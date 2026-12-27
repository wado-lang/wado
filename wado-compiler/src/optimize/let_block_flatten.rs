//! Flatten a block a statement evaluates first to expose its value to later
//! passes.

use cranelift_entity::EntityRef;

use crate::compiler_trace;
use crate::nir::{FuncParts, NirUnaryOp};
use crate::nir_arena::{BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule};
use crate::nir_package::NirPackage;

use super::arena_query::{
    block_contains_loop, contains_loop, is_local_operand, mentions_local_except, strip_refs,
};
use super::assign_to_let::promote_lone_assignments;
use super::gate::{FunctionGate, GatedPass};

/// Flatten every block a statement evaluates first, across the package, then
/// turn the lone assignment of each local no `let` binds a value to into its
/// `let` ([`promote_lone_assignments`]): an argument's in-place binding and a
/// power-assert capture are such, and flattening is what lays them out as
/// statements.
///
/// Its own pass between the post-inline peephole and `sroa`, never a peephole
/// rule: the session's pristine-map rules (`ref_elim`, `elide_box_local`,
/// `labeled_block_fusion`) analyse once at session start, so reshaping bindings
/// mid-session makes them interfere. A separate pass starts every session from
/// flattened shapes.
pub(super) fn flatten_let_blocks(project: &mut NirPackage, gate: &mut FunctionGate) -> bool {
    let rule = LetBlockFlattenRule;
    let type_table = project.type_table.borrow();
    let type_table = &*type_table;
    let functions = &project.functions;
    gate.run_gated_par(
        GatedPass::LetBlockFlatten,
        functions.len(),
        |buffers, fid| {
            let mut func = functions[fid.index()].borrow_mut();
            let FuncParts {
                body,
                locals,
                params,
                ..
            } = func.parts();
            let Some(body) = body else {
                return false;
            };
            let flattened = Engine::new(body, buffers, locals, params, type_table).run(&[&rule]);
            promote_lone_assignments(body, locals, params) || flattened
        },
    )
}

pub(super) struct LetBlockFlattenRule;

impl Rule for LetBlockFlattenRule {
    /// Every statement of `block` flattened in one pass, and the block written
    /// once: a body of many inlined calls holds as many blocks to flatten.
    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        // A stack, the next statement on top.
        let mut pending: Vec<StmtId> = engine.body.blocks[block].stmts.clone();
        pending.reverse();
        let mut flattened = Vec::with_capacity(pending.len());
        let mut changed = false;
        while let Some(sid) = pending.pop() {
            let Some(leading) = flatten(engine, sid) else {
                flattened.push(sid);
                continue;
            };
            changed = true;
            // The hoisted statements, then the binding again, whose value may
            // open with another block.
            pending.push(sid);
            pending.extend(leading.into_iter().rev());
        }
        if changed {
            engine.set_block_stmts(block, flattened);
        }
        changed
    }
}

/// Hoists the leading statements of the block `sid`'s value opens with out of
/// it, and returns them; `None` where it opens with none to hoist.
fn flatten(engine: &mut Engine, sid: StmtId) -> Option<Vec<StmtId>> {
    let (block_expr, inner, opening) = flattenable_inner_block(engine.body, sid)?;
    let mut leading = engine.body.blocks[inner].stmts.clone();
    if let Opening::Prefix(len) = opening {
        let rest = leading.split_off(len);
        compiler_trace!(
            "let_block_flatten",
            "flatten let stmt {sid:?}: hoist {len} stmt(s) ahead of a break"
        );
        engine.set_block_stmts(inner, rest);
        return Some(leading);
    }
    let tail_s = leading.pop().expect("a flattenable block has a tail");
    let StmtKind::Expr(tail_op) = engine.body.stmts[tail_s].kind else {
        unreachable!("a flattenable block's tail is a value");
    };
    compiler_trace!(
        "let_block_flatten",
        "flatten let stmt {sid:?}: hoist {} leading stmt(s)",
        leading.len()
    );
    // Clear the inner list before the outer one takes its statements, so none
    // is listed in two blocks. The binding keeps its `StmtId` and local def.
    engine.set_block_stmts(inner, Vec::new());
    // A skeleton tail moves its kind into the wrapper (`become_expr`), leaving
    // the orphaned tail statement a `Dead` node — never a shared id, which the
    // parent-map tripwire rejects.
    match tail_op {
        Operand::Expr(tail_e) => {
            engine.become_expr(block_expr, tail_e);
        }
        op @ Operand::Value(_) => {
            engine.redirect_expr(block_expr, op);
        }
    }
    Some(leading)
}

/// What of a block hoists out of it.
#[derive(Clone, Copy)]
enum Opening {
    /// Every statement but the tail value, which the block's place takes.
    Whole,
    /// The statements ahead of the first one a `break` to the block leaves
    /// from, which run whenever the block does; the block keeps the rest.
    Prefix(usize),
}

/// If the operand `sid` evaluates first runs a block with leading statements
/// to hoist, return the block wrapper expression, the block, and what of it
/// hoists.
fn flattenable_inner_block(body: &Body, sid: StmtId) -> Option<(ExprId, BlockId, Opening)> {
    let bound = strip_refs(body, body.stmts[sid].kind.leading_operand()?.as_expr()?);
    let value_e = first_evaluated(body, bound);
    let ExprKind::LabeledBlock { label, block, .. } = &body.exprs[value_e].kind else {
        return None;
    };
    let inner = *block;
    let stmts = &body.blocks[inner].stmts;
    // Flattening a block a `break` names would strip the target the jump
    // needs, so only what runs before the first such statement leaves it. Any
    // shorter prefix runs whenever the block does too, so the hoist stops at
    // the first statement it may not take rather than giving up. Nor does it
    // part a binding from the statement after it that reads it: a pair the
    // peephole rules fold (`labeled_block_fusion`, `aggregate_forward`) must
    // stay side by side.
    if let Some(first_break) = stmts
        .iter()
        .position(|&s| body.breaks_to(NodeRef::Stmt(s), label))
    {
        let mut len = stmts[..first_break]
            .iter()
            .position(|&s| contains_loop(body, NodeRef::Stmt(s)) || is_shadow_copy(body, s))
            .unwrap_or(first_break);
        while len > 0 && read_by(body, stmts[len - 1], stmts[len]) {
            len -= 1;
        }
        return (len > 0).then_some((value_e, inner, Opening::Prefix(len)));
    }
    let (&tail, leading) = stmts.split_last()?;
    if leading.is_empty() {
        return None;
    }
    let StmtKind::Expr(tail_value) = body.stmts[tail].kind else {
        return None;
    };
    // Keep a loop available to CTFE: flattening a list-building loop strands
    // its evaluation outside the value region (`ctfe_list_result`). A bound
    // block gives that up where its tail exposes a literal for SROA. An
    // argument never does, since it is the callee that reads the value
    // (`ctfe_struct_result`).
    let literal = tail_value
        .as_expr()
        .filter(|_| value_e == bound)
        .and_then(|e| literal_elements(&body.exprs[e].kind));
    if literal.is_none() && block_contains_loop(body, inner) {
        return None;
    }
    let elements = literal.unwrap_or_default();
    (!leading
        .iter()
        .any(|&s| is_shadow_copy(body, s) && !stores_reference(body, s, &elements)))
    .then_some((value_e, inner, Opening::Whole))
}

/// The elements of a struct or tuple literal.
fn literal_elements(kind: &ExprKind) -> Option<Vec<Operand>> {
    match kind {
        ExprKind::StructLiteral { fields, .. } => Some(fields.iter().map(|f| f.value).collect()),
        ExprKind::TupleLiteral { elements } => Some(elements.clone()),
        _ => None,
    }
}

/// Whether `stmt` binds a reference that is itself one of `elements`. No
/// session dissolves such a shadow, since the literal keeps the reference:
/// only `sroa` parts the two, once the block is flattened.
fn stores_reference(body: &Body, stmt: StmtId, elements: &[Operand]) -> bool {
    let StmtKind::Let {
        value: Some(value),
        local_index,
        ..
    } = body.stmts[stmt].kind
    else {
        return false;
    };
    let is_reference = value.as_expr().is_some_and(|e| {
        matches!(
            body.exprs[e].kind,
            ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                ..
            }
        )
    });
    is_reference
        && elements
            .iter()
            .any(|&element| is_local_operand(body, element, local_index))
}

/// Whether `binding` binds a local that `reader` reads.
fn read_by(body: &Body, binding: StmtId, reader: StmtId) -> bool {
    let StmtKind::Let { local_index, .. } = body.stmts[binding].kind else {
        return false;
    };
    mentions_local_except(body, NodeRef::Stmt(reader), None, local_index)
}

/// Whether `stmt` is a shadow a session dissolver owns: an immutable local copy
/// (`let a = b`, the inliner's param binding, `copy_prop`'s) or a reference to
/// a *place* (`let r = &x`, `ref_elim`'s). Hoisting one hands the same binding
/// to several rules at once (observed: a hoisted `let self = get_x` stranded a
/// `get_x.$capture_0` read after the functor was elided); once dissolved, the
/// block flattens on a later iteration. A reference to a *fresh value*
/// (`&String { … }`, `&f()`) is nobody's shadow — deferring would strand it
/// block-wrapped forever — so the reference case gates on place referents only.
fn is_shadow_copy(body: &Body, stmt: StmtId) -> bool {
    let StmtKind::Let { value, is_mut, .. } = &body.stmts[stmt].kind else {
        return false;
    };
    value
        .and_then(Operand::as_expr)
        .is_some_and(|e| match &body.exprs[e].kind {
            ExprKind::Local { .. } => !is_mut,
            ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                expr: referent,
            } => referent
                .as_expr()
                .is_some_and(|re| is_place_expr(&body.exprs[re].kind)),
            _ => false,
        })
}

/// The subexpression of `e` that runs first, which is where a block's leading
/// statements can hoist to the binding's place without reordering anything.
///
/// A reference around it applies to the tail's value either way:
/// `&mut { …; Struct { … } }` is what an inlined by-reference receiver leaves.
/// A call's argument is first when every argument ahead of it is a constant:
/// `f({ …; Slice { … } })` is what an inlined constructor leaves in argument
/// position, and hoisting it hands the literal to the split parameter ABI.
/// A field access's object is first: `{ …; $v_0 }.value` is what a call
/// `sroa_param` narrowed leaves once inlined. A binary operator's left operand
/// is first, a short-circuiting one's too.
fn first_evaluated(body: &Body, e: ExprId) -> ExprId {
    let args = match &body.exprs[e].kind {
        ExprKind::FieldAccess {
            expr: Operand::Expr(object),
            ..
        } => return first_evaluated(body, *object),
        ExprKind::Binary {
            left: Operand::Expr(left),
            ..
        } => return first_evaluated(body, *left),
        ExprKind::Call { args, .. } => args,
        _ => return e,
    };
    for arg in args {
        match arg.expr {
            Operand::Expr(first) => return first_evaluated(body, strip_refs(body, first)),
            Operand::Value(v) if body.values.kind(v).is_constant() => {}
            // A promoted read of a local a leading statement may assign.
            Operand::Value(_) => return e,
        }
    }
    e
}

/// A place expression — the lvalue forms `ref_elim` dissolves a `&`/`&mut` of.
fn is_place_expr(kind: &ExprKind) -> bool {
    matches!(
        kind,
        ExprKind::Local { .. } | ExprKind::FieldAccess { .. } | ExprKind::Index { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call_args::CallArgs;
    use crate::nir_arena::Tracked;
    use crate::nir_engine::{EngineBuffers, TEST_TYPES};
    use std::assert_matches;

    use crate::hashmap::IndexSet;
    use crate::nir::{FuncId, NirLocal};
    use crate::nir_arena::{BlockNode, ExprNode, Operand, StmtNode};
    use crate::token::Span;
    use crate::type_table::TypeTable;

    fn sp() -> Span {
        Span::new(0, 0, 0, 0)
    }

    /// An argument-less call — a straight-line impure prefix value, so the
    /// binding is a genuine intermediate (not a bare-local shadow the gate
    /// defers on).
    fn call_expr() -> ExprKind {
        ExprKind::call(FuncId::from_u32(0), vec![], CallArgs::free(vec![]))
    }

    fn local(name: &str) -> NirLocal {
        NirLocal {
            name: name.to_string(),
            type_id: TypeTable::I32,
            is_mut: false,
        }
    }

    fn let_stmt(name: &str, index: u32, value: Operand) -> StmtNode {
        StmtNode {
            kind: StmtKind::Let {
                name: name.to_string(),
                local_index: index,
                is_mut: false,
                type_id: TypeTable::I32,
                value: Some(value),
                skip_value_copy: false,
            },
            span: sp(),
        }
    }

    fn expr(body: &mut Body, kind: ExprKind) -> ExprId {
        body.exprs.push(ExprNode {
            kind,
            type_id: TypeTable::I32,
            span: sp(),
        })
    }

    /// No statement id may appear in two blocks — the double-listing failure the
    /// clear-inner-first ordering guards against.
    fn assert_single_parent(body: &Body) {
        let mut seen = IndexSet::default();
        for (_, blk) in body.blocks.iter_with_orphans() {
            for &s in &blk.stmts {
                assert!(seen.insert(s), "statement {s:?} appears in two blocks");
            }
        }
    }

    /// `let x = { let p = f(); let y = { let q = f(); (q, q) }; (p, y) }` —
    /// nested value blocks with impure straight-line prefixes. One engine session
    /// must fully un-nest them and keep the single-parent invariant (the nested
    /// case that miscompiled under the old arena hand mutation).
    #[test]
    fn nested_value_blocks_flatten_coherently() {
        let mut body = Body::empty();
        let mut locals = Tracked::new(vec![local("p"), local("q"), local("y"), local("x")]);

        let r = body.blocks.push(BlockNode {
            stmts: vec![],
            span: sp(),
        });
        let a = body.blocks.push(BlockNode {
            stmts: vec![],
            span: sp(),
        });
        let b = body.blocks.push(BlockNode {
            stmts: vec![],
            span: sp(),
        });
        assert_eq!(r, body.root());

        let arg_q = expr(&mut body, call_expr());
        let q1 = expr(
            &mut body,
            ExprKind::Local {
                index: 1,
                name: "q".into(),
            },
        );
        let q2 = expr(
            &mut body,
            ExprKind::Local {
                index: 1,
                name: "q".into(),
            },
        );
        let tuple_b = expr(
            &mut body,
            ExprKind::TupleLiteral {
                elements: vec![Operand::Expr(q1), Operand::Expr(q2)],
            },
        );
        let block_b = expr(&mut body, ExprKind::plain_block(b, TypeTable::UNIT, "test"));
        let arg_p = expr(&mut body, call_expr());
        let p_use = expr(
            &mut body,
            ExprKind::Local {
                index: 0,
                name: "p".into(),
            },
        );
        let y_use = expr(
            &mut body,
            ExprKind::Local {
                index: 2,
                name: "y".into(),
            },
        );
        let tuple_a = expr(
            &mut body,
            ExprKind::TupleLiteral {
                elements: vec![Operand::Expr(p_use), Operand::Expr(y_use)],
            },
        );
        let block_a = expr(&mut body, ExprKind::plain_block(a, TypeTable::UNIT, "test"));

        let s_letq = body.stmts.push(let_stmt("q", 1, Operand::Expr(arg_q)));
        let s_tailb = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(tuple_b)),
            span: sp(),
        });
        let s_letp = body.stmts.push(let_stmt("p", 0, Operand::Expr(arg_p)));
        let s_lety = body.stmts.push(let_stmt("y", 2, Operand::Expr(block_b)));
        let s_taila = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(tuple_a)),
            span: sp(),
        });
        let s_letx = body.stmts.push(let_stmt("x", 3, Operand::Expr(block_a)));

        body.blocks[b].stmts = vec![s_letq, s_tailb];
        body.blocks[a].stmts = vec![s_letp, s_lety, s_taila];
        body.blocks[r].stmts = vec![s_letx];

        let mut buffers = EngineBuffers::default();
        let rule = LetBlockFlattenRule;
        {
            let mut engine = Engine::new(&mut body, &mut buffers, &mut locals, &[], &TEST_TYPES);
            engine.run(&[&rule]);
        }

        assert_single_parent(&body);
        assert_matches!(body.exprs[block_a].kind, ExprKind::TupleLiteral { .. });
        assert_matches!(body.exprs[block_b].kind, ExprKind::TupleLiteral { .. });
        let root_lets: Vec<&str> = body.blocks[r]
            .stmts
            .iter()
            .filter_map(|&s| match &body.stmts[s].kind {
                StmtKind::Let { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(root_lets, vec!["p", "q", "y", "x"]);
    }
}
