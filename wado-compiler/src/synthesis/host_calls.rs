//! Carries the installed handlers across a call of the host's back into the
//! program, which can bring no argument.
//!
//! What the host may call back during is kept in globals. Calls nest, so one
//! global a kind holds the context of the innermost, and each puts back what it
//! found. Waits of different tasks overlap, so each is a `$Wait` linked to the
//! one before it: one that ends before a later one is emptied then, and leaves
//! the chain once every later one has.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Visibility;
use crate::flat_package::FlatPackage;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::name::{
    CONTEXT_LOCAL, DEPENDENCY_CALL_GLOBAL, LEAVE_WAIT, WAIT_STRUCT, WAITS_GLOBAL, WEB_CALL_GLOBAL,
    WEB_CONTEXT, dependency_context_name,
};
use crate::synthesis::common::{
    assign, block, break_stmt, entry_call, expr_stmt, if_stmt, is_some, let_mut_stmt, let_stmt,
    local_ref, loop_stmt, make_synthetic_free_function, mut_ref_expr, not_expr, option_none,
    option_some, param_local, return_stmt, some_payload, struct_literal, synth_param, synth_span,
    synthetic_record,
};
use crate::synthesis::handler_context::Context;
use crate::tir::{
    GlobalInit, StructDef, TirExpr, TirExprKind, TirFunction, TirGlobal, TirStmt, TypeId,
    field_access,
};
use crate::type_table::TypeTable;

const CONTEXT: &str = "context";
const OUTER: &str = "outer";
const WAIT: &str = "$wait";
const AT: &str = "$at";

/// What the host may call the program back during.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Crossing {
    /// A web import: the page may run a listener before it returns.
    Web,
    /// A call of a dependency, which may call a handler of the program.
    Dependency,
    /// A wait, during which a dependency's `async` function may.
    Wait,
}

/// What enters the program during a [`Crossing`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Entry {
    /// A closure's callback.
    Web,
    /// A dependency's entry to the handler this slot holds.
    Dependency(u32),
}

impl Entry {
    /// Whether `crossing` is what this may enter during.
    pub(super) fn enters_during(self, crossing: Crossing) -> bool {
        match crossing {
            Crossing::Web => self == Self::Web,
            Crossing::Dependency | Crossing::Wait => self != Self::Web,
        }
    }
}

/// The globals, and what they hold.
pub(super) struct HostCalls {
    /// `&$Context`.
    context: TypeId,
    /// `Option<&$Context>`: the innermost call's, and a wait's until it ends.
    held: TypeId,
    /// The chain of waits, where a dependency may call back during one.
    waits: Option<Waits>,
    module: ModuleSource,
}

struct Waits {
    /// `$Wait`.
    record: TypeId,
    /// `&mut $Wait`.
    wait: TypeId,
    /// `Option<&mut $Wait>`, what the global and a wait's `outer` hold.
    chain: TypeId,
}

impl HostCalls {
    /// Declare the globals, and a function answering with the context to start
    /// in for each of `entries`. `waits` is whether a dependency may call back
    /// during a wait.
    pub(super) fn mint(
        flat: &mut FlatPackage,
        context: &Context,
        entries: &IndexSet<Entry>,
        waits: bool,
    ) -> Self {
        let entered = |crossing| entries.iter().any(|entry| entry.enters_during(crossing));
        let module = flat.entry_module_source.clone();
        let mut table = flat.type_table.borrow_mut();
        let mut host_calls = Self {
            context: context.ty,
            held: table.make_option(context.ty),
            waits: None,
            module: module.clone(),
        };
        let mut globals = Vec::new();
        let mut functions = Vec::new();
        if entered(Crossing::Web) {
            globals.push((WEB_CALL_GLOBAL, host_calls.held));
        }
        if entered(Crossing::Dependency) {
            globals.push((DEPENDENCY_CALL_GLOBAL, host_calls.held));
        }
        if waits && entered(Crossing::Wait) {
            let def = StructDef::Anon(
                table.intern_synthetic_struct(module.clone(), WAIT_STRUCT.to_string()),
            );
            let record = table.make_struct(def);
            let wait = table.make_mut_ref(record);
            let chain = table.make_option(wait);
            let fields = [
                (CONTEXT.to_string(), host_calls.held),
                (OUTER.to_string(), chain),
            ];
            flat.structs
                .push(synthetic_record(def, WAIT_STRUCT, module.clone(), fields));
            globals.push((WAITS_GLOBAL, chain));
            let waits = Waits {
                record,
                wait,
                chain,
            };
            functions.push(host_calls.leaving(&waits, &table));
            host_calls.waits = Some(waits);
        }
        for (name, ty) in globals {
            flat.globals.push(TirGlobal {
                name: name.to_string(),
                def_id: None,
                ty,
                init: GlobalInit::Direct(TirExpr::new(TirExprKind::Null, ty, synth_span())),
                param: None,
                wado_mutable: true,
                visibility: Visibility::Private,
                module_source: module.clone(),
                span: synth_span(),
            });
        }
        let starts = entries.iter();
        functions.extend(starts.map(|&entry| host_calls.starting(context, entry, &table)));
        for mut function in functions {
            function.module_source = module.clone();
            flat.functions.push(Rc::new(RefCell::new(function)));
        }
        host_calls
    }

    /// Begin `crossing` in `context`, held in what `add` answers for a new
    /// local's name and type, and the statement ending it.
    ///
    /// The store stands in the calling body rather than in a function of its
    /// own: the value-copy analysis reads there what the host may run.
    pub(super) fn around(
        &self,
        crossing: Crossing,
        context: TirExpr,
        table: &TypeTable,
        add: impl FnOnce(&str, TypeId) -> u32,
    ) -> ([TirStmt; 2], TirStmt) {
        let held = option_some(context, self.held, table.compiler_items());
        let global = match crossing {
            Crossing::Web => WEB_CALL_GLOBAL,
            Crossing::Dependency => DEPENDENCY_CALL_GLOBAL,
            Crossing::Wait => return self.around_wait(held, table, add),
        };
        let local = add(OUTER, self.held);
        let enter = [
            let_stmt(OUTER, local, self.held, self.get(global, self.held)),
            self.set(global, held),
        ];
        (enter, self.set(global, local_ref(local, OUTER, self.held)))
    }

    fn around_wait(
        &self,
        held: TirExpr,
        table: &TypeTable,
        add: impl FnOnce(&str, TypeId) -> u32,
    ) -> ([TirStmt; 2], TirStmt) {
        let waits = self
            .waits
            .as_ref()
            .expect("a wait is crossed only where a dependency may call back during one");
        let local = add(WAIT, waits.wait);
        let wait = || local_ref(local, WAIT, waits.wait);
        let made = struct_literal(
            waits.record,
            WAIT_STRUCT,
            [
                (CONTEXT, held),
                (OUTER, self.get(WAITS_GLOBAL, waits.chain)),
            ],
        );
        let made = mut_ref_expr(made, waits.wait, synth_span());
        let latest = option_some(wait(), waits.chain, table.compiler_items());
        let enter = [
            let_stmt(WAIT, local, waits.wait, made),
            self.set(WAITS_GLOBAL, latest),
        ];
        let leave = entry_call(
            LEAVE_WAIT,
            vec![wait()],
            TypeTable::UNIT,
            self.module.clone(),
        );
        (enter, expr_stmt(leave))
    }

    /// The context `entry` starts in.
    pub(super) fn start(&self, entry: Entry) -> TirExpr {
        entry_call(
            &start_name(entry),
            Vec::new(),
            self.context,
            self.module.clone(),
        )
    }

    /// ```text
    /// fn(wait) {
    ///     wait.context = null;
    ///     let mut at = $waits;
    ///     while at has ended { at = at.outer }
    ///     $waits = at;
    /// }
    /// ```
    fn leaving(&self, waits: &Waits, table: &TypeTable) -> TirFunction {
        let items = table.compiler_items();
        let ended = self.context_of(local_ref(0, WAIT, waits.wait), table);
        let at = || local_ref(1, AT, waits.chain);
        let held = self.context_of(some_payload(at(), table), table);
        let stop_if = |condition| if_stmt(condition, block(vec![break_stmt()]), None);
        let latest = self.get(WAITS_GLOBAL, waits.chain);
        let body = vec![
            expr_stmt(assign(ended, option_none(self.held, items))),
            let_mut_stmt(AT, 1, waits.chain, latest),
            loop_stmt(block(vec![
                stop_if(not_expr(is_some(at(), items), synth_span())),
                stop_if(is_some(held, items)),
                step_out(waits, &at, table),
            ])),
            self.set(WAITS_GLOBAL, at()),
        ];
        make_synthetic_free_function(
            LEAVE_WAIT.to_string(),
            vec![synth_param(WAIT, 0, waits.wait)],
            TypeTable::UNIT,
            block(body),
            vec![
                param_local(WAIT, waits.wait, false),
                param_local(AT, waits.chain, true),
            ],
        )
    }

    /// A call in progress is what called back, whether or not a handler is
    /// installed there: a handler's method runs with its own set aside. Of the
    /// waits, a task with no handler for the slot is passed over.
    ///
    /// ```text
    /// fn() {
    ///     let mut held = $web_call or $dependency_call;
    ///     if held { return held; }
    ///     let mut at = $waits;
    ///     loop {
    ///         if at is null { break; }
    ///         held = at.context;
    ///         if held, and fills the slot { return held; }
    ///         at = at.outer;
    ///     }
    ///     return empty;
    /// }
    /// ```
    fn starting(&self, context: &Context, entry: Entry, table: &TypeTable) -> TirFunction {
        let items = table.compiler_items();
        let held = || local_ref(0, CONTEXT_LOCAL, self.held);
        let found = || some_payload(held(), table);
        let answer = || block(vec![return_stmt(Some(found()))]);
        let call = match entry {
            Entry::Web => WEB_CALL_GLOBAL,
            Entry::Dependency(_) => DEPENDENCY_CALL_GLOBAL,
        };
        let mut locals = vec![param_local(CONTEXT_LOCAL, self.held, true)];
        let mut body = vec![
            let_mut_stmt(CONTEXT_LOCAL, 0, self.held, self.get(call, self.held)),
            if_stmt(is_some(held(), items), answer(), None),
        ];
        if let (Entry::Dependency(slot), Some(waits)) = (entry, &self.waits) {
            let at = || local_ref(1, AT, waits.chain);
            let answer = match context.slot(found(), slot, table) {
                Some(handler) => block(vec![if_stmt(is_some(handler, items), answer(), None)]),
                // No handler of the effect is ever installed, so its default
                // runs, in whichever wait is the latest.
                None => answer(),
            };
            let latest = self.get(WAITS_GLOBAL, waits.chain);
            let ended = not_expr(is_some(at(), items), synth_span());
            locals.push(param_local(AT, waits.chain, true));
            body.extend([
                let_mut_stmt(AT, 1, waits.chain, latest),
                loop_stmt(block(vec![
                    if_stmt(ended, block(vec![break_stmt()]), None),
                    expr_stmt(assign(
                        held(),
                        self.context_of(some_payload(at(), table), table),
                    )),
                    if_stmt(is_some(held(), items), answer, None),
                    step_out(waits, &at, table),
                ])),
            ]);
        }
        body.push(return_stmt(Some(context.empty())));
        make_synthetic_free_function(
            start_name(entry),
            Vec::new(),
            self.context,
            block(body),
            locals,
        )
    }

    fn context_of(&self, wait: TirExpr, table: &TypeTable) -> TirExpr {
        field_access(wait, 0, CONTEXT, self.held, synth_span(), table)
    }

    fn get(&self, global: &str, ty: TypeId) -> TirExpr {
        let kind = TirExprKind::GlobalVarGet {
            module_source: self.module.clone(),
            name: global.to_string(),
        };
        TirExpr::new(kind, ty, synth_span())
    }

    fn set(&self, global: &str, value: TirExpr) -> TirStmt {
        let kind = TirExprKind::GlobalVarSet {
            module_source: self.module.clone(),
            name: global.to_string(),
            value: Box::new(value),
        };
        expr_stmt(TirExpr::new(kind, TypeTable::UNIT, synth_span()))
    }
}

/// `at = at.outer;`
fn step_out(waits: &Waits, at: &impl Fn() -> TirExpr, table: &TypeTable) -> TirStmt {
    let wait = some_payload(at(), table);
    let outer = field_access(wait, 1, OUTER, waits.chain, synth_span(), table);
    expr_stmt(assign(at(), outer))
}

fn start_name(entry: Entry) -> String {
    match entry {
        Entry::Web => WEB_CONTEXT.to_string(),
        Entry::Dependency(slot) => dependency_context_name(slot),
    }
}
