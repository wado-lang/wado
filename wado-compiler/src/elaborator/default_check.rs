//! A default is typed once, at its declaration. A site that settles the
//! declaration's type parameters to types the default's type does not fit
//! takes a value it cannot hold, which is a type mismatch at the site.
//!
//! This waits for every body's walk: a site may be walked before the
//! declaration whose defaults it leaves out.

use std::rc::Rc;

use crate::ast::Module;
use crate::elaborator::sem::{BodyKey, ModuleSemantics};
use crate::elaborator::typecheck::{TypeCheckResult, check_assignable};
use crate::elaborator::types::TypeError;
use crate::elaborator::unchecked::BodyFault;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::type_table::TypeTable;

/// Each default a site in `module` leaves out whose declared type, under the
/// type arguments the site settled, is not the type the site settled the
/// parameter or field to.
pub(super) fn mismatched_defaults(
    module: &Module,
    sem: &ModuleSemantics,
    semantics: &IndexMap<ModuleSource, Rc<ModuleSemantics>>,
    type_table: &mut TypeTable,
) -> Vec<BodyFault> {
    let mut found = Vec::new();
    for site in sem
        .types
        .walks()
        .flat_map(|facts| facts.default_sites.values())
    {
        let holders = &semantics[&site.home].types.default_holders;
        for &(default, expected) in &site.defaults {
            let found_type = site.holder_returns(&holders[&default], type_table);
            // A newtype inheriting a static is `Self` at the site: the base
            // value its default returns stands for it.
            if check_assignable(found_type, expected, type_table) != TypeCheckResult::Incompatible
                || type_table.newtype_chain_holds(expected, found_type)
            {
                continue;
            }
            found.push(BodyFault {
                body: BodyKey::enclosing(module, &site.span),
                diagnostic: TypeError::TypeMismatch {
                    expected: type_table.name(expected),
                    found: type_table.name(found_type),
                    span: site.span,
                }
                .into(),
            });
        }
    }
    found
}
