//! Resolving a call-site value through the `Block` / `Seq` wrappers lowering
//! and inlining leave around it.

use crate::wir::WirInstr;

/// Resolve the value-producing leaf of a call-site RHS through `Block` / `Seq`
/// wrappers, verifying the strip is sound: no prefix statement may branch to
/// *any* stripped frame, not just the innermost, or the branch dangles; a
/// break-with-value must target the block it exits. A trailing `Unreachable` is
/// the emitter's dead filler in a `Block`, but means "then trap" in a `Seq`.
fn resolve_wrapped_result(instr: &WirInstr, stripped_blocks: u32) -> Option<&WirInstr> {
    match instr {
        WirInstr::Seq(body) => {
            let (last, prefix) = body.split_last()?;
            if any_branch_targets_enclosing(prefix, stripped_blocks) {
                return None;
            }
            resolve_wrapped_result(last, stripped_blocks)
        }
        WirInstr::Block { body, .. } => {
            let effective_len = if matches!(body.last(), Some(WirInstr::Unreachable)) {
                body.len() - 1
            } else {
                body.len()
            };
            let value_idx = effective_len.checked_sub(1)?;
            if any_branch_targets_enclosing(&body[..value_idx], stripped_blocks + 1) {
                return None;
            }
            let last = &body[value_idx];
            if let WirInstr::Seq(seq) = last
                && let Some((WirInstr::Br { depth }, rest)) = seq.split_last()
            {
                if *depth != 0 {
                    return None;
                }
                let value_idx = rest.len().checked_sub(1)?;
                if any_branch_targets_enclosing(&rest[..value_idx], stripped_blocks + 1) {
                    return None;
                }
                return resolve_wrapped_result(&rest[value_idx], stripped_blocks + 1);
            }
            resolve_wrapped_result(last, stripped_blocks + 1)
        }
        other => Some(other),
    }
}

/// True when any instruction in `instrs` branches to one of the `frame_count`
/// innermost enclosing block frames (relative depths `0..frame_count` at this
/// position; nested control frames shift the window by one per level).
fn any_branch_targets_enclosing(instrs: &[WirInstr], frame_count: u32) -> bool {
    instrs
        .iter()
        .any(|instr| instr.branches_within(0, frame_count))
}

/// Unwrap through `Block` / `Seq` wrappers to the inner `Call` instruction, for
/// arg checking.
pub(super) fn unwrap_to_inner_call(instr: &WirInstr) -> Option<&WirInstr> {
    match resolve_wrapped_result(instr, 0) {
        Some(call @ WirInstr::Call { .. }) => Some(call),
        _ => None,
    }
}
