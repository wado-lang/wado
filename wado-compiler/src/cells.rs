//! Rewriting `Shared<T>`, the struct a copy of which is the same object, to
//! the `&mut T` it is stored as. Each construct naming the struct becomes one
//! naming the reference: `c.value` reads `*c`, and a literal is a `&mut` of a
//! place nothing else names. [`FlatPackage::erase_cells`] then maps the type
//! itself.

use crate::compiler_item::CompilerItem;
use crate::flat_package::FlatPackage;
use crate::intrinsic::Intrinsic;
use crate::name::minted_name;
use crate::synthesis::common::{deref_expr, let_mut_stmt, mut_ref_expr};
use crate::tir::{FrameLocals, TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind};
use crate::tir_visitor::TirMutVisitor;
use crate::type_table::TypeTable;

pub fn read_through_references(flat: &mut FlatPackage) {
    let table = flat.type_table.borrow();
    for function in &flat.functions {
        let function = &mut *function.borrow_mut();
        if let Some(body) = &mut function.body {
            Rewriter {
                table: &table,
                locals: FrameLocals::Function {
                    locals: &mut function.locals,
                    local_count: &mut function.local_count,
                },
            }
            .visit_block(body);
        }
    }
    flat.structs
        .retain(|decl| !table.is_compiler_struct(decl.def, CompilerItem::Shared));
}

struct Rewriter<'a> {
    table: &'a TypeTable,
    locals: FrameLocals<'a>,
}

impl TirMutVisitor for Rewriter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Closure {
                params,
                body,
                body_locals,
                ..
            } => Rewriter {
                table: self.table,
                locals: FrameLocals::Closure {
                    params,
                    body_locals,
                },
            }
            .visit_expr(body),
            TirExprKind::FieldAccess { expr: base, .. } if self.table.is_cell(base.type_id) => {
                self.visit_expr(base);
                *expr = deref_expr(base.take(), expr.type_id, expr.span);
            }
            TirExprKind::StructLiteral { fields, .. } if self.table.is_cell(expr.type_id) => {
                let [field] = fields.as_mut_slice() else {
                    unreachable!("a cell has one field");
                };
                self.visit_expr(&mut field.value);
                let held = field.value.take();
                *expr = self.cell_holding(held, expr);
            }
            // A `&` of a cell is a box holding it, so two of them say nothing
            // about the cells.
            TirExprKind::Call { func, args, .. } if func.is_intrinsic(Intrinsic::RefEq) => {
                for arg in args.iter_mut() {
                    self.visit_expr(&mut arg.expr);
                    if let Some(cell) = self.table.spelled_ref_pointee(arg.expr.type_id)
                        && self.table.is_cell(cell)
                    {
                        let span = arg.expr.span;
                        arg.expr = deref_expr(arg.expr.take(), cell, span);
                    }
                }
            }
            _ => self.walk_expr(expr),
        }
    }
}

impl Rewriter<'_> {
    /// `{ let mut held = value; &mut held }`, in place of the literal `cell`:
    /// a `&mut` of `value` itself would name the place it was read from.
    fn cell_holding(&mut self, value: TirExpr, cell: &TirExpr) -> TirExpr {
        let (type_id, span) = (value.type_id, cell.span);
        let name = minted_name("held", self.locals.next_index());
        let index = self.locals.alloc(name.clone(), type_id, true);
        let held = let_mut_stmt(&name, index, type_id, value);
        let read = TirExpr::new(TirExprKind::Local { index, name }, type_id, span);
        let lent = mut_ref_expr(read, cell.type_id, span);
        let block = TirBlock::new(
            vec![held, TirStmt::new(TirStmtKind::Expr(lent), span)],
            span,
        );
        TirExpr::new(TirExprKind::Block(block), cell.type_id, span)
    }
}
