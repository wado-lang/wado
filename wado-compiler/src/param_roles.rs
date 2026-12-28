//! What each type parameter of a struct or a variant says of the data a value
//! holds, which decides what [`TypeTable::erase_arguments`] may drop from an
//! argument filling it.
//!
//! - One that no value holds is unheld: a parameter naming what a value is for,
//!   such as the axes of a tensor whose fields are its elements and extents.
//!   Two instances that differ only there hold the same data.
//! - One that a member projects an associated type from (`G::Item`) reaches the
//!   data through an impl. A newtype and its base may answer it differently, so
//!   two instances that differ only by a newtype there may hold different data.

use crate::defs::DefId;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::monomorphize::outgrows_instance;
use crate::tir::{ResolvedType, StructDef, TypeId, TypeParamId, positional_substitution};
use crate::type_table::TypeTable;

/// The roles of the parameters of every generic declaration.
#[derive(Debug, Clone, Default)]
pub struct ParamRoles {
    /// The parameters no value holds.
    pub unheld: IndexSet<TypeParamId>,
    /// The projections a value of each declaration holds, written over the
    /// declaration's own parameters, those of the instances it holds included.
    pub projections: IndexMap<DefId, Vec<TypeId>>,
}

impl ParamRoles {
    /// The roles in `flat`, read while the declarations are still there:
    /// monomorphization drops a generic struct.
    #[must_use]
    pub fn of(flat: &FlatPackage) -> Self {
        let mut table = flat.type_table.borrow_mut();
        let declared = declared(flat);
        let unheld = unheld(&table, &declared);
        let projections = projections(&mut table, &declared);
        Self {
            unheld,
            projections,
        }
    }
}

/// A generic declaration: its parameters, and the types its values hold.
struct Declared {
    params: Vec<TypeParamId>,
    members: Vec<TypeId>,
}

fn declared(flat: &FlatPackage) -> IndexMap<DefId, Declared> {
    let structs = flat.structs.iter().filter_map(|decl| {
        let members = decl.fields.iter().map(|field| field.type_id).collect();
        Some((decl.def.decl()?, &decl.type_params, members))
    });
    let variants = flat.variants.iter().map(|decl| {
        let members = decl.cases.iter().map(|case| case.payload).collect();
        (decl.def, &decl.type_params, members)
    });
    structs
        .chain(variants)
        .filter(|(_, params, _)| !params.is_empty())
        .map(|(def, params, members)| {
            let params = params.iter().map(|param| param.id).collect();
            (def, Declared { params, members })
        })
        .collect()
}

/// A declaration the compiler knows by name keeps every parameter: what it
/// does with an instance may read the argument.
fn unheld(table: &TypeTable, declared: &IndexMap<DefId, Declared>) -> IndexSet<TypeParamId> {
    let mut unheld: IndexSet<TypeParamId> = (declared.iter())
        .filter(|(def, _)| table.compiler_type_item(**def).is_none())
        .flat_map(|(_, decl)| decl.params.iter().copied())
        .collect();
    // A parameter passed only to an unheld one is unheld too, so start from
    // all of them and take out what a member turns out to hold.
    loop {
        let mut held = IndexSet::default();
        for member in declared.values().flat_map(|decl| &decl.members) {
            collect_held(table, *member, &unheld, &mut held);
        }
        let before = unheld.len();
        unheld.retain(|param| !held.contains(param));
        if unheld.len() == before {
            return unheld;
        }
    }
}

/// Add to `held` the parameters a value of `ty` holds, where those of `unheld`
/// hold nothing.
fn collect_held(
    table: &TypeTable,
    ty: TypeId,
    unheld: &IndexSet<TypeParamId>,
    held: &mut IndexSet<TypeParamId>,
) {
    if let Some(param) = table.type_param_id(ty) {
        held.insert(param);
    }
    if let Some((def, type_args)) = instance(table, ty) {
        for (index, &arg) in type_args.iter().enumerate() {
            if !unheld.contains(&TypeParamId::nth(def, index)) {
                collect_held(table, arg, unheld, held);
            }
        }
        return;
    }
    table.any_constituent(ty, &mut |part| {
        collect_held(table, part, unheld, held);
        false
    });
}

fn projections(
    table: &mut TypeTable,
    declared: &IndexMap<DefId, Declared>,
) -> IndexMap<DefId, Vec<TypeId>> {
    let mut held: IndexMap<DefId, (IndexSet<TypeId>, IndexSet<TypeId>)> = (declared.iter())
        .map(|(&def, decl)| {
            let mut projected = IndexSet::default();
            let mut instances = IndexSet::default();
            for &member in &decl.members {
                collect_projected(table, member, &mut projected, &mut instances);
            }
            (def, (projected, instances))
        })
        .collect();
    // An instance a member holds adds its own declaration's projections, read
    // at its arguments.
    loop {
        let mut found: Vec<(DefId, TypeId)> = Vec::new();
        for (&def, (projected, instances)) in &held {
            for &held_instance in instances {
                let (inner, type_args) =
                    instance(table, held_instance).expect("collected as an instance");
                let arguments = positional_substitution(inner, type_args);
                let Some((inner_projected, _)) = held.get(&inner) else {
                    continue;
                };
                for &projection in inner_projected {
                    let read = table.substitute_type_params(projection, &arguments);
                    if table.contains_type_param(read)
                        && !projected.contains(&read)
                        && !outgrows_instance(table, read)
                    {
                        found.push((def, read));
                    }
                }
            }
        }
        if found.is_empty() {
            break;
        }
        for (def, projection) in found {
            held[&def].0.insert(projection);
        }
    }
    held.into_iter()
        .filter(|(_, (projected, _))| !projected.is_empty())
        .map(|(def, (projected, _))| (def, projected.into_iter().collect()))
        .collect()
}

/// Add to `projected` each projection a value of `ty` holds, and to
/// `instances` each instance of a generic declaration it holds.
fn collect_projected(
    table: &TypeTable,
    ty: TypeId,
    projected: &mut IndexSet<TypeId>,
    instances: &mut IndexSet<TypeId>,
) {
    if let ResolvedType::AssocTypeProjection { .. } = table.get(ty) {
        projected.insert(ty);
        return;
    }
    if instance(table, ty).is_some_and(|(_, args)| !args.is_empty()) {
        instances.insert(ty);
    }
    table.any_constituent(ty, &mut |part| {
        collect_projected(table, part, projected, instances);
        false
    });
}

/// The declaration and arguments of the struct or variant instance `ty` is.
fn instance(table: &TypeTable, ty: TypeId) -> Option<(DefId, &[TypeId])> {
    match table.get(ty) {
        ResolvedType::Struct {
            def: StructDef::Decl(def),
            type_args,
        }
        | ResolvedType::Variant { def, type_args } => Some((*def, type_args)),
        _ => None,
    }
}
