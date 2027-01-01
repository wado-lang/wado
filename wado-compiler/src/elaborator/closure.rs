//! Annotation pass for closure expressions. It walks the body so its
//! `ModuleSemantics` lands, settles how the closure holds each variable the
//! body captured, projects the closure's `fn(…)` type for the caller's
//! typecheck, and records the [`super::sem::types::ClosureCaptureInfo`] reify
//! rebuilds from.

use crate::ModuleSource;
use crate::ast::{self, AstId, Expr};
use crate::compiler_host::CompilerHost;
use crate::effect_check::{OwnedEffectData, WalkInProgress, call_rows, closure_row};
use crate::tir::{EffectRef, EffectRows, ResolvedType, RowClosing, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::Elaborator;
use super::item::reaches_location;
use super::typecheck::LendHint;
use super::types::{FunctionContext, LendTaken, TypeError};
use super::tysys::TypeSystem;
use crate::elaborator::sem::types::{
    CaptureEntry, CaptureMode, ClosureCaptureInfo, ClosureLend, LendReason, site_params,
};

/// Expected function-type info extracted from an `expected_type` hint.
struct ExpectedFn {
    ty: TypeId,
    params: Vec<TypeId>,
    return_type: TypeId,
}

impl TypeSystem {
    fn extract_expected_fn(&self, expected_type: Option<TypeId>) -> Option<ExpectedFn> {
        let tid = expected_type?;
        let tt = self.type_table.borrow();
        // See through newtype layers so a closure assigned to a `type Handler =
        // fn(...)` newtype still gets its parameter types inferred from the
        // underlying fn signature. A parameter bounded `<F: fn(...)>` lends its
        // bound the parameter types, though no closure literal is ever an `F`.
        // A closure where a `&fn(...)` goes takes them too, so that its missing
        // `&` is all that is reported.
        match tt.get(tt.callable_head(tt.peel_refs(tid))) {
            ResolvedType::Function {
                params,
                return_type,
                ..
            } => Some(ExpectedFn {
                ty: tid,
                params: params.clone(),
                return_type: *return_type,
            }),
            _ => None,
        }
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Resolve a closure parameter's type, defaulting unannotated params to
    /// the expected-type's positional param when one is available.
    fn closure_param_type(
        &mut self,
        param: &ast::ClosureParam,
        index: usize,
        expected_type: Option<TypeId>,
        expected_fn: Option<&ExpectedFn>,
    ) -> TypeId {
        if let Some(ty) = &param.ty {
            return self.resolve_type(ty);
        }
        if let Some(ef) = expected_fn {
            if let Some(&t) = ef.params.get(index) {
                return t;
            }
            // The fn-type check passes an unknown parameter, so the arity is
            // reported here.
            let (expected, _) = self
                .tysys
                .type_table
                .borrow()
                .names_for_mismatch(ef.ty, ef.ty);
            let _ = self.emit(TypeError::TypeMismatch {
                expected,
                found: format!("a closure of {} or more parameters", index + 1),
                hint: LendHint::None,
                span: param.name_span,
            });
            return TypeTable::ERROR;
        }
        // What was expected is already reported, an unknown callee's argument
        // or an unresolved annotation.
        if expected_type == Some(TypeTable::ERROR) {
            return TypeTable::ERROR;
        }
        let _ = self.emit(TypeError::CannotInferType {
            message: format!(
                "cannot infer the type of closure parameter `{}`; annotate it",
                param.name
            ),
            span: param.name_span,
        });
        TypeTable::ERROR
    }

    /// Reject default parameter values on closures. Parser accepts the syntax
    /// for uniform recovery, but defaults cannot survive the fn-type erasure
    /// closures undergo, so they're rejected here.
    fn reject_closure_defaults(&self, closure: &ast::ClosureExpr) {
        for param in &closure.params {
            if let Some(default) = &param.default {
                let _ = self.emit(TypeError::DefaultInClosure {
                    param: param.name.clone(),
                    span: default.span(),
                });
            }
        }
    }

    pub(super) fn resolve_closure(
        &mut self,
        closure: &ast::ClosureExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        self.reject_closure_defaults(closure);
        // The open slot of `<F: fn(...)>`, wherever the closure meets it, lends
        // the closure its bound's signature.
        let signature_from =
            expected_type.map(|expected| self.open_fn_bound(expected).unwrap_or(expected));
        let expected_fn = self.tysys.extract_expected_fn(signature_from);

        // Walk params + body so their facts land on `ModuleSemantics`.
        let mut closure_ctx = FunctionContext::new_closure(TypeTable::UNKNOWN, ctx);
        // In a default that reads the site's location, its holder's site
        // parameters reach the closure only by capture.
        if reaches_location(&closure.body) {
            for (name, _) in site_params(&mut self.tysys.type_table.borrow_mut()) {
                let _ = closure_ctx.lookup_or_capture(name);
            }
        }

        let params: Vec<(String, TypeId)> = closure
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let type_id = self.closure_param_type(p, i, expected_type, expected_fn.as_ref());
                self.bind_local(
                    &mut closure_ctx,
                    p.id,
                    &p.name,
                    p.name_span,
                    p.is_mut,
                    type_id,
                );
                (p.name.clone(), type_id)
            })
            .collect();

        // An explicit `|params| -> Type ...` annotation is the authoritative
        // return type; otherwise fall back to the expected fn type from the
        // surrounding context (e.g. a `let f: fn(..) -> R = ..` binding).
        let declared_return = closure.return_type.as_ref().map(|ty| self.resolve_type(ty));
        // A bare type parameter belongs to the signature the call instantiates,
        // and the closure's body determines it: `fold(0, |acc, x| acc + x)`.
        let body_expected = declared_return.or_else(|| {
            expected_fn.as_ref().map(|ef| ef.return_type).filter(|&rt| {
                !matches!(
                    self.tysys.type_table.borrow().get(rt),
                    ResolvedType::TypeParam { .. }
                )
            })
        });
        // Seed the closure's return type before walking the body, so a `?`
        // operator in the body (which checks `ctx.return_type` for
        // Result/Option) resolves against the real return type instead of the
        // UNKNOWN placeholder. Symmetric to the same seeding in
        // `reify_closure`.
        if let Some(rt) = body_expected {
            closure_ctx.return_type = rt;
        }
        // A block body is a function body: its last statement is a
        // statement, its type comes from its `return`s or else from the type
        // its context expects, and it owes one on every path that does not
        // diverge. A single-expression body (`|c|
        // c.to_ascii_uppercase()`) is its value.
        let return_type = match &closure.body {
            ast::Expr::Block(block) => {
                self.resolve_block(block, &mut closure_ctx, None);
                // A closure body is its own label stack: a loop around the
                // closure binds no `break` / `continue` written inside it.
                self.validate_loop_jumps_ast(Some(block));
                let body_type = if self.ast_block_always_exits(block) {
                    TypeTable::NEVER
                } else {
                    TypeTable::UNIT
                };
                self.record_expression_type(closure.body.id(), body_type);
                let mut return_types = self.ast_return_types_in_block(block);
                self.settle_branch_holes(&mut return_types, None);
                let return_type = declared_return
                    .or(return_types.first().copied())
                    .or(self.settled_result_expectation(body_expected))
                    .unwrap_or(body_type);
                self.check_missing_return(return_type, block, closure.span);
                return_type
            }
            body => {
                let body_type = self.resolve_expr(body, &mut closure_ctx, body_expected);
                // A diverging body returns what its context expects, as a
                // block body's does: its type is not the closure's to settle.
                let diverged_into = body_expected.filter(|_| body_type == TypeTable::NEVER);
                declared_return.or(diverged_into).unwrap_or(body_type)
            }
        };

        // `&|…| …` lasts no longer than what it is written in.
        let only_lent = ctx.lend_site.is_some_and(|site| {
            site.expr == closure.id && matches!(site.taken, LendTaken::Ref | LendTaken::MutRef)
        });
        let (captures, lent) = self.settle_captures(&closure_ctx, ctx, only_lent);
        if let Some(lend) = &lent {
            self.check_lent(closure.id, closure.span, lend, ctx);
        }

        // The type the caller checks. Reify rebuilds an equivalent one from its
        // own facts. Its row is a variable, solved here to what the body
        // performs where every row the body reads is solved already, and by the
        // effect check otherwise.
        let param_types: Vec<TypeId> = params.iter().map(|(_, t)| *t).collect();
        let performed = self.closure_performs(closure);
        let site = RowClosing {
            span: closure.span,
            module: self.home_module(closure.id).source_path(),
        };
        let mut table = self.tysys.type_table.borrow_mut();
        let var = table.mint_effect_var();
        if let Some(performed) = performed {
            table.solve_effect_var(var.as_var().expect("a variable"), performed, site);
        }
        let row = vec![var];
        let func_type = table.make_function(param_types, return_type, row.clone());
        drop(table);

        // WEP 2026-05-26: the only signal reify needs
        // for the closure's capture analysis.
        self.record_closure_captures(
            closure.id,
            ClosureCaptureInfo {
                captures,
                lent,
                declared_return,
                return_type,
                effects: row,
            },
        );

        ctx.source_bindings.extend(closure_ctx.source_bindings);
        func_type
    }

    /// How the closure whose body `closure_ctx` walked holds each variable it
    /// captures, and what it is lent. `ctx`, the frame that makes the closure,
    /// captures and writes what it only reaches from a frame of its own.
    ///
    /// A closure that may outlast a lend copies what the lent name names. One
    /// that is itself `only_lent` cannot, and holds the lend.
    fn settle_captures(
        &self,
        closure_ctx: &FunctionContext,
        ctx: &mut FunctionContext,
        only_lent: bool,
    ) -> (Vec<CaptureEntry>, Option<ClosureLend>) {
        let affine_params = self.annotate_ctx.trait_ctx.affine_params();
        let mut lent: Option<ClosureLend> = None;
        let captures = closure_ctx
            .captured()
            .map(|(name, binding)| {
                let type_id = self.apply_infer_holes(binding.type_id);
                let is_affine = self.tysys.is_affine(type_id, &affine_params);
                let referent = self.tysys.type_table.borrow().referent(type_id);
                let names_copyable =
                    referent.is_some_and(|lent| !self.tysys.is_affine(lent, &affine_params));
                let mut table = self.tysys.type_table.borrow_mut();
                let reason = if closure_ctx.written_captures.contains(name) {
                    ctx.record_written(name);
                    Some(LendReason::Written)
                } else if is_affine {
                    Some(LendReason::Affine)
                } else if binding.lent.is_some() || table.is_lent_function(type_id) {
                    Some(LendReason::Lent)
                } else {
                    None
                };
                if let Some(reason) = reason
                    && lent
                        .as_ref()
                        .is_none_or(|strongest| strongest.reason < reason)
                {
                    lent = Some(ClosureLend {
                        variable: name.to_string(),
                        reason,
                    });
                }
                let mode = if reason.is_none() && names_copyable && !only_lent {
                    CaptureMode::CopiedLend
                } else if !binding.is_mut {
                    CaptureMode::Unchanging
                } else if reason == Some(LendReason::Written) || is_affine {
                    CaptureMode::Lent(table.make_mut_ref(type_id))
                } else {
                    CaptureMode::Copied
                };
                let reached = ctx.lookup_or_capture(name);
                assert!(
                    reached.is_some(),
                    "in {}: a closure made here captures `{name}`",
                    ctx.function_name
                );
                CaptureEntry {
                    name: name.to_string(),
                    type_id,
                    mode,
                }
            })
            .collect();
        (captures, lent)
    }

    /// What the closure literal `closure`, already resolved, is lent.
    pub(super) fn closure_lend(&self, closure: &ast::ClosureExpr) -> Option<ClosureLend> {
        self.sem
            .types
            .closure_captures
            .get(&closure.id)?
            .lent
            .clone()
    }

    /// Refuse to keep the closure `expr` is or names, which is lent `lend`:
    /// where it stands, it may only be called, lent, or bound as a literal.
    pub(super) fn check_lent(
        &self,
        expr: AstId,
        span: Span,
        lend: &ClosureLend,
        ctx: &FunctionContext,
    ) {
        let taken = ctx
            .lend_site
            .filter(|site| site.expr == expr)
            .map(|site| site.taken);
        let error = match taken {
            // The method may take its receiver by value.
            None | Some(LendTaken::Receiver) => TypeError::LentClosureKept {
                lend: lend.clone(),
                span,
            },
            Some(LendTaken::Ref) if lend.reason == LendReason::Written => {
                TypeError::WritingClosureLentShared {
                    variable: lend.variable.clone(),
                    span,
                }
            }
            Some(
                LendTaken::Bound
                | LendTaken::Called
                | LendTaken::Ref
                | LendTaken::MutRef
                | LendTaken::Replaced,
            ) => return,
        };
        let _ = self.emit(error);
    }

    /// What the body of `closure`, just walked, performs, where every row it
    /// reads is solved.
    fn closure_performs(&self, closure: &ast::ClosureExpr) -> Option<Vec<EffectRef>> {
        self.walk_effects_so_far(|facts, decls, module, solved| {
            closure_row(facts, decls, module, closure, solved)
        })?
    }

    /// Solve each variable the call `expr`, just resolved, carries out in its
    /// type, where every row it reads is solved: what reads it next, a bound
    /// among them, reads the row the effect check ends with.
    pub(super) fn solve_call_rows(&self, expr: &Expr) {
        let Some(solved) = self.walk_effects_so_far(|facts, decls, module, solved| {
            call_rows(facts, decls, module, expr, solved)
        }) else {
            return;
        };
        let site = RowClosing {
            span: expr.span(),
            module: self.home_module(expr.id()).source_path(),
        };
        let mut table = self.tysys.type_table.borrow_mut();
        for (var, row) in solved {
            table.solve_effect_var(var, row, site.clone());
        }
    }

    /// What `walk` answers over the facts elaborated so far and the rows solved
    /// so far. `None` before the effect declarations are indexed.
    fn walk_effects_so_far<R>(
        &self,
        walk: impl FnOnce(&WalkInProgress<'_>, &OwnedEffectData, &ModuleSource, &EffectRows) -> R,
    ) -> Option<R> {
        let decls = self.effect_decls.as_ref()?;
        let types = self.tysys.type_table.borrow();
        let facts = WalkInProgress {
            types: &types,
            sem: &self.sem,
            resolutions: &self.tysys.resolutions,
            cm_registry: &self.tysys.cm_interface_registry,
        };
        Some(walk(
            &facts,
            decls,
            &self.current_module_source,
            types.early_effect_rows(),
        ))
    }
}
