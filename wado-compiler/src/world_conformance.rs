//! World conformance: each entry provides what the worlds it targets export.
//!
//! An entry targets the worlds it is given, by the compile's target world or by
//! the package manifest, and every world its `export(World::name)` names. For
//! each, every export the world declares has exactly one function providing it,
//! with a signature that lowers to what the world declares. A library world is
//! synthesized from the entry's own exports and a generator's `generate` crosses
//! through the request adapter its own compile injects, so neither is judged
//! here.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Type;
use crate::compiler_host::{Code, CompilerHost, Diagnostic, DiagnosticSpan, Severity};
use crate::compiler_item::CompilerItem;
use crate::component_model::CmInterfaceRegistry;
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::Logger;
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::synthesis::cm_binding::types::flat_types_from_type_id;
use crate::synthesis::cm_binding::validate_boundary_representable;
use crate::tir::{ResolvedType, TirFunction, TirModule, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;
use crate::unparse::unparse_type_into;
use crate::world_registry::{ExportMappings, WorldExportInfo, WorldRegistry};

/// Report every way an entry of `entries`, each with the worlds it is given,
/// falls short of a world it targets. False once one does.
pub(crate) fn check_world_conformance<H: CompilerHost>(
    sem: &Semantics,
    entries: &[(ModuleSource, Vec<String>)],
    logger: &Logger<'_, H>,
) -> bool {
    let worlds = sem
        .world_registry()
        .expect("a program that lowered has its world registry");
    let registry = sem
        .cm_interface_registry()
        .expect("a program that lowered has its CM registry");
    let mut conforms = true;
    for (entry, given) in entries {
        let report = |code: Code, message: String, span: DiagnosticSpan| {
            conforms = false;
            let _ = logger.error(Diagnostic {
                severity: Severity::Error,
                code,
                message,
                span: Some(span),
            });
        };
        let file = entry.source_path();
        let judge = EntryJudge {
            module: &sem.tir_modules[entry],
            tir_modules: &sem.tir_modules,
            mappings: sem.export_mappings_in(entry),
            worlds,
            registry,
            start: DiagnosticSpan {
                file: file.clone(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                space: sem.modules[entry].ast_id_space(),
            },
            file,
        };
        judge.judge(given, report);
    }
    conforms
}

/// One entry, and what it takes to judge it.
struct EntryJudge<'a> {
    module: &'a TirModule,
    tir_modules: &'a IndexMap<ModuleSource, TirModule>,
    mappings: ExportMappings,
    worlds: &'a WorldRegistry,
    registry: &'a CmInterfaceRegistry,
    file: String,
    /// The entry's first position, where a missing function is reported.
    start: DiagnosticSpan,
}

impl EntryJudge<'_> {
    fn judge(&self, given: &[String], mut report: impl FnMut(Code, String, DiagnosticSpan)) {
        let conformance = Code::WorldConformance;
        let at = |span: &Span| DiagnosticSpan::from_span(span, Some(&self.file));
        let named = self.mappings.iter().map(|m| m.world.as_str());
        let targeted: IndexSet<&str> = given.iter().map(String::as_str).chain(named).collect();
        for world in targeted {
            if self.worlds.is_generator_world(world) {
                continue;
            }
            let Some(info) = self.worlds.get(world) else {
                // A given world the registry lacks is a library's, synthesized
                // from the entry's own exports.
                for mapping in self.mappings.iter().filter(|m| m.world == world) {
                    report(
                        conformance,
                        format!(
                            "`export(…) fn {}` names the world `{world}`, which no compilation \
                             can target; only a standard library world can be",
                            mapping.function_name
                        ),
                        at(&mapping.span),
                    );
                }
                continue;
            };
            for mapping in self.mappings.iter().filter(|m| m.world == world) {
                if self
                    .worlds
                    .get_export(world, &mapping.export_name)
                    .is_none()
                {
                    report(
                        conformance,
                        format!(
                            "world `{world}` has no export `{}` for `fn {}` to provide",
                            mapping.export_name, mapping.function_name
                        ),
                        at(&mapping.span),
                    );
                }
            }
            for export in &info.exports {
                match self.provider(world, export) {
                    Ok(func) => {
                        if let Err((code, message, span)) =
                            self.signature_agrees(&func.borrow(), export)
                        {
                            report(code, message, at(&span));
                        }
                    }
                    Err((message, span)) => {
                        let span = span.map_or_else(|| self.start.clone(), |s| at(&s));
                        report(conformance, message, span);
                    }
                }
            }
        }
    }

    /// The one function of the entry providing `export` of `world`, or why
    /// there is not exactly one, at the function in question if any.
    fn provider(
        &self,
        world: &str,
        export: &WorldExportInfo,
    ) -> Result<&Rc<RefCell<TirFunction>>, (String, Option<Span>)> {
        let functions = &self.module.functions;
        let mut providers = functions.iter().filter(|f| {
            self.mappings.provided_export(world, &f.borrow()) == Some(export.name.as_str())
        });
        match (providers.next(), providers.next()) {
            (Some(f), None) => Ok(f),
            (Some(first), Some(second)) => Err((
                format!(
                    "both `fn {}` and `fn {}` provide the export `{}`; keep one of them",
                    first.borrow().name,
                    second.borrow().name,
                    export.name,
                ),
                Some(second.borrow().span),
            )),
            (None, _) => {
                let unexported = functions.iter().find(|f| {
                    let f = f.borrow();
                    f.name == export.name && !f.is_export
                });
                match unexported {
                    Some(f) => Err((
                        format!(
                            "function `{}` exists but is not marked with `export` keyword. \
                             Add `export` to make it a world entry point: `export fn {}(...)`",
                            export.name, export.name
                        ),
                        Some(f.borrow().span),
                    )),
                    None => Err((
                        format!(
                            "function `{}` is required as a world entry point but is not \
                             defined. Define it with: `export fn {}(...)`",
                            export.name, export.name
                        ),
                        None,
                    )),
                }
            }
        }
    }

    /// The boundary carries what the world declares, so the export's signature
    /// has to agree with it: the same arity, and every type lowering to the same
    /// flat Component Model values. Anything else reaches the host as a value
    /// nothing named. Only a representable signature survives flattening, so
    /// that is judged first.
    fn signature_agrees(
        &self,
        func: &TirFunction,
        export: &WorldExportInfo,
    ) -> Result<(), (Code, String, Span)> {
        let tt = self.module.type_table.borrow();
        validate_boundary_representable(func, &export.name, &tt, self.tir_modules).map_err(
            |error| {
                let span = error.span.expect("a representability error has a span");
                (error.code, error.message, span)
            },
        )?;
        let at = |span: Span| move |message: String| (Code::WorldConformance, message, span);
        if func.params.len() != export.params.len() {
            return Err(at(func.span)(format!(
                "export function `{}` has {} parameter(s), \
                 but the world expects {} parameter(s)",
                export.name,
                func.params.len(),
                export.params.len()
            )));
        }
        for (param, (world_name, world_ty)) in func.params.iter().zip(&export.params) {
            self.flat_shape_agrees(
                &format!(
                    "parameter `{world_name}` of export function `{}`",
                    export.name
                ),
                param.type_id,
                world_ty,
                &tt,
            )
            .map_err(at(param.span))?;
        }
        let Some(world_return) = export.return_type.as_ref() else {
            return Ok(());
        };
        result_wrapper_agrees(func, export, world_return, &tt, self.registry)
            .map_err(at(func.span))?;
        if matches!(tt.get(func.return_type), ResolvedType::Unit) {
            // The unit the wrapper check let through is delivered as the world's
            // own `Ok(())`, so there is no user shape left to compare.
            return Ok(());
        }
        self.flat_shape_agrees(
            &format!("the return type of export function `{}`", export.name),
            func.return_type,
            world_return,
            &tt,
        )
        .map_err(at(func.span))
    }

    /// Both sides name a type; they have to lower to the same flat CM values,
    /// or the adapter reads the boundary's words against a layout that is not
    /// theirs.
    fn flat_shape_agrees(
        &self,
        site: &str,
        user_type: TypeId,
        world_type: &Type,
        tt: &TypeTable,
    ) -> Result<(), String> {
        let user_flat = flat_types_from_type_id(user_type, self.tir_modules, tt);
        if user_flat == self.registry.cm_flatten(world_type) {
            return Ok(());
        }
        let mut world_name = String::new();
        unparse_type_into(world_type, &mut world_name);
        Err(format!(
            "{site} is `{}`, which lowers to different Component Model values than \
             the world's `{world_name}`. Change the signature to the type the world \
             declares.",
            tt.name(user_type)
        ))
    }
}

/// A `Result` world return needs a `Result` export, which flat shapes alone do
/// not say: `i32` and `Result<(), ()>` both flatten to one `i32`. Unit stands in
/// only for a `Result<(), _>`, which is all the synthesized `Ok(())` fills.
fn result_wrapper_agrees(
    func: &TirFunction,
    export: &WorldExportInfo,
    world_return: &Type,
    tt: &TypeTable,
    registry: &CmInterfaceRegistry,
) -> Result<(), String> {
    let Type::Generic(world) = world_return else {
        return Ok(());
    };
    if registry.type_decls().item_of(world_return) != Some(CompilerItem::Result)
        || tt.is_result(func.return_type)
    {
        return Ok(());
    }
    let result_name = tt.compiler_variant_name(CompilerItem::Result);
    let user_is_unit = matches!(tt.get(func.return_type), ResolvedType::Unit);
    if user_is_unit && world.args.first().is_some_and(Type::is_unit) {
        return Ok(());
    }
    let user_return_name = tt.name(func.return_type);
    Err(format!(
        "export function `{}` has return type `{user_return_name}`, \
         but the world expects a `{result_name}<_, _>` (unit stands in only \
         for a `{result_name}<(), _>`, which is all the `Ok(())` wrap fills). \
         Change the signature to return the `{result_name}` the world declares.",
        export.name
    ))
}
