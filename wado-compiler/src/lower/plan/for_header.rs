//! Redeclare a boxed `for` header binding per iteration, so what one iteration
//! referenced keeps its own box (ECMA-262 `CreatePerIterationEnvironment`).

use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::is_for_body_label;
use crate::tir::{
    FrameLocals, LetStorage, TirBlock, TirExpr, TirExprKind, TirPattern, TirStmt, TirStmtKind,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::token::Span;

pub fn redeclare_per_iteration(flat: &mut FlatPackage) {
    for func in &flat.functions {
        let mut func = func.borrow_mut();
        let func = &mut *func;
        let Some(body) = func.body.as_mut() else {
            continue;
        };
        let locals = FrameLocals::Function {
            locals: &mut func.locals,
            local_count: &mut func.local_count,
        };
        let mut headers = ForHeaders::of(&locals);
        headers.visit_block(body);
        headers
            .redeclarations(&func.address_taken_locals)
            .visit_block(body);
    }
}

/// Finds, by `for` body label, the mutable bindings a C-style `for` header
/// declares.
struct ForHeaders<'a, 'l> {
    locals: &'a FrameLocals<'l>,
    loop_spans: Vec<Span>,
    /// The locals bound so far in walk order: the body's own and the update's,
    /// both walked after the body label, are not yet among them.
    bound: IndexSet<u32>,
    for_headers: IndexMap<String, Vec<u32>>,
}

impl<'a, 'l> ForHeaders<'a, 'l> {
    fn of(locals: &'a FrameLocals<'l>) -> Self {
        Self {
            locals,
            loop_spans: Vec::new(),
            bound: IndexSet::default(),
            for_headers: IndexMap::default(),
        }
    }

    /// The redeclarations of the headers found that are boxed.
    fn redeclarations(self, boxed: &IndexSet<u32>) -> Redeclare {
        let after = self
            .for_headers
            .into_iter()
            .map(|(label, headers)| {
                let stmts = headers
                    .into_iter()
                    .filter(|header| boxed.contains(header))
                    .map(|header| redeclaration(self.locals, header))
                    .collect();
                (label, stmts)
            })
            .collect();
        Redeclare { after }
    }
}

impl TirRefVisitor for ForHeaders<'_, '_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Loop { .. } => {
                self.loop_spans.push(stmt.span);
                self.walk_stmt(stmt);
                self.loop_spans.pop();
                return;
            }
            TirStmtKind::Let { local_index, .. } => {
                self.walk_stmt(stmt);
                self.bound.insert(*local_index);
                return;
            }
            TirStmtKind::LabeledBlock { label, .. } if is_for_body_label(label) => {
                let Some(&loop_span) = self.loop_spans.last() else {
                    unreachable!("a `for` body is minted inside the loop it runs in");
                };
                let headers = self
                    .locals
                    .declarations()
                    .filter(|(index, declared)| {
                        declared.is_mut
                            && self.bound.contains(index)
                            && loop_span.encloses(&declared.span)
                    })
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>();
                if !headers.is_empty() {
                    self.for_headers.insert(label.clone(), headers);
                }
            }
            TirStmtKind::Expr(_)
            | TirStmtKind::LetDestructure { .. }
            | TirStmtKind::Return { .. }
            | TirStmtKind::Yield { .. }
            | TirStmtKind::TaskReturn { .. }
            | TirStmtKind::If { .. }
            | TirStmtKind::Break { .. }
            | TirStmtKind::Continue
            | TirStmtKind::LabeledBlock { .. }
            | TirStmtKind::VariadicForOf { .. } => {}
            TirStmtKind::WalkLoop { .. } | TirStmtKind::LeaveWalk { .. } => {
                unreachable!("`walk` runs before this phase")
            }
        }
        self.walk_stmt(stmt);
    }

    fn visit_pattern(&mut self, pattern: &TirPattern) {
        if let Some((local_index, _)) = pattern.declared_local() {
            self.bound.insert(local_index);
        }
        self.walk_pattern(pattern);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        self.walk_expr_in_frame(expr);
    }
}

/// `let mut header = header;`: the next iteration's binding.
fn redeclaration(locals: &FrameLocals, header: u32) -> TirStmt {
    let Some((name, type_id)) = locals.local(header) else {
        unreachable!("`ForHeaders` takes only locals the frame declares");
    };
    TirStmt::new(
        TirStmtKind::Let {
            name: name.to_string(),
            local_index: header,
            is_mut: true,
            type_id,
            value: Some(TirExpr::new(
                TirExprKind::Local {
                    index: header,
                    name: name.to_string(),
                },
                type_id,
                Span::default(),
            )),
            storage: LetStorage::Planned,
        },
        Span::default(),
    )
}

/// Inserts each `for` body's redeclarations after it, where a `continue` lands
/// and the update and the next condition run. A closure's body is a frame of
/// its own, settled where it is reached.
struct Redeclare {
    after: IndexMap<String, Vec<TirStmt>>,
}

impl TirMutVisitor for Redeclare {
    fn visit_block(&mut self, block: &mut TirBlock) {
        self.walk_block(block);
        let found = block.stmts.iter().enumerate().find_map(|(at, stmt)| {
            let TirStmtKind::LabeledBlock { label, .. } = &stmt.kind else {
                return None;
            };
            self.after.swap_remove(label).map(|stmts| (at + 1, stmts))
        });
        if let Some((next, stmts)) = found {
            block.stmts.splice(next..next, stmts);
        }
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) {
        let TirExprKind::Closure {
            params,
            body,
            address_taken_locals,
            body_locals,
            ..
        } = &mut expr.kind
        else {
            self.walk_expr(expr);
            return;
        };
        let locals = FrameLocals::Closure {
            params: params.as_slice(),
            body_locals,
        };
        let mut headers = ForHeaders::of(&locals);
        headers.visit_expr(body);
        headers
            .redeclarations(address_taken_locals)
            .visit_expr(body);
    }
}
