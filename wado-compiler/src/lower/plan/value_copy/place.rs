//! What an expression names, for every analysis in this module that asks. The
//! answer keeps "a value of its own" apart from "a place this walk cannot
//! follow": an analysis may ignore the first and must not ignore the second.

use super::funcset::{FuncKeyMap, FuncKeySet};
use super::needs_value_copy;
use crate::compiler_item::{CompilerItem, CompilerItems};
use crate::flat_package::FlatPackage;
use crate::hashmap::IndexMap;
use crate::lower::plan::value_copy::analyze::{carries_no_storage, returned_value};
use crate::lower::plan::value_copy::callgraph;
use crate::name::{LocalMethodName, is_contract_arg};
use crate::tir::{
    BuiltinDeclarations, CallArg, FunctionRef, ResolvedType, TirExpr, TirExprKind, TirFunction,
    TirParam, TirPattern, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
};
use crate::tir_visitor::TirRefVisitor;
use crate::type_table::TypeTable;

/// One step of a projection.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Selector {
    /// A struct field, with the type carrying it: what an interprocedural
    /// consumer keys on.
    Field {
        owner: TypeId,
        index: u32,
    },
    Variant(u32),
    Index,
}

impl Selector {
    #[must_use]
    pub fn field_index(self) -> Option<u32> {
        match self {
            Selector::Field { index, .. } => Some(index),
            Selector::Variant(_) | Selector::Index => None,
        }
    }
}

/// A storage location: a root local plus a root-first chain of projections.
/// `self.rows[0]` is `{ root: self, selectors: [Field(rows), Index] }`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Place {
    pub root: u32,
    pub selectors: Vec<Selector>,
    /// The chain read a reference part (a field, an element, a payload), so the
    /// root only references what it ends at. [`Resolver::names`] must set it as
    /// it walks — it resolves through a local binding and through a callee's
    /// [`ReturnPath`], which a second walk over the expression's syntax would
    /// follow neither of.
    pub through_ref: bool,
}

impl Place {
    #[must_use]
    pub fn local(root: u32) -> Self {
        Self {
            root,
            selectors: Vec::new(),
            through_ref: false,
        }
    }

    /// Whether every step this path takes is a field, so each `(owner, index)`
    /// along it is a key a caller can look a write up by. An `Index` or a
    /// `Variant` names no type of its own, and a `Field` past one answers for
    /// the element rather than the container the caller holds.
    #[must_use]
    pub fn field_addressable(&self) -> bool {
        !self
            .selectors
            .iter()
            .any(|s| matches!(s, Selector::Index | Selector::Variant(_)))
    }
}

/// What an expression names.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Names {
    /// Exactly this storage.
    Place(Place),
    /// A value of its own — a literal, an arithmetic result, a call that
    /// returns owned storage. Nothing else names it.
    Value,
    /// A place this walk cannot name. Every consumer owes this its
    /// conservative answer.
    Unknown,
}

/// What each local stands for. Covers every binder that hands out a name: a
/// reference, an accessor's result, a destructuring pattern, a re-seated
/// reference.
#[derive(Default)]
pub struct Bindings {
    map: IndexMap<u32, Names>,
}

impl Bindings {
    fn get(&self, local: u32) -> Option<&Names> {
        self.map.get(&local)
    }

    fn set(&mut self, local: u32, names: Names) {
        self.map.insert(local, names);
    }
}

/// The projection an accessor returns out of one of its parameters.
#[derive(Clone, Debug)]
pub struct ReturnPath {
    /// Which parameter the path is rooted at, by position. An accessor need not
    /// hand out its receiver: `StructField::get(&self, v: &T) -> F` reads a
    /// field of `v`, and reading that as `self` names the wrong storage.
    pub param: usize,
    pub selectors: Vec<Selector>,
    /// [`Place::through_ref`] for the place this path lands on, so even a
    /// fresh argument does not own it.
    pub through_ref: bool,
}

/// Which projection of which parameter each accessor returns. A call with no
/// entry returns storage this walk cannot place.
pub type ReturnPaths = FuncKeyMap<ReturnPath>;

/// The projection each function returns out of one of its parameters, for the
/// calls that name storage rather than build it.
///
/// A least fixpoint, because an accessor is routinely written over another one
/// (`fn first(&self) -> &T { return self.rows.get(0) }`) and a single pass
/// resolves the inner call to [`Names::Unknown`]. Monotone: knowing more only
/// turns an `Unknown` into a place, so a recorded entry stays valid.
#[must_use]
pub fn compute_return_paths(
    flat: &FlatPackage,
    call_graph: &callgraph::CallGraph,
    type_table: &TypeTable,
    returns_owned: &FuncKeySet,
    builtins: &BuiltinDeclarations,
) -> ReturnPaths {
    let mut paths = ReturnPaths::default();
    call_graph.solve(flat, |id| {
        let func = flat.functions[id as usize].borrow();
        if paths.get(&func.module_source, &func.name).is_some() {
            return false;
        }
        let Some(body) = &func.body else {
            return false;
        };
        // A returned construction hands its payload out uncopied, so a value
        // the copy rules defend counts alongside a reference.
        if !carries_storage(func.return_type, type_table) {
            return false;
        }
        let resolver = Resolver::new(&func, type_table, &paths, returns_owned, builtins);
        let mut returned = ReturnedPlace {
            resolver: &resolver,
            names: None,
        };
        returned.visit_block(body);
        let Some(Names::Place(place)) = returned.names else {
            return false;
        };
        let Some(param) = param_position(&func.params, place.root)
            .filter(|&i| names_caller_storage(&func.params[i], type_table))
        else {
            return false;
        };
        paths.insert(
            func.module_source.clone(),
            func.name.clone(),
            ReturnPath {
                param,
                selectors: place.selectors,
                through_ref: place.through_ref,
            },
        );
        true
    });
    paths
}

/// The single place a body returns, or `None` where it returns more than one.
struct ReturnedPlace<'r, 'a> {
    resolver: &'r Resolver<'a>,
    names: Option<Names>,
}

impl TirRefVisitor for ReturnedPlace<'_, '_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Return { value: Some(value) } = &stmt.kind {
            // A returned construction hands its payload out uncopied, so the
            // storage the call names is the payload's; an empty case carries
            // none and abstains.
            let value = returned_value(value, true, self.resolver.type_table);
            if !carries_no_storage(value) {
                let names = self.resolver.names(value);
                self.names = match self.names.take() {
                    None => Some(names),
                    Some(seen) if seen == names => Some(seen),
                    Some(_) => Some(Names::Unknown),
                };
            }
        }
        self.walk_stmt(stmt);
    }
}

/// Resolve expressions of one function against what its locals stand for.
pub struct Resolver<'a> {
    type_table: &'a TypeTable,
    /// What each accessor returns out of its receiver.
    return_paths: &'a ReturnPaths,
    /// Callees whose result is storage of its own. Every other hands back
    /// something this walk will not guess at.
    returns_owned: &'a FuncKeySet,
    /// Where each builtin declared its result comes from.
    builtins: &'a BuiltinDeclarations,
    /// Parameters naming the caller's storage, by position and the type they
    /// name. The only roots a write in this body reaches out through.
    caller_storage: IndexMap<u32, (u32, TypeId)>,
    bindings: Bindings,
}

impl<'a> Resolver<'a> {
    /// Walk `func` once, recording what each of its locals stands for. A
    /// reference parameter stands for its caller's storage.
    #[must_use]
    pub fn new(
        func: &TirFunction,
        type_table: &'a TypeTable,
        return_paths: &'a ReturnPaths,
        returns_owned: &'a FuncKeySet,
        builtins: &'a BuiltinDeclarations,
    ) -> Self {
        let mut resolver = Self {
            type_table,
            return_paths,
            returns_owned,
            builtins,
            caller_storage: IndexMap::default(),
            bindings: Bindings::default(),
        };
        for (position, param) in func.params.iter().enumerate() {
            if !names_caller_storage(param, type_table) {
                continue;
            }
            let owner = field_owner(param.type_id, type_table);
            resolver
                .caller_storage
                .insert(param.local_index, (position as u32, owner));
        }
        if let Some(body) = &func.body {
            let mut collector = BindingCollector {
                resolver: &mut resolver,
            };
            collector.visit_block(body);
        }
        resolver
    }

    /// What `local` stands for, where a binder gave it a name.
    #[must_use]
    pub fn binding(&self, local: u32) -> Option<Names> {
        self.bindings.get(local).cloned()
    }

    /// The type of the caller's storage `local` names, for a parameter naming
    /// it.
    #[must_use]
    pub fn caller_type(&self, local: u32) -> Option<TypeId> {
        self.caller_storage.get(&local).map(|(_, owner)| *owner)
    }

    /// Which of the caller's handles `local` is, for a parameter naming a
    /// caller's storage.
    #[must_use]
    pub fn caller_position(&self, local: u32) -> Option<u32> {
        self.caller_storage
            .get(&local)
            .map(|(position, _)| *position)
    }

    /// Whether `expr` is a call handing back the storage of an argument it was
    /// given by value rather than by reference. The result names that
    /// argument's place either way, but only one given by reference has an
    /// owner whose later writes an alias analysis can refuse a share on.
    #[must_use]
    pub fn hands_back_by_value(&self, expr: &TirExpr) -> bool {
        let TirExprKind::Call { func, args, .. } = &expr.kind else {
            return false;
        };
        self.builtins.part_of_params(&**func).is_some_and(|params| {
            params
                .iter()
                .any(|&p| !self.type_table.is_reference(arg_at(func, args, p).type_id))
        })
    }

    /// The projection `func` returns out of one of its parameters.
    #[must_use]
    pub fn return_path(&self, func: &FunctionRef) -> Option<&ReturnPath> {
        self.return_paths.get(&func.module_source, &func.name)
    }

    /// What `expr` names. Total over the expression kinds: a shape with no arm
    /// of its own is [`Self::unclassified`], never silently nothing.
    #[must_use]
    pub fn names(&self, expr: &TirExpr) -> Names {
        match &expr.kind {
            TirExprKind::Local { index, .. } => self
                .bindings
                .get(*index)
                .cloned()
                .unwrap_or(Names::Place(Place::local(*index))),
            TirExprKind::FieldAccess {
                expr: inner,
                field_index,
                ..
            } => self.part(
                self.project(
                    inner,
                    Selector::Field {
                        owner: field_owner(inner.type_id, self.type_table),
                        index: *field_index,
                    },
                ),
                expr.type_id,
            ),
            TirExprKind::VariantPayload {
                expr: inner,
                case_index,
                ..
            } => self.part(
                self.project(inner, Selector::Variant(*case_index)),
                expr.type_id,
            ),
            TirExprKind::Index { expr: inner, .. } => {
                self.part(self.project(inner, Selector::Index), expr.type_id)
            }
            TirExprKind::Cast { expr: inner, .. }
            | TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: inner,
            } => self.names(inner),
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => match self.names(inner) {
                Names::Place(p) => Names::Place(p),
                Names::Value | Names::Unknown => Names::Unknown,
            },
            // A member read references the slot in place, so it names the storage
            // of the one parameter its result is part of, one `Index` further
            // in. `Index` is the honest selector: the index is a runtime value,
            // so which component it lands on is not known here.
            TirExprKind::Call { func, args, .. } if self.builtins.declares(&**func) => {
                match self.builtins.part_of_params(&**func) {
                    Some(&[p]) => self.part(
                        self.project(arg_at(func, args, p), Selector::Index),
                        expr.type_id,
                    ),
                    // `builtin::select` hands back one of two, naming neither.
                    _ => self.unclassified(expr),
                }
            }
            TirExprKind::Call { func, args, .. } => {
                match self.return_path(func) {
                    Some(path) => match self.names(arg_at(func, args, path.param)) {
                        Names::Place(mut place) => {
                            place.selectors.extend(path.selectors.iter().copied());
                            place.through_ref |= path.through_ref;
                            Names::Place(place)
                        }
                        // A fresh receiver does not own what it references.
                        Names::Value if path.through_ref => Names::Unknown,
                        other => other,
                    },
                    None if self.returns_owned.contains(&func.module_source, &func.name) => {
                        Names::Value
                    }
                    None => self.unclassified(expr),
                }
            }
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::StructLiteral { .. }
            | TirExprKind::TupleLiteral { .. }
            | TirExprKind::ArrayLiteral { .. }
            | TirExprKind::VariantConstruct { .. }
            | TirExprKind::EnumConstruct { .. }
            | TirExprKind::Binary { .. } => Names::Value,
            _ => self.unclassified(expr),
        }
    }

    /// What a result no arm classifies names. One carrying no storage aliases
    /// nothing, whatever computed it.
    fn unclassified(&self, expr: &TirExpr) -> Names {
        if carries_storage(expr.type_id, self.type_table) {
            Names::Unknown
        } else {
            Names::Value
        }
    }

    /// What a part of type `part_type` names, out of a value `whole` names. A
    /// reference part points to storage its holder does not own, as an
    /// iterator's `repr` points to the list it walks, so a fresh holder does
    /// not make what it points at fresh.
    fn part(&self, whole: Names, part_type: TypeId) -> Names {
        if !self.type_table.is_reference(part_type) {
            return whole;
        }
        match whole {
            Names::Place(mut place) => {
                place.through_ref = true;
                Names::Place(place)
            }
            Names::Value | Names::Unknown => Names::Unknown,
        }
    }

    fn project(&self, inner: &TirExpr, selector: Selector) -> Names {
        match self.names(inner) {
            Names::Place(mut place) => {
                place.selectors.push(selector);
                Names::Place(place)
            }
            Names::Value => Names::Value,
            Names::Unknown => Names::Unknown,
        }
    }

    /// Bind a sub-pattern matching a part of type `part_type`, as its holder
    /// declares it, of what `whole` names. A binding's own type cannot stand
    /// in: match ergonomics adds a reference to it.
    fn bind_part(&mut self, pattern: &TirPattern, whole: &Names, part_type: TypeId) {
        let part = self.part(whole.clone(), part_type);
        self.bind_pattern(pattern, &part, part_type);
    }

    /// Bind `pattern`, matching a value of type `matched`, to what `base`
    /// names.
    fn bind_pattern(&mut self, pattern: &TirPattern, base: &Names, matched: TypeId) {
        match pattern {
            TirPattern::Binding { local_index, .. } | TirPattern::Narrow { local_index, .. } => {
                self.bindings.set(*local_index, base.clone());
            }
            TirPattern::Struct {
                struct_type,
                fields,
                ..
            } => {
                let owner = field_owner(*struct_type, self.type_table);
                let field_types = self
                    .type_table
                    .struct_field_types(owner)
                    .expect("a struct pattern matches a registered struct");
                for field in fields {
                    let nested = match base {
                        Names::Place(place) => {
                            let mut place = place.clone();
                            place.selectors.push(Selector::Field {
                                owner,
                                index: field.field_index,
                            });
                            Names::Place(place)
                        }
                        Names::Value => Names::Value,
                        Names::Unknown => Names::Unknown,
                    };
                    let field_type = field_types[field.field_index as usize];
                    self.bind_part(&field.pattern, &nested, field_type);
                }
            }
            // The binding names the value the pattern tested, not a projection of
            // it: deepening by the payload's selector is sound and measures worse.
            TirPattern::Tuple(elements, _) => {
                let element_types = self
                    .type_table
                    .tuple_representation(self.type_table.peel_refs(matched))
                    .expect("a tuple pattern matches a tuple");
                assert!(elements.len() <= element_types.len());
                for (element, &element_type) in elements.iter().zip(&element_types) {
                    self.bind_part(element, base, element_type);
                }
            }
            TirPattern::Variant {
                bindings,
                payload_type,
                ..
            } => {
                for binding in bindings {
                    self.bind_part(binding, base, *payload_type);
                }
            }
            TirPattern::Or(alternatives) => {
                for pattern in alternatives {
                    self.bind_pattern(pattern, base, matched);
                }
            }
            TirPattern::Wildcard
            | TirPattern::Literal(_)
            | TirPattern::Enum { .. }
            | TirPattern::ConstantValue { .. }
            | TirPattern::Range { .. }
            | TirPattern::PerInstance { .. } => {}
        }
    }
}

/// The expression a place projection is taken over, or `None` for anything
/// else. Names the node set every place walk here shares.
#[must_use]
pub fn projection_base(expr: &TirExpr) -> Option<&TirExpr> {
    match &expr.kind {
        TirExprKind::FieldAccess { expr: inner, .. }
        | TirExprKind::VariantPayload { expr: inner, .. }
        | TirExprKind::Index { expr: inner, .. }
        | TirExprKind::Cast { expr: inner, .. }
        | TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef | TirUnaryOp::Deref,
            expr: inner,
        } => Some(inner),
        _ => None,
    }
}

/// Whether this is a local or a projection over one — the shapes the TIR itself
/// spells as a place. Every other is something built.
#[must_use]
pub fn is_place(expr: &TirExpr) -> bool {
    place_walk(expr, None)
}

/// [`is_place`] over the source's wider place grammar — a global reads as
/// `GlobalVarGet`, `a[i]` as a call to the indexing accessor. What a `&mut self`
/// receiver is asked, since only a place may write through to the caller.
#[must_use]
pub fn is_source_place(expr: &TirExpr, items: &CompilerItems) -> bool {
    place_walk(expr, Some(items))
}

/// `{ local = value; local }`, a binding a contract check makes of a call's
/// argument where the value is evaluated. Nothing but the check and the call
/// reads the local, so the value may be bound uncopied. An assert's operand
/// capture makes the same shape, but its local is read again by the failure
/// branch, so it is no such binding.
pub struct InPlaceBinding<'e> {
    pub local: u32,
    /// The assignment's target, the `local` written.
    pub target: &'e TirExpr,
    pub value: &'e TirExpr,
    /// The trailing read of `local`.
    pub read: &'e TirExpr,
}

/// `stmts` as an [`InPlaceBinding`], if they are one.
#[must_use]
pub fn in_place_binding(stmts: &[TirStmt]) -> Option<InPlaceBinding<'_>> {
    let [assign, read] = stmts else {
        return None;
    };
    let (
        TirStmtKind::Expr(TirExpr {
            kind: TirExprKind::Assign { target, value },
            ..
        }),
        TirStmtKind::Expr(
            read @ TirExpr {
                kind: TirExprKind::Local { index, name },
                ..
            },
        ),
    ) = (&assign.kind, &read.kind)
    else {
        return None;
    };
    (is_contract_arg(name)
        && matches!(target.kind, TirExprKind::Local { index: assigned, .. } if assigned == *index))
    .then_some(InPlaceBinding {
        local: *index,
        target,
        value,
        read,
    })
}

/// What `&referent` takes the value of: the value an in-place binding binds
/// ([`in_place_binding`]), or `referent` itself.
#[must_use]
pub fn borrowed_value(referent: &TirExpr) -> &TirExpr {
    match &referent.kind {
        TirExprKind::Block(block) => {
            in_place_binding(&block.stmts).map_or(referent, |binding| binding.value)
        }
        _ => referent,
    }
}

/// The value a shared borrow `&value` takes when the reference refers to a
/// value of its own: `value` names no storage, or the `&` copies it
/// ([`TypeTable::ref_is_copy`]).
#[must_use]
pub fn borrowed_own_value<'e>(expr: &'e TirExpr, type_table: &TypeTable) -> Option<&'e TirExpr> {
    let TirExprKind::Unary {
        op: TirUnaryOp::Ref,
        expr: referent,
    } = &expr.kind
    else {
        return None;
    };
    let value = borrowed_value(referent);
    (type_table.ref_is_copy(expr.type_id) || !names_storage(value, type_table)).then_some(value)
}

/// Whether `value` is storage a reference to it reaches: a source place,
/// what a reference reads, or a projection of either. A field of a call's
/// result is none of them, so `&value` there refers to a value of its own,
/// unless that result is a reference the projection reads through.
#[must_use]
pub fn names_storage(value: &TirExpr, type_table: &TypeTable) -> bool {
    if is_source_place(value, type_table.compiler_items()) {
        return true;
    }
    match &value.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            ..
        } => true,
        _ => projection_base(value).is_some_and(|base| {
            type_table.is_reference(base.type_id) || names_storage(base, type_table)
        }),
    }
}

fn place_walk(expr: &TirExpr, source_forms: Option<&CompilerItems>) -> bool {
    match &expr.kind {
        TirExprKind::Local { .. } => true,
        TirExprKind::GlobalVarGet { .. } => source_forms.is_some(),
        TirExprKind::Call { func, args, .. } => source_forms.is_some_and(|items| {
            is_index_accessor(func, items)
                && args
                    .first()
                    .is_some_and(|a| place_walk(&a.expr, source_forms))
        }),
        _ => projection_base(expr).is_some_and(|inner| place_walk(inner, source_forms)),
    }
}

/// The values a source place computes on its way to the storage, in the order
/// it computes them: the subscripts along its index chain.
pub fn source_place_subscripts_mut<'e>(
    expr: &'e mut TirExpr,
    items: &CompilerItems,
) -> Vec<&'e mut TirExpr> {
    let mut subscripts = Vec::new();
    collect_subscripts(expr, items, &mut subscripts);
    subscripts
}

fn collect_subscripts<'e>(
    expr: &'e mut TirExpr,
    items: &CompilerItems,
    out: &mut Vec<&'e mut TirExpr>,
) {
    match &mut expr.kind {
        TirExprKind::Index { expr: inner, index } => {
            collect_subscripts(inner, items, out);
            out.push(index);
        }
        TirExprKind::Call { func, args, .. } if is_index_accessor(func, items) => {
            let mut args = args.iter_mut();
            let container = args
                .next()
                .expect("an index accessor takes its container first");
            collect_subscripts(&mut container.expr, items, out);
            out.extend(args.map(|arg| &mut arg.expr));
        }
        TirExprKind::FieldAccess { expr: inner, .. }
        | TirExprKind::VariantPayload { expr: inner, .. }
        | TirExprKind::Cast { expr: inner, .. }
        | TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef | TirUnaryOp::Deref,
            expr: inner,
        } => collect_subscripts(inner, items, out),
        _ => {}
    }
}

/// Whether this callee is what `a[i]` dispatches to: the `Index*` trait method,
/// or the `array_get_*` builtin under it. Both take the container as `args[0]`.
pub fn is_index_accessor(func: &FunctionRef, items: &CompilerItems) -> bool {
    if let Some(intrinsic) = func.intrinsic() {
        return matches!(
            intrinsic,
            "array_get_value" | "array_get_value_u8" | "array_get_ref" | "array_get_ref_mut"
        );
    }
    implements_one_of(
        func,
        items,
        &[
            CompilerItem::IndexValue,
            CompilerItem::IndexRef,
            CompilerItem::IndexRefMut,
        ],
    )
}

/// Whether this callee is what `a[i] = v` dispatches to: `IndexAssign`.
pub fn is_index_assign(func: &FunctionRef, items: &CompilerItems) -> bool {
    implements_one_of(func, items, &[CompilerItem::IndexAssign])
}

/// Whether the method `func` calls implements one of the traits `traits`.
fn implements_one_of(func: &FunctionRef, items: &CompilerItems, traits: &[CompilerItem]) -> bool {
    func.method_info
        .as_ref()
        .and_then(LocalMethodName::trait_decl)
        .is_some_and(|declared| items.trait_among(declared, traits).is_some())
}

/// The place an argument names, past the `&`/`&mut` it is wrapped in.
#[must_use]
pub fn unwrap_ref(argument: &TirExpr) -> &TirExpr {
    match &argument.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr,
        } => expr,
        _ => argument,
    }
}

/// The place of this body a `&self` / `&mut self` receiver is taken of, or
/// `None` where it reaches its referent through a reference: `&*r`, or a
/// reference value such as a capture holding one. That referent is no place
/// this body owns.
#[must_use]
pub fn receiver_place(receiver: &TirExpr) -> Option<&TirExpr> {
    match &receiver.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr,
        } if !matches!(
            expr.kind,
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                ..
            }
        ) =>
        {
            Some(expr)
        }
        _ => None,
    }
}

/// The root local a place expression is taken over. Needs no types, so a
/// consumer wanting only the root needs no resolver.
#[must_use]
pub fn place_root(expr: &TirExpr) -> Option<u32> {
    match &expr.kind {
        TirExprKind::Local { index, .. } => Some(*index),
        // A deref leaves the root's own storage for whatever it points at, which
        // is no local of this body.
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            ..
        } => None,
        _ => place_root(projection_base(expr)?),
    }
}

/// The field indices `expr` selects from its [`place_root`] outward, up to the
/// first step that is no field, so the chain covers everything that step
/// reaches.
#[must_use]
pub fn field_chain(expr: &TirExpr) -> Vec<u32> {
    fn walk(expr: &TirExpr, chain: &mut Vec<u32>) -> bool {
        match &expr.kind {
            TirExprKind::Local { .. } => true,
            TirExprKind::Cast { expr: inner, .. } => walk(inner, chain),
            TirExprKind::FieldAccess {
                expr: inner,
                field_index,
                ..
            } => {
                let whole = walk(inner, chain);
                if whole {
                    chain.push(*field_index);
                }
                whole
            }
            _ => {
                if let Some(base) = projection_base(expr) {
                    walk(base, chain);
                }
                false
            }
        }
    }
    let mut chain = Vec::new();
    walk(expr, &mut chain);
    chain
}

/// What a place is, as far as taking its address goes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlaceKind {
    /// A local, or what `*r` reads: storage of its own.
    Storage,
    /// A struct field or a tuple element.
    Field,
    /// Any other value: a payload, a call's result.
    Value,
}

impl PlaceKind {
    #[must_use]
    pub fn of(place: &TirExpr) -> Self {
        match &place.kind {
            TirExprKind::Local { .. }
            | TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                ..
            } => Self::Storage,
            TirExprKind::FieldAccess { .. } => Self::Field,
            _ => Self::Value,
        }
    }
}

/// What `&place` lowers to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlaceRef {
    /// The handle of the object the place holds.
    Handle,
    /// The cell that is the place's storage: the one boxing moves a local
    /// into, or the one `*r` reads through.
    Storage,
    /// The cell the field holds its value in.
    FieldCell,
    /// A new cell holding a copy of the value, naming nothing the place's
    /// root owns.
    NewCell,
}

impl PlaceRef {
    /// `&` of a place of `kind` holding a `ty`.
    #[must_use]
    pub fn of(kind: PlaceKind, ty: TypeId, type_table: &TypeTable) -> Self {
        if !type_table.is_boxed_reference_target(ty) {
            return Self::Handle;
        }
        match kind {
            PlaceKind::Storage => Self::Storage,
            PlaceKind::Field if type_table.boxes_slot(ty) => Self::FieldCell,
            PlaceKind::Field | PlaceKind::Value => Self::NewCell,
        }
    }

    #[must_use]
    pub fn of_place(place: &TirExpr, type_table: &TypeTable) -> Self {
        Self::of(PlaceKind::of(place), place.type_id, type_table)
    }
}

/// The type a [`Selector::Field`] is keyed by. Minted here alone, so a callee
/// recording a write and a caller looking it up cannot spell the key apart. A
/// newtype peels to its representation head, since it names its base's storage:
/// `List<u8>::index_assign` records under `List`, and a `ByteList` handle must
/// find it there.
#[must_use]
pub fn field_owner(base_type: TypeId, type_table: &TypeTable) -> TypeId {
    let peeled = type_table.peel_refs(base_type);
    type_table.peel_refs(type_table.representation_head(peeled))
}

/// Whether this parameter hands the body storage the caller still reaches, to
/// return or to write. A by-value one was deep-copied at the call, or is
/// confined: passed uncopied and copied before a write, and handed back only as
/// a projection the caller copies where it takes it over.
pub fn names_caller_storage(param: &TirParam, type_table: &TypeTable) -> bool {
    type_table.is_reference(param.type_id)
}

/// The parameter bound to `local`, by position.
#[must_use]
pub fn param_position(params: &[TirParam], local: u32) -> Option<usize> {
    params.iter().position(|p| p.local_index == local)
}

/// The argument a call to `func` passes for parameter `param`, a position
/// something declared or derived about `func` names. One past the arguments
/// is that answer's defect, not a call handing nothing back.
#[must_use]
pub fn arg_at<'e>(func: &FunctionRef, args: &'e [CallArg], param: usize) -> &'e TirExpr {
    assert!(
        param < args.len(),
        "`{}` names parameter {param}, past its {} arguments",
        func.name,
        args.len()
    );
    &args[param].expr
}

/// Whether a value of this type could name storage someone else still reaches:
/// a reference, or a value the copy rules defend. A `Copy`-shaped one carries
/// none of its own, so a reader of it gets an independent value.
#[must_use]
pub fn carries_storage(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_table.is_reference(type_id) || needs_value_copy(type_id, type_table)
}

/// [`carries_storage`] asked before monomorphization. A type parameter is
/// whatever a call instantiates it with, so it answers for the widest of them.
#[must_use]
pub fn may_carry_storage(type_id: TypeId, type_table: &TypeTable) -> bool {
    carries_storage(type_id, type_table)
        || matches!(type_table.get(type_id), ResolvedType::TypeParam { .. })
}

/// Records what every binder in a body hands out.
struct BindingCollector<'r, 'a> {
    resolver: &'r mut Resolver<'a>,
}

impl TirRefVisitor for BindingCollector<'_, '_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index,
                type_id,
                value,
                ..
            } => {
                // A reference-typed local redirects reads through it to its
                // referent; any other local owns its own storage, so it stays
                // its own place even when the value it starts with came from
                // elsewhere. Keyed on the local's own declared type, not the
                // initializer's — a payload projected out of a generic
                // associated type can still carry the unresolved projection
                // as its own `type_id` where the local's declared type is
                // already the monomorphized reference. A reference declared
                // without a value names nothing until an assignment binds it.
                let names = if !self.resolver.type_table.is_reference(*type_id) {
                    Names::Place(Place::local(*local_index))
                } else if let Some(value) = value {
                    self.resolver.names(value)
                } else {
                    Names::Unknown
                };
                self.resolver.bindings.set(*local_index, names);
            }
            TirStmtKind::LetDestructure { pattern, value, .. } => {
                let base = self.resolver.names(value);
                self.resolver.bind_pattern(pattern, &base, value.type_id);
            }
            _ => {}
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target, value } => {
                if let TirExprKind::Local { index, .. } = &target.kind
                    && self.resolver.type_table.is_reference(target.type_id)
                {
                    let names = self.resolver.names(value);
                    self.resolver.bindings.set(*index, names);
                }
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                let base = self.resolver.names(scrutinee);
                for arm in arms {
                    self.resolver
                        .bind_pattern(&arm.pattern, &base, scrutinee.type_id);
                }
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}
