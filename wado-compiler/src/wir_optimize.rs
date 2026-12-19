//! WIR optimization — structural and peephole passes on `WirPackage`, between
//! `wir_build` and `codegen::emit`. Each documents itself in its own module; the
//! phase sequence in [`optimize_wir`] is the only statement of what runs in what
//! order. `nullable_ref` is a mandatory representation lowering and runs at every
//! `-O`; the rest are skipped at `-O0`. What is left here needs post-lowering shapes.

pub(crate) mod array;
mod branch_hint;
mod cleanup;
mod const_forward;
mod const_global;
mod dce;
mod dedupe_const_globals;
mod demanded_bits;
mod elide_local;
mod elide_struct;
mod empty_work;
mod liveness;
mod local_coalesce;
mod local_layout;
mod local_nullability;
mod loop_unroll;
mod nullability;
mod nullable_ref;
mod overwritten_stores;
mod peephole;
pub(crate) use peephole::SPECULATED_ARM_NODES;
mod prune_dead_data;
mod reuse_loads;
mod share_constant_objects;
mod sroa_variant_return;
mod unbox_handle;
mod util;

use crate::compiler_host::{SpanEmitter, in_span};
use crate::optimize::OptLevel;
use crate::optimize::pass_dump::{self, Phase};
use crate::parallel::Executor;
use crate::wir::WirPackage;

pub use dce::{compact_dead_items, dce_unreachable_types, mark_unreachable_defined_functions};

use array::{
    elide_zero_fill_of_fresh_arrays, promote_constant_arrays_to_data, split_large_array_literals,
};
use branch_hint::{infer_branch_hints, select_br_ifs};
use cleanup::{cleanup, cleanup_global_inits};
use const_forward::forward_struct_field_constants;
use const_global::promote_const_global_inits;
use dedupe_const_globals::dedupe_const_globals;
use demanded_bits::drop_undemanded_masks;
use elide_local::elide_dead_stores;
use elide_struct::{elide_adjacent_box_locals, flatten_seq_assignments, unwrap_box_locals};
use empty_work::elide_empty_work;
use local_coalesce::coalesce_locals;
use local_layout::{drop_unreferenced_locals, lay_out_locals};
use local_nullability::relax_unset_nonnull_locals;
use loop_unroll::unroll_array_loops;
use nullable_ref::lower_nullable_refs;
use peephole::run_peephole;
use prune_dead_data::prune_dead_data;
use share_constant_objects::share_constant_objects;
use sroa_variant_return::flatten_variant_slots;
use unbox_handle::unbox_handles;

/// What a pass run's passes are called: `wir/<pass>` for the main package,
/// `wir/<module>:<pass>` for a `#![wasm_module]` package's.
///
/// `WADO_SKIP_PASS` and `WADO_DUMP_PASS_*` match on those names and count
/// occurrences per name, so sharing them across the two runs would make the
/// allocator occurrence #1 of every pass and bisect the wrong module.
#[derive(Clone, Copy)]
struct PassScope<'a>(Option<&'a str>);

impl PassScope<'_> {
    fn name(self, pass: &str) -> String {
        match self.0 {
            None => format!("wir/{pass}"),
            Some(module) => format!("wir/{module}:{pass}"),
        }
    }
}

/// Run a single WIR optimization pass with profiling.
///
/// Honours `WADO_LIST_PASSES`, `WADO_DUMP_PASS_BEFORE`, and
/// `WADO_DUMP_PASS_AFTER` — see `crate::optimize::pass_dump`.
fn wir_pass(
    scope: PassScope,
    pass: &str,
    module: &mut WirPackage,
    profiler: &dyn SpanEmitter,
    f: impl FnOnce(&mut WirPackage),
) {
    let name = scope.name(pass);
    pass_dump::list_pass(&name);
    if pass_dump::should_skip_pass(&name) {
        return;
    }
    pass_dump::dump_wir(&name, module, Phase::Before);
    in_span(profiler, &name, || f(module));
    pass_dump::dump_wir(&name, module, Phase::After);
}

/// Run the WIR-level optimizations in place. At `-O0` only dead-item compaction
/// runs, so the emitter never sees `dead_*_indices`. `lower_nullable_refs` is the
/// exception, running before that gate: the frontend already emits `None` as
/// `ref.null`, and this picks the matching WIR repr, so skipping it miscompiles
/// rather than merely slowing things down.
pub fn optimize_wir(
    module: &mut WirPackage,
    opt_level: OptLevel,
    profiler: &dyn SpanEmitter,
    exec: &Executor,
) {
    optimize_scoped(module, opt_level, profiler, PassScope(None), exec);
}

fn optimize_scoped(
    module: &mut WirPackage,
    opt_level: OptLevel,
    profiler: &dyn SpanEmitter,
    scope: PassScope,
    exec: &Executor,
) {
    optimize_wasm_modules(module, opt_level, profiler, exec);

    // Mandatory representation lowering — runs before the `-O0` gate. See above.
    lower_nullable_refs(module);

    if opt_level == OptLevel::O0 {
        dce::compact_dead_items(module);
        finalize_locals(module, exec);
        return;
    }

    // Phase 1: type representation, before any value-level pass sees it.
    in_span(profiler, &scope.name("phase1_type_repr"), || {
        // Inline trivial `alias = source` copies so SROA sees RefTest/RefCast on source.
        wir_pass(scope, "propagate_trivial_copies", module, profiler, |m| {
            peephole::propagate_trivial_copies(m, exec);
        });
    });

    // Phase 2: box-local elimination — substitute `inner` at the single
    // `StructGet` use of a cell local `lower::plan::boxing` minted.
    wir_pass(scope, "elide_adjacent_box_locals", module, profiler, |m| {
        elide_adjacent_box_locals(m);
    });
    wir_pass(scope, "unwrap_box_locals", module, profiler, |m| {
        unwrap_box_locals(m);
    });

    // Phase 3: forward constant struct fields. List literals arrive as
    // `StructNew List<T> { repr: array.new_fixed, used: N }`, so bounds-check
    // elimination keys on that shape.
    in_span(profiler, &scope.name("phase3_data_flow"), || {
        wir_pass(
            scope,
            "forward_struct_field_constants",
            module,
            profiler,
            |m| {
                forward_struct_field_constants(m, exec);
            },
        );
    });

    // Phase 4: rewrite library call patterns into tighter instruction sequences.
    in_span(profiler, &scope.name("phase4_lib_rewrites"), || {
        wir_pass(
            scope,
            "promote_constant_arrays_to_data",
            module,
            profiler,
            |m| {
                promote_constant_arrays_to_data(m);
            },
        );
        wir_pass(scope, "split_large_array_literals", module, profiler, |m| {
            split_large_array_literals(m);
        });
        wir_pass(
            scope,
            "elide_zero_fill_of_fresh_arrays",
            module,
            profiler,
            |m| {
                elide_zero_fill_of_fresh_arrays(m);
            },
        );
    });

    // Phase 5: peephole (instruction selection, const fold, copy elision), then
    // flatten seq assignments so the copy propagation below sees the
    // destructures they hide. Leftover Nops/dead locals are cleaned in phase 7.
    in_span(profiler, &scope.name("phase5_peephole"), || {
        wir_pass(scope, "reuse_loads", module, profiler, |m| {
            reuse_loads::reuse_loads(m, exec);
        });
        wir_pass(scope, "elide_overwritten_stores", module, profiler, |m| {
            overwritten_stores::elide_overwritten_stores(m, exec);
        });
        wir_pass(scope, "run_peephole", module, profiler, |m| {
            exec.for_each_mut(&mut m.functions, |func| {
                run_peephole(&mut func.body, &nullability::Nullability::new(&func.locals));
            });
        });
        wir_pass(scope, "flatten_seq_assignments", module, profiler, |m| {
            flatten_seq_assignments(m, exec);
        });
        // Re-run copy propagation: `flatten_seq_assignments` exposes fresh
        // `LocalSet alias = LocalGet temp` copies the phase-1 run never saw.
        wir_pass(
            scope,
            "propagate_trivial_copies_post_sroa",
            module,
            profiler,
            |m| {
                peephole::propagate_trivial_copies(m, exec);
            },
        );
        // Variant-slot flattening: now that `flatten_seq_assignments` + copy
        // propagation have exposed the clean `multivalue_bind […] = call;
        // x = if Ok { payload } else { return Err }` shape, split a `ref W` result
        // slot into `W`'s multi-value layout (`compute_variant_layout`, the same
        // engine single-level SROA uses), removing the per-element inner box that
        // single-level variant-return SROA leaves boxed. Runs to a fix-point, so
        // nested-in-nested slots peel one level per round.
        wir_pass(scope, "flatten_variant_slots", module, profiler, |m| {
            flatten_variant_slots(m);
        });
        // After copy propagation, which leaves the moves between places it joins.
        wir_pass(scope, "unbox_handles", module, profiler, |m| {
            unbox_handles(m);
        });
    });

    // Phase 6: strip the stores no read sees, so codegen doesn't emit dead
    // locals. The WIR-synthesised ones (`$match_scrut_N`, multi-value temps,
    // `$pair_temp_N`) are out of every TIR pass's reach.
    wir_pass(scope, "elide_dead_stores", module, profiler, |m| {
        elide_dead_stores(m, exec);
    });
    // After dead-store elimination, whose dropped reads demand nothing, and
    // before local coalescing, which joins the reads of two locals into one.
    wir_pass(scope, "drop_undemanded_masks", module, profiler, |m| {
        drop_undemanded_masks(m, exec);
    });

    // Phase 7: global cleanup, then final body cleanup (Nops, dead code after
    // `Unreachable`) before codegen.
    in_span(profiler, &scope.name("phase7_global_cleanup"), || {
        // Promote now-constant global inits to eager Wasm constants first, so
        // `elide_empty_work` removes the calls to each `$initialize_module` they
        // empty.
        wir_pass(scope, "promote_const_global_inits", module, profiler, |m| {
            promote_const_global_inits(m);
        });
        wir_pass(scope, "cleanup_global_inits", module, profiler, |m| {
            cleanup_global_inits(m);
        });
        // Before the dedupe, so a user global holding the same object merges in.
        wir_pass(scope, "share_constant_objects", module, profiler, |m| {
            share_constant_objects(m);
        });
        // Merge identical immutable const globals now that they are immutable.
        wir_pass(scope, "dedupe_const_globals", module, profiler, |m| {
            dedupe_const_globals(m);
        });
        wir_pass(scope, "cleanup", module, profiler, |m| {
            cleanup(m, exec);
        });
        // The folds again, over what phase 5 left after the first run: a handle
        // `unbox_handles` unboxed reads its backing as a `ref.null`, which
        // decides the null tests on it once `cleanup` drops the handle's read.
        wir_pass(scope, "run_peephole_post_cleanup", module, profiler, |m| {
            exec.for_each_mut(&mut m.functions, |func| {
                run_peephole(&mut func.body, &nullability::Nullability::new(&func.locals));
            });
        });
        // Drop data segments `register_literal_data` registered speculatively
        // but no surviving `array.new_data` ended up reading (a bounded
        // force-eager global promoted to `array.new_fixed` instead).
        wir_pass(scope, "prune_dead_data", module, profiler, |m| {
            prune_dead_data(m);
        });
        // Collapse `if cond { br N }` guards into `br_if`, then infer trap-based hints.
        wir_pass(scope, "select_br_if", module, profiler, |m| {
            select_br_ifs(m);
        });
        // After `select_br_if`, which gives a once-guard the `br_if` form it reads.
        wir_pass(scope, "elide_empty_work", module, profiler, |m| {
            elide_empty_work(m);
        });
        // After `select_br_if`, which gives a loop's exit the `br_if` it reads,
        // and before branch hints wrap that exit's condition.
        if opt_level != OptLevel::Os {
            wir_pass(scope, "unroll_array_loops", module, profiler, |m| {
                unroll_array_loops(m);
            });
        }
        wir_pass(scope, "infer_branch_hints", module, profiler, |m| {
            infer_branch_hints(m);
        });
    });

    // Phase 8: mark functions/types/globals orphaned by earlier passes dead,
    // then compact. Globals are marked after functions so a global read only by
    // an already-dead function is itself pruned, and locals before types so a
    // type only a dead local names is pruned too.
    in_span(profiler, &scope.name("phase8_dce_compact"), || {
        dce::mark_unreachable_defined_functions(module);
        dce::mark_unreferenced_globals(module);
        exec.for_each_mut(&mut module.functions, drop_unreferenced_locals);
        dce_unreachable_types(module);
        dce::compact_dead_items(module);
    });

    // Phase 9: settle the locals. A local read once is forwarded into its read
    // first, while no merge has given its name a second live range.
    // Coalescing turns a copy between two merged locals into a self-copy it
    // drops, and leaves set-then-get pairs across them. Tee fusion comes late:
    // a tee hides the copy it replaces from every pass before it. A set fused
    // into its local's only read leaves a tee nothing reads, which dead-store
    // elimination takes back to its value.
    wir_pass(scope, "forward_once_read_locals", module, profiler, |m| {
        peephole::fuse_once_read_local_tees(m, exec);
        elide_dead_stores(m, exec);
    });
    wir_pass(scope, "coalesce_locals", module, profiler, |m| {
        coalesce_locals(m, exec);
    });
    wir_pass(scope, "fuse_remaining_local_tees", module, profiler, |m| {
        peephole::fuse_remaining_local_tees(m, exec);
    });
    wir_pass(
        scope,
        "elide_fused_write_only_locals",
        module,
        profiler,
        |m| {
            elide_dead_stores(m, exec);
            cleanup(m, exec);
        },
    );
    wir_pass(scope, "fold_forwarded_comparisons", module, profiler, |m| {
        peephole::fold_forwarded_comparisons(m, exec);
    });
    finalize_locals(module, exec);
}

/// Run this same list over each `#![wasm_module(...)]` core module.
///
/// Codegen emits those packages verbatim, so this is the only WIR-level
/// optimization they get. Reachability is seeded from the module's own exports
/// first, so an unused allocator variant is dropped at every `-O`.
///
/// Recursion terminates at one level: such a package has no nested
/// `wasm_modules` of its own.
fn optimize_wasm_modules(
    module: &mut WirPackage,
    opt_level: OptLevel,
    profiler: &dyn SpanEmitter,
    exec: &Executor,
) {
    let mut wasm_modules = std::mem::take(&mut module.wasm_modules);
    for (name, wasm_module) in &mut wasm_modules {
        dce::mark_unreachable_defined_functions(wasm_module);
        // A wasm module has a 1:1 function/type correspondence — each function
        // owns the func type at its own index — so a dead function's type is
        // dead too.
        for i in wasm_module.dead_func_indices.clone() {
            wasm_module.dead_type_indices.insert(i);
        }
        optimize_scoped(
            wasm_module,
            opt_level,
            profiler,
            PassScope(Some(name)),
            exec,
        );
    }
    module.wasm_modules = wasm_modules;
}

/// Settle each local's Wasm type and lay the locals out in emission order.
/// Called on every `optimize_wir` exit path, so `-O0` finalizes too.
fn finalize_locals(module: &mut WirPackage, exec: &Executor) {
    relax_unset_nonnull_locals(module);
    exec.for_each_mut(&mut module.functions, lay_out_locals);
}
