//! Link phase — flatten a per-module `Package` of TIR into a `FlatPackage` of
//! flat lists, and plan the component model surface: world exports, test
//! exports, bundled functions. Sits between type erasure and monomorphization.

use std::cell::RefCell;
use std::rc::Rc;

use crate::flat_package::FlatPackage;
use crate::hashmap::IndexMap;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::package::Package;
<<<<<<< HEAD
use crate::tir::{BuiltinDeclarations, TirFunction};
#[cfg(debug_assertions)]
use crate::tir::{TirExpr, TirExprKind, TirStmt, TirStmtKind};
#[cfg(debug_assertions)]
use crate::tir_place::slots_mut;
#[cfg(debug_assertions)]
use crate::tir_visitor::{DeferredLocals, TirRefVisitor};
||||||| fc516dd16341
use crate::tir::{BuiltinDeclarations, TirFunction};
=======
use crate::tir::BuiltinDeclarations;
#[cfg(debug_assertions)]
use crate::tir::TirFunction;
>>>>>>> origin/main
use crate::type_table::TypeTable;
use crate::wir_build::component_plan;

/// Link a `Package` into a `FlatPackage`.
///
/// Flattens per-module TIR data into flat lists and builds the component plan.
pub fn link(package: Package) -> FlatPackage {
    // Extract the shared type table from the first module.
    let type_table: Rc<RefCell<TypeTable>> = package
        .tir_modules
        .values()
        .next()
        .expect("package must have at least one module")
        .type_table
        .clone();

    // Build the component plan before consuming tir_modules.
    let component_plan = component_plan::build_component_plan(
        &package.component_exports(),
        &package.exported_tests(),
        &package.export_binding_names,
        &package.post_return_binding_names,
        &package.cm_interface_registry,
        package.is_lib_world(),
        &package.host_core_exports,
        &package.guest_callbacks,
    );

    // Flatten all per-module TIR into flat lists.
    let mut functions = Vec::new();
    let mut structs = Vec::new();
    let mut enums = Vec::new();
    let mut variants = Vec::new();
    let mut flags = Vec::new();
    let mut globals = Vec::new();
    let mut tests = Vec::new();
    let mut wasm_module_sources: IndexMap<ModuleSource, String> = IndexMap::default();
    let mut declarations = Vec::new();

    for (_ms, tir_mod) in package.tir_modules {
        let ms: ModuleSource = tir_mod.module_source.clone();
        let is_entry = ms == package.entry_module_source;

        // Functions: set module_source on each function
        for func_rc in tir_mod.functions {
            func_rc.borrow_mut().module_source = ms.clone();
            functions.push(func_rc);
        }

        structs.extend(tir_mod.structs);
        enums.extend(tir_mod.enums);
        variants.extend(tir_mod.variants);
        flags.extend(tir_mod.flags);
        globals.extend(tir_mod.globals);

        if is_entry {
            tests = tir_mod.tests;
        }

        if let Some(wm) = tir_mod.wasm_module {
            wasm_module_sources.insert(ms.clone(), wm);
        }
        if !tir_mod.declarations.is_empty() {
            declarations.push((ms, tir_mod.declarations));
        }
    }

    #[cfg(debug_assertions)]
    assert_no_stub_shadowing(&functions, "link");

    FlatPackage {
        entry_module_source: package.entry_module_source,
        type_table,
        interner: package.interner,
        dispatch_wrappers: package.dispatch_wrappers,
        handler_slots: package.handler_slots,
        functions,
        structs,
        enums,
        variants,
        flags,
        globals,
        tests,
        wasm_module_sources,
        builtin_declarations: BuiltinDeclarations::new(declarations),
        module_name: package.module_name,
        cm_interface_registry: package.cm_interface_registry,
        world_registry: package.world_registry,
        used_wasi_functions: package.used_wasi_functions,
        strip_names: package.strip_names,
        coverage_section: package.coverage_section,
        demanded_imports_section: package.demanded_imports_section,
        codegen_flags: package.codegen_flags,
        marked_calls: IndexSet::default(),
        heat_map: package.heat_map,
        skip_validation: package.skip_validation,
        target_world: package.target_world,
        export_binding_names: package.export_binding_names,
        component_plan,
        builtin_registry: package.builtin_registry,
        wasm_assets: package.wasm_assets,
        trait_env: package.trait_env,
        pruned: IndexSet::default(),
    }
}

/// Assert that no bodyless stub shares a definition's name. A name carries its
/// declaring module, so one name is one function, and a stub sharing one is a
/// call bound to nothing — surfacing far later as an unsatisfied trait bound at
/// WIR build. Running it at each stage boundary names the stage at fault. Shape
/// stubs and `core:builtin` / `core:rt` intrinsic pairs are not collisions.
#[cfg(debug_assertions)]
pub(crate) fn assert_no_stub_shadowing(functions: &[Rc<RefCell<TirFunction>>], stage: &str) {
    let mut bodied: IndexMap<String, ModuleSource> = IndexMap::default();
    for f in functions {
        let f = f.borrow();
        if f.body.is_some() {
            bodied.insert(f.name.clone(), f.module_source.clone());
        }
    }
    let collisions: Vec<(String, ModuleSource, ModuleSource)> = functions
        .iter()
        .filter_map(|f| {
            let f = f.borrow();
            if f.body.is_some() || f.module_source == ModuleSource::builtin() {
                return None;
            }
            bodied
                .get(&f.name)
                .map(|def| (f.name.clone(), f.module_source.clone(), def.clone()))
        })
        .collect();
    assert!(
        collisions.is_empty(),
        "after {stage}: a bodyless stub shares a definition's name \
         (name, stub module, definition module): {collisions:#?}"
    );
}

/// Assert that each slot the code changes is `mut` in its frame's local table,
/// which is what a pass asks whether a slot can change. A move emptying the
/// place it moved out of changes no value the program can read.
#[cfg(debug_assertions)]
pub(crate) fn assert_changed_slots_are_mut(functions: &[Rc<RefCell<TirFunction>>]) {
    for function in functions {
        let function = function.borrow();
        let Some(body) = &function.body else {
            continue;
        };
        let mut changed = ChangedSlots {
            slots_mut: slots_mut(&[], &function.locals),
            deferred: DeferredLocals::default(),
            function: &function.name,
        };
        changed.deferred.visit_block(body);
        changed.visit_block(body);
    }
}

#[cfg(debug_assertions)]
struct ChangedSlots<'a> {
    slots_mut: Vec<bool>,
    deferred: DeferredLocals,
    function: &'a str,
}

#[cfg(debug_assertions)]
impl ChangedSlots<'_> {
    fn assert_mut(&self, index: u32, name: &str) {
        assert!(
            self.slots_mut[index as usize],
            "`{}` changes `{name}`, whose slot {index} is not `mut`",
            self.function,
        );
    }
}

#[cfg(debug_assertions)]
impl TirRefVisitor for ChangedSlots<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            name,
            is_mut: true,
            ..
        } = &stmt.kind
        {
            self.assert_mut(*local_index, name);
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target, value } => {
                if let TirExprKind::Local { index, name } = &target.kind
                    && !self.deferred.0.contains_key(index)
                    && !matches!(value.kind, TirExprKind::Null)
                {
                    self.assert_mut(*index, name);
                }
                self.walk_expr(expr);
            }
            TirExprKind::Closure {
                params,
                body,
                body_locals,
                ..
            } => {
                let params_mut: Vec<bool> = params.iter().map(|param| param.is_mut).collect();
                let mut inner = ChangedSlots {
                    slots_mut: slots_mut(&params_mut, body_locals),
                    deferred: DeferredLocals::default(),
                    function: self.function,
                };
                inner.deferred.visit_expr(body);
                inner.visit_expr(body);
            }
            _ => self.walk_expr(expr),
        }
    }
}
