//! Carries the installed handlers across a call of the host's back into the
//! program, which can bring no argument.
//!
//! Each call or wait during which the host may call back is a `$HostCall` for
//! as long as it lasts, linked to the one before it. Waits of different tasks
//! overlap, so one may end before a later one does: it is emptied then, and
//! leaves the chain once every later one has.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Visibility;
use crate::flat_package::FlatPackage;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::name::{
    CONTEXT_LOCAL, HOST_CALL_STRUCT, HOST_CALLS_GLOBAL, LEAVE_HOST_CALL, host_context_name,
};
use crate::synthesis::common::{
    assign, block, break_stmt, entry_call, expr_stmt, if_stmt, is_some, let_mut_stmt, let_stmt,
    local_ref, loop_stmt, make_synthetic_free_function, mut_ref_expr, not_expr, option_none,
    option_some, param_local, return_stmt, some_payload, struct_literal, synth_param, synth_span,
};
use crate::synthesis::handler_context::Context;
use crate::tir::{
    GlobalInit, StructDef, TirExpr, TirExprKind, TirField, TirFunction, TirGlobal, TirStmt,
    TirStruct, TypeId, field_access,
};
use crate::type_table::TypeTable;

const CONTEXT: &str = "context";
const OUTER: &str = "outer";
const CALL: &str = "$host_call";
const AT: &str = "$at";

/// The chain of `$HostCall`s.
pub(super) struct HostCalls {
    /// `$HostCall`.
    record: TypeId,
    /// `&mut $HostCall`.
    call: TypeId,
    /// `Option<&mut $HostCall>`, what the global and a call's `outer` hold.
    calls: TypeId,
    /// `Option<&$Context>`, what a call holds until it ends.
    held: TypeId,
    /// `&$Context`.
    context: TypeId,
    module: ModuleSource,
}

impl HostCalls {
    /// Declare the chain, and a function answering with the context to start in
    /// for each of `starts`: the slot of the handler wanted, or `None` for
    /// whatever the latest call was made in.
    pub(super) fn mint(
        flat: &mut FlatPackage,
        context: &Context,
        starts: &IndexSet<Option<u32>>,
    ) -> Self {
        let module = flat.entry_module_source.clone();
        let mut table = flat.type_table.borrow_mut();
        let def = StructDef::Anon(
            table.intern_synthetic_struct(module.clone(), HOST_CALL_STRUCT.to_string()),
        );
        let record = table.make_struct(def);
        let call = table.make_mut_ref(record);
        let host_calls = Self {
            record,
            call,
            calls: table.make_option(call),
            held: table.make_option(context.ty),
            context: context.ty,
            module: module.clone(),
        };
        let field = |name: &str, ty, index| {
            TirField::plain(
                name.to_string(),
                Visibility::Private,
                ty,
                index,
                synth_span(),
            )
        };
        flat.structs.push(TirStruct {
            def,
            type_args: Vec::new(),
            name: HOST_CALL_STRUCT.to_string(),
            module_source: module.clone(),
            visibility: Visibility::Private,
            type_params: Vec::new(),
            monomorph_info: None,
            fields: vec![
                field(CONTEXT, host_calls.held, 0),
                field(OUTER, host_calls.calls, 1),
            ],
            span: synth_span(),
            wire_name_policy: None,
            doc: None,
        });
        let none = TirExpr::new(TirExprKind::Null, host_calls.calls, synth_span());
        flat.globals.push(TirGlobal {
            name: HOST_CALLS_GLOBAL.to_string(),
            ty: host_calls.calls,
            init: GlobalInit::Direct(none),
            param: None,
            wado_mutable: true,
            visibility: Visibility::Private,
            module_source: module.clone(),
            span: synth_span(),
        });
        let functions = std::iter::once(host_calls.leaving(&table)).chain(
            starts
                .iter()
                .map(|&slot| host_calls.starting(context, slot, &table)),
        );
        for mut function in functions {
            function.module_source = module.clone();
            flat.functions.push(Rc::new(RefCell::new(function)));
        }
        host_calls
    }

    /// Begin a call made in `context`, held in what `add` answers for a new
    /// local's name and type, and the statement ending it.
    ///
    /// The store stands in the calling body rather than in a function of its
    /// own: the value-copy analysis reads there what the host may run.
    pub(super) fn around(
        &self,
        context: TirExpr,
        table: &TypeTable,
        add: impl FnOnce(&str, TypeId) -> u32,
    ) -> ([TirStmt; 2], TirStmt) {
        let items = table.compiler_items();
        let local = add(CALL, self.call);
        let call = || local_ref(local, CALL, self.call);
        let made = struct_literal(
            self.record,
            HOST_CALL_STRUCT,
            [
                (CONTEXT, option_some(context, self.held, items)),
                (OUTER, self.latest()),
            ],
        );
        let made = mut_ref_expr(made, self.call, synth_span());
        let enter = [
            let_stmt(CALL, local, self.call, made),
            self.set_latest(option_some(call(), self.calls, items)),
        ];
        let leave = entry_call(
            LEAVE_HOST_CALL,
            vec![call()],
            TypeTable::UNIT,
            self.module.clone(),
        );
        (enter, expr_stmt(leave))
    }

    /// The context a body the host calls starts in.
    pub(super) fn start(&self, slot: Option<u32>) -> TirExpr {
        let name = host_context_name(slot);
        entry_call(&name, Vec::new(), self.context, self.module.clone())
    }

    /// ```text
    /// fn(call) {
    ///     call.context = null;
    ///     let mut at = $host_calls;
    ///     while at has ended { at = at.outer }
    ///     $host_calls = at;
    /// }
    /// ```
    fn leaving(&self, table: &TypeTable) -> TirFunction {
        let items = table.compiler_items();
        let ended = self.context_of(local_ref(0, CALL, self.call), table);
        let at = || local_ref(1, AT, self.calls);
        let held = self.context_of(some_payload(at(), table), table);
        let stop_if = |condition| if_stmt(condition, block(vec![break_stmt()]), None);
        let body = vec![
            expr_stmt(assign(ended, option_none(self.held, items))),
            let_mut_stmt(AT, 1, self.calls, self.latest()),
            loop_stmt(block(vec![
                stop_if(not_expr(is_some(at(), items), synth_span())),
                stop_if(is_some(held, items)),
                self.step_out(&at, table),
            ])),
            self.set_latest(at()),
        ];
        make_synthetic_free_function(
            LEAVE_HOST_CALL.to_string(),
            vec![synth_param(CALL, 0, self.call)],
            TypeTable::UNIT,
            block(body),
            vec![
                param_local(CALL, self.call, false),
                param_local(AT, self.calls, true),
            ],
        )
    }

    /// ```text
    /// fn() {
    ///     let mut at = $host_calls;
    ///     loop {
    ///         if at is null { return empty; }
    ///         if at has not ended, and fills `slot` { return at.context; }
    ///         at = at.outer;
    ///     }
    /// }
    /// ```
    fn starting(&self, context: &Context, slot: Option<u32>, table: &TypeTable) -> TirFunction {
        let items = table.compiler_items();
        let at = || local_ref(0, AT, self.calls);
        let held = || local_ref(1, CONTEXT_LOCAL, self.held);
        let found = || some_payload(held(), table);
        let mut answer = block(vec![return_stmt(Some(found()))]);
        if let Some(slot) = slot {
            let handler = context
                .slot(found(), slot, table)
                .expect("a callback waits for a live slot");
            answer = block(vec![if_stmt(is_some(handler, items), answer, None)]);
        }
        let empty = block(vec![return_stmt(Some(context.empty()))]);
        let body = vec![
            let_mut_stmt(AT, 0, self.calls, self.latest()),
            loop_stmt(block(vec![
                if_stmt(not_expr(is_some(at(), items), synth_span()), empty, None),
                let_stmt(
                    CONTEXT_LOCAL,
                    1,
                    self.held,
                    self.context_of(some_payload(at(), table), table),
                ),
                if_stmt(is_some(held(), items), answer, None),
                self.step_out(&at, table),
            ])),
        ];
        make_synthetic_free_function(
            host_context_name(slot),
            Vec::new(),
            self.context,
            block(body),
            vec![
                param_local(AT, self.calls, true),
                param_local(CONTEXT_LOCAL, self.held, false),
            ],
        )
    }

    fn context_of(&self, call: TirExpr, table: &TypeTable) -> TirExpr {
        field_access(call, 0, CONTEXT, self.held, synth_span(), table)
    }

    /// `at = at.outer;`
    fn step_out(&self, at: &impl Fn() -> TirExpr, table: &TypeTable) -> TirStmt {
        let call = some_payload(at(), table);
        let outer = field_access(call, 1, OUTER, self.calls, synth_span(), table);
        expr_stmt(assign(at(), outer))
    }

    fn latest(&self) -> TirExpr {
        let kind = TirExprKind::GlobalVarGet {
            module_source: self.module.clone(),
            name: HOST_CALLS_GLOBAL.to_string(),
        };
        TirExpr::new(kind, self.calls, synth_span())
    }

    fn set_latest(&self, call: TirExpr) -> TirStmt {
        let kind = TirExprKind::GlobalVarSet {
            module_source: self.module.clone(),
            name: HOST_CALLS_GLOBAL.to_string(),
            value: Box::new(call),
        };
        expr_stmt(TirExpr::new(kind, TypeTable::UNIT, synth_span()))
    }
}
