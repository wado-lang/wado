//! Devirtualize an `IndirectCall` whose callee traces back to one
//! `ClosureToCanonical`, so the `$call` behind it becomes a direct call the
//! inliner can splice.
//!
//! `lower`'s fn-param specializer takes the closure that never leaves its
//! declaring local. Every iterator adaptor parks one in a struct field
//! instead, and the read of that field only exists after `inline`.

use crate::call_args::CallArgs;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::nir::{CallParamSource, FuncId};
use crate::nir_arena::{
    ArenaCallArg, BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind,
};
use crate::nir_engine::{Engine, Rule};
use crate::nir_package::NirPackage;
use crate::nir_visitor::exprs_under;

use super::arena_query::{is_pure_nontrapping_operand_typed, strip_refs};
use super::construction::Construction;

/// One functor's `$call`: the callee to name, and per parameter `dae` left it,
/// where its value comes from and whether it writes the caller's storage.
struct CallTarget {
    func_id: FuncId,
    params: Vec<(CallParamSource, bool)>,
    user_arity: usize,
}

impl CallTarget {
    fn takes_env(&self) -> bool {
        self.params
            .first()
            .is_some_and(|&(source, _)| source == CallParamSource::Env)
    }

    /// Whether the call's argument at canonical position `at` reaches `$call`.
    fn passes(&self, at: usize) -> bool {
        self.params
            .iter()
            .any(|&(source, _)| source == CallParamSource::User(at))
    }
}

pub(super) struct ClosureDevirtRule<'a> {
    targets: IndexMap<(ModuleSource, u32), CallTarget>,
    construction: Construction<'a>,
}

/// Index every functor's `$call` under what a `ClosureToCanonical` carries:
/// its module and functor id.
pub(super) fn build_closure_devirt<'a>(
    project: &NirPackage,
    construction: Construction<'a>,
) -> ClosureDevirtRule<'a> {
    let mut targets: IndexMap<(ModuleSource, u32), CallTarget> = IndexMap::default();
    for functor in &project.closure_functors {
        let func = functor.call_method.borrow();
        if func.is_dead || func.body.is_none() {
            continue;
        }
        let sources = functor.call_param_sources();
        targets.insert(
            (functor.module_source.clone(), functor.id),
            CallTarget {
                func_id: func.id.expect("a functor's `$call` is stamped with an id"),
                params: sources
                    .into_iter()
                    .zip(func.params().iter().map(|p| p.is_mut_ref))
                    .collect(),
                user_arity: functor.canonical_user_params.len(),
            },
        );
    }
    ClosureDevirtRule {
        targets,
        construction,
    }
}

/// Every enclosing block of `node`, innermost first, each with the index of
/// the statement of that block the node is under.
fn ancestor_positions(engine: &Engine, node: NodeRef) -> Vec<(BlockId, usize)> {
    let mut out = Vec::new();
    let mut cur = node;
    while let Some(parent) = engine.parent_of(cur) {
        if let NodeRef::Block(block) = parent {
            let NodeRef::Stmt(stmt) = cur else {
                break;
            };
            let Some(at) = engine.body.blocks[block]
                .stmts
                .iter()
                .position(|&s| s == stmt)
            else {
                break;
            };
            out.push((block, at));
        }
        cur = parent;
    }
    out
}

/// Whether the wrapper's statement runs before the call's, in a block that
/// holds them both.
///
/// The devirtualized call is what makes the wrapper's value dead, so a later
/// pass may drop the region the wrapper sits in.
fn runs_before(engine: &Engine, canonical: ExprId, call: ExprId) -> bool {
    let Some(&(block, at)) = ancestor_positions(engine, NodeRef::Expr(canonical)).first() else {
        return false;
    };
    ancestor_positions(engine, NodeRef::Expr(call))
        .into_iter()
        .any(|(call_block, call_at)| call_block == block && call_at > at)
}

/// The local the wrapper's functor is parked in, when it holds the same object
/// at a later call as here: bound once, with no reference into it.
fn functor_local(engine: &mut Engine, canonical: ExprId) -> Option<(u32, String)> {
    let ExprKind::ClosureToCanonical { functor, .. } = &engine.body.exprs[canonical].kind else {
        return None;
    };
    let ExprKind::Local { index, name } = &engine.body.exprs[functor.as_expr()?].kind else {
        return None;
    };
    let (index, name) = (*index, name.clone());
    if !engine.local_has_one_version(index) || engine.body_address_taken().contains(&index) {
        return None;
    }
    Some((index, name))
}

/// Every `ClosureToCanonical { … }` a `let` among `stmts` binds, or builds a
/// struct or a case holding, whose functor is not a local yet, as the `let`'s
/// position, the wrapper, and the functor.
fn unparked_wrappers(engine: &Engine, stmts: &[StmtId]) -> Vec<(usize, ExprId, ExprId)> {
    let mut found = Vec::new();
    for (at, &stmt) in stmts.iter().enumerate() {
        let StmtKind::Let {
            value: Some(value), ..
        } = engine.body.stmts[stmt].kind
        else {
            continue;
        };
        let mut wrappers = Vec::new();
        built_wrappers(engine.body, value, &mut wrappers);
        // Parking runs a functor ahead of whatever the value builds before it.
        let movable = || {
            wrappers
                .first()
                .map(|&(canonical, _)| Operand::Expr(canonical))
                == Some(value)
                || is_pure_nontrapping_operand_typed(engine.body, value, Some(engine.type_table()))
        };
        if !wrappers.is_empty() && movable() {
            found.extend(
                wrappers
                    .into_iter()
                    .map(|(canonical, functor)| (at, canonical, functor)),
            );
        }
    }
    found
}

/// The wrappers the literal `op` is made of, each with its functor, those with
/// a local for one left out.
fn built_wrappers(body: &Body, op: Operand, found: &mut Vec<(ExprId, ExprId)>) {
    let Some(expr) = op.as_expr() else {
        return;
    };
    let expr = strip_refs(body, expr);
    match &body.exprs[expr].kind {
        ExprKind::ClosureToCanonical { functor, .. } => {
            if let Some(functor) = functor.as_expr()
                && !matches!(body.exprs[functor].kind, ExprKind::Local { .. })
            {
                found.push((expr, functor));
            }
        }
        ExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                built_wrappers(body, field.value, found);
            }
        }
        ExprKind::VariantConstruct { payload, .. } => built_wrappers(body, *payload, found),
        _ => {}
    }
}

impl ClosureDevirtRule<'_> {
    /// The `$call` this canonical wrapper dispatches `args` to, when every
    /// argument `dae` dropped from it can go unevaluated.
    fn target(&self, engine: &Engine, canonical: ExprId, args: &[Operand]) -> Option<&CallTarget> {
        let ExprKind::ClosureToCanonical {
            functor_id,
            closure_module,
            ..
        } = &engine.body.exprs[canonical].kind
        else {
            return None;
        };
        let target = self.targets.get(&(closure_module.clone(), *functor_id))?;
        assert_eq!(
            args.len(),
            target.user_arity,
            "a call through a closure's canonical signature passes one argument per user param"
        );
        let types = Some(engine.type_table());
        let droppable = args.iter().enumerate().all(|(at, &arg)| {
            target.passes(at) || is_pure_nontrapping_operand_typed(engine.body, arg, types)
        });
        droppable.then_some(target)
    }

    /// The wrapper `call` dispatches through and the `$call` behind it, when
    /// this rule can make the dispatch direct.
    fn dispatched_wrapper(
        &self,
        engine: &mut Engine,
        call: ExprId,
    ) -> Option<(ExprId, &CallTarget)> {
        let ExprKind::IndirectCall { callee, .. } = &engine.body.exprs[call].kind else {
            return None;
        };
        let callee = *callee;
        // Naming the functor's local drops the callee operand, and with it
        // whatever the trace saw through — an inlined helper's writes, say.
        if !is_pure_nontrapping_operand_typed(engine.body, callee, Some(engine.type_table())) {
            return None;
        }
        let canonical = self.construction.canonical(engine, callee)?;
        let ExprKind::IndirectCall { args, .. } = &engine.body.exprs[call].kind else {
            unreachable!("matched an IndirectCall above");
        };
        let target = self.target(engine, canonical, args)?;
        // A `$call` that takes no env names no functor, so nothing ties the
        // call to where the wrapper sits.
        (!target.takes_env() || runs_before(engine, canonical, call)).then_some((canonical, target))
    }

    /// Every wrapper declared in `block` some `IndirectCall` dispatches
    /// through to a `$call` taking the env, with those calls. Parking a functor
    /// nothing reads would only add a binding.
    ///
    /// Walks that block alone: `runs_before` only admits a call sharing the
    /// wrapper's block, so no call outside the region can reach one inside it.
    fn dispatched_wrappers(
        &self,
        engine: &mut Engine,
        block: BlockId,
    ) -> IndexMap<ExprId, Vec<ExprId>> {
        let mut calls: IndexMap<ExprId, Vec<ExprId>> = IndexMap::default();
        for call in exprs_under(engine.body, NodeRef::Block(block)) {
            if let Some((canonical, target)) = self.dispatched_wrapper(engine, call)
                && target.takes_env()
            {
                calls.entry(canonical).or_default().push(call);
            }
        }
        calls
    }
}

impl Rule for ClosureDevirtRule<'_> {
    /// `f(args)` where `f`'s value came from one functor → `$call(f, args)`,
    /// less what `dae` dropped from `$call`.
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let Some((canonical, target)) = self.dispatched_wrapper(engine, id) else {
            return false;
        };
        let ExprKind::IndirectCall { args, ceiling, .. } = &engine.body.exprs[id].kind else {
            unreachable!("`dispatched_wrapper` matched an IndirectCall");
        };
        let (args, ceiling) = (args.clone(), *ceiling);
        let span = engine.body.exprs[id].span;
        let receiver = if target.takes_env() {
            let Some((local, name)) = functor_local(engine, canonical) else {
                return false;
            };
            let type_id = engine.locals()[local as usize].type_id;
            Some(engine.alloc_expr(ExprKind::Local { index: local, name }, type_id, span))
        } else {
            None
        };
        let passed = target
            .params
            .iter()
            .filter_map(|&(source, is_mut)| match source {
                CallParamSource::Env => None,
                CallParamSource::User(at) => Some(ArenaCallArg {
                    expr: args[at],
                    is_mut,
                }),
            });
        let args = match receiver {
            Some(receiver) => CallArgs::method(
                ArenaCallArg {
                    expr: Operand::Expr(receiver),
                    is_mut: target.params[0].1,
                },
                passed,
            ),
            None => CallArgs::free(passed.collect()),
        };
        let call = ExprKind::call(target.func_id, Vec::new(), args).under(ceiling);
        engine.replace_expr_kind(id, call);
        true
    }

    /// Park a canonical wrapper's functor in a local, so the call sites reached
    /// by the wrapper have a handle on the one object it holds.
    fn apply_block(&self, engine: &mut Engine, id: BlockId) -> bool {
        let stmts = engine.body.blocks[id].stmts.clone();
        let candidates = unparked_wrappers(engine, &stmts);
        if candidates.is_empty() {
            return false;
        }
        let dispatched = self.dispatched_wrappers(engine, id);
        let Some((at, canonical, functor)) = candidates
            .into_iter()
            .find(|&(_, canonical, _)| dispatched.contains_key(&canonical))
        else {
            return false;
        };
        // The calls can name the parked functor now, in this same run.
        for &call in &dispatched[&canonical] {
            engine.enqueue(NodeRef::Expr(call));
        }
        let type_id = engine.body.exprs[functor].type_id;
        let span = engine.body.exprs[functor].span;
        let (bind, read) = engine.bind_minted("functor", Operand::Expr(functor), type_id, span);
        let ExprKind::ClosureToCanonical {
            functor_id,
            target_fn_type,
            closure_module,
            ..
        } = engine.body.exprs[canonical].kind.clone()
        else {
            unreachable!("`unparked_wrappers` matched a ClosureToCanonical");
        };
        engine.replace_expr_kind(
            canonical,
            ExprKind::ClosureToCanonical {
                functor: Operand::Expr(read),
                functor_id,
                target_fn_type,
                closure_module,
            },
        );
        let mut kept = stmts;
        kept.insert(at, bind);
        engine.set_block_stmts(id, kept);
        true
    }
}
