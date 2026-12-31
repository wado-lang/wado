//! Reflect bridge synthesis, over erased types: lowering names a value bridge
//! after the subject and member type as erasure left them, and members sharing
//! a mangled member type share one index-dispatched bridge (WEP 2026-06-13).
//! Only a type whose bridge some body names gets any.

use std::cell::RefCell;
use std::rc::Rc;

use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::variant_tag_helper_name;
use crate::reflect_marker::bridged_type;
use crate::tir::{
    ResolvedType, StructDef, TemplateShape, TirExpr, TirExprKind, TirFunction, TirVariantCase,
    TypeId,
};
use crate::tir_visitor::TirRefVisitor;
use crate::type_table::TypeTable;

use super::affine_drop;
use super::traits::{
    generate_case_bridge_helpers, generate_field_bridge_helpers, generate_hole_bridge_helpers,
    generate_variant_instance_discriminant_fn,
};

/// The types some body's marker needs a bridge of, by structural mangle, in its
/// order. The mangle is the bridge's identity, so a type interned twice
/// collapses onto one.
type Subjects = IndexMap<String, TypeId>;

struct Demand<'a> {
    type_table: &'a TypeTable,
    types: IndexSet<TypeId>,
}

impl TirRefVisitor for Demand<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Call {
            func,
            type_args,
            args,
        } = &expr.kind
        {
            (self.types).extend(bridged_type(self.type_table, func, type_args, args));
        }
        self.walk_expr(expr);
    }
}

fn subjects(flat: &FlatPackage) -> Subjects {
    let type_table = flat.type_table.borrow();
    let mut demand = Demand {
        type_table: &type_table,
        types: IndexSet::default(),
    };
    for function in &flat.functions {
        if let Some(body) = &function.borrow().body {
            demand.visit_block(body);
        }
    }
    let mut subjects: Subjects = (demand.types.into_iter())
        .map(|ty| (type_table.mangle_type_arg_for_generic(ty), ty))
        .collect();
    subjects.sort_unstable_keys();
    subjects
}

/// Mint the value bridges of every struct and variant type a body's marker
/// names one of.
pub fn synthesize_reflect_bridges(flat: &mut FlatPackage) {
    let mut generated = Vec::new();
    let subjects = subjects(flat);
    collect_struct_bridges(flat, &subjects, &mut generated);
    collect_variant_bridges(flat, &subjects, &mut generated);
    // The generators mark moves for drop elaboration, which has already run.
    for function in &generated {
        affine_drop::strip_moves(&mut function.borrow_mut());
    }
    flat.functions.extend(generated);
}

/// `$field_get$S$F` and `$field_ref$S$F` for each `ReflectStruct`-derived
/// struct, and for each anonymous shape only a substitution reached, which
/// synthesis did not see; `$hole_get$S$V`,
/// `$hole_ref$S$V` and `$template_segment$S` where that shape is a template's.
fn collect_struct_bridges(
    flat: &FlatPackage,
    subjects: &Subjects,
    generated: &mut Vec<Rc<RefCell<TirFunction>>>,
) {
    let targets: Vec<usize> = {
        let tt = flat.type_table.borrow();
        flat.structs
            .iter()
            .enumerate()
            .filter(|(_, s)| match s.def {
                StructDef::Anon(shape) => {
                    !tt.anon_shape_is_open(shape)
                        && (tt.is_reflected(s.def) || !tt.anon_struct_is_written(shape))
                }
                StructDef::Decl(_) => s.type_params.is_empty() && tt.is_reflected(s.def),
            })
            .map(|(i, _)| i)
            .collect()
    };

    // The subject is the bridge's identity, so a type reached twice — the same
    // instantiation appearing more than once in `flat.structs` — collapses onto
    // one helper, as the variant path already does.
    // Keyed on the subject's mangle, not its `TypeId`: the mangle is what the
    // helper is named after, so two ids that spell the same way would still
    // produce one name twice. The variant path keys the same way.
    let mut seen_subjects: IndexSet<String> = IndexSet::default();
    for index in targets {
        let decl = &flat.structs[index];
        let fields: Vec<(TypeId, u32)> = decl.fields.iter().map(|f| (f.type_id, f.index)).collect();
        let (subject, ref_subject) = {
            let mut tt = flat.type_table.borrow_mut();
            // The instantiation's own head and arguments are the intern key, so
            // this is a lookup that happens to mint when the type was pruned.
            let subject = tt.make_monomorphized_struct_from_args(decl.def, decl.type_args.clone());
            let ref_subject = tt.make_ref(subject);
            (subject, ref_subject)
        };
        let subject_mangle = flat
            .type_table
            .borrow()
            .mangle_type_arg_for_generic(subject);
        if !subjects.contains_key(&subject_mangle) || !seen_subjects.insert(subject_mangle) {
            continue;
        }
        let shape: Option<TemplateShape> = match decl.def {
            StructDef::Anon(shape) => flat.type_table.borrow().template_shape(shape).cloned(),
            StructDef::Decl(_) => None,
        };
        let helpers = match shape {
            Some(shape) => {
                generate_hole_bridge_helpers(&flat.type_table, &shape, &fields, subject, decl.span)
            }
            None => generate_field_bridge_helpers(
                &flat.type_table,
                &fields,
                subject,
                ref_subject,
                decl.span,
            ),
        };
        push_helpers(helpers, &decl.module_source, generated);
    }
}

/// `$case_extract$V$P` / `$case_construct$V$P` for each `ReflectVariant`-derived
/// variant type. A generic variant keeps a single declaration, so its instances
/// are the `Variant` types naming it with arguments.
fn collect_variant_bridges(
    flat: &FlatPackage,
    subjects: &Subjects,
    generated: &mut Vec<Rc<RefCell<TirFunction>>>,
) {
    for (mangled, &subject) in subjects {
        let ResolvedType::Variant { def, type_args } =
            flat.type_table.borrow().get(subject).clone()
        else {
            continue;
        };
        assert!(
            flat.type_table.borrow().is_reflected(StructDef::Decl(def)),
            "a marker names a bridge of `{mangled}`, which reflects nothing"
        );
        let decl = flat
            .variants
            .iter()
            .find(|v| v.def == def)
            .expect("a variant instance's declaration is in the package");
        let span = decl.span;
        let cases: Vec<TirVariantCase> = {
            let mut tt = flat.type_table.borrow_mut();
            decl.cases
                .iter()
                .map(|c| TirVariantCase {
                    payload: tt.substitute_positional(c.payload, def, &type_args),
                    ..c.clone()
                })
                .collect()
        };
        let ref_subject = flat.type_table.borrow_mut().make_ref(subject);
        let mut helpers =
            generate_case_bridge_helpers(&flat.type_table, &cases, subject, ref_subject, span);
        // The tag read is named after the subject, and lowering mints the call
        // after monomorphization, so the generic declaration's `discriminant`
        // is a template nothing instantiates.
        if !type_args.is_empty() {
            helpers.push(generate_variant_instance_discriminant_fn(
                variant_tag_helper_name(mangled),
                ref_subject,
                subject,
                span,
            ));
        }
        push_helpers(helpers, &decl.module_source, generated);
    }
}

/// `link` — which assigns each synthesized function its home module — has
/// already run by this phase, so the module is set here instead.
fn push_helpers(
    helpers: Vec<TirFunction>,
    module_source: &ModuleSource,
    generated: &mut Vec<Rc<RefCell<TirFunction>>>,
) {
    for mut helper in helpers {
        helper.module_source = module_source.clone();
        generated.push(Rc::new(RefCell::new(helper)));
    }
}
