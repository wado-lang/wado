//! Cleanup and normalization pass for WIR.
//!
//! Removes nops, a sequence of one instruction, a block nothing branches to,
//! redundant `ref.as_non_null`, and dead code after an instruction that always
//! diverges. Leaves unnarrowed what an instruction traps on when null, which
//! turns a non-null read of a nullable slot into a nullable one. Called
//! multiple times throughout the pipeline as an interpass utility rather than a
//! standalone optimization.

use crate::hashmap::IndexSet;
use crate::parallel::Executor;
use crate::wir::{WirInstr, WirLocals, WirPackage};
use crate::wir_visitor::WirMutVisitor;

use super::util::{for_each_null_trapping_operand, is_side_effect_free, own_traps};

pub(super) fn cleanup(module: &mut WirPackage, exec: &Executor) {
    let nonnull_calls = nonnull_result_functions(module);
    exec.for_each_mut(&mut module.functions, |func| {
        clean_body(&mut func.body, &func.locals, &nonnull_calls);
    });
}

/// The `WirFuncId` indices of the defined functions whose one result is a
/// non-null reference. Read only once no pass retypes a signature, so a call's
/// value is as non-null as its callee declares.
pub(super) fn nonnull_result_functions(module: &WirPackage) -> IndexSet<u32> {
    module
        .functions
        .iter()
        .enumerate()
        .filter(|(_, func)| {
            matches!(
                module.types[func.type_id.index() as usize].expect_func().results.as_slice(),
                [result] if result.is_nonnull_ref()
            )
        })
        .map(|(position, _)| module.defined_func_index(position))
        .collect()
}

pub(super) fn clean_body(
    body: &mut Vec<WirInstr>,
    locals: &WirLocals,
    nonnull_calls: &IndexSet<u32>,
) {
    CleanupVisitor {
        nonnull_calls,
        locals,
    }
    .visit_body(body);
}

/// Elide the redundant `RefAsNonNull` wrappers `struct_new` adds for
/// non-nullable fields from every global initializer, so a promoted initializer
/// reads in the same normal form as a function body. Emitted output is
/// unchanged: the wrapper is already transparent to `is_const_expressible`,
/// to `dedupe_const_globals`, and to the emitter.
pub(super) fn cleanup_global_inits(module: &mut WirPackage) {
    let nonnull_calls = nonnull_result_functions(module);
    for global in &mut module.globals {
        CleanupVisitor {
            nonnull_calls: &nonnull_calls,
            locals: &WirLocals::default(),
        }
        .visit_instr(&mut global.init);
    }
}

struct CleanupVisitor<'a> {
    nonnull_calls: &'a IndexSet<u32>,
    locals: &'a WirLocals,
}

impl CleanupVisitor<'_> {
    fn is_nonnull(&self, instr: &WirInstr) -> bool {
        match instr {
            WirInstr::Call { func_id, .. } => self.nonnull_calls.contains(&func_id.index()),
            _ => instr.is_nonnull_result(),
        }
    }
}

impl WirMutVisitor for CleanupVisitor<'_> {
    fn visit_body(&mut self, body: &mut Vec<WirInstr>) {
        self.walk_body(body);
        // A block nothing branches to is its body, spliced in where it stood.
        // `visit_instr` already took one producing a value to a `Seq`.
        *body = std::mem::take(body)
            .into_iter()
            .flat_map(|instr| match instr {
                WirInstr::Block {
                    result: None,
                    mut body,
                    ..
                } if !body.iter().any(|i| i.branches_to(0)) => {
                    lower_branches_past(&mut body);
                    body
                }
                other => vec![other],
            })
            .filter(|i| !matches!(i, WirInstr::Nop))
            .collect();
        if let Some(pos) = body.iter().position(WirInstr::always_diverges) {
            // Validation takes the end of a block or an `if` as reachable, so
            // past one that diverges an `unreachable` stays for the stack the
            // enclosing block expects.
            if body[pos].ends_with_terminator() {
                body.truncate(pos + 1);
            } else if body.len() > pos + 1 {
                body.truncate(pos + 2);
                body[pos + 1] = WirInstr::Unreachable;
            }
        }
    }

    fn visit_instr(&mut self, instr: &mut WirInstr) {
        self.walk_instr(instr);
        // A value block nothing branches to is the sequence of its body.
        if let WirInstr::Block {
            result: Some(_),
            body,
            ..
        } = instr
            && !body.iter().any(|i| i.branches_to(0))
        {
            let mut items = std::mem::take(body);
            lower_branches_past(&mut items);
            *instr = WirInstr::Seq(items);
        }
        // A sequence its `Nop`s left with one instruction is that instruction,
        // the form every fold matches.
        if let WirInstr::Seq(items) = instr
            && let [_] = items.as_slice()
        {
            *instr = items.pop().expect("one item");
        }
        if let WirInstr::RefAsNonNull(inner) = instr
            && self.is_nonnull(inner)
        {
            *instr = std::mem::replace(inner.as_mut(), WirInstr::Nop);
        }
        relax_null_trapping_objects(instr, self.locals);
    }
}

/// Lower by one every branch in `body` that leaves past the label of the block
/// `body` is being taken out of, which no branch in it targets. Labels count
/// as [`WirInstr::branches_to`] counts them.
fn lower_branches_past(body: &mut [WirInstr]) {
    fn lower(instr: &mut WirInstr, labels: u32) {
        let past = |depth: &mut u32| {
            if *depth > labels {
                *depth -= 1;
            }
        };
        match instr {
            WirInstr::Br { depth } => past(depth),
            WirInstr::BrIf { depth, condition } => {
                past(depth);
                lower(condition, labels);
            }
            WirInstr::BrTable {
                index,
                targets,
                default,
            } => {
                targets.iter_mut().chain([default]).for_each(past);
                lower(index, labels);
            }
            WirInstr::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                lower(condition, labels);
                for i in then_body.iter_mut().chain(else_body.iter_mut().flatten()) {
                    lower(i, labels + 1);
                }
            }
            WirInstr::Block { body, .. } | WirInstr::Loop { body, .. } => {
                for i in body {
                    lower(i, labels + 1);
                }
            }
            other => other.for_each_child_mut(&mut |c| lower(c, labels)),
        }
    }
    for i in body {
        lower(i, 0);
    }
}

/// Leave out the narrowing of each operand `instr` traps on when null by
/// itself: a `RefAsNonNull`, or the `ref.as_non_null` codegen adds after a
/// non-null read of a nullable global or array slot. That moves the trap to
/// `instr`, past the operands evaluated between them, so it is done only where
/// those have no effect. They may still trap: a narrowing wraps a value the
/// types already hold non-null, so its trap never fires and moving it reorders
/// nothing. Each operand is checked once, and only after one that is narrowed.
/// A tee into a nullable local passes the null on, so the narrowing of its
/// value moves the same way.
fn relax_null_trapping_objects(instr: &mut WirInstr, locals: &WirLocals) {
    let own = own_traps(instr);
    let mut narrowed = false;
    let mut last_effect = None;
    let mut position = 0;
    instr.for_each_child(&mut |operand| {
        if narrowed {
            if !is_side_effect_free(operand) {
                last_effect = Some(position);
            }
        } else if own.on_null().any(|p| p == position) && is_narrowed(operand, locals) {
            narrowed = true;
        }
        position += 1;
    });
    if !narrowed {
        return;
    }
    for_each_null_trapping_operand(instr, |position, operand| {
        if last_effect.is_none_or(|e| e < position) {
            relax_nonnull(operand, locals);
        }
    });
}

fn is_narrowed(object: &WirInstr, locals: &WirLocals) -> bool {
    match object {
        WirInstr::RefAsNonNull(_) => true,
        WirInstr::Seq(items) => items.last().is_some_and(|v| is_narrowed(v, locals)),
        WirInstr::LocalTee { local, value } => {
            locals.is_nullable_ref(*local) && is_narrowed(value, locals)
        }
        WirInstr::GlobalGet { result_ty, .. } | WirInstr::ArrayGet { result_ty, .. } => {
            result_ty.is_nonnull_ref()
        }
        _ => false,
    }
}

/// Undo what [`is_narrowed`] finds.
fn relax_nonnull(object: &mut WirInstr, locals: &WirLocals) {
    match object {
        WirInstr::RefAsNonNull(inner) => {
            *object = std::mem::replace(inner.as_mut(), WirInstr::Nop);
            relax_nonnull(object, locals);
        }
        WirInstr::Seq(items) => {
            if let Some(value) = items.last_mut() {
                relax_nonnull(value, locals);
            }
        }
        WirInstr::LocalTee { local, value } if locals.is_nullable_ref(*local) => {
            relax_nonnull(value, locals);
        }
        WirInstr::GlobalGet { result_ty, .. } | WirInstr::ArrayGet { result_ty, .. } => {
            result_ty.set_nullable();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::Arc;

    use super::*;
    use crate::wir::{WirFuncId, WirName, WirType, WirTypeId};

    fn array_ty() -> WirTypeId {
        WirTypeId::new(0, Arc::from("a"))
    }

    /// A non-null read of a nullable global slot, which codegen narrows.
    fn global_read() -> WirInstr {
        WirInstr::GlobalGet {
            name: WirName { fq: "g".into() },
            result_ty: WirType::Ref {
                type_id: array_ty(),
                nullable: false,
            },
        }
    }

    fn store_into(array: WirInstr, value: WirInstr) -> Vec<WirInstr> {
        vec![WirInstr::ArraySet {
            type_id: array_ty(),
            array: Box::new(WirInstr::RefAsNonNull(Box::new(array))),
            index: Box::new(WirInstr::I32Const(0)),
            value: Box::new(value),
        }]
    }

    fn stored_array(body: &[WirInstr]) -> &WirInstr {
        let [WirInstr::ArraySet { array, .. }] = body else {
            panic!("{body:?}");
        };
        array
    }

    #[test]
    fn a_store_takes_its_array_unnarrowed() {
        let mut body = store_into(global_read(), WirInstr::I32Const(1));
        clean(&mut body);
        assert!(!stored_array(&body).is_nonnull_result(), "{body:?}");
    }

    fn clean(body: &mut Vec<WirInstr>) {
        clean_body(body, &WirLocals::default(), &IndexSet::default());
    }

    /// A body teeing a non-null read into the local `t`, nullable or not.
    fn tee_into(nullable: bool) -> (Vec<WirInstr>, WirLocals) {
        let mut locals = WirLocals::default();
        let t = locals.add(
            "t",
            WirType::Ref {
                type_id: array_ty(),
                nullable,
            },
        );
        let tee = WirInstr::LocalTee {
            local: t,
            value: Box::new(global_read()),
        };
        let body = store_into(
            tee,
            WirInstr::LocalGet {
                local: t,
                result_ty: WirType::I32,
            },
        );
        (body, locals)
    }

    fn teed_read(body: &[WirInstr]) -> &WirInstr {
        let [WirInstr::ArraySet { array, .. }] = body else {
            panic!("{body:?}");
        };
        let WirInstr::LocalTee { value, .. } = array.as_ref() else {
            panic!("{array:?}");
        };
        value
    }

    #[test]
    fn a_tee_into_a_nullable_local_passes_the_narrowing_on() {
        let (mut body, locals) = tee_into(true);
        clean_body(&mut body, &locals, &IndexSet::default());
        assert!(!teed_read(&body).is_nonnull_result(), "{body:?}");
    }

    #[test]
    fn a_tee_into_a_non_null_local_keeps_the_narrowing() {
        let (mut body, locals) = tee_into(false);
        clean_body(&mut body, &locals, &IndexSet::default());
        assert!(teed_read(&body).is_nonnull_result(), "{body:?}");
    }

    fn effect() -> WirInstr {
        WirInstr::Call {
            func_id: WirFuncId::new(0, Arc::from("f")),
            args: Vec::new(),
        }
    }

    #[test]
    fn a_store_whose_value_has_an_effect_keeps_the_narrowing() {
        let mut body = store_into(global_read(), effect());
        clean(&mut body);
        assert!(stored_array(&body).is_nonnull_result(), "{body:?}");
    }

    #[test]
    fn a_call_ref_takes_its_function_unnarrowed_after_any_argument() {
        let mut body = vec![WirInstr::CallRef {
            type_id: array_ty(),
            func_ref: Box::new(WirInstr::RefAsNonNull(Box::new(global_read()))),
            args: vec![effect()],
        }];
        clean(&mut body);
        let [WirInstr::CallRef { func_ref, .. }] = body.as_slice() else {
            panic!("{body:?}");
        };
        assert!(!func_ref.is_nonnull_result(), "{body:?}");
    }

    #[test]
    fn a_call_keeps_its_narrowing_unless_its_callee_returns_non_null() {
        let narrowed_call = || vec![WirInstr::RefAsNonNull(Box::new(effect()))];
        let mut body = narrowed_call();
        clean(&mut body);
        assert_matches!(body.as_slice(), [WirInstr::RefAsNonNull(_)]);
        let mut body = narrowed_call();
        clean_body(&mut body, &WirLocals::default(), &IndexSet::from_iter([0]));
        assert_matches!(body.as_slice(), [WirInstr::Call { .. }]);
    }

    fn return_seven() -> WirInstr {
        WirInstr::Return {
            value: Some(Box::new(WirInstr::I32Const(7))),
        }
    }

    #[test]
    fn code_after_an_if_branching_to_its_own_end_stays() {
        let mut body = vec![
            WirInstr::If {
                condition: Box::new(effect()),
                result: None,
                then_body: vec![WirInstr::Br { depth: 0 }],
                else_body: Some(vec![WirInstr::Br { depth: 0 }]),
            },
            return_seven(),
        ];
        clean(&mut body);
        assert_matches!(
            body.as_slice(),
            [WirInstr::If { .. }, WirInstr::Return { .. }]
        );
    }

    #[test]
    fn code_after_a_block_a_return_operand_leaves_stays() {
        let mut body = vec![
            WirInstr::Block {
                label: None,
                result: None,
                body: vec![WirInstr::Return {
                    value: Some(Box::new(WirInstr::Seq(vec![
                        WirInstr::Br { depth: 0 },
                        WirInstr::I32Const(0),
                    ]))),
                }],
            },
            return_seven(),
        ];
        clean(&mut body);
        assert_matches!(
            body.as_slice(),
            [WirInstr::Block { .. }, WirInstr::Return { .. }]
        );
    }

    /// A loop whose body holds `block { br_if <depth> }`: depth 0 targets the
    /// block, depth 1 the loop.
    fn loop_around_block(depth: u32) -> Vec<WirInstr> {
        vec![WirInstr::Loop {
            label: None,
            body: vec![WirInstr::Block {
                label: None,
                result: None,
                body: vec![WirInstr::BrIf {
                    depth,
                    condition: Box::new(effect()),
                }],
            }],
        }]
    }

    #[test]
    fn a_block_nothing_branches_to_is_spliced_and_branches_past_it_lowered() {
        let mut body = loop_around_block(1);
        clean(&mut body);
        let [WirInstr::Loop { body: inner, .. }] = body.as_slice() else {
            panic!("{body:?}");
        };
        assert_matches!(inner.as_slice(), [WirInstr::BrIf { depth: 0, .. }]);
    }

    #[test]
    fn a_block_a_branch_targets_stays() {
        let mut body = loop_around_block(0);
        clean(&mut body);
        let [WirInstr::Loop { body: inner, .. }] = body.as_slice() else {
            panic!("{body:?}");
        };
        assert_matches!(inner.as_slice(), [WirInstr::Block { .. }]);
    }

    #[test]
    fn a_value_block_nothing_branches_to_is_its_sequence() {
        let mut body = vec![WirInstr::Drop(Box::new(WirInstr::Block {
            label: None,
            result: Some(WirType::I32),
            body: vec![effect(), WirInstr::I32Const(7)],
        }))];
        clean(&mut body);
        assert_matches!(
            body.as_slice(),
            [WirInstr::Drop(value)] if matches!(value.as_ref(), WirInstr::Seq(items) if items.len() == 2)
        );
    }
}
