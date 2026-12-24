//! Compiles projections away once every call names its callee.
//!
//! A projection ends in `yield`, which lends a place to its caller and hands
//! control back to the statements past it once the caller's use of the place
//! ends. A call of one is spelled `*call`, the place it lends.
//!
//! - A projection with nothing left to do past its `yield` returns the
//!   reference it lends, and its call needs no more than any other.
//! - Any other returns a frame: the reference, and what the rest of its body
//!   reads. The rest becomes a function of its own, its finish, which takes
//!   the frame ([`split`]). Each use of such a call runs the finish on every
//!   way out of it ([`uses`]).

mod split;
mod uses;

use std::cell::RefCell;
use std::rc::Rc;

use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::{Bail, ErrorSink};
use crate::name::{FunctionId, projection_finish_name, projection_frame_name};
use crate::tir::{
    FunctionRef, StructDef, TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt, TirStmtKind,
    TypeId,
};
use crate::tir_visitor::TirRefVisitor;

/// A projection whose call returns a frame.
struct Framed {
    def: StructDef,
    /// The frame's type.
    frame: TypeId,
    /// The reference the projection lends, which the frame's first field holds.
    lent: TypeId,
    /// The function that runs the rest of the projection.
    finish: FunctionRef,
}

/// The projections that return a frame, by the function a call names.
type FramedIndex = IndexMap<FunctionId, Framed>;

/// The name of a frame's field holding the reference lent.
const LENT_FIELD: &str = "lent";

pub fn expand_projections(flat: &mut FlatPackage, errors: &dyn ErrorSink) -> Result<(), Bail> {
    let projections: IndexMap<FunctionId, Rc<RefCell<TirFunction>>> = flat
        .functions
        .iter()
        .filter(|function| holds_yield(&function.borrow()))
        .map(|function| (function_id(&function.borrow()), Rc::clone(function)))
        .collect();
    let framed = frames(flat, &projections);
    for (id, projection) in &projections {
        if !framed.contains_key(id) {
            split::return_at_yields(&mut projection.borrow_mut());
        }
    }
    if framed.is_empty() {
        return Ok(());
    }
    for function in &flat.functions {
        uses::finish_uses(
            &mut function.borrow_mut(),
            &framed,
            &flat.type_table,
            errors,
        )?;
    }
    for (id, framed) in &framed {
        let (frame, finish) =
            split::split(&mut projections[id].borrow_mut(), framed, &flat.type_table);
        flat.structs.push(frame);
        flat.functions.push(Rc::new(RefCell::new(finish)));
    }
    Ok(())
}

fn function_id(function: &TirFunction) -> FunctionId {
    FunctionId::free(&function.module_source, &function.name)
}

/// The projections that have work left past a `yield`, each with the frame it
/// returns. One that yields what another lends has that one to finish.
fn frames(
    flat: &FlatPackage,
    projections: &IndexMap<FunctionId, Rc<RefCell<TirFunction>>>,
) -> FramedIndex {
    let mut lends_through: IndexMap<FunctionId, IndexSet<FunctionId>> = IndexMap::default();
    let mut found: Vec<FunctionId> = Vec::new();
    for (id, projection) in projections {
        let projection = projection.borrow();
        if split::leaves_work(&projection, &flat.type_table.borrow()) {
            found.push(id.clone());
        }
        for lender in called_in_yields(&projection) {
            if projections.contains_key(&lender) {
                let through = lends_through.entry(lender).or_default();
                through.insert(id.clone());
            }
        }
    }
    let mut framed = FramedIndex::default();
    while let Some(id) = found.pop() {
        if framed.contains_key(&id) {
            continue;
        }
        found.extend(lends_through.get(&id).into_iter().flatten().cloned());
        let projection = projections[&id].borrow();
        let mut table = flat.type_table.borrow_mut();
        let def = StructDef::Anon(table.intern_synthetic_struct(
            projection.module_source.clone(),
            projection_frame_name(&projection.name),
        ));
        let entry = Framed {
            def,
            frame: table.make_struct(def),
            lent: projection.return_type,
            finish: FunctionRef {
                module_source: projection.module_source.clone(),
                name: projection_finish_name(&projection.name),
                template: None,
                monomorph_info: None,
                method_info: None,
            },
        };
        framed.insert(id, entry);
    }
    framed
}

fn holds_yield(function: &TirFunction) -> bool {
    struct Finder(bool);
    impl TirRefVisitor for Finder {
        fn visit_stmt(&mut self, stmt: &TirStmt) {
            match stmt.kind {
                TirStmtKind::Yield { .. } => self.0 = true,
                _ => self.walk_stmt(stmt),
            }
        }
    }
    let mut finder = Finder(false);
    walk_body(function.body.as_ref(), &mut finder);
    finder.0
}

/// The functions called in the places `function` yields.
fn called_in_yields(function: &TirFunction) -> IndexSet<FunctionId> {
    #[derive(Default)]
    struct Finder {
        in_yield: bool,
        called: IndexSet<FunctionId>,
    }
    impl TirRefVisitor for Finder {
        fn visit_stmt(&mut self, stmt: &TirStmt) {
            self.in_yield = matches!(stmt.kind, TirStmtKind::Yield { .. });
            self.walk_stmt(stmt);
            self.in_yield = false;
        }
        fn visit_expr(&mut self, expr: &TirExpr) {
            if self.in_yield
                && let TirExprKind::Call { func, .. } = &expr.kind
            {
                self.called.insert(func.function_id());
            }
            self.walk_expr(expr);
        }
    }
    let mut finder = Finder::default();
    walk_body(function.body.as_ref(), &mut finder);
    finder.called
}

fn walk_body(body: Option<&TirBlock>, visitor: &mut impl TirRefVisitor) {
    if let Some(body) = body {
        visitor.visit_block(body);
    }
}
