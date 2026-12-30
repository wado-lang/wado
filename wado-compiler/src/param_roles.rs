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
use crate::tir::{ResolvedType, TypeId, TypeParamId};
use crate::type_table::TypeTable;

/// The roles of the parameters of every generic declaration.
#[derive(Debug, Clone, Default)]
pub struct ParamRoles {
    /// The parameters no value holds.
    pub unheld: IndexSet<TypeParamId>,
    /// The types a value of each declaration holds, over the declaration's own
    /// parameters, where one of them reaches a projection. The arguments alone
    /// do not say what an instance of such a declaration holds.
    pub projecting: IndexMap<DefId, Vec<TypeId>>,
}

impl ParamRoles {
    /// The roles in `flat`, read while the declarations are still there:
    /// monomorphization drops a generic struct.
    #[must_use]
    pub fn of(flat: &FlatPackage) -> Self {
        let table = flat.type_table.borrow();
        let declared = declared(flat);
        Self {
            unheld: unheld(&table, &declared),
            projecting: projecting(&table, declared),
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
    let ty = table.representation_head(ty);
    if let Some(param) = table.type_param_id(ty) {
        held.insert(param);
    }
    if let Some((def, type_args)) = table.instance_parts(ty) {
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

fn projecting(
    table: &TypeTable,
    declared: IndexMap<DefId, Declared>,
) -> IndexMap<DefId, Vec<TypeId>> {
    let mut reaching: IndexSet<DefId> = IndexSet::default();
    loop {
        let before = reaching.len();
        for (&def, decl) in &declared {
            if (decl.members.iter()).any(|&member| reaches_projection(table, member, &reaching)) {
                reaching.insert(def);
            }
        }
        if reaching.len() == before {
            break;
        }
    }
    (declared.into_iter())
        .filter(|(def, _)| reaching.contains(def))
        .map(|(def, decl)| (def, decl.members))
        .collect()
}

/// Whether a value of `ty` holds a projection, where the declarations in
/// `reaching` are known to hold one.
fn reaches_projection(table: &TypeTable, ty: TypeId, reaching: &IndexSet<DefId>) -> bool {
    let ty = table.representation_head(ty);
    matches!(table.get(ty), ResolvedType::AssocTypeProjection { .. })
        || (table.instance_parts(ty)).is_some_and(|(def, _)| reaching.contains(&def))
        || table.any_constituent(ty, &mut |part| reaches_projection(table, part, reaching))
}
