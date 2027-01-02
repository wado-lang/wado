//! `break L1: L2: { … }`, where `L2` never falls through, becomes `L2: { … }`
//! with every `break L2: v` retargeted to `break L1: v`. An inlined callee
//! returning another inlined callee's result leaves this shape, and the rules
//! that read a block's exits (`slot_temp_sroa`, `labeled_block_fusion`) then
//! see the inner exits' literals and calls rather than one opaque block.
//!
//! `return L2: { … }`, a callee inlined where its caller returns its result,
//! is the same shape: every `break L2: v` becomes `return v`, and
//! `multi_value_return` then sees the literals the function returns.

use crate::nir_arena::{BlockId, Body, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule};

pub(super) struct BreakBlockSpliceRule;

impl Rule for BreakBlockSpliceRule {
    fn apply_block(&self, engine: &mut Engine, id: BlockId) -> bool {
        let mut changed = false;
        let mut stmts = engine.body.blocks[id].stmts.clone();
        for held in &mut stmts {
            let Some((outer, inner, block, retargets)) = plan(engine.body, *held) else {
                continue;
            };
            for s in retargets {
                let kind = &mut engine.body.stmts[s].kind;
                let StmtKind::Break { label, value } = kind else {
                    unreachable!("a retarget is a `break`")
                };
                match &outer {
                    Some(outer) => *label = Some(outer.clone()),
                    None => *kind = StmtKind::Return { value: *value },
                }
                engine.enqueue(NodeRef::Stmt(s));
            }
            let span = engine.body.stmts[*held].span;
            *held = engine.alloc_stmt(
                StmtKind::LabeledBlock {
                    label: inner,
                    block,
                },
                span,
            );
            changed = true;
        }
        if changed {
            engine.set_block_stmts(id, stmts);
        }
        changed
    }
}

/// The outer label, or `None` for the function, the inner label and block, and
/// the inner breaks to retarget, where `s` is `break outer: inner: { … }` or
/// `return inner: { … }` and no retargeted break sits under a block rebinding
/// `outer`, which would take it instead.
fn plan(body: &Body, s: StmtId) -> Option<(Option<String>, String, BlockId, Vec<StmtId>)> {
    let (outer, value) = match &body.stmts[s].kind {
        StmtKind::Break {
            label: Some(outer),
            value: Some(Operand::Expr(value)),
        } => (Some(outer), value),
        StmtKind::Return {
            value: Some(Operand::Expr(value)),
        } => (None, value),
        _ => return None,
    };
    let ExprKind::LabeledBlock {
        label: inner,
        block,
        ..
    } = &body.exprs[*value].kind
    else {
        return None;
    };
    // Under one name, the spliced block would take the retargeted breaks.
    if outer == Some(inner) || body.falls_through(*block) {
        return None;
    }
    let mut walk = Retargets {
        outer: outer.map(String::as_str),
        inner,
        rebound: 0,
        found: Vec::new(),
    };
    walk.node(body, NodeRef::Block(*block))
        .then(|| (outer.cloned(), inner.clone(), *block, walk.found))
}

struct Retargets<'a> {
    /// `None` for the function, which no block rebinds.
    outer: Option<&'a str>,
    inner: &'a str,
    /// How many enclosing blocks rebind `outer`.
    rebound: u32,
    found: Vec<StmtId>,
}

impl Retargets<'_> {
    /// `false` where a retarget would be captured.
    fn node(&mut self, body: &Body, node: NodeRef) -> bool {
        let binds = match node {
            NodeRef::Stmt(s) => match &body.stmts[s].kind {
                StmtKind::Break { label: Some(l), .. } if l == self.inner => {
                    if self.rebound > 0 {
                        return false;
                    }
                    self.found.push(s);
                    None
                }
                StmtKind::LabeledBlock { label, .. } => Some(label.as_str()),
                _ => None,
            },
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::LabeledBlock { label, .. } => Some(label.as_str()),
                _ => None,
            },
            NodeRef::Block(_) | NodeRef::Pat(_) => None,
        };
        // A block rebinding `inner` takes its own breaks.
        if binds == Some(self.inner) {
            return true;
        }
        let rebinds = binds.is_some() && binds == self.outer;
        self.rebound += u32::from(rebinds);
        let mut ok = true;
        body.for_each_child(node, |c| ok = ok && self.node(body, c));
        self.rebound -= u32::from(rebinds);
        ok
    }
}
