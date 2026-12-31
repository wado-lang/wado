//! A template shape's `$hole_fmt` bridge: hole `k` rendered through the format
//! trait its specifier selects, into a caller's `Formatter`. Runs
//! pre-monomorphize, so the emitted trait calls resolve there.
//!
//! The `Formatter` literal a specifier builds names its fields through
//! [`FormatterField`], checked against the declaration. Its sentinels are
//! repeated in Rust, and pinned by the e2e fixture `template_format_spec.wado`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::compiler_item::{CompilerItem, FormatterField};
use crate::defs::DefId;
use crate::elaborator::trait_env::{BlanketImpl, TraitEnv};
use crate::elaborator::{ImplAsk, ImplReach, InstanceBody, InstanceImpl, InstanceOrder};
use crate::format_spec;
use crate::format_spec::{Align, FormatKind, TemplateFormatSpec};
use crate::module_source::ModuleSource;
use crate::name::{FqTraitName, LocalMethodName, MarkerBridge};
use crate::synthesis::common::{
    alloc_named_local, assign, expr_stmt, int_literal, let_mut_stmt, let_taken_stmt, local_ref,
    locals_from_params, make_synthetic_free_function, mut_ref_expr, ref_expr,
};
use crate::synthesis::traits::case_index_dispatch;
use crate::tir::{
    CallArg, FunctionRef, MonomorphInfo, ResolvedType, StructDef, TemplateId, TirBlock, TirExpr,
    TirExprKind, TirFunction, TirModule, TirParam, TirStmt, TirStmtKind, TirStruct, TirStructField,
    TypeArgMap, TypeId, TypeParamId, deref_to_depth, field_access, reinterpret,
};
use crate::token::Span;
use crate::type_table::TypeTable;

/// Every `core:prelude/format` symbol this synthesiser needs, resolved once
/// through the [`CompilerItem`] registry.
#[derive(Clone, Debug)]
pub(super) struct FormatStdlibNames {
    pub formatter: String,
    /// In the order [`Align`] names them.
    pub alignment_cases: [EnumCase; 3],
}

#[derive(Clone, Debug)]
pub(super) struct EnumCase {
    pub name: String,
    pub index: u32,
}

impl FormatStdlibNames {
    pub fn from_type_table(type_table: &TypeTable) -> Self {
        let items = type_table.compiler_items();
        let case = |item| {
            let (_, _, name, index) = items.require_enum_case(item);
            EnumCase {
                name: name.to_string(),
                index,
            }
        };
        Self {
            formatter: items.struct_name(CompilerItem::Formatter).to_string(),
            alignment_cases: [
                case(CompilerItem::AlignmentLeft),
                case(CompilerItem::AlignmentCenter),
                case(CompilerItem::AlignmentRight),
            ],
        }
    }

    /// The `Alignment` case for `align`, defaulting to right as the stdlib does.
    pub fn alignment_case(&self, align: Option<Align>) -> &EnumCase {
        match align.unwrap_or(Align::Right) {
            Align::Left => &self.alignment_cases[0],
            Align::Center => &self.alignment_cases[1],
            Align::Right => &self.alignment_cases[2],
        }
    }
}

/// Mint `$hole_fmt$<shape>(t: &S, index: i32, f: &mut Formatter)` for every
/// template shape in `module`, arm `index` rendering hole `index` through the
/// trait method its specifier selects.
pub fn synthesize_hole_fmt_helpers(
    module: &mut TirModule,
    tt: &Rc<RefCell<TypeTable>>,
    trait_env: &Arc<TraitEnv>,
) {
    let helpers = hole_fmt_helpers(&module.structs, tt, trait_env);
    module
        .functions
        .extend(helpers.into_iter().map(|f| Rc::new(RefCell::new(f))));
}

/// `$hole_fmt` for each closed template shape among `structs`. An open shape
/// gets none: it holds a hole of type `X` by `&`, and the shape `X = i32`
/// reaches holds the `i32` by value, so monomorphization builds one for each
/// concrete shape a substitution reaches.
pub(crate) fn hole_fmt_helpers(
    structs: &[TirStruct],
    tt: &Rc<RefCell<TypeTable>>,
    trait_env: &Arc<TraitEnv>,
) -> Vec<TirFunction> {
    let names = FormatStdlibNames::from_type_table(&tt.borrow());
    structs
        .iter()
        .filter_map(|s| hole_fmt_helper(s, tt, trait_env, &names))
        .collect()
}

fn hole_fmt_helper(
    s: &TirStruct,
    tt: &Rc<RefCell<TypeTable>>,
    trait_env: &Arc<TraitEnv>,
    names: &FormatStdlibNames,
) -> Option<TirFunction> {
    let (struct_type, holes) = {
        let table = tt.borrow();
        let StructDef::Anon(id) = s.def else {
            return None;
        };
        if table.anon_shape_is_open(id) {
            return None;
        }
        let shape = table.template_shape(id)?;
        let struct_type = table.find_struct_type(s.def)?;
        let holes: Vec<HoleFmtArm> = shape
            .holes
            .iter()
            .zip(&s.fields)
            .map(|(hole, field)| HoleFmtArm {
                field_type: field.type_id,
                hole_type: hole.ty,
                spec: hole.spec.as_deref().map(|spec| {
                    format_spec::parse(spec)
                        .expect("the parser rejects a malformed format specifier")
                }),
            })
            .collect();
        (struct_type, holes)
    };
    let ctx = TemplateCtx {
        tt,
        module_src: s.module_source.clone(),
        trait_env,
        names,
    };
    let mut helper = build_hole_fmt_helper(struct_type, &holes, s.span, &ctx);
    helper.module_source = s.module_source.clone();
    Some(helper)
}

/// One arm of a shape's `$hole_fmt` helper, at the hole's own index: the
/// field holding it, as the struct types it, and the hole's type and specifier.
struct HoleFmtArm {
    field_type: TypeId,
    hole_type: TypeId,
    spec: Option<TemplateFormatSpec>,
}

/// The formatter a hole with a specifier renders through, by its locals.
#[derive(Clone, Copy)]
struct OwnFormatter<'a> {
    spec: &'a TemplateFormatSpec,
    /// The caller's text, which it writes on.
    buf: u32,
    own: u32,
}

/// Build one shape's `$hole_fmt` helper: `t` is local 0, `index` local 1 and
/// `f` local 2; arm `k` renders hole `k`.
fn build_hole_fmt_helper(
    struct_type: TypeId,
    holes: &[HoleFmtArm],
    span: Span,
    ctx: &TemplateCtx,
) -> TirFunction {
    let (ref_struct_type, formatter_type, mut_ref_formatter, string_type, helper_name) = {
        let mut table = ctx.tt.borrow_mut();
        let formatter_type = table.make_compiler_struct(CompilerItem::Formatter);
        (
            table.make_ref(struct_type),
            formatter_type,
            table.make_mut_ref(formatter_type),
            table.make_compiler_struct(CompilerItem::String),
            MarkerBridge::HoleFmt.shape_name(&table.mangle_type_arg_for_generic(struct_type)),
        )
    };
    let param = |name: &str, type_id: TypeId, local_index: u32| TirParam {
        name: name.to_string(),
        type_id,
        local_index,
        is_mut: false,
        span,
    };
    let params = vec![
        param("t", ref_struct_type, 0),
        param("index", TypeTable::I32, 1),
        param("f", mut_ref_formatter, 2),
    ];
    let mut locals = locals_from_params(&params);
    let mut next_local = locals.len() as u32;
    let mut alloc = |name: &str, type_id, is_mut| {
        let name = Some(name.to_string());
        alloc_named_local(&mut next_local, &mut locals, name, type_id, is_mut)
    };
    let own_formatters: Vec<Option<OwnFormatter>> = holes
        .iter()
        .map(|hole| {
            let spec = hole.spec.as_ref().filter(|s| s.needs_formatter_fields())?;
            let buf = alloc("buf", string_type, false);
            let own = alloc("own", formatter_type, true);
            Some(OwnFormatter { spec, buf, own })
        })
        .collect();
    let local = |index: u32, name: &str, type_id: TypeId| {
        TirExpr::new(
            TirExprKind::Local {
                index,
                name: name.to_string(),
            },
            type_id,
            span,
        )
    };
    let f_local = || local(2, "f", mut_ref_formatter);
    let buf_of = |formatter: TirExpr| {
        field_access(
            formatter,
            FormatterField::Buf.index(),
            string_type,
            span,
            &ctx.tt.borrow(),
        )
    };

    let render_hole = |index: u32, hole: &HoleFmtArm, own_formatter: Option<OwnFormatter>| {
        let field = field_access(
            local(0, "t", ref_struct_type),
            index,
            hole.field_type,
            span,
            &ctx.tt.borrow(),
        );
        let kind = hole
            .spec
            .as_ref()
            .map_or(FormatKind::Display, |spec| spec.kind);
        let (dispatch, value) = {
            let tt = ctx.tt.borrow();
            (
                tt.peel_spelled_refs(hole.hole_type),
                deref_to_depth(field, 0, &tt),
            )
        };
        let render = |formatter| trait_fmt_call(dispatch, value, formatter, kind, span, ctx);
        let stmts = match own_formatter {
            None => render(f_local()),
            // Nothing reaches `f` while the hole renders, so `own` writes on
            // the very text `f` holds rather than on a copy.
            Some(OwnFormatter { spec, buf, own }) => {
                let literal = build_formatter_literal(
                    &local_ref(buf, "buf", string_type),
                    formatter_type,
                    spec,
                    ctx.tt,
                    ctx.names,
                    span,
                );
                let own_local = || local_ref(own, "own", formatter_type);
                let mut stmts = vec![
                    let_taken_stmt("buf", buf, string_type, buf_of(f_local())),
                    let_mut_stmt("own", own, formatter_type, literal),
                ];
                stmts.extend(render(mut_ref_expr(own_local(), mut_ref_formatter, span)));
                stmts.push(expr_stmt(assign(buf_of(f_local()), buf_of(own_local()))));
                stmts
            }
        };
        TirExpr::new(
            TirExprKind::Block(TirBlock::new(stmts, span)),
            TypeTable::UNIT,
            span,
        )
    };
    let dispatch = case_index_dispatch(
        local(1, "index", TypeTable::I32),
        (0..)
            .zip(holes.iter().zip(own_formatters))
            .map(|(index, (hole, own))| (index, render_hole(index, hole, own))),
        TypeTable::UNIT,
        span,
    );
    let body = TirBlock::new(vec![TirStmt::new(TirStmtKind::Expr(dispatch), span)], span);
    make_synthetic_free_function(helper_name, params, TypeTable::UNIT, body, locals)
}

/// Read-only context shared across all template-expansion helpers.
struct TemplateCtx<'a> {
    tt: &'a Rc<RefCell<TypeTable>>,
    module_src: ModuleSource,
    trait_env: &'a Arc<TraitEnv>,
    names: &'a FormatStdlibNames,
}

/// The full `Formatter { … }` literal a field-setting specifier asks for,
/// writing on `buf`.
fn build_formatter_literal(
    buf: &TirExpr,
    formatter_type: TypeId,
    spec: &TemplateFormatSpec,
    tt: &Rc<RefCell<TypeTable>>,
    names: &FormatStdlibNames,
    span: Span,
) -> TirExpr {
    let alignment_type = {
        let def = tt
            .borrow()
            .require_compiler_item_def(CompilerItem::Alignment);
        tt.borrow_mut().make_enum(def)
    };
    let align_case = names.alignment_case(spec.align);
    let fill_char = spec.fill.unwrap_or(if spec.zero_pad { '0' } else { ' ' });

    let fields = FormatterField::ALL
        .iter()
        .map(|field| {
            let value = match field {
                FormatterField::Fill => {
                    TirExpr::new(TirExprKind::CharLiteral(fill_char), TypeTable::CHAR, span)
                }
                FormatterField::Align => TirExpr::new(
                    TirExprKind::EnumConstruct {
                        enum_type: alignment_type,
                        case_index: align_case.index,
                        case_name: align_case.name.clone(),
                    },
                    alignment_type,
                    span,
                ),
                FormatterField::SignPlus => TirExpr::new(
                    TirExprKind::BoolLiteral(spec.sign_plus),
                    TypeTable::BOOL,
                    span,
                ),
                FormatterField::Alternate => TirExpr::new(
                    TirExprKind::BoolLiteral(spec.alternate),
                    TypeTable::BOOL,
                    span,
                ),
                FormatterField::ZeroPad => TirExpr::new(
                    TirExprKind::BoolLiteral(spec.zero_pad),
                    TypeTable::BOOL,
                    span,
                ),
                FormatterField::Width => {
                    int_literal(spec.width.unwrap_or(FormatterField::NO_WIDTH).into(), span)
                }
                FormatterField::Precision => int_literal(
                    spec.precision
                        .unwrap_or(FormatterField::PRECISION_DEFAULT)
                        .into(),
                    span,
                ),
                FormatterField::Indent => int_literal(0, span),
                FormatterField::Buf => buf.clone(),
            };
            TirStructField {
                value,
                field_index: field.index(),
            }
        })
        .collect();

    TirExpr::new(
        TirExprKind::StructLiteral {
            struct_type: formatter_type,
            struct_name: names.formatter.clone(),
            fields,
        },
        formatter_type,
        span,
    )
}

/// Peel a newtype receiver to its base type so a format call targets the
/// inherited impl — a newtype renders its underlying value for every format
/// kind except `Inspect` (which overrides it with the ` as Name` tag). A manual
/// `impl <Trait>` on the newtype stops the peel.
fn peel_transparent_newtype(
    type_id: TypeId,
    kind: FormatKind,
    trait_name: &FqTraitName,
    ctx: &TemplateCtx,
) -> TypeId {
    if kind == FormatKind::Inspect {
        return type_id;
    }
    let tt = ctx.tt.borrow();
    if !matches!(tt.get(type_id), ResolvedType::Newtype { .. }) {
        return type_id;
    }
    written_newtype_link(ctx.trait_env, trait_name, type_id, &tt)
        .unwrap_or_else(|| tt.reflect_structure_head(type_id))
}

/// Unified format trait dispatch: emit the `value.fmt(&mut f)` call,
/// delegating to the Wado-level trait implementation (including blanket impls).
fn trait_fmt_call(
    type_id: TypeId,
    val: TirExpr,
    fmt: TirExpr,
    kind: FormatKind,
    span: Span,
    ctx: &TemplateCtx,
) -> Vec<TirStmt> {
    let (trait_name, method) = {
        let tt = ctx.tt.borrow();
        let items = tt.compiler_items();
        let item = kind.trait_item();
        (&items.trait_fq(item), items.trait_method_def(item))
    };
    let target = peel_transparent_newtype(type_id, kind, trait_name, ctx);
    let (val, type_id) = if target == type_id {
        (val, type_id)
    } else {
        (reinterpret(val, target, span), target)
    };

    let MethodCallInfo {
        local_name,
        monomorph_info,
        impl_module,
        template,
    } = method_call_info_for_type(type_id, trait_name, method, ctx);
    let mangled = local_name.to_mangled_name();

    let ref_type = ctx.tt.borrow_mut().make_ref(type_id);
    let receiver = ref_expr(val, ref_type, span);

    let call = TirExpr::new(
        TirExprKind::method_call(
            receiver,
            FunctionRef {
                module_source: impl_module,
                name: mangled,
                template,
                monomorph_info,
                method_info: Some(local_name),
            },
            vec![],
            vec![CallArg::new(fmt, false)],
        ),
        TypeTable::UNIT,
        span,
    );
    vec![TirStmt::new(TirStmtKind::Expr(call), span)]
}

/// All information needed to build a `FunctionRef` for a trait method call on a given type.
struct MethodCallInfo {
    local_name: LocalMethodName,
    monomorph_info: Option<MonomorphInfo>,
    impl_module: ModuleSource,
    template: Option<TemplateId>,
}

/// Build `MethodCallInfo` for a trait method call on `type_id`: its name, the
/// module and template of the body it reaches, and what instantiates that.
fn method_call_info_for_type(
    type_id: TypeId,
    trait_name: &FqTraitName,
    method: DefId,
    ctx: &TemplateCtx,
) -> MethodCallInfo {
    let method_name = ctx.trait_env.defs.name(method);
    // A format trait takes no arguments.
    let local_name =
        (ctx.tt.borrow()).method_name_on(type_id, trait_name, &[], method_name.to_string());
    if let Some(info) = blanket_method_call_info(&local_name, type_id, method, ctx) {
        return info;
    }
    let tt = ctx.tt.borrow();
    let template = trait_call_template(ctx.trait_env, &local_name, type_id, &ctx.module_src, &tt);
    MethodCallInfo {
        local_name,
        monomorph_info: None,
        impl_module: template
            .as_ref()
            .map_or_else(|| ctx.module_src.clone(), |t| t.home(tt.defs())),
        template,
    }
}

/// The link of `receiver`'s newtype chain whose answer to `trait_name` a call
/// names, as the elaborator's does: the receiver, or the base it inherits the
/// answer from, whether a template or a derived body supplies it. A newtype
/// field over an enum compares by the enum's derived `eq`, named by the enum.
pub(crate) fn answering_link(
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<TypeId> {
    answering_instance(trait_name, receiver, tt).map(|(link, _)| link)
}

fn answering_instance(
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<(TypeId, InstanceBody)> {
    match instance_order(trait_name, receiver, tt)? {
        InstanceOrder::One(chosen) => Some((chain_link(receiver, chosen.depth, tt), chosen.body)),
        InstanceOrder::Nothing => None,
        InstanceOrder::Tied(blocks) => unreachable!(
            "the elaborator accepted `{}: {trait_name}`, which {blocks:?} tie on",
            tt.fq_type_name(receiver)
        ),
    }
}

/// The template a call instantiates from `body`, `of_block` finding it in a
/// written block; `None` where the compiler supplies it.
fn instance_template(
    body: InstanceBody,
    tt: &TypeTable,
    of_block: impl FnOnce(DefId) -> Option<TemplateId>,
) -> Option<TemplateId> {
    match body {
        InstanceBody::Block(block) => of_block(block),
        InstanceBody::Supplied => None,
        InstanceBody::EqFromCmp(block) => Some(PairedEq::in_block(block, tt).template()),
    }
}

/// The type a call answered at `depth` along the chain the solver walks from
/// `receiver` is named by.
fn chain_link(receiver: TypeId, depth: u32, tt: &TypeTable) -> TypeId {
    let mut level = receiver;
    for _ in 0..depth {
        level = match tt.get(level) {
            ResolvedType::Newtype { base_type, .. } => *base_type,
            ResolvedType::Flags { .. } => TypeTable::U32,
            _ => unreachable!("the solver's chain from `{receiver:?}` has no level {depth}"),
        };
    }
    level
}

/// The template a call of the trait method `info` on `receiver` instantiates,
/// else the derived body beside the type the call is named by. A type of no
/// module, such as a `fn(..)`, is derived for in each module `using` it. `None`
/// while the receiver's head awaits substitution.
pub(crate) fn trait_call_template(
    trait_env: &TraitEnv,
    info: &LocalMethodName,
    receiver: TypeId,
    using: &ModuleSource,
    tt: &TypeTable,
) -> Option<TemplateId> {
    if tt.receiver_head_awaits_substitution(receiver) {
        return None;
    }
    let trait_name = info.trait_name.as_ref()?;
    let answer = answering_instance(trait_name, receiver, tt);
    let written = answer.and_then(|(_, body)| {
        instance_template(body, tt, |block| {
            trait_env.named_template(block, info.declared_method_name())
        })
    });
    if let Some(template) = written {
        return Some(template.called_by(info));
    }
    let link = answer.map_or(receiver, |(link, _)| link);
    let home = tt.impl_home(link).unwrap_or_else(|| using.clone());
    Some(TemplateId::derived(home, info))
}

/// The template a call of `info` on the concrete `receiver` instantiates, a
/// derived body included; `None` for an inherent method no block writes.
pub(crate) fn method_template_at(
    trait_env: &TraitEnv,
    info: &LocalMethodName,
    receiver: TypeId,
    using: &ModuleSource,
    tt: &TypeTable,
) -> Option<TemplateId> {
    let receiver = tt.peel_spelled_refs(receiver);
    if info.trait_name.is_some() {
        return trait_call_template(trait_env, info, receiver, using, tt);
    }
    inherent_method_template(trait_env, info.declared_method_name(), receiver, tt)
        .map(|template| template.called_by(info))
}

/// The inherent block answering `receiver.method()`, else the one a newtype
/// inherits it from.
fn inherent_method_template(
    trait_env: &TraitEnv,
    method: &str,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<TemplateId> {
    trait_env
        .answering_template(
            &tt.impl_receiver_key(receiver),
            None,
            &[],
            method,
            |block| tt.solver().impl_reaches_instance(tt, None, block, receiver),
        )
        .or_else(|| match tt.get(receiver) {
            ResolvedType::Newtype { base_type, .. } => {
                inherent_method_template(trait_env, method, *base_type, tt)
            }
            _ => None,
        })
}

/// Whether a written impl of `trait_` with methods reaches `receiver` itself.
pub(crate) fn written_impl_reaches(
    trait_env: &TraitEnv,
    trait_: DefId,
    receiver: TypeId,
    tt: &TypeTable,
) -> bool {
    written_impl_reaches_where(trait_env, trait_, receiver, tt, |_| true)
}

/// [`written_impl_reaches_by`] as the solver answers each block's reach,
/// asked in no frame: a written impl's target reaches a receiver whatever
/// bounds its binders carry.
pub(crate) fn written_impl_reaches_where(
    trait_env: &TraitEnv,
    trait_: DefId,
    receiver: TypeId,
    tt: &TypeTable,
    admits: impl Fn(DefId) -> bool,
) -> bool {
    let solver = tt.solver();
    written_impl_reaches_by(trait_env, trait_, receiver, tt, |block| {
        admits(block) && solver.impl_reaches_instance(tt, None, block, receiver)
    })
}

/// Whether a written impl of `trait_` with methods for which `reaches` holds
/// is filed under `receiver`'s key.
pub(crate) fn written_impl_reaches_by(
    trait_env: &TraitEnv,
    trait_: DefId,
    receiver: TypeId,
    tt: &TypeTable,
    reaches: impl Fn(DefId) -> bool,
) -> bool {
    if matches!(tt.get(receiver), ResolvedType::Function { .. }) {
        return trait_env
            .methodful_function_impls(trait_)
            .into_iter()
            .any(reaches);
    }
    trait_env
        .methodful_impls_by_receiver(&tt.impl_receiver_key(receiver), trait_)
        .any(reaches)
}

/// The trait's `eq` emitted into the block of a `cmp` written alone.
#[derive(Clone, Copy)]
pub(crate) struct PairedEq {
    pub(crate) eq: DefId,
    pub(crate) block: DefId,
}

impl PairedEq {
    fn in_block(block: DefId, tt: &TypeTable) -> Self {
        let eq = tt.compiler_items().trait_method_def(CompilerItem::Eq);
        Self { eq, block }
    }

    pub(crate) fn template(self) -> TemplateId {
        TemplateId::in_block(self.eq, self.block)
    }
}

/// The `eq` that a `cmp` written alone gives `instance`, when `trait_` is
/// `Eq`. It is the instance's own, as a written one would be, so a newtype
/// answers `==` with it rather than with its base's.
pub(crate) fn eq_from_written_cmp(
    trait_: DefId,
    instance: TypeId,
    tt: &TypeTable,
) -> Option<PairedEq> {
    if tt.compiler_items().trait_def(CompilerItem::Eq) != Some(trait_) {
        return None;
    }
    let (CompilerItem::Ord, block) = tt.solver().comparison_written_alone(tt, instance)? else {
        return None;
    };
    Some(PairedEq::in_block(block, tt))
}

/// Whether `type_id` is one of the five reflection kinds, i.e. whether a
/// `Reflect*`-bounded blanket can claim it.
pub(crate) fn has_reflect_kind(type_id: TypeId, tt: &TypeTable) -> bool {
    tt.reflect_kind(type_id).is_some()
}

/// The blanket the order selects for `receiver`, at whichever level of its
/// newtype chain answers (WEP 2026-09-01).
pub(crate) fn ranked_blanket<'a>(
    trait_env: &'a TraitEnv,
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<&'a BlanketImpl> {
    blanket_link(trait_env, trait_name, receiver, tt).map(|(blanket, _)| blanket)
}

/// [`ranked_blanket`] with the link of `receiver`'s chain it answers.
fn blanket_link<'a>(
    trait_env: &'a TraitEnv,
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<(&'a BlanketImpl, TypeId)> {
    let InstanceOrder::One(InstanceImpl {
        body: InstanceBody::Block(block),
        depth,
    }) = instance_order(trait_name, receiver, tt)?
    else {
        return None;
    };
    let blanket = trait_env.blanket_of_block(block)?;
    Some((blanket, chain_link(receiver, depth, tt)))
}

/// What the order selects for `trait_name`, its arguments included, on
/// `receiver`.
fn instance_order(
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<InstanceOrder> {
    tt.solver()
        .instance_order_named(tt, receiver, trait_name.canonical()?, trait_name.args())
}

/// The link of `receiver`'s chain whose written impl of `trait_name` the order
/// selects, with its depth: the receiver itself at depth 0.
fn written_impl_link(
    trait_env: &TraitEnv,
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<(TypeId, u32)> {
    let InstanceOrder::One(InstanceImpl { body, depth }) =
        instance_order(trait_name, receiver, tt)?
    else {
        return None;
    };
    let written = match body {
        InstanceBody::Block(block) => trait_env.blanket_of_block(block).is_none(),
        InstanceBody::EqFromCmp(_) => true,
        InstanceBody::Supplied => false,
    };
    written.then(|| (chain_link(receiver, depth, tt), depth))
}

/// Whether the order answers `receiver: trait_name` with an impl written for
/// `receiver` itself, or the `Eq` a `cmp` it writes alone gives it.
pub(crate) fn written_impl_at(
    trait_env: &TraitEnv,
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> bool {
    written_impl_link(trait_env, trait_name, receiver, tt).is_some_and(|(_, depth)| depth == 0)
}

/// The newtype link at or below `receiver` whose written impl of `trait_name`
/// the order selects.
pub(crate) fn written_newtype_link(
    trait_env: &TraitEnv,
    trait_name: &FqTraitName,
    receiver: TypeId,
    tt: &TypeTable,
) -> Option<TypeId> {
    written_impl_link(trait_env, trait_name, tt.peel_spelled_refs(receiver), tt)
        .map(|(link, _)| link)
        .filter(|&link| matches!(tt.get(link), ResolvedType::Newtype { .. }))
}

/// Whether a blanket derives over reflection: one of its receiver-param bounds
/// is a `Reflect*` trait.
pub(crate) fn blanket_is_reflect_keyed(blanket: &BlanketImpl, tt: &TypeTable) -> bool {
    let items = tt.compiler_items();
    (blanket.bound_traits.iter())
        .any(|&bound| (items.trait_among(bound, &CompilerItem::REFLECT_KINDS)).is_some())
}

/// The blanket a `type_id.trait::method()` call dispatches to where the order
/// selects one at the receiver itself, with the blanket's module and method
/// template. One a newtype inherits from its base is called by the base's name,
/// which [`answering_link`] names.
pub(crate) fn blanket_dispatch_for(
    trait_env: &TraitEnv,
    type_id: TypeId,
    trait_name: &FqTraitName,
    method: DefId,
    tt: &mut TypeTable,
) -> Option<(MonomorphInfo, ModuleSource, TemplateId)> {
    let method_name = trait_env.defs.name(method);
    let (blanket, link) = blanket_link(trait_env, trait_name, type_id, tt)?;
    if link != type_id {
        return None;
    }
    let blanket_module = blanket.module.clone();
    let generic_name = LocalMethodName::new(
        blanket.receiver_binder(tt.defs()),
        Some(trait_name.clone()),
        method_name.to_string(),
    )
    .to_mangled_name();
    let impl_type_args = blanket_impl_args(blanket, type_id, &[], tt)?;
    let template = trait_env
        .method_template(blanket.def, method)
        .unwrap_or_else(|| panic!("a blanket of `{trait_name}` provides no `{method_name}`"));
    Some((
        MonomorphInfo {
            generic_name,
            impl_type_args,
            method_type_args: vec![],
        },
        blanket_module,
        template,
    ))
}

/// The type args a value blanket's instance keys on for `receiver`, reached at
/// `trait_args`, each projection recorded on it; `None` where one does not
/// resolve, so the blanket does not apply. The trait arguments settle the
/// slots only they name (`T` in `impl<S, T> Put<T> for S`); a call that has
/// none to give leaves such a blanket unresolved.
pub(crate) fn blanket_impl_args(
    blanket: &BlanketImpl,
    receiver: TypeId,
    trait_args: &[TypeId],
    tt: &mut TypeTable,
) -> Option<Vec<TypeId>> {
    let slots = blanket_settled_slots(blanket, receiver, trait_args, tt);
    (0..)
        .take(blanket.param_sources.len())
        .map(|index| {
            let slot = TypeParamId {
                owner: blanket.def,
                index,
            };
            slots.get(&slot).copied()
        })
        .collect()
}

/// The slots of `blanket` that `receiver` and `trait_args` settle, as the
/// solver binds them: the receiver's own, what the trait arguments bind, and
/// what its bounds project off those. None where the blanket's target or trait
/// arguments miss them.
pub(crate) fn blanket_settled_slots(
    blanket: &BlanketImpl,
    receiver: TypeId,
    trait_args: &[TypeId],
    tt: &mut TypeTable,
) -> TypeArgMap {
    let ask = ImplAsk::Whole {
        receiver: Some(receiver),
        trait_args,
    };
    match tt.solver().impl_binding_at(tt, None, blanket.def, ask) {
        ImplReach::Binds(slots) => slots,
        ImplReach::Misses => TypeArgMap::default(),
    }
}

/// The call through the blanket providing `local_name` where no written impl
/// does.
fn blanket_method_call_info(
    local_name: &LocalMethodName,
    type_id: TypeId,
    method: DefId,
    ctx: &TemplateCtx,
) -> Option<MethodCallInfo> {
    let trait_name = local_name.trait_name.as_ref()?;
    let (monomorph_info, blanket_module, template) = blanket_dispatch_for(
        ctx.trait_env,
        type_id,
        trait_name,
        method,
        &mut ctx.tt.borrow_mut(),
    )?;
    Some(MethodCallInfo {
        local_name: local_name.clone(),
        monomorph_info: Some(monomorph_info),
        impl_module: blanket_module,
        template: Some(template),
    })
}
