//! Compiles projections away once every call names its callee.
//!
//! A projection ends in `yield`, which lends a place to its caller and hands
//! control back to the statements past it once the caller's use of the place
//! ends. A call of one is spelled `*call`, the place it lends.
//!
//! - A projection with nothing left to do past its `yield` returns the
//!   reference it lends, and its call needs no more than any other. Where the
//!   reference is a copy anyway, it returns the value ([`by_value`]).
//! - Any other returns a frame: the reference, and what the rest of its body
//!   reads. The rest becomes a function of its own, its finish, which takes
//!   the frame ([`split`]). Each use of such a call runs the finish on every
//!   way out of it ([`uses`]).
//!
//! A projection writing `contract` clauses is its unchecked twin, which holds
//! the body. The checked function hands on what the twin returns.

mod by_value;
mod split;
mod uses;

use std::cell::RefCell;
use std::rc::Rc;

use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::{Bail, ErrorSink};
use crate::lower::plan::value_copy::reach::ClosureCaptures;
use crate::lower::plan::value_copy::register_type_templates;
use crate::name::{
    FunctionId, checked_function_name, projection_finish_name, projection_frame_name,
};
use crate::tir::{
    FunctionRef, LetStorage, StructDef, TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt,
    TirStmtKind, TypeId,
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

/// The projections that return a frame, by the function holding the body.
type FramedIndex = IndexMap<FunctionId, Framed>;

/// The function holding a projection's body, by its checked function's id.
type CheckedIndex = IndexMap<FunctionId, FunctionId>;

/// The name of a frame's field holding the reference lent.
const LENT_FIELD: &str = "lent";

pub fn expand_projections(flat: &mut FlatPackage, errors: &dyn ErrorSink) -> Result<(), Bail> {
    let projections: IndexMap<FunctionId, Rc<RefCell<TirFunction>>> = flat
        .functions
        .iter()
        .filter(|function| holds_yield(&function.borrow()))
        .map(|function| (function_id(&function.borrow()), Rc::clone(function)))
        .collect();
    let checked: CheckedIndex = projections
        .iter()
        .filter_map(|(id, projection)| {
            let projection = projection.borrow();
            let name = checked_function_name(&projection.name)?;
            Some((
                FunctionId::from_module_source(&projection.module_source, &name),
                id.clone(),
            ))
        })
        .collect();
    let framed = frames(flat, &projections, &checked);
    let mut by_value: IndexSet<FunctionId> = IndexSet::default();
    for (id, projection) in &projections {
        if framed.contains_key(id) {
            continue;
        }
        let mut projection = projection.borrow_mut();
        split::return_at_yields(&mut projection);
        if flat
            .type_table
            .borrow()
            .ref_holds_value(projection.return_type)
        {
            by_value.insert(id.clone());
        }
    }
    for (function, twin) in &checked {
        if by_value.contains(twin) {
            by_value.insert(function.clone());
        }
    }
    if !by_value.is_empty() {
        let table = flat.type_table.borrow();
        for function in &flat.functions {
            let mut function = function.borrow_mut();
            let id = function_id(&function);
            if let Some(body) = &mut function.body {
                by_value::read_calls(body, &by_value, &table);
            }
            if by_value.contains(&id) {
                by_value::return_values(&mut function, &table);
            }
        }
    }
    if framed.is_empty() {
        return Ok(());
    }
    // Whether a value keeps a borrow asks what its type holds.
    register_type_templates(flat);
    let captures = ClosureCaptures::collect(flat);
    for function in &flat.functions {
        let mut function = function.borrow_mut();
        let of = checked.get(&function_id(&function));
        let uses = uses::FramedCalls {
            framed: &framed,
            checked: &checked,
            captures: &captures,
        };
        match of.and_then(|twin| framed.get(twin)) {
            Some(own) => {
                let forward = take_forward(&mut function, own);
                uses::finish_uses(&mut function, uses, &flat.type_table, errors)?;
                let body = function.body.as_mut().expect("it held the forward");
                body.stmts.push(forward);
            }
            None => uses::finish_uses(&mut function, uses, &flat.type_table, errors)?,
        }
    }
    for (id, framed) in &framed {
        let (frame, finish) =
            split::split(&mut projections[id].borrow_mut(), framed, &flat.type_table);
        flat.structs.push(frame);
        flat.functions.push(Rc::new(RefCell::new(finish)));
    }
    Ok(())
}

/// Take the last statement of `function`, the checked function of the
/// projection `framed`: a `return` of the twin's call, whose frame it hands on.
fn take_forward(function: &mut TirFunction, framed: &Framed) -> TirStmt {
    function.return_type = framed.frame;
    let body = (function.body.as_mut()).expect("a checked function has a body");
    let mut forward = body.stmts.pop().expect("a checked function calls its twin");
    let TirStmtKind::Return { value: Some(call) } = &mut forward.kind else {
        unreachable!("a checked projection returns what its twin lends")
    };
    call.type_id = framed.frame;
    forward
}

fn function_id(function: &TirFunction) -> FunctionId {
    FunctionId::from_module_source(&function.module_source, &function.name)
}

/// The projections that have work left past a `yield`, each with the frame it
/// returns. One that yields what another lends has that one to finish.
fn frames(
    flat: &FlatPackage,
    projections: &IndexMap<FunctionId, Rc<RefCell<TirFunction>>>,
    checked: &CheckedIndex,
) -> FramedIndex {
    let mut lends_through: IndexMap<FunctionId, IndexSet<FunctionId>> = IndexMap::default();
    let mut found: Vec<FunctionId> = Vec::new();
    for (id, projection) in projections {
        let projection = projection.borrow();
        if split::leaves_work(&projection, &flat.type_table.borrow()) {
            found.push(id.clone());
        }
        for lender in called_in_yields(&projection) {
            let lender = checked.get(&lender).cloned().unwrap_or(lender);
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

fn bind_local(
    local_index: u32,
    name: String,
    value: TirExpr,
    is_mut: bool,
    storage: LetStorage,
) -> TirStmt {
    let (type_id, span) = (value.type_id, value.span);
    TirStmt::new(
        TirStmtKind::Let {
            name,
            local_index,
            is_mut,
            type_id,
            value: Some(value),
            storage,
        },
        span,
    )
}

fn walk_body(body: Option<&TirBlock>, visitor: &mut impl TirRefVisitor) {
    if let Some(body) = body {
        visitor.visit_block(body);
    }
}
