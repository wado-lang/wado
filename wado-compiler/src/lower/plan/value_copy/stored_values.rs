//! How evaluating an expression moves storage through a [`Graph`]: the reading
//! of TIR that [`super::points_to`], over the whole program, and
//! [`super::flow`], over one body, share. Each says what a local, a global, a
//! call and a pattern are in its own graph.

use super::last_use::collect_child_exprs;
use super::place::carries_storage;
use super::points_to::{Graph, Slot};
use crate::module_source::ModuleSource;
use crate::tir::{
    BuiltinDeclaration, ResolvedType, RetainInto, RetainSpec, ReturnConvention, TirBlock, TirExpr,
    TirExprKind, TirMatchArm, TirPattern, TirStmt, TirUnaryOp, TypeId,
};
use crate::type_table::TypeTable;

/// An evaluated operand: its value, and its own storage where it is a place.
pub(super) type Operand = (Option<u32>, Option<u32>);

pub(super) trait StoredValues {
    fn graph(&mut self) -> &mut Graph;

    fn type_table(&self) -> &TypeTable;

    /// Whether a value of type `ty` holds a handle to storage.
    fn holds_handle(&self, ty: TypeId) -> bool;

    /// The node whose set is every location code out of sight may reach.
    fn escape(&self) -> u32;

    /// The node naming the storage of the local `index`.
    fn local_place(&mut self, index: u32) -> u32;

    /// The node naming the storage of a global.
    fn global_place(&mut self, module: &ModuleSource, name: &str) -> u32;

    /// The node naming the location `loc` alone. Nothing else may flow into it.
    fn naming(&mut self, loc: u32) -> u32;

    /// The node holding what the locations in `reference`'s set hold. Nothing
    /// else may flow into it.
    fn held_by(&mut self, reference: u32) -> u32;

    /// Store what `from` names into what `into` names, as the body does.
    fn write(&mut self, into: u32, from: u32);

    /// The value of `expr`, or `None` where it names no storage.
    fn eval(&mut self, expr: &TirExpr) -> Option<u32>;

    fn stmt(&mut self, stmt: &TirStmt) -> Option<u32>;

    /// Bind `pattern` to the parts of `scrutinee`, evaluated to `operand`.
    fn bind_pattern(&mut self, pattern: &TirPattern, scrutinee: &TirExpr, operand: Operand);

    /// A node holding the union of `values`, `None` where there is nothing.
    fn join(&mut self, values: impl IntoIterator<Item = Option<u32>>) -> Option<u32> {
        let values: Vec<u32> = values.into_iter().flatten().collect();
        match values.as_slice() {
            [] => None,
            [one] => Some(*one),
            _ => {
                let node = self.graph().node();
                for v in values {
                    self.graph().copy(v, node);
                }
                Some(node)
            }
        }
    }

    fn deref(&mut self, reference: Option<u32>) -> Option<u32> {
        reference.map(|r| self.held_by(r))
    }

    /// The node whose set is the storage `expr` names, evaluating what it
    /// reads, or `None` for an expression no storage holds, which is then left
    /// unevaluated.
    fn place(&mut self, expr: &TirExpr) -> Option<u32> {
        match &expr.kind {
            TirExprKind::Local { index, .. } => Some(self.local_place(*index)),
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => Some(self.global_place(module_source, name)),
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => Some(self.referent(inner)),
            TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner } => self.projected(inner),
            TirExprKind::Index { expr: inner, index } => {
                let place = self.projected(inner)?;
                self.eval(index);
                Some(place)
            }
            _ => None,
        }
    }

    /// The storage a projection over `base` names: `base`'s own, or what it
    /// refers to where it is a reference read through.
    fn projected(&mut self, base: &TirExpr) -> Option<u32> {
        if self.type_table().is_spelled_reference(base.type_id) {
            Some(self.referent(base))
        } else {
            self.place(base)
        }
    }

    /// The storage the reference `reference` evaluates to names.
    fn referent(&mut self, reference: &TirExpr) -> u32 {
        self.eval(reference).unwrap_or_else(|| self.graph().node())
    }

    /// The storage a reference to, or an assignment to, `expr` names: its place,
    /// or a temporary holding its value, as `get().field = v` writes.
    fn place_or_temporary(&mut self, expr: &TirExpr) -> u32 {
        self.place(expr).unwrap_or_else(|| {
            let temp = self.graph().node();
            if let Some(value) = self.eval(expr) {
                self.graph().copy(value, temp);
            }
            self.naming(temp)
        })
    }

    /// Evaluate `expr` once: its value, and the storage it names where it is
    /// a place.
    fn operand(&mut self, expr: &TirExpr) -> Operand {
        let Some(place) = self.place(expr) else {
            return (self.eval(expr), None);
        };
        // A local's node holds its value already; reading it evaluates nothing.
        let value = if matches!(expr.kind, TirExprKind::Local { .. }) {
            self.eval(expr)
        } else {
            self.holds_handle(expr.type_id).then(|| self.held_by(place))
        };
        (value, Some(place))
    }

    fn block_value(&mut self, block: &TirBlock) -> Option<u32> {
        let mut tail = None;
        for stmt in &block.stmts {
            tail = self.stmt(stmt);
        }
        tail
    }

    fn if_value(
        &mut self,
        condition: &TirExpr,
        then_branch: &TirBlock,
        else_branch: Option<&TirBlock>,
    ) -> Option<u32> {
        self.eval(condition);
        let t = self.block_value(then_branch);
        let e = else_branch.and_then(|b| self.block_value(b));
        self.join([t, e])
    }

    fn match_value(&mut self, scrutinee: &TirExpr, arms: &[TirMatchArm]) -> Option<u32> {
        let operand = self.operand(scrutinee);
        let mut results = Vec::new();
        for arm in arms {
            self.bind_pattern(&arm.pattern, scrutinee, operand);
            if let Some(guard) = &arm.guard {
                self.eval(guard);
            }
            results.push(self.eval(&arm.body));
        }
        self.join(results)
    }

    /// The value of an expression that carries whatever its children do.
    fn children_value(&mut self, expr: &TirExpr) -> Option<u32> {
        let mut children = Vec::new();
        collect_child_exprs(expr, &mut children);
        let values: Vec<Option<u32>> = children.into_iter().map(|c| self.eval(c)).collect();
        self.join(values)
    }

    /// The result of a builtin whose arguments were handed over as `handed`,
    /// as its declaration states: it is part of the arguments it names, and
    /// each retained argument, or what it points to, lands where the
    /// declaration says.
    fn declared_result(
        &mut self,
        decl: &BuiltinDeclaration,
        args: &[&TirExpr],
        handed: &[Option<u32>],
    ) -> u32 {
        let result = self.graph().node();
        // A part of what a reference names is held there: a value read out of
        // it carries what that storage holds, a reference into it names it.
        if let Some(ReturnConvention::PartOf(params)) = &decl.returns {
            for &p in params {
                let Some(h) = handed[p] else { continue };
                if decl.reads_out_of(p) {
                    self.graph().load(h, result);
                } else {
                    self.graph().copy(h, result);
                }
            }
        }
        for spec in &decl.retains {
            let Some(source) = handed[spec.source] else {
                continue;
            };
            if !self.retains_storage(spec, args[spec.source].type_id) {
                continue;
            }
            let kept = if spec.elements {
                self.held_by(source)
            } else {
                source
            };
            let into: Vec<usize> = match spec.into {
                RetainInto::Result => {
                    self.graph().copy(kept, result);
                    Vec::new()
                }
                RetainInto::Param(p) => vec![p],
                RetainInto::Anywhere => {
                    let escape = self.escape();
                    self.graph().copy(kept, result);
                    self.graph().copy(kept, escape);
                    decl.mut_params.iter().copied().collect()
                }
            };
            for dst in into.into_iter().filter_map(|p| handed[p]) {
                self.write(dst, kept);
            }
        }
        result
    }

    /// Whether what `spec` retains out of an argument of type `source` names
    /// storage: anything but the elements of an array of plain values, which
    /// are copied and hold no handle.
    fn retains_storage(&self, spec: &RetainSpec<usize>, source: TypeId) -> bool {
        let tt = self.type_table();
        match (spec.elements, tt.get(tt.peel_spelled_refs(source))) {
            (true, ResolvedType::BuiltinArray(element)) => {
                carries_storage(*element, tt) || self.holds_handle(*element)
            }
            _ => true,
        }
    }
}

/// How a builtin takes the argument at `position`, as its declaration states.
pub(super) fn declared_slot(decl: &BuiltinDeclaration, position: usize) -> Slot {
    Slot {
        by_ref: decl.reference_params.contains(&position),
        writes: decl.mut_params.contains(&position),
    }
}
