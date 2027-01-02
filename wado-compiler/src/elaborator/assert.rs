//! Annotate `assert`: pick the operands a failure quotes and mark each one
//! conditional where a short-circuit can skip it. See
//! `docs/wep-2026-08-19-power-assert-coverage.md`.

use crate::ast::{self, AssertStmt, AstId, Expr, UnaryOp};
use crate::compiler_host::CompilerHost;
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::{assert_capture_name, assert_seen_name, assert_text_name};
use crate::source_place;
use crate::tir::TypeId;
use crate::unparse::unparse_expr_source;

use super::Elaborator;
use super::types::FunctionContext;
use crate::compiler_item::CompilerItem;
use crate::elaborator::sem::ModuleSemantics;
use crate::elaborator::sem::types::{AssertCaptureInfo, AssertSlot, DesugarKind};
use crate::elaborator::template::RenderedTemplate;
use crate::token::Quote;
use crate::type_table::TypeTable;

impl<H: CompilerHost> Elaborator<'_, H> {
    pub(super) fn desugar_assert(&mut self, assert_stmt: &AssertStmt, ctx: &mut FunctionContext) {
        self.record_desugar(assert_stmt.id, DesugarKind::Assert);

        let mut mint = || assert_capture_name(ctx.fresh_serial());
        let mut scanner = CaptureScanner::new(&mut mint);
        scanner.scan_root(&assert_stmt.condition);
        let CaptureScanner {
            slots,
            ast_id_to_slot,
            ..
        } = scanner;

        let mut scope = ctx.enter_scope();
        debug_assert!(scope.assert_capture_ctx.is_none());
        let ctx = &mut scope.replacing(
            |ctx| &mut ctx.assert_capture_ctx,
            Some(AssertCaptureContext {
                slots,
                ast_id_to_slot,
                in_progress: IndexSet::default(),
            }),
        );

        let cond_type = self.resolve_condition_expr(&assert_stmt.condition, ctx);

        // Reserved here because `reify_assert` allocates `$cond` at this
        // point too, and the two walks must stay in local-index lockstep.
        let _cond_local_index = ctx.add_local("$cond".to_string(), cond_type, false, None);

        // Matches the cold-branch allocation in `reify_assert`.
        let conditional_names: Vec<String> = ctx
            .assert_capture_ctx
            .as_ref()
            .expect("assert_capture_ctx survives resolution")
            .slots
            .iter()
            .filter(|c| c.conditional)
            .map(|c| assert_text_name(&c.name))
            .collect();
        let string_type = self
            .tysys
            .type_table
            .borrow_mut()
            .make_compiler_struct(CompilerItem::String);
        for name in conditional_names {
            ctx.add_local(name, string_type, false, None);
        }

        // Walk the assert message for fact recording too.
        if let Some(msg) = &assert_stmt.message {
            self.resolve_expr(msg, ctx, None);
            self.infer_holes.require_rendered(RenderedTemplate {
                id: assert_stmt.id,
                holes: vec![(msg.id(), None)],
                has_text: false,
                quote: Quote::Cooked,
                span: assert_stmt.span,
            });
        }

        let AssertCaptureContext {
            slots,
            ast_id_to_slot,
            ..
        } = ctx
            .assert_capture_ctx
            .take()
            .expect("assert_capture_ctx must survive resolution");

        // WEP 2026-05-26: record the capture-slot table
        // so reify can pick the same sub-expressions for `let $vK = …;`
        // materialisation. Invert `ast_id_to_slot` so the recorded `slots`
        // vector is indexed by slot (matching `$vK` naming).
        let mut slot_ast_ids: Vec<Option<AstId>> = vec![None; slots.len()];
        for (&ast_id, &slot_idx) in &ast_id_to_slot {
            if let Some(entry) = slot_ast_ids.get_mut(slot_idx) {
                *entry = Some(ast_id);
            }
        }
        let stage5_slots: Vec<AssertSlot> = slots
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                slot_ast_ids[i].map(|ast_id| AssertSlot {
                    ast_id,
                    capture_label: c.source.clone(),
                    conditional: c.conditional,
                    is_place: c.is_place,
                    hoisted: c.hoisted,
                })
            })
            .collect();
        self.record_assert_captures(
            assert_stmt.id,
            AssertCaptureInfo {
                condition_source: unparse_expr_source(&assert_stmt.condition),
                line: assert_stmt.span.line,
                slots: stage5_slots,
            },
        );
    }

    /// Hook the body walk calls on an `AstId` flagged for capture: resolves
    /// the sub-tree for fact recording and allocates the slot's locals.
    pub(super) fn resolve_with_assert_capture(
        &mut self,
        ast_id: AstId,
        slot_idx: usize,
        expr: &Expr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        ctx.assert_capture_ctx
            .as_mut()
            .expect("assert_capture_ctx present (guarded by caller)")
            .in_progress
            .insert(ast_id);

        let type_id = self.resolve_expr(expr, ctx, expected_type);

        ctx.assert_capture_ctx
            .as_mut()
            .expect("assert_capture_ctx survives recursive resolve")
            .in_progress
            .shift_remove(&ast_id);

        let (cap_name, conditional, is_place, hoisted) = {
            let cap = &ctx
                .assert_capture_ctx
                .as_ref()
                .expect("assert_capture_ctx survives recursive resolve")
                .slots[slot_idx];
            (cap.name.clone(), cap.conditional, cap.is_place, cap.hoisted)
        };

        // Index accounting only: reify allocates the same locals in the same
        // order and is the side that emits their bindings. `defining_ast_id =
        // None` keeps them out of LSP hover / go-to-def.
        if is_place && !conditional {
            // Re-read; no local of its own.
        } else {
            ctx.add_local(cap_name.clone(), type_id, !hoisted, None);
            if conditional {
                ctx.add_local(assert_seen_name(&cap_name), TypeTable::BOOL, true, None);
            }
        }

        type_id
    }
}

/// The text a conditional slot renders when the run never reached it.
pub(super) const NOT_EVALUATED: &str = "<not evaluated>";

/// The text a slot renders when a move in the condition emptied its place.
pub(super) const MOVED: &str = "<moved>";

/// Render every recorded capture plan, for `wado dump --assert-plan`.
pub(crate) fn render_plans(sem: &ModuleSemantics) -> String {
    let mut out = String::new();
    for info in sem.types.assert_captures.values() {
        out.push_str(&format!(
            "{}: assert {}\n",
            info.line, info.condition_source
        ));
        if info.slots.is_empty() {
            out.push_str("  (no operand captured)\n");
            continue;
        }
        for (i, slot) in info.slots.iter().enumerate() {
            let reach = if slot.conditional {
                "conditional"
            } else {
                "always"
            };
            let bind = match (slot.hoisted, slot.is_place && !slot.conditional) {
                (true, _) => "hoisted",
                (false, true) => "re-read",
                (false, false) => "in-place",
            };
            out.push_str(&format!(
                "  #{i}  {reach:<11}  {bind:<8}  {}\n",
                slot.capture_label
            ));
        }
    }
    out
}

/// One sub-expression captured during the power-assert scan.
struct Capture {
    /// The local the rewritten condition refers to.
    name: String,
    /// Source text of the original sub-expression, used in the failure message.
    source: String,
    /// See [`super::sem::types::AssertSlot::conditional`].
    conditional: bool,
    /// See [`super::sem::types::AssertSlot::is_place`].
    is_place: bool,
    /// See [`super::sem::types::AssertSlot::hoisted`].
    hoisted: bool,
}

/// Whether the failure branch can re-read `expr` instead of binding it. Only a
/// binding qualifies: a field read moved into the cold branch shifts what field
/// scalarization sees.
fn is_place_expr(expr: &Expr) -> bool {
    matches!(expr, Expr::Ident(_))
}

/// Whether `expr` computes nothing an operand could observe. Such a fragment
/// neither earns a slot nor keeps a later operand from being bound ahead.
fn is_inert(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_) => true,
        Expr::Cast(c) => is_inert(&c.expr),
        Expr::Unary(u) => u.op == UnaryOp::Neg && is_inert(&u.expr),
        _ => false,
    }
}

/// The place `expr`, a `&place`, lends, where it is more than a variable: a
/// part of one, or what a call may lend.
fn lent_part(expr: &Expr) -> Option<&Expr> {
    let Expr::Unary(unary) = expr else {
        return None;
    };
    let reached = match source_place::root(&unary.expr) {
        Expr::Ident(_) => !matches!(unary.expr, Expr::Ident(_)),
        Expr::Call(_) | Expr::MethodCall(_) | Expr::StaticMethodCall(_) => true,
        _ => false,
    };
    (unary.op == UnaryOp::Ref && reached).then_some(&unary.expr)
}

/// Whether evaluating `expr` runs nothing that could write a place.
fn runs_nothing(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_) | Expr::Ident(_) => true,
        Expr::FieldAccess(f) => runs_nothing(&f.expr),
        Expr::Cast(c) => runs_nothing(&c.expr),
        Expr::Unary(u) => {
            is_inert(expr)
                || matches!(u.op, UnaryOp::Ref | UnaryOp::MutRef) && runs_nothing(&u.expr)
        }
        _ => false,
    }
}

/// The local an lvalue chain roots at. `None` where it roots in an rvalue,
/// which names no local the condition could also read.
fn place_root_name(expr: &Expr) -> Option<String> {
    match source_place::root(expr) {
        Expr::Ident(ident) => Some(ident.name.clone()),
        _ => None,
    }
}

/// What the walk knows about an operand on reaching it, before its own children
/// can change any of it.
struct Position {
    is_root: bool,
    conditional: bool,
    /// Everything evaluated before this operand is bound ahead of it, so this
    /// one may be too.
    bindable: bool,
    /// How many places were already read where they sit. Binding this operand
    /// ahead moves it before every one of them.
    places_len: usize,
    /// How many writes the walk had recorded, so this operand's own subtree is
    /// everything appended past it.
    writes_len: usize,
}

/// Per-assert state carried on [`FunctionContext::assert_capture_ctx`]
/// while [`Elaborator::resolve_expr`] is resolving the condition.
pub(super) struct AssertCaptureContext {
    /// Pre-scanned captures, indexed by slot.
    slots: Vec<Capture>,
    /// AST node identity → slot index. The elaborator hook consults this
    /// at every `resolve_expr` entry.
    ast_id_to_slot: IndexMap<AstId, usize>,
    /// `AstId`s currently being recursively resolved by the hook. Stops
    /// the hook from re-firing on the same node during the inner
    /// `resolve_expr` call.
    in_progress: IndexSet<AstId>,
}

impl AssertCaptureContext {
    /// Slot index for `ast_id`, when (a) the scanner flagged it for
    /// capture and (b) it isn't already being recursively resolved by
    /// the hook itself.
    pub(super) fn slot_for(&self, ast_id: AstId) -> Option<usize> {
        if self.in_progress.contains(&ast_id) {
            return None;
        }
        self.ast_id_to_slot.get(&ast_id).copied()
    }
}

/// Decides which sub-expressions of an assert condition become capture slots.
/// No source-text dedup: `f() == f()` gets a slot per occurrence, so each
/// evaluates as the source wrote it.
struct CaptureScanner<'a> {
    /// Names the next slot's local.
    mint: &'a mut dyn FnMut() -> String,
    slots: Vec<Capture>,
    ast_id_to_slot: IndexMap<AstId, usize>,
    /// The condition itself, which `$cond` already holds.
    is_root: bool,
    /// A short-circuit lies above, so the capture may go unevaluated.
    conditional: bool,
    /// Everything evaluated so far is bound ahead, so the next operand may be
    /// too. Cleared by the first fragment left in place.
    frontier_ok: bool,
    /// Places read where they sit, in scan order: the read stays in the
    /// condition, so a later operand bound ahead of it runs first.
    places_behind: Vec<String>,
    /// Writes the walk has passed, in scan order: the local a `&mut` or a
    /// method receiver names, or `None` where an unentered subtree could write
    /// anything.
    writes: Vec<Option<String>>,
}

impl<'a> CaptureScanner<'a> {
    fn new(mint: &'a mut dyn FnMut() -> String) -> Self {
        Self {
            mint,
            slots: Vec::new(),
            ast_id_to_slot: IndexMap::default(),
            is_root: true,
            conditional: false,
            frontier_ok: true,
            places_behind: Vec::new(),
            writes: Vec::new(),
        }
    }

    fn scan_root(&mut self, expr: &Expr) {
        self.is_root = true;
        self.scan(expr);
    }

    fn add(&mut self, source: String, ast_id: AstId, is_place: bool, pos: &Position) {
        // The condition is false whenever the message prints, and a binding of
        // it would leave the check writing a local, which no optimizer then
        // drives to `false`.
        if pos.is_root {
            return;
        }
        let conditional = self.conditional;
        if is_place {
            self.places_behind.push(source.clone());
        }
        let hoisted = pos.bindable && !conditional && !is_place && !self.disturbs_behind(pos);
        let idx = if let Some(idx) = self.place_slot(&source, is_place, conditional) {
            idx
        } else {
            let idx = self.slots.len();
            self.slots.push(Capture {
                name: (self.mint)(),
                source,
                conditional,
                is_place,
                hoisted,
            });
            idx
        };
        self.ast_id_to_slot.insert(ast_id, idx);
        // A place passes the fact through, never restores it: a receiver that
        // cleared it still forbids binding what follows.
        self.frontier_ok = hoisted || (is_place && !conditional && pos.bindable);
    }

    /// Whether binding this operand ahead would put a write it performs before
    /// a read the condition left behind. A place first read inside the subtree
    /// does not count: binding the node moves the whole group.
    fn disturbs_behind(&self, pos: &Position) -> bool {
        let behind = &self.places_behind[..pos.places_len];
        if behind.is_empty() {
            return false;
        }
        self.writes[pos.writes_len..]
            .iter()
            .any(|write| write.as_ref().is_none_or(|name| behind.contains(name)))
    }

    /// The slot an earlier occurrence of this place already earned: it is
    /// re-read in the failure branch, so one slot serves them all. Two that may
    /// each go unread stay apart, since one flag cannot say which ran.
    fn place_slot(&self, source: &str, is_place: bool, conditional: bool) -> Option<usize> {
        if !is_place || conditional {
            return None;
        }
        self.slots
            .iter()
            .position(|slot| slot.is_place && !slot.conditional && slot.source == source)
    }

    fn scan(&mut self, expr: &Expr) {
        let ast_id = expr.id();
        let is_root = std::mem::replace(&mut self.is_root, false);
        let conditional = self.conditional;
        let pos = Position {
            is_root,
            conditional,
            bindable: self.frontier_ok,
            places_len: self.places_behind.len(),
            writes_len: self.writes.len(),
        };

        self.scan_node(expr, ast_id, &pos);

        // A fragment left in place forbids binding anything after it.
        if !self.ast_id_to_slot.contains_key(&ast_id) && !is_inert(expr) {
            self.frontier_ok = false;
        }
    }

    /// A receiver is never captured: rendering it may cost a whole container,
    /// and a failure branch holding it keeps the optimizer from taking the
    /// container apart. What computes its place is captured, and nothing after
    /// the receiver may be bound ahead, since binding copies and value
    /// semantics would hide the call's own mutation.
    fn scan_receiver(&mut self, expr: &Expr) {
        self.scan_place_operands(expr);
        self.frontier_ok = false;
    }

    /// A `matches` scrutinee is the operand the test reads, so it is captured
    /// where the failure branch can re-read it.
    fn scan_scrutinee(&mut self, expr: &Expr) {
        if is_place_expr(expr) && !self.conditional {
            self.scan(expr);
        }
        self.frontier_ok = false;
    }

    /// A `&mut` and a `&mut self` receiver are the only channels into a
    /// local the rest of the condition also reads.
    fn record_write(&mut self, expr: &Expr) {
        if let Some(name) = place_root_name(expr) {
            self.writes.push(Some(name));
        }
    }

    /// Scan what a call evaluates ahead of itself, when `expr` is one.
    fn scan_call_operands(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Call(c) => {
                // The callee is left alone: capturing it would turn a direct
                // call into an indirect one.
                self.frontier_ok = false;
                self.scan_args(&c.args);
            }
            Expr::MethodCall(m) => {
                // The scan runs ahead of resolution, so `&mut self` is not yet
                // knowable: every place receiver counts as written.
                self.record_write(&m.receiver);
                self.scan_receiver(&m.receiver);
                self.scan_args(&m.args);
            }
            Expr::StaticMethodCall(s) => {
                self.frontier_ok = false;
                self.scan_args(&s.args);
            }
            _ => return false,
        }
        true
    }

    /// A call is lent a place once every argument is evaluated, so a `&place`
    /// is captured only where the arguments after it run nothing.
    fn scan_args(&mut self, args: &[Expr]) {
        for (at, arg) in args.iter().enumerate() {
            match lent_part(arg) {
                Some(place) if !args[at + 1..].iter().all(runs_nothing) => {
                    self.scan_lent_operands(place);
                }
                _ => self.scan(arg),
            }
        }
    }

    /// The operands `place`, which [`lent_part`] answered, is found by.
    fn scan_lent_operands(&mut self, place: &Expr) {
        self.scan_call_operands(source_place::root(place));
        self.scan_place_operands(place);
    }

    /// The operands that compute a place without reading it: each subscript's
    /// index, down a chain of subscripts, fields and derefs.
    fn scan_place_operands(&mut self, place: &Expr) {
        match place {
            Expr::Index(i) => {
                self.scan_receiver(&i.expr);
                self.scan(&i.index);
            }
            Expr::FieldAccess(f) => self.scan_place_operands(&f.expr),
            Expr::Unary(u) => self.scan_place_operands(&u.expr),
            _ => {}
        }
    }

    fn scan_node(&mut self, expr: &Expr, ast_id: AstId, pos: &Position) {
        let conditional = pos.conditional;
        match expr {
            Expr::Ident(ident) => {
                self.add(ident.name.clone(), ast_id, true, pos);
            }
            Expr::Binary(b) => {
                self.scan(&b.left);
                self.conditional = conditional || b.op.is_short_circuit();
                self.scan(&b.right);
                self.conditional = conditional;
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            // Bound whole, marker and all: a binding of the call alone would
            // leave the marker nothing to retarget.
            Expr::Unary(u) if u.op == UnaryOp::Vouched && self.scan_call_operands(&u.expr) => {
                self.add(unparse_expr_source(expr), ast_id, false, pos);
            }
            // The value is gone once the condition ran, and quoting it first
            // would read it.
            Expr::Unary(u) if u.op == UnaryOp::Move => {}
            Expr::Unary(u) => {
                // A binding would type `-50` as `i32`, losing the bidirectional
                // coercion `i64 == -50` needs.
                if is_inert(expr) {
                    return;
                }
                // `&mut` needs a mutable lvalue; the binding is immutable.
                if u.op == UnaryOp::MutRef {
                    self.record_write(&u.expr);
                    return;
                }
                // `&place` names the place: a slot for the place would bind its
                // value and hand the reference that copy. Only what computes the
                // place is captured under it. A call may lend one too, which
                // only its declaration says, and the scan runs ahead of that.
                if let Some(place) = lent_part(expr) {
                    self.scan_lent_operands(place);
                    self.add(unparse_expr_source(expr), ast_id, false, pos);
                    return;
                }
                self.scan(&u.expr);
                // A binding for the `&` node would lose the function-reference
                // coercion; the place under it renders without one anyway.
                if u.op == UnaryOp::Ref && matches!(&u.expr, Expr::Ident(_)) {
                    return;
                }
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::Call(_) | Expr::MethodCall(_) | Expr::StaticMethodCall(_) => {
                self.scan_call_operands(expr);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::ComparisonChain(chain) => {
                self.scan(&chain.first);
                // A chain evaluates every term, so none of them is conditional
                // and `self.conditional` stands as the enclosing scan left it.
                for cmp in &chain.comparisons {
                    self.scan(&cmp.right);
                }
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::Cast(c) => {
                if is_inert(expr) {
                    return;
                }
                // A `&mut` cast to another is lent to the call it is written
                // for, so binding the cast would hold it past the call.
                if matches!(c.target_type, ast::Type::MutReference(_))
                    && source_place::lent(expr).is_some()
                {
                    self.scan(expr.past_casts());
                    return;
                }
                self.scan(&c.expr);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::Matches(m) => {
                self.scan_scrutinee(&m.expr);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::Index(_) => {
                self.scan_place_operands(expr);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::TupleLiteral(t) => {
                // A literal takes its shape from the expected type, which a
                // binding would drop; its elements are ordinary operands.
                for elem in &t.elements {
                    self.scan(elem);
                }
            }
            Expr::StructLiteral(sl) => {
                for field in &sl.fields {
                    self.scan(&field.value);
                }
            }
            Expr::FieldAccess(_) => {
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::TemplateString(_) => {
                // The rendered string only: a captured interpolation would
                // evaluate twice, once for its slot and once for the template.
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::TaggedTemplate(_) => {
                // The tag's result only, for the same reason.
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::If(i) => {
                // Bodies are not walked: this node's own capture is the value
                // of the branch the run took. Its condition chose that branch.
                self.writes.push(None);
                match &i.condition {
                    ast::Condition::Expr(cond) => self.scan(cond),
                    ast::Condition::LetChain { elements, .. } => {
                        for (index, element) in elements.iter().enumerate() {
                            self.conditional = conditional || index > 0;
                            self.scan(element.expr());
                        }
                        self.conditional = conditional;
                    }
                }
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::Match(m) => {
                // Arms are not walked, for the reason `If` bodies are not.
                self.writes.push(None);
                self.scan(&m.expr);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::Block(_) | Expr::LabeledBlock(_) => {
                // Statements are not walked: a binding inside one is not an
                // operand of the condition.
                self.writes.push(None);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::Range(r) => {
                self.scan(&r.start);
                self.scan(&r.end);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            Expr::TryOp(t) => {
                self.scan(&t.expr);
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            // Renders its signature, all `Inspect` has for one. The body is not
            // walked: nothing there has a value when the condition failed.
            Expr::Closure(_) => {
                self.add(unparse_expr_source(expr), ast_id, is_place_expr(expr), pos);
            }
            // Neither captured nor walked; the WEP's *Known gaps* has the
            // reason for each. What the walk does not enter may write anything,
            // so nothing after one of these binds ahead of a place.
            Expr::Literal(_) | Expr::Error(_) => {}
            Expr::WithHandler(_)
            | Expr::Spread(_, _)
            | Expr::Assign(_)
            | Expr::CompoundAssign(_)
            | Expr::TupleComprehension(_) => self.writes.push(None),
        }
    }
}
