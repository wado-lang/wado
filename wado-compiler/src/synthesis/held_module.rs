//! What a derive sees of a module.

use std::cell::RefCell;
use std::rc::Rc;

use crate::elaborator::held_types::Head;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::tir::{
    TirEnum, TirFlags, TirFunction, TirModule, TirNewtype, TirResource, TirStruct, TirVariantDecl,
};
use crate::type_table::TypeTable;

/// A module with only the declarations whose type the program holds. An impl
/// derived for any other answers no call, so a derive reads its module through
/// this and sees no other.
pub(crate) struct HeldModule<'m> {
    pub(crate) module_source: &'m ModuleSource,
    pub(crate) type_table: &'m Rc<RefCell<TypeTable>>,
    pub(crate) functions: &'m mut Vec<Rc<RefCell<TirFunction>>>,
    pub(crate) structs: Vec<&'m TirStruct>,
    pub(crate) enums: Vec<&'m TirEnum>,
    pub(crate) variants: Vec<&'m TirVariantDecl>,
    pub(crate) flags: Vec<&'m TirFlags>,
    pub(crate) newtypes: Vec<&'m TirNewtype>,
    pub(crate) resources: Vec<&'m TirResource>,
}

impl<'m> HeldModule<'m> {
    pub(crate) fn of(module: &'m mut TirModule, held: &IndexSet<Head>) -> Self {
        fn held_of<'d, T, H: Into<Head>>(
            held: &IndexSet<Head>,
            decls: &'d [T],
            head: impl Fn(&T) -> H,
        ) -> Vec<&'d T> {
            (decls.iter())
                .filter(|decl| held.contains(&head(decl).into()))
                .collect()
        }
        Self {
            module_source: &module.module_source,
            type_table: &module.type_table,
            functions: &mut module.functions,
            structs: held_of(held, &module.structs, |decl| decl.def),
            enums: held_of(held, &module.enums, |decl| decl.def),
            variants: held_of(held, &module.variants, |decl| decl.def),
            flags: held_of(held, &module.flags, |decl| decl.def),
            newtypes: held_of(held, &module.newtypes, |decl| decl.def),
            resources: held_of(held, &module.resources, |decl| decl.head.def()),
        }
    }
}
