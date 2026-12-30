//! Optimization passes for Wado NIR, rewriting the [`NirPackage`] in place. Each
//! pass documents itself in its own module under `optimize/`; the sequence of
//! `run_pass` calls below is the only statement of what runs in what order.
//! `docs/optimizer.md` is the reader-facing inventory, and WEP 2026-06-05 covers
//! the two-tier NIR, the rewrite engine, and the gate.

mod aggregate_forward;
mod alias;
pub(crate) mod arena_query;
mod arm_scrutinee;
mod assign_to_let;
mod body_memo;
mod bounds;
mod break_block_splice;
mod census;
mod clone_forward;
mod closure_devirt;
mod cold_outline;
mod compact;
mod condition_implication;
mod const_branch_prune;
mod const_folding;
mod const_object_globalization;
mod construction;
mod container_sroa;
mod copy_elision;
mod copy_prop;
mod dae;
pub mod dce;
mod dead_field;
mod drop_value;
mod drve;
mod elide_box_local;
mod elide_local;
mod entry_guarded_hoist;
mod extract;
mod field_facts;
mod field_scalarize;
mod gate;
mod guarded_narrowing;
mod heap_effect;
mod identity_cast;
mod if_chain_to_match;
mod inline;
mod known_case;
mod labeled_block_fusion;
mod let_block_flatten;
mod licm;
mod load_reuse;
mod loop_version_bce;
mod match_to_bitset;
mod match_to_switch;
mod merge_instances;
mod mod_ref;
pub(crate) mod multi_value_param;
pub(crate) mod multi_value_return;
mod overwritten_stores;
mod param_specialize;
mod peephole;
mod range_comparison;
mod ref_elim;
mod scalar_forward;
mod select_lowering;
mod shared_escape;
mod split_and_condition;
mod sroa;
mod sroa_param;
pub(crate) mod sroa_variant_return;
mod store_load_forward;
mod string_push;
mod tuple_projection;
mod unsigned_range_check;
mod value_copy;
mod value_copy_demote;
mod value_range;
mod writes;

#[cfg(debug_assertions)]
use std::ops::ControlFlow;
use std::sync::Arc;

// The NIR audits are the only readers, and they are debug-only.
#[cfg(debug_assertions)]
use crate::hashmap::IndexSet;
#[cfg(debug_assertions)]
use crate::nir::NirUnaryOp;
#[cfg(debug_assertions)]
use crate::nir_arena::{ExprId, ExprKind, NodeRef};
#[cfg(debug_assertions)]
use crate::nir_value_graph::ValueKind;
#[cfg(debug_assertions)]
use crate::tir::ResolvedType;
#[cfg(debug_assertions)]
use crate::trace::filter;
#[cfg(debug_assertions)]
use crate::type_table::TypeTable;
#[cfg(debug_assertions)]
use cranelift_entity::EntityRef;

use compact::Compaction;
use const_branch_prune::prune_constant_branches;
use const_folding::{fold_constants, fold_constants_all};
use const_object_globalization::globalize_const_objects;
use container_sroa::scalarize_containers;
use copy_elision::elide_value_copies;
use copy_prop::propagate_copies;
use dae::eliminate_dead_arguments;
use dce::{
    Initializers, ReachabilityCache, analyze_dce, filter_bytes_literals, filter_string_literals,
    remove_unreachable_closure_functors, remove_unreachable_functions, remove_unreachable_globals,
    remove_unreachable_types, unhoist_unobserved_globals,
};
use drve::eliminate_dead_return_values;
use field_scalarize::scalarize_hot_fields;
pub use inline::InlineLog;
use inline::inline_functions;
pub(crate) use inline::is_constant_arg;
use licm::apply_licm;
use load_reuse::LentArrays;
use match_to_switch::match_to_switch_globals;
use mod_ref::{SummaryCache, summarize};
use scalar_forward::forward_scalar_temps;
use sroa::scalar_replace_aggregates;
use sroa_param::{SroaParamState, sroa_single_field_parameters};
use sroa_variant_return::scalarize_variant_returns;
use store_load_forward::forward_stores_to_loads;
use value_copy_demote::demote_value_copies;

use field_facts::BindingsMemo;
use gate::{FunctionGate, GatedPass};
use heap_effect::HeapEffectsCache;
use peephole::InlineSide;

use crate::compiler_host::{SpanEmitter, in_span};
use crate::nir_package::NirPackage;
use crate::parallel::Executor;
use crate::{MAX_INLINE_THRESHOLD, OptOverrides, compiler_trace};

/// Configuration for optimization passes
struct OptConfig {
    /// Number of fixed-point iterations
    iterations: u32,
    /// What one copy of a callee may cost to run, for it to be worth splicing,
    /// at each [`Heat`] of call site.
    inline_thresholds: inline::Thresholds,
    /// Percent the inliner may grow the whole unit by, however many copies the
    /// threshold would otherwise admit, or `None` to leave it unbounded. See
    /// [`inline::InlineBudget`].
    inline_growth: Option<u32>,
    /// The clones `param_specialize` may mint over the whole run.
    specializations: usize,
    /// Whether exhausting `iterations` is a defect rather than a budget — true
    /// for the caps `-O2`/`-Os` and `-O3` size so the loop converges under them.
    cap_is_defect: bool,
}

impl OptConfig {
    /// `level`'s budget, as `opt` overrides it, or `None` at `-O0`, which runs
    /// no loop.
    fn of(level: OptLevel, opt: OptOverrides) -> Option<Self> {
        let OptOverrides {
            // The compile entered these, decisions ahead of the optimizer included.
            skip_passes: _,
            inline_threshold,
            inline_hot_callsite_threshold,
            inline_cold_callsite_threshold,
            inline_growth,
            iterations,
            specializations,
            // Closure lifting reads this, ahead of the optimizer.
            closure_specializations: _,
            // Applying the profile reads these, ahead of reify.
            predictable_branch_threshold: _,
            profile_summary_cutoff_hot: _,
            profile_summary_cutoff_cold: _,
        } = opt;
        for threshold in [
            inline_threshold,
            inline_hot_callsite_threshold,
            inline_cold_callsite_threshold,
        ]
        .into_iter()
        .flatten()
        {
            assert!(threshold <= MAX_INLINE_THRESHOLD);
        }
        let (level_iterations, level_threshold) = match level {
            OptLevel::O0 => return None,
            OptLevel::O1 => (2, 6),
            // Threshold 24 against the fuel benchmarks, on prices that count
            // what a round splices into the callee. At 20 microgpt infer loses
            // 6.4%; 28 buys no row and grows fts 14% and cbor_twitter 6%.
            // `inline::net_cost` subtracts the call site a splice removes, so
            // the gate is `gross - (CALL + params) <= 24`.
            OptLevel::O2 => (15, 24),
            // At 24 sqlite_parse, sqlite_highlight and cbor_twitter grow 19-21%
            // over 16.
            OptLevel::Os => (15, 16),
            // The heaviest source in the tree — the Gale-generated SQLite
            // parser in `benchmark/sqlite_parse` — converges in 6, so 20 is
            // slack.
            //
            // Threshold 39, O2's 24 scaled by the ratio O3 has kept to O2. The
            // Gale CSS3 parser's test world grows with it in no step: 1.54MB at
            // 26, 1.67MB at 39, 1.77MB at 45, in about the same time.
            OptLevel::O3 => (20, 39),
        };
        // A hot site at 5x the level's threshold. At 4x the cbor serialize rows
        // lose 10-13% of fuel: their drivers price 108 with their callees at a
        // profiled hot site. Fuel does not price a huge function's native code,
        // and at 8x of as-written prices `cbor_twitter`'s deserializer ran 58%
        // longer by the wall clock for the same fuel. LLVM's ratio is 3000 to
        // 225, about 13x. A cold site at a quarter: no fuel region moved from a
        // half down to an eighth, and a quarter grew gale_gen least.
        let plain = inline_threshold.unwrap_or(level_threshold);
        Some(Self {
            iterations: iterations.unwrap_or(level_iterations),
            inline_thresholds: inline::Thresholds {
                cold: inline_cold_callsite_threshold.unwrap_or(plain / 4),
                plain,
                hot: inline_hot_callsite_threshold.unwrap_or(plain * 5),
            },
            inline_growth,
            specializations: specializations.unwrap_or(param_specialize::MAX_TOTAL_SPECIALIZATIONS),
            cap_is_defect: level != OptLevel::O1 && iterations.is_none(),
        })
    }
}

/// Optimization level. Every level runs DCE; [`OptConfig::of`] sets each one's
/// loop and inline budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OptLevel {
    /// DCE alone, which keeps compiling a test cheap. Nothing else changes
    /// the program.
    O0,
    /// The default of `wado run` and `wado test`: compile speed and run speed
    /// in balance.
    O1,
    /// For a release build.
    #[default]
    O2,
    /// For fuzzing the optimizer, more than for a build.
    O3,
    /// Size optimizations. Same as O2 plus name section stripping.
    /// Intended for frontend/browser deployment.
    Os,
}

/// Longest string literal materialized as a constant `array.new_fixed<u8>`
/// rather than a passive data segment; above it the compact repr is kept and the
/// global stays lazy. `-O3` trades code size for more eager string globals,
/// while `-Os` and the rest stay conservative. A global hoisted by
/// `const_object_globalization` overrides it via `prefer_fixed_string_repr`.
fn string_inline_max_bytes(opt_level: OptLevel) -> usize {
    match opt_level {
        OptLevel::O3 => 8,
        _ => NirPackage::DEFAULT_STRING_INLINE_MAX_BYTES,
    }
}

/// The optimizer's entry point. Every level runs DCE, which cuts codegen work
/// sharply; `O1` and above run it twice, before the fixed-point loop to shrink
/// the working set and after it to sweep what the loop made dead. What runs in
/// between is the pass sequence below, scaled by [`OptLevel`] and by whatever
/// `opt` overrides of that level's defaults. Functions are visited on
/// `parallelism` threads, which changes nothing in the result.
pub fn optimize(
    mut project: NirPackage,
    opt_level: OptLevel,
    opt: OptOverrides,
    parallelism: usize,
    profiler: &dyn SpanEmitter,
) -> NirPackage {
    let config = OptConfig::of(opt_level, opt);
    let exec = Arc::new(Executor::new(parallelism));
    // Decide the short-string inline threshold once, from the opt level. Read
    // by `wir_build` (`translate_packed_array` / `register_literal_data`) to
    // pick a constant `array.new_fixed<u8>` repr for strings at or below it —
    // which lets a constant string global promote to an eager Wasm constant.
    project.string_inline_max_bytes = string_inline_max_bytes(opt_level);
    census::report(&project, "post-lower");
    if config.is_some() {
        run_pass("nir/merge_instances", &mut project, profiler, |p| {
            merge_instances::merge_instances(p)
        });
    }
    // One table for the whole of optimization: a descriptor names a function and
    // says nothing about its body, so clearing bodies leaves every entry current
    // and only an appended function needs a new one.
    let mut descriptors = dce::DescriptorCache::default();
    run_dce(
        &mut project,
        profiler,
        &mut descriptors,
        &exec,
        Initializers::DropUnread,
    );
    if let Some(config) = config {
        run_optimization_passes(&mut project, &config, profiler, &mut descriptors, &exec);
        run_dce(
            &mut project,
            profiler,
            &mut descriptors,
            &exec,
            Initializers::KeepEffects,
        );
        shape_for_wir(&mut project, profiler, &mut descriptors, &exec);
        project.strip_names = opt_level == OptLevel::Os;
    }
    census::report(&project, "end-of-optimize");
    #[cfg(debug_assertions)]
    audit_nir(&project, "end-of-optimize");
    project
}

/// The passes after the final DCE: they read bounds the loop froze and leave
/// the body in the shapes WIR building expects, so nothing but extraction may
/// run after them.
fn shape_for_wir(
    project: &mut NirPackage,
    profiler: &dyn SpanEmitter,
    descriptors: &mut dce::DescriptorCache,
    exec: &Arc<Executor>,
) {
    // After the final DCE, which a `HeapEffectsCache` must not outlive.
    let mut heap_effects = HeapEffectsCache::default();
    let mut bindings = BindingsMemo::default();
    // No pass from here on reads a parameter whole that was read only by field,
    // so which take the ABI is settled. SROA then splits an aggregate local
    // that is handed only to such a parameter, before `promote_fields` buries
    // its field reads in values.
    run_pass("nir/multi_value_param", project, profiler, |p| {
        multi_value_param::classify_multi_value_params(p, exec, &mut heap_effects)
    });
    run_bounded_fixpoint("nir/sroa", project, profiler, exec, |p, g| {
        scalar_replace_aggregates(p, g, &mut heap_effects)
    });
    // FieldAccess promotion: scalar fields over stable receivers freeze to
    // operands (born-as-operands), so store-load forwarding / cse become
    // operand reads. Runs after the optimization loop (so the struct shape is
    // post-SROA) but BEFORE select_lowering / multi_value_return, which rewrite
    // the body into WIR-shaped forms a scoped walk would misread. The
    // two soundness gates (scalar-field + receiver-availability) and the WIR
    // const-local propagation keep it default-safe.
    run_pass("nir/promote_fields", project, profiler, |p| {
        extract::freeze_pure_arith(p, exec, &mut bindings, Some(&mut heap_effects))
    });
    // Re-run the structural BCE matcher now that `promote_fields` froze
    // invariant bounds (`arr.used`) into constant operands the in-loop
    // cond-impl could not see; pair with `const_branch_prune` so the
    // now-`false` checks' panic blocks are removed. Must precede
    // `select_lowering`, which reshapes conditions out of matcher form.
    run_bounded_fixpoint(
        "nir/cond_impl_post_promote",
        project,
        profiler,
        exec,
        |p, g| condition_implication::eliminate_post_promote(p, g) | prune_constant_branches(p, g),
    );
    // Loop-versioned BCE: a check whose bound is loop-invariant but not
    // statically related to the loop guard (the relation lives at the
    // call site) is deleted in a fast clone guarded by the runtime
    // residual `H < B`; the original loop is kept as the slow arm. Runs
    // after `cond_impl_post_promote` so only statically-unprovable
    // checks are versioned, and before `select_lowering`, which
    // reshapes conditions out of matcher form.
    run_pass("nir/loop_version_bce", project, profiler, |p| {
        loop_version_bce::version_loops(p, descriptors, exec, &mut heap_effects, &mut bindings)
    });
    // After versioning, whose fast arm no longer checks an index ahead of the
    // element read this moves.
    run_pass("nir/entry_guarded_hoist", project, profiler, |p| {
        entry_guarded_hoist::hoist_entry_guarded_reads(p, exec, &mut heap_effects)
    });
    // Again after the passes since the loop, which copy and hoist reads: a
    // versioned loop's two arms, a hoisted bound, a scalar's shadow init.
    run_bounded_fixpoint("nir/load_reuse", project, profiler, exec, |p, g| {
        load_reuse::reuse_loads(p, g, &mut heap_effects, LentArrays::Reused)
    });
    run_bounded_fixpoint("nir/overwritten_stores", project, profiler, exec, |p, g| {
        overwritten_stores::elide_overwritten_stores(p, g, &mut heap_effects)
    });
    // After every bounds-check eliminator, which read the signed halves.
    run_pass("nir/unsigned_range_check", project, profiler, |p| {
        unsigned_range_check::fuse_unsigned_range_checks(p, exec)
    });

    // Post-optimization rewrites: select lowering for branchless Wasm
    run_pass("nir/select_lowering", project, profiler, |p| {
        select_lowering::select_lowering(p, exec)
    });
    run_pass("nir/split_and_condition", project, profiler, |p| {
        split_and_condition::split_and_conditions(p, exec)
    });

    // The multi-value ABI's return side runs after every other transformation,
    // so it sees the final NIR shape.
    run_pass("nir/multi_value_return", project, profiler, |p| {
        multi_value_return::classify_multi_value_returns(p, exec)
    });

    // Freeze re-emittable pure arithmetic (constants / local reads composed by
    // Binary/Unary/Cast) into operand values, materialised by the WIR
    // extractor. Runs after every binary-walking pass, so none sees the promoted form;
    // orphaned arith / local-read nodes become unreachable from the skeleton
    // root and are simply not emitted. (`FieldAccess` promotion ran above,
    // after SROA.)
    run_pass("nir/freeze_pure_arith", project, profiler, |p| {
        extract::freeze_pure_arith(p, exec, &mut bindings, None)
    });
    run_pass("nir/exact_narrowing", project, profiler, |p| {
        guarded_narrowing::lower_exact_narrowings(p, exec)
    });
}

fn run_dce(
    project: &mut NirPackage,
    profiler: &dyn SpanEmitter,
    descriptors: &mut dce::DescriptorCache,
    exec: &Executor,
    initializers: Initializers,
) {
    in_span(profiler, "nir/dce", || {
        // Removing callers exposes unobserved globals; removing their stores
        // can empty an initializer and make its once guard unobserved in turn.
        // Each round is a whole-module analysis, so it carries a span of its own.
        let mut round = 0;
        let analysis = loop {
            let (analysis, settled) = in_span(profiler, &format!("nir/dce/round {round}"), || {
                let functions_before = live_bodies(project);
                let globals_before = project.globals.len();
                let mut summaries = summarize(project, exec).0;
                if unhoist_unobserved_globals(project, descriptors, &summaries, exec) {
                    // A rewritten body only lost work, so its real summary
                    // shrank, and the stale table refuses deletions nothing
                    // has a reason to refuse.
                    summaries = summarize(project, exec).0;
                }
                let analysis = analyze_dce(project, descriptors, exec);
                // Clearing an unreachable function's body leaves its entry
                // describing the body it had, which no surviving body calls.
                remove_unreachable_functions(project, &analysis.functions);
                remove_unreachable_globals(
                    project,
                    &analysis.globals,
                    &summaries,
                    initializers,
                    exec,
                );
                let settled = functions_before == live_bodies(project)
                    && globals_before == project.globals.len();
                (analysis, settled)
            });
            round += 1;
            if settled {
                break analysis;
            }
        };
        filter_string_literals(project);
        remove_unreachable_types(project, &analysis);
        filter_bytes_literals(project);
        remove_unreachable_closure_functors(project);
        project.rebuild_variant_indices();
    });
}

/// How many functions still carry a body: what one DCE round is measured by,
/// since removal clears the body and leaves the entry.
fn live_bodies(project: &NirPackage) -> usize {
    project
        .functions
        .iter()
        .filter(|f| f.borrow().body.is_some())
        .count()
}

/// Defensive iteration cap for the post-loop cleanup fixpoints
/// (`cond_impl_post_promote`, `const_fold_post_global`).
/// In practice these converge in a handful of rounds; the cap exists only so an
/// oscillating rewrite pair cannot hang compilation, mirroring the bounded
/// iteration count of the main fixed-point loop.
const POST_LOOP_FIXPOINT_CAP: u32 = 100;

/// Run `step` to a fixed point under [`run_pass`] instrumentation, bounded by
/// [`POST_LOOP_FIXPOINT_CAP`]. Returns whether any round changed the IR; emits a
/// debug diagnostic if the cap is reached (a sign of an oscillating rewrite).
///
/// `step` gets a gate of the fixpoint's own: round 0 processes every function,
/// each later round processes what the one before marked changed.
fn run_bounded_fixpoint(
    name: &'static str,
    project: &mut NirPackage,
    profiler: &dyn SpanEmitter,
    exec: &Arc<Executor>,
    mut step: impl FnMut(&mut NirPackage, &mut FunctionGate) -> bool,
) -> bool {
    let mut gate = FunctionGate::new(project, exec);
    run_pass(name, project, profiler, |p| {
        let mut changed = false;
        for i in 0..POST_LOOP_FIXPOINT_CAP {
            let stepped = in_span(profiler, &format!("{name}/round {i}"), || {
                step(p, &mut gate)
            });
            if !stepped {
                break;
            }
            changed = true;
            if i + 1 == POST_LOOP_FIXPOINT_CAP {
                profiler.debug(&format!(
                    "{name} hit the post-loop fixpoint cap ({POST_LOOP_FIXPOINT_CAP}); \
                     stopping (possible oscillating rewrite)"
                ));
            }
        }
        changed
    })
}

/// Run `step` until it changes nothing, returning whether any run changed
/// something.
fn until_quiet(mut step: impl FnMut() -> bool) -> bool {
    let mut changed = false;
    while step() {
        changed = true;
    }
    changed
}

/// Run a single optimization pass with profiling, returning whether it changed anything.
///
/// Honours the `WADO_LIST_PASSES`, `WADO_DUMP_PASS_BEFORE`, and
/// `WADO_DUMP_PASS_AFTER` developer-debug env vars (see `pass_dump`).
fn run_pass(
    name: &str,
    project: &mut NirPackage,
    profiler: &dyn SpanEmitter,
    f: impl FnOnce(&mut NirPackage) -> bool,
) -> bool {
    pass_dump::list_pass(name);
    if pass_dump::should_skip_pass(name) {
        return false;
    }
    pass_dump::dump_nir(name, project, pass_dump::Phase::Before);
    let changed = in_span(profiler, name, || f(project));
    pass_dump::dump_nir(name, project, pass_dump::Phase::After);
    // Per pass this is a body walk per function, which doubles a debug compile.
    // The always-on check runs once, at the end of `optimize`; this one earns
    // its cost only when a developer wants the pass named.
    #[cfg(debug_assertions)]
    if filter().enabled(NIR_AUDIT) {
        audit_nir(project, name);
    }
    changed
}

#[cfg(debug_assertions)]
fn audit_nir(project: &NirPackage, pass: &str) {
    audit_promoted_opaques(project, pass);
    audit_promoted_reads(project, pass);
    audit_assign_types(project, pass);
    audit_writes_through_shared(project, pass);
}

/// No store or `&mut` reaches its place through a `&`, which grants reading
/// alone, a cell's included. The nearest reference on the path is what grants
/// the write: a `&mut` read out from behind a `&` writes the place it names,
/// not the `&`'s referent. Nor is a `&` handed where a callee writes. A call
/// handed a `&` writes nothing through it unless it holds a `&mut`, and the
/// call verdicts lean on that.
#[cfg(debug_assertions)]
fn audit_writes_through_shared(project: &NirPackage, pass: &str) {
    let tt = project.type_table.borrow();
    for func in &project.functions {
        let func = func.borrow();
        let Some(body) = &func.body else {
            continue;
        };
        let through_shared = |mut place: ExprId| loop {
            let (ExprKind::FieldAccess { expr: base, .. }
            | ExprKind::Index { expr: base, .. }
            | ExprKind::Unary {
                op: NirUnaryOp::Deref,
                expr: base,
            }) = &body.exprs[place].kind
            else {
                return false;
            };
            let Some(base) = base.as_expr() else {
                return false;
            };
            match tt.get(body.exprs[base].type_id) {
                ResolvedType::Ref(_) => return true,
                ResolvedType::MutRef(_) => return false,
                _ => place = base,
            }
        };
        body.for_each_reachable_node(|node| {
            let NodeRef::Expr(e) = node else {
                return;
            };
            let written = match &body.exprs[e].kind {
                ExprKind::Assign { target, .. } => Some(*target),
                ExprKind::Unary {
                    op: NirUnaryOp::MutRef,
                    expr,
                } => expr.as_expr(),
                ExprKind::Call { func_id, args, .. } => {
                    let callee = project.functions[func_id.index()].borrow();
                    let shared = args.iter().zip(&callee.params).position(|(arg, param)| {
                        matches!(tt.get(param.type_id), ResolvedType::MutRef(_))
                            && matches!(tt.get(body.operand_type(arg.expr)), ResolvedType::Ref(_))
                    });
                    assert!(
                        shared.is_none(),
                        "[NIR] {pass}: {e:?} of `{}` hands a `&` to `&mut` parameter {shared:?} of `{}`",
                        func.name,
                        callee.name
                    );
                    None
                }
                _ => None,
            };
            assert!(
                !written.is_some_and(through_shared),
                "[NIR] {pass}: {e:?} of `{}` writes a place reached through a `&`",
                func.name
            );
        });
    }
}

/// Every opaque leaf of a promoted operand reads a local. Extraction re-emits
/// nothing else, and every node walk assumes a promoted operand names no
/// skeleton node.
#[cfg(debug_assertions)]
fn audit_promoted_opaques(project: &NirPackage, pass: &str) {
    for func in &project.functions {
        let func = func.borrow();
        let Some(body) = &func.body else {
            continue;
        };
        let mut seen = IndexSet::default();
        body.for_each_reachable_node(|node| {
            body.for_each_operand(node, |op| {
                let Some(v) = op.as_value() else { return };
                body.values.walk_values::<()>(v, &mut seen, |leaf, kind| {
                    if let ValueKind::Opaque(oid) = kind {
                        assert!(
                            body.values.opaque_local(*oid).is_some(),
                            "[NIR] {pass}: a promoted operand of `{}` must read a local at \
                             each opaque leaf, but {leaf:?} reads none",
                            func.name
                        );
                    }
                    ControlFlow::Continue(true)
                });
            });
        });
    }
}

/// Every assignment is typed `()`. Codegen reads an expression's value from its
/// type, so an assignment typed as its field binds a value that no Wasm
/// instruction left on the stack.
#[cfg(debug_assertions)]
fn audit_assign_types(project: &NirPackage, pass: &str) {
    for func in &project.functions {
        let func = func.borrow();
        let Some(body) = &func.body else {
            continue;
        };
        for (e, node) in body.exprs.iter_with_orphans() {
            assert!(
                !matches!(node.kind, ExprKind::Assign { .. }) || node.type_id == TypeTable::UNIT,
                "[NIR] {pass}: assignment {e:?} of `{}` must be typed `()`",
                func.name
            );
        }
    }
}

/// `WADO_TRACE` target that puts [`audit_nir`] at every pass
/// boundary, so a break names the pass that caused it.
#[cfg(debug_assertions)]
const NIR_AUDIT: &str = "promoted_reads";

/// Every local a promoted operand reads still has a definition. A pooled read
/// is invisible to a skeleton walk, so a pass that drops the binding leaves the
/// operand naming a slot that no longer exists, and the extractor emits a
/// `local.get` of it.
#[cfg(debug_assertions)]
fn audit_promoted_reads(project: &NirPackage, pass: &str) {
    for func in &project.functions {
        let func = func.borrow();
        let Some(body) = &func.body else {
            continue;
        };
        let mut read: IndexSet<u32> = IndexSet::default();
        body.promoted_local_reads(&mut read);
        if read.is_empty() {
            continue;
        }
        let mut bound: IndexSet<u32> = func.params.iter().map(|p| p.local_index).collect();
        body.for_each_reachable_node(|node| bound.extend(body.bound_local(node)));
        for idx in &read {
            assert!(
                bound.contains(idx),
                "[NIR] {pass}: a promoted operand of `{}` reads local {idx}, which has no \
                 definition left",
                func.name
            );
        }
    }
}

pub mod pass_dump {
    use std::cell::RefCell;
    use std::sync::{Arc, Mutex, OnceLock};

    use super::NirPackage;
    use crate::hashmap::{IndexMap, IndexSet};
    use crate::nir_unparse::unparse_nir_package;
    use crate::parallel::lock;
    use crate::trace;
    use crate::wir::WirPackage;
    use crate::wir_unparse::unparse_wir;

    #[derive(Copy, Clone)]
    pub enum Phase {
        Before,
        After,
    }

    impl Phase {
        fn env_var(self) -> &'static str {
            match self {
                Self::Before => "WADO_DUMP_PASS_BEFORE",
                Self::After => "WADO_DUMP_PASS_AFTER",
            }
        }

        fn label(self) -> &'static str {
            match self {
                Self::Before => "before",
                Self::After => "after",
            }
        }
    }

    fn dump_before_list() -> &'static Vec<String> {
        static LIST: OnceLock<Vec<String>> = OnceLock::new();
        LIST.get_or_init(|| {
            trace::parse_env_list(std::env::var(Phase::Before.env_var()).ok().as_deref())
        })
    }

    fn dump_after_list() -> &'static Vec<String> {
        static LIST: OnceLock<Vec<String>> = OnceLock::new();
        LIST.get_or_init(|| {
            trace::parse_env_list(std::env::var(Phase::After.env_var()).ok().as_deref())
        })
    }

    fn list_passes_enabled() -> bool {
        static FLAG: OnceLock<bool> = OnceLock::new();
        *FLAG.get_or_init(|| std::env::var("WADO_LIST_PASSES").is_ok())
    }

    fn skip_list() -> &'static Vec<String> {
        static LIST: OnceLock<Vec<String>> = OnceLock::new();
        LIST.get_or_init(|| trace::parse_env_list(std::env::var("WADO_SKIP_PASS").ok().as_deref()))
    }

    /// What one compile skips, and how many times it has run each pass, which
    /// an `@<n>` entry counts from the compile's start.
    #[derive(Default)]
    pub struct Skips {
        passes: Vec<String>,
        counts: Mutex<IndexMap<String, u32>>,
    }

    thread_local! {
        static SKIPPED: RefCell<Arc<Skips>> = RefCell::default();
    }

    /// While it lives, the passes and decisions
    /// [`crate::OptOverrides::skip_passes`] names are skipped on this thread,
    /// and on the threads [`crate::parallel::Executor`] fans its work out to,
    /// since a decision can be made inside a visit. A compile nested inside
    /// another (a Kiln generator's) skips its own list and counts its own
    /// passes, and the outer one's come back when it ends.
    pub struct SkipScope {
        outer: Arc<Skips>,
    }

    impl SkipScope {
        /// A compile's scope, skipping `passes`.
        pub fn enter(passes: &[String]) -> Self {
            Self::resume(&Arc::new(Skips {
                passes: passes.to_vec(),
                counts: Mutex::default(),
            }))
        }

        /// The scope `current` returned on another thread, its counts shared.
        /// It runs once per visited function, so it allocates nothing.
        pub fn resume(skips: &Arc<Skips>) -> Self {
            let outer = SKIPPED.replace(Arc::clone(skips));
            Self { outer }
        }

        /// What this thread skips, for a visit on another thread to resume.
        pub fn current() -> Arc<Skips> {
            SKIPPED.with_borrow(Arc::clone)
        }
    }

    impl Drop for SkipScope {
        fn drop(&mut self) {
            SKIPPED.with_borrow_mut(|skips| std::mem::swap(skips, &mut self.outer));
        }
    }

    /// Whether the compile makes the optimization decision `name`: a choice no
    /// pass's own name covers, such as lowering eliding a value copy, or the
    /// value pool folding a constant operation for every pass that interns
    /// one. Skipping one keeps the shape the decision would have improved, so
    /// a check is measured against it as against a pass. A decision takes no
    /// `@<n>`: the optimizer's threads ask it in no fixed order.
    pub fn decides(name: &str) -> bool {
        if list_passes_enabled() {
            static LISTED: OnceLock<Mutex<IndexSet<String>>> = OnceLock::new();
            let mut listed = LISTED.get_or_init(Mutex::default).lock().unwrap();
            if listed.insert(name.to_string()) {
                list_pass(name);
            }
        }
        !skips_by_name(name)
    }

    fn skips_by_name(name: &str) -> bool {
        SKIPPED.with_borrow(|skips| skips.passes.iter().any(|s| s == name))
            || skip_list().iter().any(|s| s == name)
    }

    /// Whether the compile skips `name`, by its own list or by the
    /// comma-separated `WADO_SKIP_PASS`. An entry is the bare pass name
    /// (`nir/ref_elim`) or `<pass>@<n>`, the `<n>`th run of the pass in this
    /// compile, counted from 1, so bisection can target one iteration.
    pub fn should_skip_pass(name: &str) -> bool {
        SKIPPED.with_borrow(|skips| {
            if skips.passes.is_empty() && skip_list().is_empty() {
                return false;
            }
            let mut counts = lock(&skips.counts);
            let n = counts.entry(name.to_string()).or_insert(0);
            *n += 1;
            let nth = format!("{name}@{n}");
            skips
                .passes
                .iter()
                .chain(skip_list())
                .any(|s| *s == name || *s == nth)
        })
    }

    fn matches(name: &str, phase: Phase) -> bool {
        let list = match phase {
            Phase::Before => dump_before_list(),
            Phase::After => dump_after_list(),
        };
        list.iter().any(|n| n == name)
    }

    pub fn list_pass(name: &str) {
        if list_passes_enabled() {
            trace::write(&format!("[pass] {name}"));
        }
    }

    pub fn dump_nir(name: &str, project: &NirPackage, phase: Phase) {
        if matches(name, phase) {
            let label = phase.label();
            trace::write(&format!("=== NIR {label} {name} ==="));
            trace::write(&unparse_nir_package(project));
            trace::write(&format!("=== end NIR {label} {name} ==="));
        }
    }

    pub fn dump_wir(name: &str, module: &WirPackage, phase: Phase) {
        if matches(name, phase) {
            let label = phase.label();
            trace::write(&format!("=== WIR {label} {name} ==="));
            trace::write(&unparse_wir(module));
            trace::write(&format!("=== end WIR {label} {name} ==="));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{SkipScope, should_skip_pass};

        #[test]
        fn an_occurrence_counts_from_the_start_of_its_compile() {
            for _ in 0..2 {
                let _scope = SkipScope::enter(&["p@2".to_string()]);
                assert!(!should_skip_pass("p"));
                assert!(should_skip_pass("p"));
                assert!(!should_skip_pass("p"));
            }
        }
    }
}

/// Run the NIR passes to a fixed point, exiting early once an iteration changes
/// nothing, then [`settle_after_loop`]. Each pass's position is justified in the
/// comment beside its call.
fn run_optimization_passes(
    project: &mut NirPackage,
    config: &OptConfig,
    profiler: &dyn SpanEmitter,
    descriptor_cache: &mut dce::DescriptorCache,
    exec: &Arc<Executor>,
) {
    // So `nir/inline` weighs a function by literals that carry only what some
    // code reads.
    run_pass("nir/dead_field", project, profiler, |p| {
        dead_field::remove_dead_fields(p, exec)
    });
    // Before anything prices a body, so `nir/inline`'s cold discount describes
    // the function it copies. Ahead of the gate too, so the call graph is built
    // over the split shape rather than growing into it.
    run_pass("nir/cold_outline", project, profiler, |p| {
        cold_outline::outline_cold_regions(p)
    });
    // Per-function dirty-set gate. Every loop pass is gate-aware:
    // a per-function pass (`gated!`) skips functions unchanged since it last ran;
    // an interprocedural pass scans all functions but reports exactly the ones
    // it touched. Both go through `&mut gate`.
    let mut gate = gate::FunctionGate::new(project, exec);
    // Keyed by each function's write count, so each pass that reads heap
    // effects re-solves only what the passes before it rewrote.
    let mut heap_effects = HeapEffectsCache::default();
    let mut mod_ref_summaries = SummaryCache::default();
    let mut sroa_param_state = SroaParamState::default();
    let mut specialization_state =
        param_specialize::SpecializationState::new(config.specializations);
    // Held across the loop: the budget anchors on the unit as the loop found it,
    // so what the rounds add together stays bounded. See `InlineBudget`.
    let mut inline_budget = inline::InlineBudget::new(config.inline_growth);
    // Also held across the loop: released once the loop has converged with
    // functions still held, which is when a hold can no longer pay.
    let mut inline_holds = inline::InlineHolds::default();
    let mut inline_scans = inline::InlineScans::default();
    let mut compaction = Compaction::default();
    let compact = |project: &mut NirPackage, compaction: &mut Compaction| {
        run_pass("nir/compact", project, profiler, |p| {
            compaction.sweep(&p.functions, exec);
            false
        });
    };
    // The walks behind the reachable set `nir/inline` and
    // `nir/param_specialize` read their call sites over.
    let mut reachability = ReachabilityCache::default();
    // Dense `Match` → `Switch` in global initializer bodies. Functions are
    // lowered by `MatchToSwitchRule` inside the unified peephole session; the
    // function-level loop never mutates global initializer bodies, so a single
    // pass over globals here is equivalent to running it each iteration.
    run_pass("nir/match_to_switch_globals", project, profiler, |p| {
        match_to_switch_globals(p)
    });
    // What changed in the iteration just run, and so the convergence flag:
    // empty ends the loop, non-empty after it names what held the loop open.
    let mut iter_changed: Vec<&'static str> = Vec::new();
    let mut i = 0;
    // The cap sizes one convergence. Releasing the inline holds opens a second
    // run, which gets the cap again: a program that takes most of it to
    // converge once would otherwise hit it on the rounds the release adds.
    let mut limit = config.iterations;
    while i < limit {
        i += 1;
        iter_changed.clear();
        // What a round leaves unreachable — a callee inlined into every caller,
        // the original every call of which now reaches a clone — is otherwise
        // carried to the DCE after the loop, and every pass walks it each round
        // until then. On a Gale test that is a third of the bodies. A clone a
        // later call may be pointed at again is a root, as `param_specialize`
        // keeps it.
        // The first round follows the DCE before the loop, which left nothing.
        if i > 1 {
            run_pass("nir/drop_unreachable", project, profiler, |p| {
                let cached = specialization_state.cached_clones(p);
                let reachable = dce::reachable_function_positions(
                    p,
                    descriptor_cache,
                    &mut reachability,
                    exec,
                    cached,
                );
                // A callee that lost callers may now take what it could not
                // while they called it: a constant every caller passes, a
                // parameter none reads, inlining into its only caller.
                for callee in remove_unreachable_functions(p, &reachable.all) {
                    gate.mark_changed(callee);
                }
                false
            });
        }
        in_span(profiler, &format!("nir/iteration {i}"), || {
            macro_rules! record {
                ($name:expr, $c:expr) => {{
                    if $c {
                        iter_changed.push($name);
                    }
                }};
            }
            // A gate-aware pass: receives `&mut gate`, skips functions it has
            // already processed at their current revision, and reports its own
            // per-function changes.
            //
            // A drained column skips the round at the schedule, not inside the
            // pass. A pass builds its whole-program state before it reaches its
            // first function, and a drained column means no function changed since
            // it last ran, so that round would rebuild the state and rewrite
            // nothing.
            macro_rules! gated {
                (@run $name:expr, $id:expr, $pass:expr) => {
                    run_pass($name, project, profiler, |p| {
                        gate.any_pending($id, p.functions.len()) && $pass(p, &mut gate)
                    })
                };
                ($name:expr, $id:expr, $pass:expr) => {{
                    record!($name, gated!(@run $name, $id, $pass));
                }};
            }
            // Reports changes to the gate but not to `iter_changed` — must never
            // keep the loop alive on its own.
            macro_rules! gate_only {
                ($name:expr, $id:expr, $pass:expr) => {{
                    gated!(@run $name, $id, $pass);
                }};
            }
            // Container SROA must run before inline in each iteration: inline
            // expands `Index::index` and friends into raw
            // `builtin::array_get_value` + field-access pairs, after which the method-call
            // shape this pass keys on is gone. Running early also catches the `[]`
            // desugaring while its inner `Constructor` is still a plain `Call`.
            gated!(
                "nir/container_sroa",
                GatedPass::ContainerSroa,
                scalarize_containers
            );
            // Peephole engine, pre-inline run — several rules over one worklist; see
            // `optimize/peephole.rs`. Before inline so `string_push` still sees the
            // `buf.push_str("0.")` shape, which the inliner's expansion would erase.
            // Hosts `MatchToSwitchRule` (`include_match = true`), so `inline` copies
            // `Switch`-shaped bodies, and `const_branch_prune`.
            gated!("nir/peephole", GatedPass::PeepholePre, |p, g| {
                peephole::run_peephole(
                    p,
                    g,
                    InlineSide::Pre,
                    &mut heap_effects,
                    &mut mod_ref_summaries,
                )
            });
            // `nir/inline` keeps every value copy a call until the loop first
            // converges, so each round judges a copy in the body the last round's
            // splices landed it in. Before `nir/value_copy_demote`, which would
            // turn a copy this drops whole into a spine copy.
            gated!("nir/copy_elision", GatedPass::CopyElision, |p, g| {
                elide_value_copies(p, g, &mut heap_effects)
            });
            // Demote deep `$value_copy$T` copies of `List<E>` to shallow spine
            // copies when the binding's elements are provably never mutated through
            // it. Runs before `nir/inline`, where the `$value_copy$T(arg)` shape it
            // matches disappears.
            gate_only!(
                "nir/value_copy_demote",
                GatedPass::ValueCopyDemote,
                |p, g| demote_value_copies(p, g, descriptor_cache, &mut heap_effects)
            );
            // Single-field parameter SROA: rewrite functions whose parameter type
            // is `&S` for a single-field struct (a cell being the canonical
            // case) to take the inner scalar directly. Runs before `nir/inline`
            // so the inliner sees post-SROA signatures and can propagate the
            // scalar through call chains. NIR analog of WIR's `sroa_param`; see
            // `optimize/sroa_param.rs`.
            gated!("nir/sroa_param", GatedPass::SroaParam, |p, g| {
                sroa_single_field_parameters(p, g, &mut sroa_param_state)
            });
            // Variant returns become tuple returns: `Result<T, E>` -> `[tag, slots]`.
            // Runs beside `sroa_param` and before `nir/inline` for the same reason —
            // the inliner, and every value pass after it, then sees an integer tag
            // and plain locals where a boxed variant used to be opaque. The Wasm ABI
            // is left to `multi_value_return`, which already flattens a destructured
            // tuple return.
            gated!(
                "nir/sroa_variant_return",
                GatedPass::SroaVariantReturn,
                scalarize_variant_returns
            );
            // `inline` self-reports the callers it modified to the gate (no
            // `bump_all`); it only mutates caller bodies, so it reports just those.
            gated!("nir/inline", GatedPass::Inline, |p, g| inline_functions(
                p,
                config.inline_thresholds,
                &mut inline_budget,
                &mut inline_holds,
                g,
                descriptor_cache,
                &mut mod_ref_summaries,
                &mut inline_scans,
                &mut reachability,
            ));
            // Peephole engine, post-inline run. `elide_local` runs again over
            // inline's freshly dead bindings. No `MatchToSwitchRule` — the
            // pre-inline run lowered every reachable `Match` already.
            gated!("nir/peephole", GatedPass::PeepholePost, |p, g| {
                peephole::run_peephole(
                    p,
                    g,
                    InlineSide::Post,
                    &mut heap_effects,
                    &mut mod_ref_summaries,
                )
            });
            // Where the arenas run furthest past their live trees: `inline`
            // copied whole bodies in, and the peephole orphaned most of what
            // they hold.
            compact(project, &mut compaction);
            gated!(
                "nir/let_block_flatten",
                GatedPass::LetBlockFlatten,
                let_block_flatten::flatten_let_blocks
            );
            gated!("nir/sroa", GatedPass::Sroa, |p, g| {
                scalar_replace_aggregates(p, g, &mut heap_effects)
            });
            gated!("nir/copy_prop", GatedPass::CopyProp, |p, g| {
                propagate_copies(p, g, &mut heap_effects)
            });
            // DAE / DRVE after `copy_prop` shrinks signatures and discards unused
            // let-bindings before `const_fold` revisits the simplified body.
            // Running here (rather than at WIR level) lets `inline` see the slimmer
            // signatures on the next iteration and lets `dce` clean up the freshly
            // dead computation in the same fixed-point loop. (Write-only local
            // elimination moved into the unified `nir/peephole` pass above.)
            gated!("nir/dae", GatedPass::Dae, eliminate_dead_arguments);
            gated!("nir/drve", GatedPass::Drve, eliminate_dead_return_values);
            // The flow-sensitive half of constant folding — env-bound locals,
            // forwarded struct fields, immutable-global reads, constant-branch
            // collapse — where the env-free half runs in `nir/peephole`. It absorbs
            // `field_forward`, which used to alternate one statement per round and
            // left `-O3` non-convergent. No `cse` pass: hash-consing already shares.
            gated!("nir/const_fold", GatedPass::ConstFold, |p, g| {
                fold_constants(p, g, &mut heap_effects)
            });
            // After `const_fold`, which forwards the stored constants, so what
            // is left to reuse is a value only a local can carry.
            gated!("nir/load_reuse", GatedPass::LoadReuse, |p, g| {
                load_reuse::reuse_loads(p, g, &mut heap_effects, LentArrays::InPlace)
            });
            // After `load_reuse`, which leaves a store's value to the reads it
            // fed, so no read is left between it and the next store.
            gated!(
                "nir/overwritten_stores",
                GatedPass::OverwrittenStores,
                |p, g| { overwritten_stores::elide_overwritten_stores(p, g, &mut heap_effects) }
            );
            // Trivial-block / dead-statement pruning moved into the pre-inline
            // `nir/peephole` run above; the post-loop runs keep their own engine
            // sessions (`prune_constant_branches`).
            // After `const_fold`, so a caller's config struct literal already holds
            // folded constants; inside the loop, so a constant a later pass exposes
            // is carried down its whole call chain too. Its column only skips a
            // round no function changed before: a per-function skip would trust a
            // summary taken before a callee gained a write, an unsound substitution
            // (see its module doc).
            gated!(
                "nir/param_specialize",
                GatedPass::ParamSpecialize,
                |p, g| {
                    param_specialize::specialize_const_params(
                        p,
                        &mut specialization_state,
                        g,
                        descriptor_cache,
                        &mut reachability,
                        &mut heap_effects,
                    )
                }
            );
            gated!("nir/licm", GatedPass::Licm, |p, g| {
                apply_licm(p, g, &mut heap_effects)
            });
            compact(project, &mut compaction);
        });
        compiler_trace!(
            "opt_loop",
            "iter {i:>3}: changed_by = [{}]",
            iter_changed.join(", ")
        );
        if iter_changed.is_empty() {
            if inline_holds.release(&mut gate) {
                compiler_trace!("opt_loop", "iter {i:>3}: inline holds released");
                limit = i + config.iterations;
                continue;
            }
            profiler.debug(&format!("NIR optimizer converged after {i} iteration(s)"));
            break;
        }
    }
    if let Some(report) = inline_budget.report() {
        profiler.debug(&report);
    }
    project.specialization_cap = specialization_state.cap_hit();
    if !iter_changed.is_empty() {
        let held = inline_holds
            .unreleased()
            .map(|unreleased| format!("; the inliner has {unreleased}"))
            .unwrap_or_default();
        let report = format!(
            "NIR optimizer hit the {limit}-iteration cap without converging; \
             still changing: [{}]{held}",
            iter_changed.join(", "),
        );
        profiler.debug(&report);
        // A pass reported a change it did not make, or is taking one step per
        // round where one walk reaches its fixpoint. A release build pays it.
        debug_assert!(!config.cap_is_defect, "{report}");
    }
    settle_after_loop(
        project,
        profiler,
        descriptor_cache,
        exec,
        &mut gate,
        &mut heap_effects,
    );
}

/// The passes that would not settle inside the loop: each rewrites what a loop
/// pass would take back up, or matches a shape the loop has to finish first.
fn settle_after_loop(
    project: &mut NirPackage,
    profiler: &dyn SpanEmitter,
    descriptor_cache: &mut dce::DescriptorCache,
    exec: &Arc<Executor>,
    gate: &mut FunctionGate,
    heap_effects: &mut HeapEffectsCache,
) {
    // Hot Field Scalarization runs once after the main loop converges.
    // Running inside the loop would cause the write-back/re-read stmts it
    // inserts to be counted as new field accesses on the next iteration,
    // triggering spurious re-scalarization of the same fields.
    run_pass("nir/field_scalarize", project, profiler, |p| {
        scalarize_hot_fields(p, gate, heap_effects)
    });
    // Forward the scalarization shadow inits (`$hfs_x = obj.f`) to constants.
    // `field_scalarize` runs after the fixed-point loop, so no in-loop
    // `store_load_forward` sees its shadow reads; this once-over folds an
    // `obj.f` whose field a scoped walk still knows (`obj` built from a
    // constant literal upstream) into the literal, before globalization. Runs
    // before `const_object_globalization` so it never sees the nullable
    // `GlobalVarGet`s globalization emits.
    // Folding and pruning belong in the same loop: a forward decides a capacity
    // guard, and it is *pruning* that guard which removes the call whose heap
    // bump hides the next one. A run of appends folds one guard per pass
    // otherwise, and its buffer's length stays unknown from the second on.
    run_bounded_fixpoint(
        "nir/store_load_forward_post_scalarize",
        project,
        profiler,
        exec,
        |p, g| {
            forward_stores_to_loads(p, g)
                | fold_constants_all(p, g, heap_effects)
                | prune_constant_branches(p, g)
        },
    );
    // Body globalization: hoist constant, read-only aggregate `let` bindings
    // into shared immutable module globals so they build once at instantiation
    // (WEP-2026-05-31). Runs once after the fixpoint converges, on the stable
    // post-optimization shape, so the read-only gate and the const-aggregate
    // recognizer see fully-inlined / array-literal-materialized bindings. The
    // inline `GlobalVarSet`s it emits are promoted to eager Wasm constants by
    // `wir_optimize::const_global`; the final `run_dce` reclaims the dead
    // binding locals.
    run_pass("nir/const_object_globalization", project, profiler, |p| {
        let mut reachability = ReachabilityCache::default();
        let reachable =
            dce::reachable_function_positions(p, descriptor_cache, &mut reachability, exec, []);
        globalize_const_objects(p, &reachable.entries, exec)
    });
    // Clean up after globalization: fold the `global:X.used` length reads it
    // exposes (recovered via `const_folding`'s `GlobalFieldEnv`) and prune the
    // now-constant bounds-check branches, so a hoisted constant-index array
    // keeps the bounds-check elimination it had as a local. Only `const_fold` /
    // `branch_prune` run here — re-entering the full loop is unsafe, since the
    // nullable `GlobalVarGet`s globalization emits are not meant to flow back
    // through `value_copy` / `sroa` (which is why globalization runs last).
    run_bounded_fixpoint(
        "nir/const_fold_post_global",
        project,
        profiler,
        exec,
        |p, g| fold_constants_all(p, g, heap_effects) | prune_constant_branches(p, g),
    );
    // Forward the inliner's leftover single-use pure-scalar value-parameter
    // temps into their uses. Runs last, after every scalarization / globalization
    // recognizer has matched its shape, so it only strips dead-weight locals.
    run_pass("nir/scalar_forward", project, profiler, |p| {
        forward_scalar_temps(p, gate)
    });
    // Forward read-only clones that inlining + const-object globalization leave
    // behind (`array_clone(&array_clone(&$const_obj))` into a read-only
    // binding). Runs last: `const_object_globalization` — which creates the
    // const global the residual clone reads — is itself a post-loop pass, so the
    // flat `let t = array_clone(&global.field)` shape only exists here, after the
    // pre-inline value-copy elider that cannot reach it has long run.
    run_pass("nir/clone_forward", project, profiler, |p| {
        clone_forward::forward_redundant_clones(p, descriptor_cache, exec)
    });
}
