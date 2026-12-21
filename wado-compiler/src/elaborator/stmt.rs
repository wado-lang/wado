//! Statement resolution (let, return, if, loop, break, continue, etc.).

use std::rc::Rc;
use std::sync::Arc;

use crate::ast::{
    self, AstId, AstVisitor, Block, BreakStmt, Condition, ConditionElement, Expr, ExprStmt,
    ForOfStmt, ForStmt, IfExpr, Item, LetStmt, Literal, Pattern, ReturnKeyword, ReturnStmt, Stmt,
    TaskReturnStmt, Type, WhileStmt, walk_expr, walk_stmt,
};
use crate::compiler_host::CompilerHost;
use crate::elaborator::sig::AssocConstSig;
use crate::name::RefKind;
use crate::tir::{InstancePattern, ResolvedType, TirPattern, TypeId};
use crate::tir_visitor::remap_local_reads;
use crate::token::Span;
use crate::type_table::TypeTable;
use crate::unparse::{case_pattern_head, unparse_instance_pattern, unparse_pattern_source};

use super::held_mut_ref::Holder;
use super::method_call::MethodCallInput;
use super::method_lookup::REPLACE_ON_ASSIGN_TYPE;
use super::orchestration::{CircularNewtypes, refused_expanding};
use super::pending_selection::{ElementHome, Undecided};
use super::type_resolution::slot_type_ids;
use super::types::{BindingSite, FunctionContext, MustBind, TypeError};
use super::tysys::TypeSystem;
use super::util;
use super::{Elaborator, ForwardDefaults};
use crate::ast::{BinaryOp, RangeKind, StructPatternField};
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::elaborator::expr::MemberOwner;
use crate::elaborator::float_literal::FloatFormat;
use crate::elaborator::sem::types::{
    BodyFacts, DesugarKind, ForOfIndexWalk, ForOfIteratorInfo, ForOfStart, InPlaceWalk,
    OperatorDispatch,
};
use crate::elaborator::trait_env::written_type_source;
use crate::elaborator::trait_query::assoc_const_owner;
use crate::elaborator::types::{GenericNewtypeInfo, ImplMemberKind, ParamSlot, StructFieldInfo};
use crate::elaborator::util::reserve_float_pattern_locals;
use crate::name::{
    Receiver, constant_pattern_local_name, for_body_label, mangle_local_item_name, minted_name,
    namespace_member_alias, range_local_name,
};
use crate::primitive::PrimitiveType;
use crate::resolve::Resolutions;
use crate::source_place::Write;
use crate::symbol_notation::render;
use crate::tir::StructDef;
use crate::{hashmap, tir};

/// The traits a for-of walks a value by: an iterator walks itself, and an
/// affine collection `ForOf`, which `IntoIterator`'s unmarked impls do not
/// reach (WEP: Affine Types). Each with the method the walk calls first.
const WALK_TRAITS: [(CompilerItem, &str); 3] = [
    (CompilerItem::Iterator, "next"),
    (CompilerItem::IntoIterator, "into_iter"),
    (CompilerItem::ForOf, "start"),
];

/// Tracks the reference binding mode for match ergonomics.
/// When matching a reference-typed scrutinee, bindings inherit the reference kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RefBinding {
    None,
    Ref,
    MutRef,
}

/// Variables a pattern binds into the function context, as `(name,
/// local_index, type_id)` triples in declaration (pre-order). The body walk's
/// pattern resolvers return these instead of a `TirPattern`: reify
/// rebuilds the real pattern node independently, so the only thing the walk
/// must surface is the binding set (used by or-pattern validation).
type PatBindings = Vec<(String, u32, TypeId)>;

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Walk a block: resolve each statement and manage the lexical scope.
    /// `expected_type` reaches the trailing statement so its coercion fact lands.
    pub(super) fn resolve_block(
        &mut self,
        block: &Block,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) {
        self.resolve_block_with_position(block, ctx, expected_type, false);
    }

    /// Resolve a block whose value is consumed (the block is in expression
    /// position: an `Expr::Block`, an `if`/`match` arm, a labeled-block
    /// expression). The trailing `match`/`if`/labeled-block is resolved as a
    /// value even without an `expected_type`, so it keeps its arm-agreed type
    /// instead of being pinned to `Unit` by `resolve_stmt`.
    pub(super) fn resolve_block_value(
        &mut self,
        block: &Block,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) {
        self.resolve_block_with_position(block, ctx, expected_type, true);
    }

    pub(super) fn resolve_block_with_position(
        &mut self,
        block: &Block,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
        tail_value: bool,
    ) {
        let ctx = &mut ctx.enter_scope();
        let items = self.sem.decls.fn_local_items.clone();
        util::replaced(
            self,
            |elaborator| &mut elaborator.sem.decls.fn_local_items,
            items,
            |this| this.resolve_block_stmts(block, ctx, expected_type, tail_value),
        );
    }

    fn resolve_block_stmts(
        &mut self,
        block: &Block,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
        tail_value: bool,
    ) {
        self.hoist_local_items(block);
        let len = block.stmts.len();
        for (i, s) in block.stmts.iter().enumerate() {
            // The trailing statement is resolved in value position when the
            // block's value is consumed — either an `expected_type` flows in
            // (for coercion) or the block itself sits in expression position
            // (`tail_value`). A bare `match`/`if` tail then keeps its
            // arm-agreed value type instead of `resolve_stmt` pinning it to
            // `Unit` (which only suits a discarded statement-position match).
            if (expected_type.is_some() || tail_value) && i == len - 1 {
                if let Stmt::Expr(expr_stmt) = s {
                    self.resolve_expr(&expr_stmt.expr, ctx, expected_type);
                    continue;
                }
                // Neither goes through the `resolve_expr` wrapper, so each
                // records its type for `ast_block_result_type` to read.
                if let Stmt::If(if_stmt) = s {
                    let ty = self.resolve_if_expr(if_stmt, ctx, expected_type);
                    self.record_expression_type(if_stmt.id, ty);
                    continue;
                }
                if let Stmt::Match(match_expr) = s {
                    let ty = self.resolve_match_expr(match_expr, ctx, expected_type);
                    self.record_expression_type(match_expr.id, ty);
                    continue;
                }
                if let Stmt::LabeledBlock(labeled_block) = s {
                    self.resolve_labeled_block_with_expected(
                        labeled_block,
                        ctx,
                        expected_type,
                        tail_value,
                    );
                    continue;
                }
            }
            self.resolve_stmt(s, ctx);
        }
    }

    /// Bring a block's local items into scope ahead of its statements.
    fn hoist_local_items(&mut self, block: &Block) {
        let items: Vec<&ast::Item> = block
            .stmts
            .iter()
            .filter_map(|s| match s {
                Stmt::Item(item) => Some(&**item),
                _ => None,
            })
            .collect();
        let circular = CircularNewtypes::of(items.iter().copied(), &self.tysys.resolutions);
        if !circular.members.is_empty() {
            Rc::make_mut(&mut self.tysys.data)
                .circular_newtypes
                .extend(circular.members);
        }
        for (_, error) in circular.errors {
            let _ = self.emit(error);
        }
        // A local may name one declared after it, or itself, so what the
        // types owe is asked once every local is stated to the solver.
        let ((), held) = self.holding_bounds(|this| this.resolve_local_items(&items));
        let defs: Vec<DefId> = items
            .iter()
            .filter(|item| matches!(item, ast::Item::Struct(_) | ast::Item::Newtype(_)))
            .map(|item| self.tysys.def_at(item.id()))
            .collect();
        // What the rest of the walk asks of them, whether one is affine say,
        // reads the program's tables, which a publish copies while shared.
        if !defs.is_empty() {
            Rc::make_mut(&mut self.tysys.data).publish(&self.sem.decls.local, &defs);
            self.sem.decls.fn_local_defs.extend(&defs);
            let expanding = self.tysys.expanding_decls(|def| defs.contains(&def));
            let refused = refused_expanding(items.iter().copied(), &expanding, |id| {
                self.tysys.def_at(id)
            });
            for (def, error) in refused {
                Rc::make_mut(&mut self.tysys.data).refuse_members(def);
                self.sem.decls.local.refuse_members(def);
                let _ = self.emit(error);
            }
        }
        if self.tysys.solver_built {
            // Taken out of the table, which every clone of the type system
            // shares, the solver extends in place rather than as a copy.
            let mut solver = self
                .tysys
                .type_table
                .borrow_mut()
                .take_solver()
                .expect("the table holds the built solver");
            Arc::make_mut(&mut solver).state_local(&self.tysys, &self.sem.decls.local, &defs);
            self.tysys.type_table.borrow_mut().set_solver(solver);
        }
        self.release_bounds(held);
        // A default is an expression over the whole block's types, so it waits
        // for every local's fields and for the solver to know them.
        for item in &items {
            if let ast::Item::Struct(struct_decl) = item {
                self.resolve_local_field_defaults(struct_decl);
            }
        }
    }

    fn resolve_local_field_defaults(&mut self, struct_decl: &ast::StructDecl) {
        let def = self.tysys.def_at(struct_decl.id);
        let field_types: Vec<TypeId> = self.sem.decls.local.struct_fields[&def]
            .fields
            .iter()
            .map(|(_, type_id, _)| *type_id)
            .collect();
        self.enter_decl_params_scope(def, &struct_decl.type_params)
            .resolve_field_defaults(struct_decl, &field_types);
    }

    /// Structs, then newtypes to a fixpoint (a base may name a later one),
    /// then struct fields.
    fn resolve_local_items(&mut self, items: &[&ast::Item]) {
        for item in items {
            if let ast::Item::Struct(struct_decl) = item {
                self.declare_local_struct(struct_decl);
            }
        }
        let mut pending: Vec<&ast::Newtype> = items
            .iter()
            .filter_map(|item| match item {
                ast::Item::Newtype(newtype_decl) => Some(newtype_decl),
                _ => None,
            })
            .collect();
        while !pending.is_empty() {
            let before = pending.len();
            pending.retain(|newtype_decl| !self.resolve_local_newtype(newtype_decl));
            if pending.len() == before {
                break;
            }
        }
        for item in items {
            self.resolve_local_item(item);
        }
    }

    /// Resolve a statement for its facts. Reify rebuilds the `TirStmt`(s)
    /// from the AST; desugared constructs that expand to multiple statements
    /// record their `DesugarKind` tag here.
    pub(super) fn resolve_stmt(&mut self, stmt: &Stmt, ctx: &mut FunctionContext) {
        self.in_statement(stmt.span(), |this| this.resolve_stmt_kind(stmt, ctx));
    }

    /// Walk `walk` as the statement at `span`, whose reports absorb the
    /// variables it mints and none minted outside it.
    pub(super) fn in_statement<R>(&mut self, span: Span, walk: impl FnOnce(&mut Self) -> R) -> R {
        let outer = self.infer_holes.statement.replace(span);
        let walked = walk(self);
        self.infer_holes.statement = outer;
        walked
    }

    fn resolve_stmt_kind(&mut self, stmt: &Stmt, ctx: &mut FunctionContext) {
        match stmt {
            Stmt::Let(let_stmt) => self.resolve_let(let_stmt, ctx),
            Stmt::Expr(expr_stmt) => self.resolve_expr_stmt(expr_stmt, ctx),
            Stmt::Return(ret_stmt) => self.resolve_return(ret_stmt, ctx),
            Stmt::TaskReturn(tr_stmt) => self.resolve_task_return(tr_stmt, ctx),
            Stmt::If(if_stmt) => self.resolve_if_stmt(if_stmt, ctx),
            Stmt::While(while_stmt) => self.resolve_while(while_stmt, ctx),
            Stmt::For(for_stmt) => self.resolve_for(for_stmt, ctx),
            Stmt::ForOf(for_of) => self.resolve_for_of(for_of, ctx),
            Stmt::Loop(loop_stmt) => self.resolve_block(&loop_stmt.body, ctx, None),
            Stmt::Match(match_expr) => {
                // A `match` in statement position discards its result, so pin
                // the expected type to `Unit` (the WIR builder drops each arm
                // body's value). Record the resolved type explicitly because
                // `resolve_match_expr` does not go through the `resolve_expr`
                // wrapper.
                let ty = self.resolve_match_expr(match_expr, ctx, Some(TypeTable::UNIT));
                self.record_expression_type(match_expr.id, ty);
            }
            Stmt::Break(break_stmt) => self.resolve_break(break_stmt, ctx),
            Stmt::Continue(_) => {}
            Stmt::Assert(a) => self.desugar_assert(a, ctx),
            Stmt::LabeledBlock(labeled_block) => self.resolve_labeled_block(labeled_block, ctx),
            // Already resolved ahead of the block's statements.
            Stmt::Item(_) => {}
            // Parser error-recovery placeholder: the syntax error was already
            // reported, so there is nothing to record.
            Stmt::Error(_) => {}
        }
    }

    /// Resolve a `Stmt::Item` — a declaration inside a function body, scoped to
    /// the block that writes it. A struct or newtype is minted under a mangled
    /// `{name}@{AstId}` so sibling blocks cannot collide in the module's shared
    /// tables. The other kinds are parsed but not resolved, having no
    /// per-`AstId` fact for reify.
    fn resolve_local_item(&mut self, item: &ast::Item) {
        ForwardDefaults(self).visit_item(item);
        match item {
            ast::Item::Struct(struct_decl) => self.resolve_local_struct(struct_decl),
            // `hoist_local_items` resolved these ahead of the struct fields.
            ast::Item::Newtype(_) => {}
            // Parsed but not yet resolved — see the doc comment on
            // `resolve_local_item` above.
            ast::Item::Enum(_)
            | ast::Item::Variant(_)
            | ast::Item::Flags(_)
            | ast::Item::Impl(_)
            | ast::Item::Trait(_) => {}
            // `at_local_item_start` never recognizes these at block
            // position, so `parse_item` never produces one here — except
            // `Error`, which parse-error recovery can still surface (see
            // `Stmt::Error` handling in `resolve_stmt`, already a no-op).
            // Listed explicitly (no wildcard) so a future `Item` variant
            // forces a decision here instead of silently no-op'ing.
            ast::Item::Use(_)
            | ast::Item::Function(_)
            | ast::Item::Interface(_)
            | ast::Item::TupleTypeDecl(_)
            | ast::Item::BuiltinTypeDecl(_)
            | ast::Item::Resource(_)
            | ast::Item::World(_)
            | ast::Item::Test(_)
            | ast::Item::Global(_)
            | ast::Item::Error(_) => {}
        }
    }

    /// Give a local struct its identity before any of its block's
    /// declarations are resolved, so a type may name one written later.
    fn declare_local_struct(&mut self, struct_decl: &ast::StructDecl) {
        let def = self.tysys.def_at(struct_decl.id);
        if struct_decl.is_affine {
            self.tysys.type_table.borrow_mut().mark_affine_decl(def);
        }
        // Mirrors `intern_all_decl_types`'s "base entry" for a module-level
        // generic struct: its usage sites mint separate instance
        // TypeIds, and this one exists so `type_id_of_decl` has something to
        // find. The head is the declaration, not the `Foo@AstId` storage
        // spelling, which names none.
        let type_id = self
            .tysys
            .type_table
            .borrow_mut()
            .make_struct(StructDef::Decl(def));
        self.tysys
            .type_table
            .borrow_mut()
            .register_decl_type(struct_decl.id, type_id);
        let mangled_name = mangle_local_item_name(&struct_decl.name, struct_decl.id);
        self.sem
            .decls
            .fn_local_items
            .insert(struct_decl.name.clone(), def);
        // The type parameters are final already — read off the AST, not
        // resolved — so only the fields are left for `resolve_local_struct`.
        let type_param_type_ids = slot_type_ids(
            def,
            &ParamSlot::list(&struct_decl.type_params),
            &mut self.tysys.type_table.borrow_mut(),
        );
        self.sem.decls.local.struct_fields.insert(
            def,
            StructFieldInfo {
                name: mangled_name,
                // The declaring file, not the walk's: a trait default body is
                // walked standing in each inheriting impl's module.
                ..StructFieldInfo::of_decl(
                    self.tysys.resolutions.defs().module(def).clone(),
                    struct_decl,
                    Vec::new(),
                    type_param_type_ids,
                )
            },
        );
    }

    fn resolve_local_struct(&mut self, struct_decl: &ast::StructDecl) {
        let def = self.tysys.def_at(struct_decl.id);
        let mut scope = self.enter_decl_params_scope(def, &struct_decl.type_params);
        let fields: Vec<_> = struct_decl
            .fields
            .iter()
            .map(|field| {
                let mut type_id = scope.resolve_struct_field(field);
                let outer = scope
                    .tysys
                    .type_table
                    .borrow()
                    .reaches_foreign_param(type_id, def);
                if outer {
                    let field_type = scope.tysys.type_table.borrow().name(type_id);
                    let _ = scope.emit(TypeError::LocalStructOuterParam {
                        struct_name: struct_decl.name.clone(),
                        field: field.name.clone(),
                        field_type,
                        span: field.span,
                    });
                    type_id = TypeTable::ERROR;
                }
                (field.name.clone(), type_id, field.visibility)
            })
            .collect();

        let type_params = scope.project_type_params(&struct_decl.type_params);
        drop(scope);

        self.sem
            .types
            .decl_type_params
            .insert(struct_decl.id, type_params);

        self.sem
            .decls
            .local
            .struct_fields
            .get_mut(&def)
            .expect("`declare_local_struct` ran over this block first")
            .fields = fields;
    }

    /// Report what a signature's written types cannot mean.
    pub(super) fn reject_signature_annotations(
        &mut self,
        params: &[ast::Param],
        return_type: Option<&ast::Type>,
    ) {
        for param in params {
            self.reject_written_annotation(&param.ty);
        }
        if let Some(ty) = return_type {
            self.reject_written_annotation(ty);
        }
    }

    /// Report what a written type cannot mean: a name no declaration answers,
    /// then a `..X` naming something that is not a pack.
    pub(super) fn reject_written_annotation(&mut self, ty: &ast::Type) {
        self.reject_unresolved_annotation(ty);
        self.reject_non_pack_spreads(ty);
    }

    /// Report every `..X` in a written type whose `X` no type parameter list
    /// declares a pack.
    pub(super) fn reject_non_pack_spreads(&self, ty: &ast::Type) {
        let bad: Vec<(String, Span)> = ty
            .pack_spreads()
            .into_iter()
            .filter(|spread| {
                let spreads_pack = self
                    .binder_at(spread.id, &spread.name)
                    .is_some_and(|binder| self.tysys.type_table.borrow().is_type_pack(binder));
                !spreads_pack && self.repeat_pack_at(spread.id, &spread.name).is_none()
            })
            .map(|spread| (spread.name.clone(), spread.span))
            .collect();
        for (name, span) in bad {
            let _ = self.emit(TypeError::SpreadOfNonPack { name, span });
        }
    }

    /// Report a written type position naming a type no declaration answers
    /// here, and say whether it did. Unlike a bound or a signature it names no
    /// type parameter it does not already have in scope, so the site's answer
    /// is decisive.
    pub(super) fn reject_unresolved_annotation(&mut self, ty: &ast::Type) -> bool {
        !self.logger.has_errors() && self.reject_unresolved_heads(ty)
    }

    /// [`Self::reject_unresolved_annotation`] over each of a turbofish's
    /// arguments, which name types as an annotation does. Each is reported
    /// whatever was reported before, as the call's own resolution reaches it.
    pub(super) fn reject_unresolved_args(&mut self, args: &[ast::Type]) {
        for arg in args {
            self.reject_unresolved_heads(arg);
        }
    }

    /// Report each head of `ty` naming no type here, and say whether one did.
    fn reject_unresolved_heads(&mut self, ty: &ast::Type) -> bool {
        let mut reported = false;
        self.walk_type_heads(ty, &mut |scope, id, name, span, has_args| {
            if name == "Self" || scope.binder_at(id, name).is_some() {
                return false;
            }
            if scope.reject_non_type_decl(id, name, span) {
                reported = true;
                return true;
            }
            if scope.decl_key_at(Some(id)).is_some() {
                return false;
            }
            // A bare name has tiers the module scope does not hold, `Self` and
            // the frame's parameters among them. A head carrying arguments has none.
            if !has_args && scope.resolve_named_type(id, name, span, false) != TypeTable::UNKNOWN {
                return false;
            }
            let _ = scope.emit(TypeError::UnknownType {
                name: name.to_string(),
                span,
            });
            reported = true;
            true
        });
        reported
    }

    /// Resolve a local newtype, reporting whether its base came out known.
    ///
    /// An unknown base registers nothing: a newtype registered against
    /// `UNKNOWN` is indistinguishable from a real one, and the next round of
    /// the caller's fixpoint would bind a dependent to it and keep it.
    fn resolve_local_newtype(&mut self, newtype_decl: &ast::Newtype) -> bool {
        // A generic one names no single type: each instantiation resolves the
        // base AST with its arguments substituted, so what is recorded is the
        // declaration — the same entry a module-level generic newtype makes.
        let def = self.tysys.def_at(newtype_decl.id);
        let base = self.tysys.data.newtype_base(def, newtype_decl);
        if !newtype_decl.type_params.is_empty() {
            self.sem
                .decls
                .local
                .generic_newtypes
                .insert(def, GenericNewtypeInfo::of_decl(newtype_decl, base));
            self.sem
                .decls
                .fn_local_items
                .insert(newtype_decl.name.clone(), def);
            return true;
        }
        let base_type_id = self.resolve_type(&base);
        if base_type_id == TypeTable::UNKNOWN {
            return false;
        }
        self.sem.decls.local.declare_newtype(
            &self.tysys.type_table,
            def,
            newtype_decl.id,
            base_type_id,
        );
        self.sem
            .decls
            .fn_local_items
            .insert(newtype_decl.name.clone(), def);
        true
    }

    pub(super) fn resolve_labeled_block(
        &mut self,
        labeled_block: &ast::LabeledBlockStmt,
        ctx: &mut FunctionContext,
    ) {
        self.resolve_labeled_block_with_expected(labeled_block, ctx, None, false);
    }

    fn resolve_labeled_block_with_expected(
        &mut self,
        labeled_block: &ast::LabeledBlockStmt,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
        tail_value: bool,
    ) {
        // A stmt-position block yields no value, but it is still a break
        // target: its frame keeps an inner `break LABEL` from landing on an
        // outer block expression reusing the name. Its collected types are
        // dropped with the block's value.
        self.resolve_block_with_position(
            &labeled_block.block,
            &mut ctx.enter_labeled_block(labeled_block.label.clone(), expected_type),
            expected_type,
            tail_value,
        );
    }

    pub(super) fn resolve_let(&mut self, let_stmt: &LetStmt, ctx: &mut FunctionContext) {
        self.resolve_let_annotated(let_stmt, ctx);
    }

    fn resolve_let_annotated(&mut self, let_stmt: &LetStmt, ctx: &mut FunctionContext) {
        // Handle uninitialized declaration: `let x: T;` (no initializer)
        if let_stmt.value.is_none() {
            self.resolve_uninit_let(let_stmt, ctx);
            return;
        }

        // From here on `value` is guaranteed to be Some.
        let ast_value = let_stmt.value.as_ref().unwrap();

        // Check for tuple literal to array coercion when type annotation is present
        let (value_type, type_id) = if let Some(annotated_type) = &let_stmt.ty {
            let target_type = self.with_writable_holes(|e| e.resolve_type(annotated_type));
            self.reject_unresolved_annotation(annotated_type);
            // Publish the resolved whole-pattern annotation so reify reads it
            // instead of re-running `resolve_type` against the AST.
            let key = let_stmt.id;
            self.sem.types.let_annotated_types.insert(key, target_type);

            // Special case: tuple literal with Tuple type annotation. A literal
            // with spread elements (`[..F::method()]`) needs the general
            // `resolve_tuple_literal` path, which expands each spread; the
            // element-wise fast path below would resolve a bare `Spread` and ICE.
            let has_spread = matches!(ast_value, ast::Expr::TupleLiteral(t)
                if t.elements.iter().any(|e| matches!(e, ast::Expr::Spread(..))));
            if let ast::Expr::TupleLiteral(tuple_lit) = ast_value
                && !has_spread
            {
                {
                    let tuple_elems = self.tysys.type_table.borrow().as_tuple(target_type);
                    if let Some(expected_elem_types) = tuple_elems {
                        for (i, elem) in tuple_lit.elements.iter().enumerate() {
                            let expected = expected_elem_types.get(i).copied();
                            let resolved = self.resolve_expr(elem, ctx, expected);
                            if let Some(expected_type) = expected {
                                self.typecheck_value(elem, resolved, expected_type);
                            }
                        }

                        // Also check length mismatch
                        if tuple_lit.elements.len() != expected_elem_types.len() {
                            let _ = self.emit(TypeError::PatternTypeMismatch {
                                expected: format!(
                                    "tuple with {} elements",
                                    expected_elem_types.len()
                                ),
                                found: format!("tuple with {} elements", tuple_lit.elements.len()),
                                span: ast_value.span(),
                            });
                        }

                        (target_type, target_type)
                    } else {
                        let value_type = self.resolve_expr(ast_value, ctx, Some(target_type));
                        (value_type, target_type)
                    }
                }
            } else if let ast::Expr::StructLiteral(struct_lit) = ast_value {
                // Handle implicit struct literal: let p: Point = { x: 1, y: 2 }
                if struct_lit.name.is_none() {
                    // `resolve_expr` decides what an unnamed literal against a
                    // declared struct means. Deciding it a second time here is
                    // how the two spellings came to check different things.
                    let is_struct = matches!(
                        self.tysys.type_table.borrow().get(target_type),
                        ResolvedType::Struct { .. }
                    );
                    if is_struct || self.implicit_struct_target(Some(target_type)).is_some() {
                        (
                            self.resolve_expr(ast_value, ctx, Some(target_type)),
                            target_type,
                        )
                    } else if let Some(coerced) = self
                        .try_coerce_composite_newtype(ast_value, ctx, target_type)
                        .or_else(|| self.try_coerce_struct_to_map(ast_value, ctx, target_type))
                    {
                        (coerced, target_type)
                    } else {
                        self.report_if_not_a_map_target(target_type, struct_lit.span);
                        let value_type = self.resolve_expr(ast_value, ctx, None);
                        (value_type, target_type)
                    }
                } else {
                    // Named struct literal - resolve normally
                    let value_type = self.resolve_expr(ast_value, ctx, Some(target_type));
                    (value_type, target_type)
                }
            } else {
                // Use expected type for numeric literal coercion
                let value_type = self.resolve_expr(ast_value, ctx, Some(target_type));
                (value_type, target_type)
            }
        } else {
            let value_type = self.resolve_expr(ast_value, ctx, None);
            (value_type, value_type)
        };

        // A `let … else` checks its annotation as the type pattern it is.
        if let Some(else_block) = &let_stmt.else_block {
            self.resolve_let_else(let_stmt, value_type, else_block, ctx);
            return;
        }

        if let_stmt.ty.is_some() {
            if self
                .tysys
                .type_table
                .borrow()
                .is_resource_narrowing(value_type, type_id)
            {
                self.reject_refutable_narrowing(
                    value_type,
                    type_id,
                    let_stmt.name_span,
                    BindingSite::Let,
                );
            } else {
                self.typecheck_value(ast_value, value_type, type_id);
            }
        }

        self.resolve_let_pattern(
            &let_stmt.pattern,
            type_id,
            let_stmt.is_mut,
            let_stmt.span,
            BindingSite::Let,
            ctx,
        );
    }

    /// Resolve a `let PAT = EXPR else { ... }` statement. The else block is
    /// resolved in its own scope (it must not see the pattern bindings) and
    /// must diverge; the refutable pattern's bindings then enter `ctx` so the
    /// rest of the enclosing block can use them.
    fn resolve_let_else(
        &mut self,
        let_stmt: &LetStmt,
        scrutinee_type: TypeId,
        else_block: &Block,
        ctx: &mut FunctionContext,
    ) {
        self.resolve_block(else_block, ctx, None);
        if !self.ast_block_always_exits(else_block) {
            let _ = self.emit(TypeError::LetElseMustDiverge {
                span: else_block.span,
            });
        }
        let pattern = let_stmt.else_pattern();
        let first = ctx.local_count();
        let bindings = self.resolve_if_pattern(&pattern, scrutinee_type, ctx, let_stmt.span);
        if let_stmt.is_mut {
            ctx.make_mutable(&bindings);
        }
        ctx.twin_locals(first);
        if self.let_else_pattern_is_irrefutable(&pattern, scrutinee_type) {
            let _ = self.emit(TypeError::InvalidPattern {
                message: "irrefutable pattern in `let ... else`: the else block can never run; \
                          use a plain `let` instead"
                    .to_string(),
                span: let_stmt.name_span,
            });
        }
    }

    /// Whether a resolved `let ... else` pattern is definitely irrefutable
    /// (always binds), which would make its else block unreachable.
    /// Conservative: only the unambiguous top-level binding forms are flagged,
    /// so a refutable pattern is never wrongly rejected.
    fn let_else_pattern_is_irrefutable(
        &mut self,
        pattern: &Pattern,
        scrutinee_type: TypeId,
    ) -> bool {
        match pattern {
            Pattern::Wildcard | Pattern::Ident { .. } | Pattern::MutIdent { .. } => true,
            Pattern::Typed { pattern, ty, .. } => {
                let target = self.resolve_type(ty);
                !self
                    .tysys
                    .type_table
                    .borrow()
                    .is_resource_narrowing(scrutinee_type, target)
                    && self.let_else_pattern_is_irrefutable(pattern, target)
            }
            // Destructuring may hold refutable sub-patterns; the rest are
            // refutable outright (or a parser-recovery placeholder). Never flag.
            Pattern::Tuple(..)
            | Pattern::Struct { .. }
            | Pattern::Literal { .. }
            | Pattern::Variant { .. }
            | Pattern::Or(_)
            | Pattern::Range { .. }
            | Pattern::Equal { .. }
            | Pattern::Error(_) => false,
        }
    }

    /// Report a tuple pattern naming more elements than the tuple holds, or,
    /// without `..`, fewer. Answers whether the arity fits.
    fn check_tuple_pattern_arity(
        &self,
        written: usize,
        has_rest: bool,
        held: usize,
        span: Span,
    ) -> bool {
        let [expected, found] = if has_rest && written > held {
            [
                format!("tuple with at least {written} elements"),
                format!("tuple with {held} elements"),
            ]
        } else if !has_rest && written != held {
            [
                format!("tuple with {held} elements"),
                format!("pattern with {written} elements"),
            ]
        } else {
            return true;
        };
        let _ = self.emit(TypeError::PatternTypeMismatch {
            expected,
            found,
            span,
        });
        false
    }

    /// The type each element of a tuple pattern matches against `held`,
    /// reporting an arity that does not fit. Only the elements ahead of a
    /// variadic pack have a fixed position, so a pattern over one stops there
    /// with `..`.
    fn tuple_pattern_element_types(
        &self,
        written: usize,
        has_rest: bool,
        held: &[TypeId],
        span: Span,
    ) -> Vec<TypeId> {
        let pack_at = {
            let table = self.tysys.type_table.borrow();
            held.iter().position(|&t| table.is_type_pack(t))
        };
        let fixed = if let Some(pack_at) = pack_at {
            if !has_rest || written > pack_at {
                let _ = self.emit(TypeError::PatternTypeMismatch {
                    expected: format!(
                        "`..` after at most {pack_at} elements, since a variadic pack follows them"
                    ),
                    found: format!("pattern with {written} elements"),
                    span,
                });
            }
            &held[..pack_at]
        } else {
            self.check_tuple_pattern_arity(written, has_rest, held.len(), span);
            held
        };
        (0..written)
            .map(|i| fixed.get(i).copied().unwrap_or(TypeTable::UNKNOWN))
            .collect()
    }

    /// Report the fields a struct pattern without `..` leaves out.
    fn check_struct_pattern_complete(
        &self,
        head: StructDef,
        fields: &[StructPatternField],
        span: Span,
    ) {
        let Some(struct_info) = self.lookup_struct_fields_of(head) else {
            return;
        };
        let missing: Vec<_> = struct_info
            .fields
            .iter()
            .filter(|(name, _, _)| !fields.iter().any(|f| f.field_name == *name))
            .map(|(name, _, _)| name.clone())
            .collect();
        if !missing.is_empty() {
            let _ = self.emit(TypeError::PatternTypeMismatch {
                expected: format!(
                    "all fields (missing: {}), or use `..` to ignore remaining fields",
                    missing.join(", ")
                ),
                found: format!(
                    "pattern with {} of {} fields",
                    fields.len(),
                    struct_info.fields.len()
                ),
                span,
            });
        }
    }

    /// Resolve an uninitialized let declaration, `let x: T;`, whose use before
    /// assignment the bind phase has already ruled out.
    fn resolve_uninit_let(&mut self, let_stmt: &LetStmt, ctx: &mut FunctionContext) {
        let annotated_type = let_stmt
            .ty
            .as_ref()
            .expect("parser ensures type annotation for uninit let");
        let type_id = self.with_writable_holes(|e| e.resolve_type(annotated_type));
        self.reject_unresolved_annotation(annotated_type);
        match (&let_stmt.pattern, let_stmt.pattern.as_name()) {
            (_, Some(n)) => {
                self.refuse_held_mut_ref(type_id, Holder::Held("a variable"), n.span);
                self.bind_local(
                    ctx,
                    n.id,
                    n.name,
                    n.span,
                    let_stmt.is_mut || n.is_mut,
                    type_id,
                );
            }
            (Pattern::Wildcard, None) => {}
            _ => {
                let _ = self.emit(TypeError::InvalidPattern {
                    message: "an uninitialized `let` declares a single name; \
                              destructure where the value is given"
                        .to_string(),
                    span: let_stmt.name_span,
                });
            }
        }
    }

    /// Check the binding of a walk over a type pack, a `for` or a tuple
    /// comprehension: a name, `_`, or a tuple of them as long as the element.
    pub(super) fn check_pack_binding(
        &self,
        binding: &Pattern,
        binding_type: TypeId,
        span: Span,
    ) -> bool {
        let parts = match binding {
            Pattern::Tuple(elems, _) => elems.iter().collect(),
            binding => vec![binding],
        };
        if let Some(reason) = parts.iter().find_map(|p| refutable_shape(p)) {
            self.reject_refutable(BindingSite::ForOf, &reason, span);
            return false;
        }
        if !parts
            .iter()
            .all(|p| p.as_name().is_some() || matches!(p, Pattern::Wildcard))
        {
            let _ = self.emit(TypeError::InvalidPattern {
                message: "a walk over a type pack binds a name, `_`, or a tuple of them"
                    .to_string(),
                span,
            });
            return false;
        }
        let Pattern::Tuple(elems, has_rest) = binding else {
            return true;
        };
        let Some(held) = self.tysys.type_table.borrow().as_tuple(binding_type) else {
            let _ = self.emit(TypeError::PatternTypeMismatch {
                expected: "tuple type".to_string(),
                found: self.tysys.type_table.borrow().name(binding_type),
                span,
            });
            return false;
        };
        self.check_tuple_pattern_arity(elems.len(), *has_rest, held.len(), span)
    }

    /// Bind the names a type-pack walk's binding spells, an element past the
    /// end with the error type.
    pub(super) fn bind_pack_binding(
        &mut self,
        binding: &Pattern,
        binding_type: TypeId,
        is_mut: bool,
        ctx: &mut FunctionContext,
    ) {
        let elems = match binding {
            Pattern::Tuple(elems, _) => {
                let held = self
                    .tysys
                    .type_table
                    .borrow()
                    .elem_types_or_self(binding_type);
                elems
                    .iter()
                    .zip(held.into_iter().chain(std::iter::repeat(TypeTable::ERROR)))
                    .collect()
            }
            binding => vec![(binding, binding_type)],
        };
        for (pattern, ty) in elems {
            if let Some(n) = pattern.as_name() {
                self.bind_local(ctx, n.id, n.name, n.span, is_mut || n.is_mut, ty);
            }
        }
    }

    /// Why `pattern` itself, apart from its parts, can fail against `scrutinee`.
    /// A case cannot when no other case of its type holds a value.
    fn refutation(&self, pattern: &Pattern, scrutinee: TypeId) -> Option<String> {
        match pattern {
            Pattern::Variant { variant_name, .. }
                if !self.another_case_holds_a_value(scrutinee, variant_name) =>
            {
                None
            }
            _ => refutable_shape(pattern),
        }
    }

    /// Whether a value of `scrutinee` can be a case other than `name`. A type
    /// with no cases to ask about answers `true`.
    fn another_case_holds_a_value(&self, scrutinee: TypeId, name: &str) -> bool {
        let head = self
            .tysys
            .type_table
            .borrow()
            .scrutinee_structure_head(scrutinee);
        if let Some(enumeration) = self.tysys.enum_of_type(head) {
            return enumeration.cases.len() > 1;
        }
        let (Some(variant), Some(payloads)) = (
            self.tysys.variant_of_type(head),
            self.tysys.case_payload_types(head),
        ) else {
            return true;
        };
        let name = self.strip_ns_prefix(name).unwrap_or(name);
        variant
            .cases
            .iter()
            .zip(payloads)
            .any(|(case, payload)| case.name != name && !self.is_uninhabited(payload))
    }

    fn reject_refutable(&self, site: BindingSite, reason: &str, span: Span) {
        let (position, remedy) = match site {
            BindingSite::Let => ("`let` binding", "use `let ... else` or `if let` instead"),
            BindingSite::ForOf => (
                "`for` binding",
                "match on the element in the loop body instead",
            ),
        };
        let _ = self.emit(TypeError::InvalidPattern {
            message: format!("refutable pattern in {position}: {reason}; {remedy}"),
            span,
        });
    }

    /// The pattern that tests the case `name` of `type_id`, where it has one.
    fn case_pattern_of_type(&self, type_id: TypeId, name: &str) -> Option<String> {
        let tt = self.tysys.type_table.borrow();
        let head = tt.scrutinee_structure_head(type_id);
        if let Some(info) = self.tysys.enum_of_type(head) {
            return info
                .cases
                .iter()
                .any(|c| c.name == name)
                .then(|| case_pattern_head(name, false, false));
        }
        let (_, case) = self.tysys.variant_of_type(head)?.case_named(name)?;
        let has_payload = case.has_payload(&tt);
        let pattern = case_pattern_head(
            name,
            has_payload,
            !has_payload && tt.as_option(head).is_some(),
        );
        Some(if has_payload {
            format!("{pattern}(_)")
        } else {
            pattern
        })
    }

    /// Whether `case_name`, written under `qualifier`, is a case the scrutinee
    /// offers. A newtype's cases are its base's.
    pub(super) fn is_known_case_of_type(
        &mut self,
        type_id: TypeId,
        case_name: &str,
        qualifier: Option<&Type>,
    ) -> bool {
        if !self.pattern_qualifier_matches_scrutinee(type_id, qualifier) {
            return false;
        }
        let type_id = self
            .tysys
            .type_table
            .borrow()
            .scrutinee_structure_head(type_id);
        let resolved = self.tysys.type_table.borrow().get(type_id).clone();
        match &resolved {
            ResolvedType::Enum { .. } => self
                .tysys
                .enum_of_type(type_id)
                .is_some_and(|info| info.cases.iter().any(|c| c.name == case_name)),
            ResolvedType::Variant { .. } => self
                .tysys
                .variant_of_type(type_id)
                .is_some_and(|info| info.case_named(case_name).is_some()),
            _ => false,
        }
    }

    /// Whether a written pattern qualifier names the type the scrutinee takes its
    /// cases from, by declaration rather than by the name written.
    pub(super) fn pattern_qualifier_matches_scrutinee(
        &mut self,
        scrutinee_type: TypeId,
        qualifier: Option<&Type>,
    ) -> bool {
        let Some(qualifier) = qualifier else {
            return true;
        };
        let base_type = self
            .tysys
            .type_table
            .borrow()
            .scrutinee_structure_head(scrutinee_type);
        let scrutinee_args = match self.tysys.type_table.borrow().get(base_type) {
            ResolvedType::Enum { .. } => None,
            ResolvedType::Variant { type_args, .. } => {
                (!type_args.is_empty()).then(|| type_args.clone())
            }
            ResolvedType::Struct {
                def: StructDef::Decl(_),
                type_args,
            } if !type_args.is_empty() => Some(type_args.clone()),
            _ => return false,
        };
        // Every name on the chain qualifies the same cases: `C::Green`,
        // `E::Green` and `Color::Green` where `type C = Color; type E = C`.
        let chain_defs = self
            .tysys
            .type_table
            .borrow()
            .structure_chain_defs(scrutinee_type);
        let names_scrutinee = |elab: &mut Self, q: &Type| {
            elab.qualifier_def(q)
                .is_some_and(|def| chain_defs.contains(&def))
        };
        match qualifier {
            Type::Named(t) => {
                names_scrutinee(self, qualifier)
                    // `ns::Case` parses as a `Named("ns")` qualifier plus a bare
                    // `Case`, so a prefix naming no type names a module.
                    || chain_defs
                        .iter()
                        .any(|def| self.namespace_reaches_type(&t.name, t.id, *def))
            }
            // The name answers first, so a qualifier naming another type never
            // has its arguments read: nothing it wrote there could be accepted.
            Type::Generic(g) => {
                names_scrutinee(self, qualifier)
                    && self.qualifier_args_agree(scrutinee_args.as_deref(), &g.args)
            }
            Type::NamespacedGeneric(ns) => {
                names_scrutinee(self, qualifier)
                    && (ns.args.is_empty()
                        || self.qualifier_args_agree(scrutinee_args.as_deref(), &ns.args))
            }
            Type::Function(_)
            | Type::Tuple(_)
            | Type::Reference(_)
            | Type::MutReference(_)
            | Type::TypePackSpread(_)
            | Type::Infer(_)
            | Type::Error(_) => false,
        }
    }

    /// Whether the type arguments a qualifier writes are the ones the scrutinee
    /// carries, each read at its own reference site rather than counted.
    fn qualifier_args_agree(&mut self, scrutinee: Option<&[TypeId]>, written: &[Type]) -> bool {
        let Some(scrutinee) = scrutinee else {
            return false;
        };
        scrutinee.len() == written.len()
            && written
                .iter()
                .zip(scrutinee)
                .all(|(w, s)| self.qualifier_arg_agrees(w, *s))
    }

    /// Whether one written qualifier argument is the scrutinee's at that
    /// position.
    fn qualifier_arg_agrees(&mut self, written: &Type, scrutinee: TypeId) -> bool {
        let resolved = self.resolve_type(written);
        if resolved == TypeTable::UNKNOWN && !matches!(written, Type::Infer(_)) {
            self.reject_unresolved_annotation(written);
        }
        let tt = self.tysys.type_table.borrow();
        // A generic body's own parameter, an `_`, or a name that reached no
        // type names no instantiation, so it can disagree with none.
        let abstract_at = |id: TypeId| {
            matches!(tt.get(id), ResolvedType::TypeParam { .. }) || tt.contains_undecided(id)
        };
        abstract_at(resolved) || abstract_at(scrutinee) || resolved == scrutinee
    }

    /// The declaration a written qualifier means, the resolve pass answering
    /// first: a generic newtype has one before any use names its arguments.
    fn qualifier_def(&mut self, qualifier: &Type) -> Option<DefId> {
        let (site, span, name) = match qualifier {
            Type::Named(t) => (t.id, t.span, t.name.clone()),
            Type::Generic(g) => (g.id, g.span, g.name.clone()),
            Type::NamespacedGeneric(ns) => (
                ns.id,
                ns.span,
                namespace_member_alias(&ns.namespace, &ns.name),
            ),
            _ => return None,
        };
        if let Some(def) = self.decl_key_at(Some(site)) {
            return Some(def);
        }
        let resolved = self.resolve_named_type(site, &name, span, false);
        self.tysys.type_table.borrow().nominal_def(resolved)
    }

    /// Whether `def`'s type is reachable as a member of the namespace `alias`
    /// imports, a re-export counting as such a reach.
    #[expect(
        clippy::disallowed_methods,
        reason = "the walk answers for `ns::Type` under the import's `ns$Type` alias"
    )]
    fn namespace_reaches_type(&self, alias: &str, site: AstId, def: DefId) -> bool {
        let member = namespace_member_alias(alias, self.tysys.resolutions.defs().name(def));
        self.namespace_alias_source(alias, site).is_some()
            && self
                .tysys
                .resolutions
                .imported_as(&self.home_module(site), &member)
                == Some(def)
    }

    /// The case path as written, `_::` included.
    fn format_pattern_case_name(
        &self,
        case_name: &str,
        qualifier: Option<&Type>,
        inferred_qualifier: Option<Span>,
    ) -> String {
        match (qualifier, inferred_qualifier) {
            (Some(qualifier), _) => format!("{}::{case_name}", written_type_source(qualifier)),
            (None, Some(_)) => format!("_::{case_name}"),
            (None, None) => case_name.to_string(),
        }
    }

    /// `type_id` wrapped in the scrutinee's reference kind — the one place that
    /// wrap happens, because it is where `&mut` onto a scalar is refused where
    /// no arm ends to store it back: Wasm GC has no interior pointer to one, so
    /// it would reference a copy. An arm's binding holds the value instead,
    /// which reify stores back at the arm's exits.
    fn pattern_binding_type(
        &self,
        name: &str,
        type_id: TypeId,
        ref_binding: RefBinding,
        must_bind: bool,
        span: Span,
    ) -> TypeId {
        match ref_binding {
            RefBinding::None => type_id,
            RefBinding::Ref => self
                .tysys
                .type_table
                .borrow_mut()
                .intern(ResolvedType::Ref(type_id)),
            RefBinding::MutRef => {
                if must_bind && self.tysys.is_replace_on_assign_place_type(type_id) {
                    let _ = self.emit(TypeError::CannotMutate {
                        message: format!(
                            "cannot bind '{name}' as a mutable reference to {REPLACE_ON_ASSIGN_TYPE}: \
                             destructure by value, or take the reference to the whole value"
                        ),
                        span,
                    });
                }
                self.tysys
                    .type_table
                    .borrow_mut()
                    .intern(ResolvedType::MutRef(type_id))
            }
        }
    }

    /// Resolve a pattern that must bind: a `let`'s, or a `for`'s.
    pub(super) fn resolve_let_pattern(
        &mut self,
        pattern: &ast::Pattern,
        type_id: TypeId,
        is_mut: bool,
        span: Span,
        site: BindingSite,
        ctx: &mut FunctionContext,
    ) {
        self.resolve_if_pattern_inner(
            pattern,
            type_id,
            &mut ctx.replacing(|ctx| &mut ctx.must_bind, Some(MustBind { site, is_mut })),
            span,
            span,
            RefBinding::None,
        );
    }

    /// The struct a pattern destructures (a newtype's base), and whether its
    /// written name names it. A scrutinee that is no struct is reported instead.
    fn struct_pattern_head(
        &self,
        type_name: Option<&str>,
        type_name_id: Option<AstId>,
        scrutinee: TypeId,
        span: Span,
    ) -> Option<(StructDef, bool)> {
        let head = {
            let tt = self.tysys.type_table.borrow();
            match tt.get(tt.reflect_structure_head(scrutinee)) {
                // A generic struct over a parameter its function has yet to
                // fill, as `Pair<T>` is inside `fn f<T>`.
                ResolvedType::Struct {
                    def: StructDef::Decl(def),
                    type_args,
                } if !type_args.is_empty() => self
                    .lookup_struct_fields_of_decl(*def)
                    .is_some()
                    .then_some(StructDef::Decl(*def)),
                ResolvedType::Struct { def, .. } => Some(*def),
                _ => None,
            }
        };
        let Some(head) = head else {
            let _ = self.emit(TypeError::PatternTypeMismatch {
                expected: "struct type".to_string(),
                found: self.tysys.type_table.borrow().name(scrutinee),
                span,
            });
            return None;
        };
        let name_matches = type_name.is_none_or(|written| {
            let matches = self.tysys.pattern_qualifier_matches(type_name_id, head);
            if !matches {
                let (expected, found) =
                    self.pattern_mismatch_names(type_name_id, written, scrutinee);
                let _ = self.emit(TypeError::PatternTypeMismatch {
                    expected,
                    found,
                    span,
                });
            }
            matches
        });
        Some((head, name_matches))
    }

    /// The two spellings a pattern mismatch prints.
    ///
    /// The written qualifier and the scrutinee's rendering can be the same
    /// text — two declarations of one name is precisely what this mismatch
    /// reports — so each takes its module then, in the same notation and under
    /// the same rule as [`TypeTable::names_for_mismatch`].
    fn pattern_mismatch_names(
        &self,
        site: Option<AstId>,
        written: &str,
        scrutinee: TypeId,
    ) -> (String, String) {
        let found = self.tysys.type_table.borrow().name(scrutinee);
        let plain = || (written.to_string(), found.clone());
        if found != written {
            return plain();
        }
        let Some(def) = site.and_then(|site| self.tysys.resolutions.declared_if_walked(site))
        else {
            return plain();
        };
        let defs = self.tysys.resolutions.defs();
        let expected = render(&defs.module(def).to_string(), defs.name(def));
        let qualified = self.tysys.type_table.borrow().canonical_name(scrutinee);
        if expected == qualified {
            return plain();
        }
        (expected, qualified)
    }

    /// Resolve an expression statement
    pub(super) fn resolve_expr_stmt(&mut self, expr_stmt: &ExprStmt, ctx: &mut FunctionContext) {
        self.resolve_expr(&expr_stmt.expr, ctx, None);
    }

    /// `return` and `resume` leave the function alike, so one check serves
    /// both; they differ only in where each may be written.
    pub(super) fn resolve_return(&mut self, ret_stmt: &ReturnStmt, ctx: &mut FunctionContext) {
        assert!(
            ret_stmt.keyword == ReturnKeyword::Return || ret_stmt.value.is_some(),
            "the parser gives every `resume` a value"
        );
        match (ret_stmt.keyword, ctx.in_handler_method) {
            (ReturnKeyword::Return, false) | (ReturnKeyword::Resume, true) => {}
            (ReturnKeyword::Return, true) => {
                let _ = self.emit(TypeError::ReturnInHandler {
                    span: ret_stmt.span,
                });
            }
            (ReturnKeyword::Resume, false) => {
                let _ = self.emit(TypeError::ResumeOutsideHandler {
                    span: ret_stmt.span,
                });
                // No operation's return type to check the value against.
                if let Some(value) = &ret_stmt.value {
                    self.resolve_expr(value, ctx, None);
                }
                return;
            }
        }
        // An `async fn` names its result with `task return`; a bare `return`
        // still ends the function, carrying whatever was already delivered.
        if ctx.is_async && ret_stmt.keyword == ReturnKeyword::Return && ret_stmt.value.is_some() {
            let _ = self.emit(TypeError::ReturnValueInAsync {
                span: ret_stmt.span,
            });
        }
        let return_type = ctx.return_type;
        let Some(expr) = ret_stmt.value.as_ref() else {
            if !ctx.is_async {
                self.typecheck(TypeTable::UNIT, return_type, ret_stmt.span);
            }
            return;
        };
        // The return type is the expected type, so a literal coerces to it.
        let value_type = self.resolve_expr(expr, ctx, Some(return_type));
        self.typecheck_returned(expr, value_type, return_type, ret_stmt.span);
    }

    /// Check a returned value against the type it must have, which settles a
    /// variable that rode a prior binding into it
    /// (`let v = gen()?; return Ok(v)`).
    fn typecheck_returned(
        &mut self,
        value: &Expr,
        value_type: TypeId,
        expected: TypeId,
        span: Span,
    ) {
        self.typecheck(value_type, expected, span);
        let value_type = self.apply_infer_holes(value_type);
        self.record_widening(value.id(), value_type, expected);
    }

    pub(super) fn resolve_task_return(
        &mut self,
        tr_stmt: &TaskReturnStmt,
        ctx: &mut FunctionContext,
    ) {
        if !ctx.is_async {
            let _ = self.emit(TypeError::TaskReturnOutsideAsync { span: tr_stmt.span });
        }
        let expected = ctx.task_return_type;
        let value_type = self.resolve_expr(&tr_stmt.value, ctx, expected);
        // Unchecked, a mismatch reaches the CM binding, which flattens the
        // value against the *declared* result and mis-lowers it.
        let Some(expected) = expected else {
            return;
        };
        self.typecheck_returned(&tr_stmt.value, value_type, expected, tr_stmt.span);
    }

    /// A statement-position `if`, whose value nothing reads. Reify rebuilds
    /// the `If` / if-let-chain TIR from the AST + the
    /// `DesugarKind::IfLetChain` tag; this walk only resolves the condition
    /// and blocks for their facts.
    pub(super) fn resolve_if_stmt(&mut self, if_stmt: &IfExpr, ctx: &mut FunctionContext) {
        match &if_stmt.condition {
            ast::Condition::Expr(expr) => {
                self.resolve_condition_expr(expr, ctx);
                self.resolve_block(&if_stmt.then_block, ctx, None);
                if let Some(b) = &if_stmt.else_block {
                    self.resolve_block(b, ctx, None);
                }
            }
            ast::Condition::LetChain { elements, .. } => {
                self.record_desugar(if_stmt.id, DesugarKind::IfLetChain);
                // Resolve else_block in the outer scope (chain bindings are not
                // visible there) for its facts.
                if let Some(b) = &if_stmt.else_block {
                    self.resolve_block(b, ctx, None);
                }

                let ctx = &mut ctx.enter_scope();
                self.resolve_let_chain_operands(elements, ctx);
                self.resolve_block(&if_stmt.then_block, ctx, None);
            }
        }
    }

    /// Resolve a let chain's operands in order, binding each pattern into
    /// `ctx` so later operands and the success path the caller resolves next
    /// can name it. Reify rebuilds the chain's nested `Match` / `If` shape
    /// (`reify_let_chain`).
    pub(super) fn resolve_let_chain_operands(
        &mut self,
        elements: &[ConditionElement],
        ctx: &mut FunctionContext,
    ) {
        for element in elements {
            match element {
                ConditionElement::Let {
                    pattern,
                    expr,
                    span,
                } => {
                    let scrutinee_type = self.resolve_scrutinee(expr, ctx);
                    self.resolve_if_pattern(pattern, scrutinee_type, ctx, *span);
                }
                ConditionElement::Expr(expr) => {
                    self.resolve_condition_expr(expr, ctx);
                }
            }
        }
    }

    /// The alias and type of the immutable global `ns::NAME` names in a pattern,
    /// which is a constant-value pattern as the bare `NAME` is.
    pub(super) fn namespaced_constant(
        &self,
        qualifier: Option<&Type>,
        name: &str,
    ) -> Option<(String, TypeId)> {
        let alias = self.sem.imports.pattern_ns_member(qualifier, name)?;
        let ty = self.immutable_global_type(&alias)?;
        Some((alias, ty))
    }

    /// Resolve an associated constant's body where it is read, for the facts
    /// reify inlines it with. Its names resolve in its declaring module, never
    /// to a binding of the function it lands in.
    pub(super) fn resolve_associated_const_body(
        &mut self,
        assoc: &AssocConstSig,
        ctx: &mut FunctionContext,
    ) {
        ctx.with_caller_bindings_hidden(|ctx| {
            self.with_resolving_home(Some(assoc.module.clone()), |s| {
                s.resolve_expr(&assoc.value, ctx, Some(assoc.ty))
            })
        });
    }

    /// Resolve the constant `pattern` names, recording its use, to its type:
    /// an immutable global, bare or under a namespace, or an associated
    /// constant. `None` where it names none. A case of the scrutinee is asked
    /// first by callers.
    fn resolve_pattern_constant(
        &mut self,
        pattern: &Pattern,
        ctx: &mut FunctionContext,
    ) -> Option<TypeId> {
        match pattern {
            Pattern::Ident {
                id,
                name,
                span: name_span,
            } => {
                let global = self.tysys.resolutions.declared_if_walked(*id)?;
                let ty = self
                    .immutable_global_type(name)
                    .expect("the resolver answers only an immutable global");
                self.record_reference_to_decl(*id, global, *name_span);
                Some(ty)
            }
            Pattern::Variant {
                variant_name,
                variant_qualifier,
                name_id,
                bindings,
                span,
                ..
            } if bindings.is_empty() => {
                if let Some(assoc) = self
                    .tysys
                    .associated_constant_qualified(variant_qualifier.as_ref(), variant_name)
                {
                    self.check_inherent_member_visibility(
                        assoc.inherent_member(self.tysys.resolutions.defs()),
                        MemberOwner::Written(variant_qualifier.as_ref()),
                        variant_name,
                        ImplMemberKind::AssociatedConstant,
                        Some(*name_id),
                        *span,
                    );
                    self.record_reference_to_def(*name_id, assoc.decl);
                    self.resolve_associated_const_body(&assoc, ctx);
                    return Some(assoc.ty);
                }
                let (alias, ty) =
                    self.namespaced_constant(variant_qualifier.as_ref(), variant_name)?;
                self.record_item_reference_by_name(*name_id, &alias);
                Some(ty)
            }
            _ => None,
        }
    }

    /// Whether `pattern` names a constant [`Self::resolve_pattern_constant`]
    /// resolves.
    pub(super) fn names_pattern_constant(&self, pattern: &Pattern) -> bool {
        match pattern {
            Pattern::Ident { id, .. } => self.tysys.resolutions.declared_if_walked(*id).is_some(),
            Pattern::Variant {
                variant_name,
                variant_qualifier,
                bindings,
                ..
            } if bindings.is_empty() => {
                let qualifier = variant_qualifier.as_ref();
                self.tysys
                    .associated_constant_qualified(qualifier, variant_name)
                    .is_some()
                    || self.namespaced_constant(qualifier, variant_name).is_some()
            }
            _ => false,
        }
    }

    /// The type of the immutable global `name` refers to (defined here or
    /// imported), if it names one.
    pub(super) fn immutable_global_type(&self, name: &str) -> Option<TypeId> {
        match self.sem.decls.current_module_globals.get(name) {
            Some(&(ty, mutable)) => (!mutable).then_some(ty),
            None => self
                .sem
                .decls
                .imported_globals
                .get(name)
                .and_then(|&(_, _, ty, mutable)| (!mutable).then_some(ty)),
        }
    }

    /// Check the constant pattern `written` against the value `scrutinee`
    /// matches, read through every reference. Where its `scrutinee == constant`
    /// is a trait call, dispatch it on the pattern and reserve the local reify
    /// holds the scrutinee in. A constant holding a float names a value only
    /// the run shows, so it is noted for `float_literal_pattern` at `site`.
    fn resolve_constant_pattern(
        &mut self,
        written: &Pattern,
        constant: TypeId,
        scrutinee: TypeId,
        ctx: &mut FunctionContext,
        site: Span,
    ) {
        let (pattern_id, span) = util::constant_pattern_site(written);
        let matched = self.tysys.type_table.borrow().peel_refs(scrutinee);
        self.typecheck(constant, matched, span);
        if self.tysys.holds_float(constant) {
            self.note_inexact_float_pattern(site, unparse_pattern_source(written));
        }
        {
            let type_table = self.tysys.type_table.borrow();
            // A scalar compares by instruction, and a wide int's constant is
            // folded to a literal pattern.
            if type_table.is_scalar_primitive_like(matched) || type_table.is_wide_int(matched) {
                return;
            }
        }
        self.dispatch_constant_eq(pattern_id, span, [matched, constant], scrutinee, ctx);
    }

    /// Resolve the `==` a constant pattern at `pattern_id` tests `operands`
    /// with, and where it is a trait call, reserve the local of `local_type`
    /// that reify's `compare_constant_by_eq` holds the scrutinee in. An `==`
    /// compiled to an instruction takes none, there as here.
    fn dispatch_constant_eq(
        &mut self,
        pattern_id: AstId,
        span: Span,
        [left, right]: [TypeId; 2],
        local_type: TypeId,
        ctx: &mut FunctionContext,
    ) {
        self.resolve_binary_op(left, BinaryOp::Eq, right, span, span, Some(pattern_id));
        if self.sem.types.operator_dispatch.contains_key(&pattern_id) {
            ctx.add_local(constant_pattern_local_name(), local_type, false, None);
        }
    }

    /// Bind a refutable pattern's variables into `ctx`, returning them in
    /// declaration order; reify builds the `TirPattern` from the same AST.
    pub(super) fn resolve_if_pattern(
        &mut self,
        pattern: &Pattern,
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        span: Span,
    ) -> PatBindings {
        let (peeled_type, ref_binding) = self
            .tysys
            .peel_scrutinee_refs(scrutinee_type, RefBinding::None);
        self.resolve_if_pattern_inner(pattern, peeled_type, ctx, span, span, ref_binding)
    }

    /// `span` locates what this level reports; `site` is the whole pattern's
    /// arm or statement, where a note for the lint pass is keyed.
    fn resolve_if_pattern_inner(
        &mut self,
        pattern: &Pattern,
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        span: Span,
        site: Span,
        ref_binding: RefBinding,
    ) -> PatBindings {
        if scrutinee_type == TypeTable::ERROR
            && let Some(subpatterns) = shape_checked_subpatterns(pattern)
        {
            return subpatterns
                .into_iter()
                .flat_map(|p| {
                    self.resolve_if_pattern_inner(p, TypeTable::ERROR, ctx, span, site, ref_binding)
                })
                .collect();
        }
        if let Some(MustBind {
            site: binding_site, ..
        }) = ctx.must_bind
            && let Some(reason) = self.refutation(pattern, scrutinee_type)
        {
            self.reject_refutable(binding_site, &reason, span);
        }
        match pattern {
            Pattern::Wildcard => Vec::new(),
            Pattern::Ident {
                id,
                name,
                span: name_span,
            }
            | Pattern::MutIdent {
                id,
                name,
                span: name_span,
            } => {
                let is_mut = matches!(pattern, Pattern::MutIdent { .. });
                // `Red =>` meant as the case would bind and match every value.
                if let Some(case) = self.case_pattern_of_type(scrutinee_type, name) {
                    let _ = self.emit(TypeError::InvalidPattern {
                        message: format!(
                            "`{name}` binds a new name, and the case of that name is never \
                             tested; write `{case}` to match the case"
                        ),
                        span: *name_span,
                    });
                }
                let is_mut = is_mut || ctx.must_bind.is_some_and(|m| m.is_mut);
                let binding_type = self.pattern_binding_type(
                    name,
                    scrutinee_type,
                    ref_binding,
                    ctx.must_bind.is_some(),
                    *name_span,
                );
                // A `for` turn is the scope of the `&mut` it binds.
                let holder = match ctx.must_bind {
                    Some(MustBind {
                        site: BindingSite::Let,
                        ..
                    }) => Some(Holder::Held("a variable")),
                    Some(MustBind {
                        site: BindingSite::ForOf,
                        ..
                    }) => Some(Holder::Param),
                    None => None,
                };
                if let Some(holder) = holder {
                    self.refuse_held_mut_ref(binding_type, holder, *name_span);
                }
                let index = self.bind_local(ctx, *id, name, *name_span, is_mut, binding_type);
                vec![(name.clone(), index, binding_type)]
            }
            Pattern::Literal { value, .. } => {
                match value {
                    Literal::Null => {
                        // If the scrutinee is a variant type with a `None` case,
                        // `null` lowers to a `None` variant pattern (no binding).
                        let _ = self.try_null_as_none_pattern(scrutinee_type);
                    }
                    Literal::String(..) => {
                        self.resolve_string_pattern(pattern, scrutinee_type, ctx, span);
                    }
                    _ => self.resolve_literal_pattern(value, scrutinee_type, ctx, span, site),
                }
                Vec::new()
            }
            Pattern::Tuple(patterns, has_rest) => {
                let (scrutinee_type, ref_binding) =
                    self.tysys.peel_scrutinee_refs(scrutinee_type, ref_binding);
                let elements = self
                    .tysys
                    .type_table
                    .borrow()
                    .tuple_representation(scrutinee_type);
                let element_types =
                    if self.reports_open_pack(scrutinee_type, "match its elements", span) {
                        vec![TypeTable::ERROR; patterns.len()]
                    } else if let Some(types) = elements {
                        types
                    } else {
                        let _ = self.emit(TypeError::PatternTypeMismatch {
                            expected: "tuple type".to_string(),
                            found: self.tysys.type_table.borrow().name(scrutinee_type),
                            span,
                        });
                        vec![TypeTable::UNKNOWN; patterns.len()]
                    };
                let element_types = self.tuple_pattern_element_types(
                    patterns.len(),
                    *has_rest,
                    &element_types,
                    span,
                );
                patterns
                    .iter()
                    .zip(element_types)
                    .flat_map(|(p, ty)| {
                        self.resolve_if_pattern_inner(p, ty, ctx, span, site, ref_binding)
                    })
                    .collect()
            }
            Pattern::Variant {
                variant_name,
                variant_qualifier,
                inferred_qualifier,
                name_id,
                name_span: _,
                bindings,
                span,
            } => {
                let (scrutinee_type, ref_binding) =
                    self.tysys.peel_scrutinee_refs(scrutinee_type, ref_binding);
                // `<ns>::<Case>` (single `::`, prefix is a namespace import
                // alias) canonicalizes to the bare `<Case>`; the registries
                // below are keyed by canonical names. Multi-segment forms
                // (`<ns>::<Type>::<case>`) reach pattern resolution as a
                // `variant_qualifier` Type, not embedded in `variant_name`.
                let normalized_variant_name = self
                    .strip_ns_prefix(variant_name)
                    .unwrap_or(variant_name.as_str());
                let qualified_variant_name = self.format_pattern_case_name(
                    variant_name,
                    variant_qualifier.as_ref(),
                    *inferred_qualifier,
                );
                // A path that is no case of the scrutinee may name a constant
                // (`i32::MAX`), which matches by value.
                if bindings.is_empty()
                    && !self.is_known_case_of_type(
                        scrutinee_type,
                        normalized_variant_name,
                        variant_qualifier.as_ref(),
                    )
                {
                    // A float type's limit is the one value it holds.
                    if let Some(point) = util::float_limit_pattern(pattern, &self.tysys.resolutions)
                    {
                        self.record_limit_reference(pattern);
                        self.resolve_instance_pattern(&point, scrutinee_type, ctx, *span, site);
                        return Vec::new();
                    }
                    // An associated constant (`i32::MAX`, `f64::PI`) or a
                    // namespaced global binds nothing: it matches by value.
                    if let Some(constant) = self.resolve_pattern_constant(pattern, ctx) {
                        self.resolve_constant_pattern(pattern, constant, scrutinee_type, ctx, site);
                        return Vec::new();
                    }

                    // No variable can be spelled `V::Case`, `Case(x)` or `Case()`,
                    // so naming neither a case nor a constant is an error here.
                    let _ = self.emit(TypeError::PatternTypeMismatch {
                        expected: format!(
                            "valid case of {}",
                            self.tysys.type_table.borrow().name(scrutinee_type)
                        ),
                        found: qualified_variant_name,
                        span: *span,
                    });
                    return Vec::new();
                }

                // The cases come from the structure the scrutinee wraps, while
                // the qualifier is asked of the written type.
                let base_type = self
                    .tysys
                    .type_table
                    .borrow()
                    .reflect_structure_head(scrutinee_type);
                let resolved_type = self.tysys.type_table.borrow().get(base_type).clone();
                if !self
                    .pattern_qualifier_matches_scrutinee(scrutinee_type, variant_qualifier.as_ref())
                {
                    // The scrutinee's type, not its declaration: the qualifier
                    // is compared against the instantiation.
                    let scrutinee_name = self.tysys.type_table.borrow().name(scrutinee_type);
                    let expected = match &resolved_type {
                        ResolvedType::Enum { .. } => format!("valid case of enum {scrutinee_name}"),
                        ResolvedType::Variant { .. } => {
                            format!("valid case of variant {scrutinee_name}")
                        }
                        ResolvedType::Struct {
                            def: StructDef::Decl(_),
                            type_args,
                        } if !type_args.is_empty() => {
                            format!("valid case of variant {scrutinee_name}")
                        }
                        _ => "variant or enum case".to_string(),
                    };
                    let _ = self.emit(TypeError::PatternTypeMismatch {
                        expected,
                        found: qualified_variant_name,
                        span: *span,
                    });
                    return Vec::new();
                }
                let scrutinee_type = base_type;

                // Handle enum types (no payload, just discriminant matching)
                if let ResolvedType::Enum { .. } = &resolved_type {
                    if !bindings.is_empty() {
                        let _ = self.emit(TypeError::InvalidPattern {
                            message: format!("enum case `{variant_name}` does not have a payload"),
                            span: *span,
                        });
                    }
                    // Look up the enum case index
                    if let Some(enum_info) = self.tysys.enum_of_type(scrutinee_type).cloned() {
                        if let Some(case_data) =
                            enum_info.find_case(normalized_variant_name).cloned()
                        {
                            // Record pattern's case-name identifier -> enum case decl
                            self.record_reference_to_def(*name_id, case_data.ast_id);
                            // Enum case carries no payload — no binding.
                            return Vec::new();
                        }
                        let _ = self.emit(TypeError::PatternTypeMismatch {
                            expected: format!(
                                "one of: {}",
                                enum_info
                                    .cases
                                    .iter()
                                    .map(|c| c.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            found: qualified_variant_name,
                            span: *span,
                        });
                        return Vec::new();
                    }
                    let enum_name = self.tysys.type_table.borrow().name(scrutinee_type);
                    let _ = self.emit(TypeError::PatternTypeMismatch {
                        expected: format!("enum type `{enum_name}`"),
                        found: "unknown enum".to_string(),
                        span: *span,
                    });
                    return Vec::new();
                }

                // Record use->def for the variant case name in the pattern
                // (e.g., `Some` in `Some(x)`). Points at the case declaration's
                // span so LSP jump-to-def from the pattern lands on the case decl.
                if let Some(case_ast_id) = self
                    .tysys
                    .variant_of_type(scrutinee_type)
                    .and_then(|info| info.case_named(normalized_variant_name))
                    .map(|(_, case)| case.ast_id)
                {
                    self.record_reference_to_def(*name_id, case_ast_id);
                }
                // The cases belong to the structure the scrutinee wraps, so the
                // declaration asked for the payload type is that structure's.
                let scrutinee_decl = self.tysys.type_def(base_type);
                let payload_type: TypeId = match &resolved_type {
                    ResolvedType::Variant { type_args, .. } => self.get_variant_case_payload_type(
                        scrutinee_decl.expect("a variant answers with its declaration"),
                        normalized_variant_name,
                        type_args,
                        *span,
                    ),
                    ResolvedType::Struct {
                        def: StructDef::Decl(_),
                        type_args,
                    } if !type_args.is_empty() => {
                        let found = self.tysys.type_table.borrow().name(scrutinee_type);
                        let _ = self.emit(TypeError::PatternTypeMismatch {
                            expected: "variant type".to_string(),
                            found,
                            span: *span,
                        });
                        TypeTable::UNKNOWN
                    }
                    _ => {
                        let _ = self.emit(TypeError::PatternTypeMismatch {
                            expected: "variant or enum type".to_string(),
                            found: self.tysys.type_table.borrow().name(scrutinee_type),
                            span: *span,
                        });
                        TypeTable::UNKNOWN
                    }
                };
                if self.is_uninhabited(payload_type) {
                    let [scrutinee_name, payload_name] = [scrutinee_type, payload_type]
                        .map(|t| self.tysys.type_table.borrow().name(t));
                    let _ = self.emit(TypeError::InvalidPattern {
                        message: format!(
                            "unreachable: no `{scrutinee_name}` is a `{normalized_variant_name}`, whose payload `{payload_name}` has no value"
                        ),
                        span: *span,
                    });
                }

                // Single payload = single binding pattern.
                // For backward compatibility, we still accept `Some(x)` as single binding.
                if bindings.len() == 1 {
                    self.resolve_if_pattern_inner(
                        &bindings[0],
                        payload_type,
                        ctx,
                        *span,
                        site,
                        ref_binding,
                    )
                } else if bindings.is_empty() {
                    // Unit case like `None` - no bindings
                    Vec::new()
                } else {
                    // Multiple bindings are deprecated with single payload design.
                    // Error will be caught by test fixture updates.
                    let mut out: PatBindings = Vec::new();
                    for p in bindings {
                        out.extend(self.resolve_if_pattern_inner(
                            p,
                            TypeTable::UNKNOWN,
                            ctx,
                            *span,
                            site,
                            ref_binding,
                        ));
                    }
                    out
                }
            }
            Pattern::Struct {
                type_name,
                type_name_id,
                fields,
                has_rest,
                span: pat_span,
            } => {
                let (scrutinee_type, ref_binding) =
                    self.tysys.peel_scrutinee_refs(scrutinee_type, ref_binding);
                let head = self.struct_pattern_head(
                    type_name.as_deref(),
                    *type_name_id,
                    scrutinee_type,
                    *pat_span,
                );

                let mut field_bindings: PatBindings = Vec::new();
                for field in fields {
                    let field_type = match head {
                        Some(_) => {
                            self.lookup_field_type(scrutinee_type, &field.field_name, field.span)
                                .1
                        }
                        None => TypeTable::ERROR,
                    };
                    if head.is_some_and(|(_, type_name_matches)| type_name_matches) {
                        self.check_field_visibility(
                            scrutinee_type,
                            &field.field_name,
                            Some(field.id),
                            field.span,
                        );
                    }
                    field_bindings.extend(self.resolve_if_pattern_inner(
                        &field.pattern,
                        field_type,
                        ctx,
                        field.span,
                        site,
                        ref_binding,
                    ));
                }

                if let Some((head, _)) = head
                    && !has_rest
                {
                    self.check_struct_pattern_complete(head, fields, *pat_span);
                }
                field_bindings
            }
            Pattern::Or(alternatives) => {
                // Resolve first alternative normally
                let Some(first_alt) = alternatives.first() else {
                    return Vec::new();
                };
                let mut first_bindings = self.resolve_if_pattern_inner(
                    first_alt,
                    scrutinee_type,
                    ctx,
                    span,
                    site,
                    ref_binding,
                );
                // Match the old `collect_pattern_bindings_with_index` ordering
                // (sorted by name) so or-pattern validation compares stable
                // name lists across alternatives.
                first_bindings.sort_by(|a, b| a.0.cmp(&b.0));

                // Resolve subsequent alternatives and validate their bindings
                // against the first alternative's. The first alternative's
                // local indices are canonical; subsequent alternatives still
                // allocate their own locals (walk-order parity) but the scope
                // entries below are remapped to the first's.
                for (i, alt) in alternatives.iter().enumerate().skip(1) {
                    let mut alt_bindings = self.resolve_if_pattern_inner(
                        alt,
                        scrutinee_type,
                        ctx,
                        span,
                        site,
                        ref_binding,
                    );
                    alt_bindings.sort_by(|a, b| a.0.cmp(&b.0));

                    // Validate same names and types
                    let first_names: Vec<(&str, tir::TypeId)> = first_bindings
                        .iter()
                        .map(|(n, _, t)| (n.as_str(), *t))
                        .collect();
                    let alt_names: Vec<(&str, tir::TypeId)> = alt_bindings
                        .iter()
                        .map(|(n, _, t)| (n.as_str(), *t))
                        .collect();

                    // Over an ERROR scrutinee the bindings' types are
                    // unknown, so the names compare nothing.
                    if scrutinee_type != TypeTable::ERROR && first_names != alt_names {
                        let shown = |names: &[(&str, tir::TypeId)]| {
                            if names.is_empty() {
                                return "nothing".to_string();
                            }
                            let tt = self.tysys.type_table.borrow();
                            names
                                .iter()
                                .map(|(n, ty)| format!("`{n}: {}`", tt.name(*ty)))
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        let _ = self.emit(TypeError::InvalidPattern {
                            message: format!(
                                "or-pattern alternatives must bind the same names with the same types: \
                                 alternative 1 binds {}, but alternative {} binds {}",
                                shown(&first_names),
                                i + 1,
                                shown(&alt_names),
                            ),
                            span,
                        });
                    }
                }

                // Update scope entries to use the first alternative's local indices
                // so the arm body resolves names to the correct locals.
                //
                // Also align each binding's `defining_ast_id` with the first
                // alternative's pattern, so that LSP jump-to-def on a use
                // inside the arm body points at the first alternative's
                // binding (the canonical definition site).
                let mut first_alt_ast_ids: hashmap::IndexMap<String, AstId> =
                    hashmap::IndexMap::default();
                collect_ast_pattern_binding_ids(first_alt, &mut first_alt_ast_ids);
                for (name, local_index, _type_id) in &first_bindings {
                    if let Some(scope) = ctx.scopes.last_mut()
                        && let Some(var) = scope.get_mut(name)
                    {
                        var.index = *local_index;
                        if let Some(first_id) = first_alt_ast_ids.get(name) {
                            var.defining_ast_id = Some(*first_id);
                        }
                    }
                }

                // The or-pattern's bindings are the first alternative's
                // (matching the old `collect_pattern_bindings_with_index` Or
                // handling, which collected only the first alternative).
                first_bindings
            }
            Pattern::Range {
                start,
                end,
                kind,
                span: range_span,
            } => {
                self.resolve_range_pattern(
                    start,
                    end,
                    *kind,
                    scrutinee_type,
                    ctx,
                    *range_span,
                    site,
                );
                Vec::new()
            }
            Pattern::Equal {
                operand,
                span: equal_span,
            } => {
                let names_constant = self.names_pattern_constant(operand)
                    || util::float_limit_pattern(operand, &self.tysys.resolutions).is_some();
                if !names_constant {
                    let _ = self.emit(TypeError::InvalidPattern {
                        message: format!(
                            "`==` takes a constant, and `{}` names none",
                            unparse_pattern_source(operand)
                        ),
                        span: *equal_span,
                    });
                    return Vec::new();
                }
                let Pattern::Ident { .. } = &**operand else {
                    return self.resolve_if_pattern_inner(
                        operand,
                        scrutinee_type,
                        ctx,
                        span,
                        site,
                        ref_binding,
                    );
                };
                let constant = self
                    .resolve_pattern_constant(operand, ctx)
                    .expect("`names_pattern_constant` answered for it");
                self.resolve_constant_pattern(pattern, constant, scrutinee_type, ctx, site);
                Vec::new()
            }
            Pattern::Typed {
                id,
                pattern: inner,
                ty,
                span: typed_span,
            } => {
                let target = self.resolve_ascription(*id, ty);
                if self
                    .tysys
                    .type_table
                    .borrow()
                    .is_resource_narrowing(scrutinee_type, target)
                {
                    self.require_handle_classes(target, *typed_span);
                    match ctx.must_bind {
                        Some(MustBind {
                            site: binding_site, ..
                        }) => self.reject_refutable_narrowing(
                            scrutinee_type,
                            target,
                            *typed_span,
                            binding_site,
                        ),
                        None => self.check_narrowing_shape(inner, ref_binding, *typed_span),
                    }
                } else {
                    self.check_ascription(scrutinee_type, target, *typed_span);
                }
                self.resolve_if_pattern_inner(inner, target, ctx, span, site, ref_binding)
            }
            // Parser error-recovery placeholder; inert.
            Pattern::Error(_) => Vec::new(),
        }
    }

    /// A narrowing tests the class a handle carries, so its target must number one.
    fn require_handle_classes(&self, target: TypeId, span: Span) {
        let unnumbered = {
            let tt = self.tysys.type_table.borrow();
            tt.narrowing_classes(target)
                .is_none()
                .then(|| tt.name(target))
        };
        if let Some(name) = unnumbered {
            let _ = self.emit(TypeError::ResourceClasses {
                message: format!(
                    "a type pattern cannot narrow to `{name}`: it declares no `#[cm(..., classes = \"lo..=hi\")]`"
                ),
                span,
            });
        }
    }

    /// Resolve the type a type pattern ascribes, and record it for reify.
    fn resolve_ascription(&mut self, id: AstId, ty: &Type) -> TypeId {
        let target = self.resolve_type(ty);
        self.reject_unresolved_annotation(ty);
        self.sem.types.pattern_ascriptions.insert(id, target);
        target
    }

    /// Check an ascription no host test decides: the scrutinee must be a
    /// `target` already, and a type parameter names no type to narrow to.
    fn check_ascription(&mut self, scrutinee: TypeId, target: TypeId, span: Span) {
        let is_type_param = matches!(
            self.tysys.type_table.borrow().get(target),
            ResolvedType::TypeParam { .. }
        );
        if is_type_param && scrutinee != target {
            let name = self.tysys.type_table.borrow().name(target);
            let _ = self.emit(TypeError::InvalidPattern {
                message: format!(
                    "a type pattern needs a concrete type: `{name}` is a type parameter, \
                     so nothing states whether it narrows"
                ),
                span,
            });
            return;
        }
        self.typecheck(scrutinee, target, span);
    }

    /// A narrowing is the host's answer about the value itself: it binds that
    /// value whole, and not through a reference.
    fn check_narrowing_shape(&self, inner: &Pattern, ref_binding: RefBinding, span: Span) {
        let message = if ref_binding != RefBinding::None {
            "a type pattern narrows a resource value, not a reference to one"
        } else if !matches!(
            inner,
            Pattern::Ident { .. } | Pattern::MutIdent { .. } | Pattern::Wildcard
        ) {
            "a narrowing type pattern binds a name or `_`"
        } else {
            return;
        };
        let _ = self.emit(TypeError::InvalidPattern {
            message: message.to_string(),
            span,
        });
    }

    /// A narrowing where the pattern cannot fail over to anything.
    fn reject_refutable_narrowing(
        &self,
        value: TypeId,
        target: TypeId,
        span: Span,
        site: BindingSite,
    ) {
        let reason = {
            let tt = self.tysys.type_table.borrow();
            format!("not every `{}` is `{}`", tt.name(value), tt.name(target))
        };
        self.reject_refutable(site, &reason, span);
    }

    /// True when the scrutinee is a variant type that has a `None` case, so a
    /// `null` literal pattern lowers to a `None` variant pattern (which binds
    /// nothing). Reify rebuilds the actual `None` pattern; the body walk
    /// only needs the yes/no answer for its binding/fact walk.
    fn try_null_as_none_pattern(&self, scrutinee_type: TypeId) -> bool {
        let Some(variant_info) = self.tysys.variant_of_type(scrutinee_type) else {
            return false;
        };
        let tt = self.tysys.type_table.borrow();
        variant_info
            .case_named(tt.compiler_variant_case_name(CompilerItem::OptionNone))
            .is_some()
    }

    fn settles_literal_patterns(&self, scrutinee_type: TypeId) -> bool {
        util::settles_literal_patterns(&self.tysys.type_table.borrow(), scrutinee_type)
    }

    /// A string-literal pattern `written` on `scrutinee_type`. A type other
    /// than a `String` converts the literal as a literal converts anywhere,
    /// a type parameter through its `From<String>` bound, and tests it with
    /// its own `Eq`, all recorded at the pattern for reify.
    fn resolve_string_pattern(
        &mut self,
        written: &Pattern,
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        span: Span,
    ) {
        let target = util::string_pattern_target(&self.tysys.type_table.borrow(), scrutinee_type);
        let Some(target) = target else {
            return;
        };
        let (id, _) = util::constant_pattern_site(written);
        let string = self.get_string_struct_type();
        let (from_string, eq, is_param) = {
            let type_table = self.tysys.type_table.borrow();
            (
                type_table.from_trait_fq(string),
                type_table.compiler_trait_fq(CompilerItem::Eq),
                matches!(type_table.get(target), ResolvedType::TypeParam { .. }),
            )
        };
        let converts = if is_param {
            self.tysys
                .type_implements_trait(&self.annotate_ctx, target, &from_string)
        } else {
            self.record_literal_conversion_at(id, string, target)
        };
        if !converts
            || !self
                .tysys
                .type_implements_trait(&self.annotate_ctx, target, &eq)
        {
            self.emit_pattern_literal_error(
                util::PatternLiteralError::Mismatch("String".to_string()),
                scrutinee_type,
                span,
            );
            return;
        }
        if is_param {
            self.resolve_from_call(target, string, &from_string, id);
        }
        self.dispatch_constant_eq(id, span, [target, target], scrutinee_type, ctx);
    }

    /// Report a literal pattern that names no value of `scrutinee_type`: one
    /// that names no value at all, or, on a settled scrutinee, one of another
    /// kind or out of its range.
    fn resolve_literal_pattern(
        &mut self,
        lit: &Literal,
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        span: Span,
        site: Span,
    ) {
        match util::literal_pattern(lit) {
            Ok(pattern) => self.resolve_instance_pattern(&pattern, scrutinee_type, ctx, span, site),
            Err(Some(message)) => {
                let _ = self.emit(TypeError::InvalidPattern { message, span });
            }
            Err(None) => {}
        }
    }

    /// Report what `pattern` names no value of `scrutinee_type` at `span`, and
    /// note at `site` a float it names that a rounding step can miss. Reify
    /// rebuilds the pattern, so none is produced here, but the locals a float
    /// pattern takes are reserved, as reify takes them.
    fn resolve_instance_pattern(
        &mut self,
        pattern: &InstancePattern,
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        span: Span,
        site: Span,
    ) {
        let (errors, inexact) = if self.settles_literal_patterns(scrutinee_type) {
            let type_table = self.tysys.type_table.borrow();
            match util::settle_instance_pattern(pattern, scrutinee_type, &type_table) {
                Ok(settled) => {
                    if let util::SettledPattern::Float(_) = settled {
                        reserve_float_pattern_locals(scrutinee_type, &type_table, |name, ty| {
                            ctx.add_local(name, ty, false, None)
                        });
                    }
                    (Vec::new(), settled.names_inexact_float())
                }
                Err(errors) => (errors, false),
            }
        } else {
            (
                util::unsettled_pattern_errors(pattern),
                util::unsettled_names_inexact_float(pattern),
            )
        };
        for error in errors {
            self.emit_pattern_literal_error(error, scrutinee_type, span);
        }
        if inexact {
            self.note_inexact_float_pattern(site, unparse_instance_pattern(pattern));
        }
    }

    /// Note a pattern, written `shown`, that names one float a rounding step
    /// can miss, for the `float_literal_pattern` lint to report at `site`.
    fn note_inexact_float_pattern(&mut self, site: Span, shown: String) {
        self.sem
            .types
            .inexact_float_patterns
            .entry(site)
            .or_default()
            .insert(shown);
    }

    fn emit_pattern_literal_error(
        &self,
        error: util::PatternLiteralError,
        scrutinee_type: TypeId,
        span: Span,
    ) {
        let error = error.at(scrutinee_type, span, &self.tysys.type_table.borrow());
        let _ = self.emit(error);
    }

    /// Report a range pattern (`0..<10`, `'a'..='z'` or `0.0..<1.0`) that names
    /// no values of `scrutinee_type`. Range patterns bind nothing.
    fn resolve_range_pattern(
        &mut self,
        start: &Pattern,
        end: &Pattern,
        kind: RangeKind,
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        span: Span,
        site: Span,
    ) {
        let inclusive = matches!(kind, RangeKind::Inclusive);
        let pattern = match util::range_pattern(start, end, inclusive, &self.tysys.resolutions) {
            Some(Ok(pattern)) => pattern,
            Some(Err(messages)) => {
                for message in messages {
                    let _ = self.emit(TypeError::InvalidPattern { message, span });
                }
                return;
            }
            None => return self.resolve_constant_range([start, end], scrutinee_type, ctx, span),
        };
        self.record_limit_reference(start);
        self.record_limit_reference(end);
        self.resolve_instance_pattern(&pattern, scrutinee_type, ctx, span, site);
    }

    /// Record the use of the primitive's limit `pattern` names, if any
    /// (`i32::MAX`), which a pattern reads as the value it holds rather than
    /// through [`Self::resolve_pattern_constant`].
    fn record_limit_reference(&mut self, pattern: &Pattern) {
        if let Pattern::Variant {
            variant_name,
            variant_qualifier,
            name_id,
            ..
        } = pattern
            && let Some(assoc) = self
                .tysys
                .associated_constant_qualified(variant_qualifier.as_ref(), variant_name)
        {
            self.record_reference_to_def(*name_id, assoc.decl);
        }
    }

    /// A range with a bound naming a constant other than a primitive's limit.
    /// Its values show only when the match runs, so it compares the scrutinee
    /// with each bound by the type's order then, as a constant pattern
    /// compares by `==`. Reify holds the scrutinee in the local reserved here.
    fn resolve_constant_range(
        &mut self,
        bounds: [&Pattern; 2],
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        span: Span,
    ) {
        let scrutinee = self.tysys.type_table.borrow().peel_refs(scrutinee_type);
        if scrutinee == TypeTable::ERROR {
            return;
        }
        if !util::takes_range_patterns(&self.tysys.type_table.borrow(), scrutinee) {
            let found = self.tysys.type_table.borrow().name(scrutinee);
            let _ = self.emit(TypeError::PatternTypeMismatch {
                expected: "an integer, char or float type".to_string(),
                found,
                span,
            });
            return;
        }
        let mut origin = None;
        for bound in bounds {
            if let Some(constant) = self.resolve_pattern_constant(bound, ctx) {
                self.typecheck(constant, scrutinee, span);
                origin = origin.or(Some(util::constant_pattern_site(bound)));
                continue;
            }
            let error = match util::range_bound(bound, &self.tysys.resolutions) {
                Some(Ok(bound)) => {
                    let type_table = self.tysys.type_table.borrow();
                    util::bound_value(&bound, scrutinee, &type_table).err()
                }
                Some(Err(message)) => message.map(util::PatternLiteralError::Invalid),
                None => Some(util::PatternLiteralError::Invalid(
                    "a range bound is a literal or a constant".to_string(),
                )),
            };
            if let Some(error) = error {
                self.emit_pattern_literal_error(error, scrutinee, span);
            }
        }
        // Without a constant, a bound named nothing and was reported above.
        let Some((origin, _)) = origin else {
            return;
        };
        self.resolve_binary_op(
            scrutinee,
            BinaryOp::LtEq,
            scrutinee,
            span,
            span,
            Some(origin),
        );
        ctx.add_local(range_local_name(), scrutinee, false, None);
    }

    /// Get payload type for a variant case, substituting type parameters if needed
    pub(super) fn get_variant_case_payload_type(
        &mut self,
        variant: DefId,
        case_name: &str,
        type_args: &[TypeId],
        span: Span,
    ) -> TypeId {
        let payload_opt = self
            .type_lookup()
            .variant_cases_of(variant)
            .and_then(|info| info.case_named(case_name))
            .map(|(_, case)| case.payload);

        if let Some(payload) = payload_opt {
            // Substitute type parameters with concrete types
            return self.substitute_in_frame(payload, variant, type_args);
        }

        // The declaration is a variant — it answered `variant_cases_of` or it
        // would not be one — so the only way here is a case it does not
        // declare. The diagnostic reads its spelling at the point of
        // reporting, off the declaration.
        let variant_name = self.tysys.resolutions.defs().name(variant).to_string();
        let _ = self.emit(TypeError::PatternTypeMismatch {
            expected: format!("valid case of variant {variant_name}"),
            found: case_name.to_string(),
            span,
        });
        TypeTable::UNKNOWN
    }

    /// Resolve a for-of loop.
    ///
    /// For tuples: compile-time expansion (one copy of the body per element).
    /// For non-tuples: iterator pattern via `into_iter()` + `next()`.
    pub(super) fn resolve_for_of(&mut self, for_of: &ForOfStmt, ctx: &mut FunctionContext) {
        // Unwrap an `.enumerate()` iterable at the AST level. The elaborator
        // never resolves it as a method call, so `mc.id` carries no annotations
        // — intentional, like the `tuple.len()` short-circuits on
        // `MethodDispatch`. Reify re-detects the pattern from `for_of.iterable`.
        let (actual_iterable, is_enumerate) = util::split_enumerate(&for_of.iterable);

        // Resolve the iterable to determine its type
        let iterable_type_id = self.resolve_expr(actual_iterable, ctx, None);

        // A walk over a value already reported, or never reached, is judged no
        // further; its binding is the same.
        let unwalked = {
            let tt = self.tysys.type_table.borrow();
            if tt.is_never(iterable_type_id) {
                Some(TypeTable::NEVER)
            } else if tt.mentions_error(iterable_type_id) {
                Some(TypeTable::ERROR)
            } else {
                None
            }
        };
        if let Some(element) = unwalked {
            self.record_desugar(for_of.id, DesugarKind::ForOfNever);
            let binding_type = self.for_of_binding_type(is_enumerate, element);
            let mut scope = ctx.enter_scope();
            self.resolve_let_pattern(
                &for_of.binding,
                binding_type,
                for_of.is_mut,
                for_of.span,
                BindingSite::ForOf,
                &mut scope,
            );
            self.resolve_block(&for_of.body, &mut scope, None);
            return;
        }

        let iterable_type_id =
            if self.reports_open_pack(iterable_type_id, "walk its elements", for_of.span) {
                TypeTable::ERROR
            } else {
                iterable_type_id
            };
        // A newtype over a reference walks as that reference, unless a walk
        // answers at one of its own links.
        let iterable_type_id = self
            .wrapped_reference_view(iterable_type_id, |this| {
                WALK_TRAITS
                    .into_iter()
                    .filter_map(|(item, method)| {
                        let trait_ = this.tysys.compiler_trait_def(item)?;
                        this.trait_answering_link(iterable_type_id, None, method, Some(trait_))
                    })
                    .min()
            })
            .unwrap_or(iterable_type_id);

        // Check if it's a tuple type — looking through a single `&`/`&mut`
        // wrapper. A reference iterable (`&[..T]`) iterates element-by-ref
        // (`&T_k`), mirroring `for v of &list`.
        let tuple_info = {
            let type_table = self.tysys.type_table.borrow();
            type_table
                .as_tuple_through_ref(iterable_type_id)
                .map(|(elems, by_ref)| {
                    let has_type_pack = elems.iter().any(|e| type_table.is_type_pack(*e));
                    (elems, has_type_pack, by_ref)
                })
        };
        // TupleZip with nested TypePacks: treat as variadic so expansion
        // is deferred to monomorphization when concrete types are known.
        // `TirExprKind::TupleZip` is produced only by the `<tuple>.zip()`
        // method arm when the receiver tuple contains a `TypePack`
        // (`method_call.rs`); a concrete-tuple `.zip()` expands inline and a
        // non-tuple receiver never yields a pack-containing result. So the AST
        // shape (a `.zip()` call) plus a pack-containing result type detect the
        // deferred form without reading the resolved `iterable.kind`.
        let is_zip_variadic = matches!(
            actual_iterable,
            Expr::MethodCall(mc) if mc.method == "zip" && mc.args.is_empty()
        ) && self
            .tysys
            .type_table
            .borrow()
            .contains_type_pack(iterable_type_id);

        if let Some((elems, has_type_pack, by_ref)) = tuple_info {
            if has_type_pack || is_zip_variadic {
                self.record_desugar(for_of.id, DesugarKind::ForOfVariadic);
                self.resolve_variadic_for_of(for_of, iterable_type_id, is_enumerate, ctx);
            } else {
                self.record_desugar(for_of.id, DesugarKind::ForOfTuple);
                self.resolve_tuple_for_of(
                    for_of,
                    iterable_type_id,
                    &elems,
                    is_enumerate,
                    by_ref,
                    ctx,
                );
            }
        } else {
            // A cell walks as the `&mut` it is stored as, unless it holds an
            // iterator that is not `RefMut`: no `&mut` of that lasts across
            // turns, so the loop keeps the cell instead.
            let walks_cell = self.loop_keeps_cell(iterable_type_id);
            let iterable_type_id = if walks_cell {
                iterable_type_id
            } else {
                let mut tt = self.tysys.type_table.borrow_mut();
                tt.cell_mut_ref(iterable_type_id)
                    .unwrap_or(iterable_type_id)
            };
            let in_place = if is_enumerate {
                None
            } else {
                self.walks_place_in_place(actual_iterable, iterable_type_id, ctx)
            };
            if !is_enumerate && let Some(walk) = self.index_walk(iterable_type_id, for_of.span, ctx)
            {
                self.record_desugar(for_of.id, DesugarKind::ForOfIterator);
                let item_type = walk.item_type;
                self.sem.types.for_of_index_walks.insert(for_of.id, walk);
                let mut scope = ctx.enter_scope();
                self.resolve_let_pattern(
                    &for_of.binding,
                    item_type,
                    for_of.is_mut,
                    for_of.span,
                    BindingSite::ForOf,
                    &mut scope,
                );
                self.resolve_block(&for_of.body, &mut scope, None);
                return;
            }
            // Check that the iterable type implements IntoIterator
            let inner_type_id = self
                .tysys
                .type_table
                .borrow()
                .peel_spelled_refs(iterable_type_id);
            let implements = |this: &Self, ty: TypeId, item: CompilerItem| {
                this.tysys.compiler_trait(item).is_some_and(|trait_| {
                    this.tysys
                        .type_implements_trait(&this.annotate_ctx, ty, &trait_)
                })
            };
            // `&mut I` is an iterator only where `I: RefMut`, which a loop
            // could hold across its turns. Any other is walked through the
            // reference with a `next` on `*it` each turn, as a place is.
            let mut_pointee = self
                .tysys
                .type_table
                .borrow()
                .spelled_mut_referent(iterable_type_id);
            let through_mut = mut_pointee.filter(|&pointee| {
                implements(self, pointee, CompilerItem::Iterator)
                    && !implements(self, iterable_type_id, CompilerItem::Iterator)
                    && !self.reference_states(iterable_type_id, CompilerItem::ForOf)
                    && !self.reference_states(iterable_type_id, CompilerItem::IntoIterator)
            });
            let in_place = in_place.or(through_mut.map(|_| InPlaceWalk::EachTurn));
            let walks = |ty: TypeId| {
                WALK_TRAITS
                    .into_iter()
                    .any(|(item, _)| implements(self, ty, item))
            };
            let implements_into_iter = walks_cell
                || walks(iterable_type_id)
                || walks(inner_type_id)
                || matches!(
                    self.tysys.type_table.borrow().get(iterable_type_id),
                    ResolvedType::Unknown | ResolvedType::TypeParam { .. }
                );
            let into_iter_receiver = if implements_into_iter {
                // Reify expands the tag, so only an iterable that supports
                // iteration carries one.
                self.record_desugar(for_of.id, DesugarKind::ForOfIterator);
                if is_enumerate {
                    self.resolve_expr(&for_of.iterable, ctx, None)
                } else {
                    iterable_type_id
                }
            } else {
                if iterable_type_id != TypeTable::ERROR
                    && !self.report_unmet_trait_impl_bound(
                        iterable_type_id,
                        &[CompilerItem::IntoIterator],
                        None,
                        for_of.span,
                    )
                {
                    let type_name = self.tysys.type_table.borrow().name(iterable_type_id);
                    let _ = self.emit(TypeError::MissingTraitImpl {
                        type_name,
                        trait_name: "IntoIterator".to_string(),
                        span: for_of.span,
                    });
                }
                TypeTable::ERROR
            };
            let in_place = in_place.map(|walk| (walk, through_mut.unwrap_or(into_iter_receiver)));
            self.resolve_iterator_for_of(for_of, into_iter_receiver, in_place, ctx);
        }
    }

    /// What a for-of binds per element: the element, or `[i32, element]` under
    /// `.enumerate()`.
    fn for_of_binding_type(&self, is_enumerate: bool, element: TypeId) -> TypeId {
        if is_enumerate {
            self.tysys
                .type_table
                .borrow_mut()
                .make_tuple(vec![TypeTable::I32, element])
        } else {
            element
        }
    }

    /// Create a deferred `VariadicForOf` TIR node for `for let v of iterable`
    /// where `iterable` has a tuple type containing `TypePack` elements.
    ///
    /// The body is resolved once with the loop variable typed as an element of
    /// the pack. The monomorphizer will expand this after type substitution
    /// resolves the `TypePack` to a concrete tuple.
    fn resolve_variadic_for_of(
        &mut self,
        for_of: &ForOfStmt,
        iterable: TypeId,
        is_enumerate: bool,
        ctx: &mut FunctionContext,
    ) {
        if self.reject_expanded_control_flow(&for_of.body, "variadic") {
            return;
        }

        let unique_id = ctx.fresh_serial();

        let binding_type = {
            let (bound, _) = self
                .tysys
                .type_table
                .borrow_mut()
                .pack_walk_binding(iterable, ctx.pack_walks)
                .expect("variadic for-of requires tuple iterable");
            // Expansion supplies the index literal per unrolled element.
            self.for_of_binding_type(is_enumerate, bound)
        };

        if !self.check_pack_binding(&for_of.binding, binding_type, for_of.span) {
            return;
        }

        // Reify rebuilds the `VariadicForOf` node
        // (including the destructuring sub-bindings) from the AST + the
        // `DesugarKind::ForOfVariadic` tag. This walk binds the loop variable
        // and any destructured sub-bindings into `ctx` (recording their
        // symbols) and walks the body for its facts.
        let ctx = &mut ctx.enter_scope();
        if for_of.binding.as_name().is_none() {
            ctx.add_local_at(
                minted_name("pattern_temp", unique_id),
                binding_type,
                for_of.is_mut,
                None,
                Span::default(),
            );
        }
        self.bind_pack_binding(&for_of.binding, binding_type, for_of.is_mut, ctx);

        let index_binding = util::enumerate_index_local(is_enumerate, &for_of.binding, ctx);
        let ctx = &mut ctx.enter_enumerate_body(index_binding);
        let ctx = &mut ctx.enter_pack_walk();
        self.resolve_block(&for_of.body, ctx, None);
    }

    /// Expand `for let v of tuple { body }` by unrolling the body once per
    /// element, binding the tuple to `$tuple_N` and each element to `v` in its
    /// own block, all inside a `$tuple_for_of_N` label.
    fn resolve_tuple_for_of(
        &mut self,
        for_of: &ForOfStmt,
        iterable: TypeId,
        elems: &[TypeId],
        is_enumerate: bool,
        by_ref: bool,
        ctx: &mut FunctionContext,
    ) {
        let span = for_of.span;

        if self.reject_expanded_control_flow(&for_of.body, "tuple") {
            return;
        }
        let unique_id = ctx.fresh_serial();

        // Store iterable in a temp variable to avoid re-evaluation (reify
        // rebuilds the `$tuple_N` binding; we reserve its local slot here so
        // the walk-order local indices stay in sync with reify).
        let tuple_type_id = iterable;
        let temp_name = minted_name("tuple", unique_id);
        ctx.add_local(temp_name, tuple_type_id, false, None);

        // Capture each unrolled element's body facts separately. The
        // body is a single source sub-tree resolved once per element here;
        // without per-element capture every `AstId`-keyed map would be
        // overwritten so only the last element's facts survive (reify would
        // then dispatch every element to the last element's methods). Snapshot
        // the maps' pre-loop lengths; after each element, peel off and truncate
        // the freshly recorded tail. See `BodyFacts`.
        let overlay_base = self.sem.types.lens();
        let mut element_overlays: Vec<BodyFacts> = Vec::new();
        let instantiation = self
            .sem
            .types
            .tuple_overlays
            .get(&for_of.id)
            .map_or(0, Vec::len);
        let enclosing_home = self.infer_holes.element_home;

        for (element, &elem_type) in elems.iter().enumerate() {
            let ctx = &mut ctx.enter_scope();
            self.infer_holes.element_home = Some(ElementHome {
                for_of: for_of.id,
                instantiation,
                element,
            });

            // When iterating through a reference, the element binds by reference
            // (`&T_k`); otherwise by value. Mirrors `tuple_element_binding`.
            let bind_elem_type = if by_ref {
                self.tysys.type_table.borrow_mut().make_ref(elem_type)
            } else {
                elem_type
            };

            // Reify rebuilds the per-element block (the
            // `$tuple_N.i` field access + binding + body) from the AST + the
            // `DesugarKind::ForOfTuple` tag and per-element overlays. This walk
            // binds the loop variable(s) into `ctx` and walks the body so every
            // element's facts are captured.
            let binding_type = self.for_of_binding_type(is_enumerate, bind_elem_type);
            self.resolve_let_pattern(
                &for_of.binding,
                binding_type,
                for_of.is_mut,
                span,
                BindingSite::ForOf,
                ctx,
            );

            // Resolve the body AST (each expansion gets its own resolution with
            // different element types) for its facts.
            self.settling_selections(Undecided::Wait, |this| {
                this.resolve_block(&for_of.body, ctx, None);
            });

            // Capture this element's body annotations and reset the maps back to
            // their pre-loop state so the next element records from a clean
            // slate.
            element_overlays.push(self.sem.types.split_off(overlay_base));
        }
        self.infer_holes.element_home = enclosing_home;

        // Record this for-of's per-element overlays as one instantiation (in
        // deterministic walk order). A nested inner for-of resolves once per
        // outer element, appending one entry per outer element; reify's visit
        // counter pairs them up in the same order.
        let for_of_key = for_of.id;
        self.sem
            .types
            .tuple_overlays
            .entry(for_of_key)
            .or_default()
            .push(element_overlays);
    }

    /// Lower a non-tuple `for let v of iterable { body }` into a labelled block
    /// binding `$iter_N = iterable.into_iter()` around a `loop` that matches
    /// `$iter_N.next()`, breaking on `None`. The synthetic local and both
    /// dispatches carry no defining `AstId`, so clicking `for` does not drag the
    /// user into `Iterator::next`. `into_iter_receiver_type` is the type the
    /// loop walks `for_of.iterable` as, or `ERROR` where it cannot be iterated.
    /// `in_place` is how the loop advances the iterator a place holds, or a
    /// `&mut` points to, and that iterator's type; such a loop binds no
    /// `$iter_N`.
    fn resolve_iterator_for_of(
        &mut self,
        for_of: &ForOfStmt,
        into_iter_receiver_type: TypeId,
        in_place: Option<(InPlaceWalk, TypeId)>,
        ctx: &mut FunctionContext,
    ) {
        let span = for_of.span;
        let unique_id = ctx.fresh_serial();
        let iter_var = minted_name("iter", unique_id);
        let label = minted_name("for_of", unique_id);

        let iterator = self.tysys.compiler_trait(CompilerItem::Iterator);
        let reference_starts_its_walk =
            self.reference_states(into_iter_receiver_type, CompilerItem::ForOf);
        let reference_states_its_walk = reference_starts_its_walk
            || self.reference_states(into_iter_receiver_type, CompilerItem::IntoIterator);
        // A loop walks an iterator as it stands, a reference advancing what
        // it points to, and so a cell holding an iterator, whose `next`
        // advances what it holds.
        let walks_cell = self.loop_keeps_cell(into_iter_receiver_type);
        let walks_operand = walks_cell
            || in_place.is_some()
            || !reference_states_its_walk
                && iterator.as_ref().is_some_and(|trait_| {
                    self.tysys.type_implements_trait(
                        &self.annotate_ctx,
                        into_iter_receiver_type,
                        trait_,
                    )
                });
        // An affine value moves into the loop through `ForOf::start`, so the
        // loop owns what it walks. A copyable one walks its `IntoIterator`,
        // whose iterator shares the operand's storage where a moved one would
        // cost a copy of a list read after the loop (WEP: Affine Types).
        let walks_value = reference_starts_its_walk
            || !walks_operand
                && self.tysys.is_affine(
                    into_iter_receiver_type,
                    &self.annotate_ctx.trait_ctx.affine_params(),
                )
                && self
                    .tysys
                    .compiler_trait(CompilerItem::ForOf)
                    .is_some_and(|trait_| {
                        self.tysys.type_implements_trait(
                            &self.annotate_ctx,
                            into_iter_receiver_type,
                            &trait_,
                        )
                    });
        let (start_name, start_trait) = if walks_value {
            (
                "start",
                self.tysys.required_compiler_trait(CompilerItem::ForOf),
            )
        } else {
            (
                "into_iter",
                self.tysys
                    .required_compiler_trait(CompilerItem::IntoIterator),
            )
        };

        // `<receiver>.start()` / `.into_iter()` — the synthetic call passes
        // `call_id == None` so `record_method_dispatch` skips it; the
        // outcome's `dispatch` carries the `(self_kind, FunctionRef)` reify
        // needs to reproduce the same call shape
        // (WEP 2026-05-26).
        let (start, iter_type) = if walks_operand {
            (
                None,
                in_place.map_or(into_iter_receiver_type, |(_, iterator)| iterator),
            )
        } else {
            let outcome = self.resolve_method_call_with(
                MethodCallInput {
                    receiver: into_iter_receiver_type,
                    receiver_ast: None,
                    method_name: start_name,
                    method_id: None,
                    call_id: None,
                    defaults_site: None,
                    type_args: vec![],
                    args: &[],
                    expected_type: None,
                    span,
                    required_trait: start_trait,
                },
                ctx,
            );
            (outcome.dispatch, outcome.type_id)
        };

        // Iterator-trait conformance check, mirroring the pre-refactor
        // surface error. A `ForOf` state answers `next` without being one, and
        // so does a cell holding an iterator.
        if !walks_value
            && !walks_cell
            && !iterator.is_some_and(|trait_| {
                self.tysys
                    .type_implements_trait(&self.annotate_ctx, iter_type, &trait_)
            })
            && !matches!(
                self.tysys.type_table.borrow().get(iter_type),
                ResolvedType::Unknown | ResolvedType::Error | ResolvedType::TypeParam { .. }
            )
            && !self.report_unmet_trait_impl_bound(iter_type, &[CompilerItem::Iterator], None, span)
        {
            let type_name = self.tysys.type_table.borrow().name(iter_type);
            let _ = self.emit(TypeError::MissingTraitImpl {
                type_name,
                trait_name: "Iterator".to_string(),
                span,
            });
        }

        // `let mut $iter_N = …;` — `defining_ast_id: None` keeps this
        // synthetic local out of `local_symbols`. Reify rebuilds the `let`;
        // we reserve the local slot here for walk-order parity.
        if in_place.is_none() {
            ctx.add_local(iter_var, iter_type, /* is_mut */ true, None);
        }

        // Make `$for_of_N` visible to a body-level `break $for_of_N`
        // (no existing user does this, but the validation in `resolve_break`
        // would otherwise reject it).
        let ctx = &mut ctx.enter_label(label);

        // `$iter_N.next()` — dispatch on the `$iter_N` local, no AST. A
        // `ForOf` state turns by its own `next`; anything else is an
        // iterator, whose turn is `Iterator::next`. A kept cell's is that of
        // what it holds, which no method an impl gives the cell answers for.
        let next_receiver = if walks_cell {
            let cell_ref = self.tysys.type_table.borrow_mut().cell_mut_ref(iter_type);
            cell_ref.expect("a kept cell")
        } else {
            iter_type
        };
        let next_trait = if walks_value {
            None
        } else {
            self.tysys.required_compiler_trait(CompilerItem::Iterator)
        };
        let next_outcome = self.resolve_method_call_with(
            MethodCallInput {
                receiver: next_receiver,
                receiver_ast: None,
                method_name: "next",
                method_id: None,
                call_id: None,
                // A `ForOf` state's own `next` may declare a default, which
                // the loop fills under its own node.
                defaults_site: Some(for_of.id),
                type_args: vec![],
                args: &[],
                expected_type: None,
                span,
                required_trait: next_trait,
            },
            ctx,
        );
        let next_params = next_outcome.signature.map(|facts| {
            (facts.param_names.into_iter())
                .zip(facts.param_defaults)
                .collect::<Vec<_>>()
        });
        let next_dispatch = next_outcome.dispatch;
        let option_type = next_outcome.type_id;

        // Build the `Option::Some(<user binding>)` arm pattern directly as
        // TIR. Resolving the user's `for_of.binding` against the Item type
        // delegates name binding / destructuring to `resolve_if_pattern_inner`,
        // which preserves the binding's real `AstId` (LSP hover on the loop
        // variable still works). The wrapping `TirPattern::Variant` is
        // built by hand so the lowering never synthesises an AST node — the
        // `Some` token has no source position, so giving it one would be
        // misleading.
        let some_case_name = self
            .tysys
            .type_table
            .borrow()
            .compiler_variant_case_name(CompilerItem::OptionSome)
            .to_string();
        // `.next()` returns `Option<Item>`. Extract the `Some` payload type
        // for the binding scrutinee. Bind out of the borrow first so the
        // `get_variant_case_payload_type` call below can re-borrow `&mut self`.
        let option_shape: Option<(DefId, Vec<TypeId>)> =
            match self.tysys.type_table.borrow().get(option_type).clone() {
                ResolvedType::Variant { def, type_args } => Some((def, type_args)),
                _ => None,
            };
        let item_type = match option_shape {
            Some((def, type_args)) => {
                self.get_variant_case_payload_type(def, &some_case_name, &type_args, span)
            }
            // A non-Option `.next()` was diagnosed above, so the binding
            // carries the error.
            None => TypeTable::ERROR,
        };

        // WEP 2026-05-26: record the iterator-path
        // dispatch decision so reify can re-emit the synthetic
        // `into_iter()` / `next()` calls without re-dispatching. Only
        // record when every dispatch the loop makes succeeded (the
        // trait-check error path above bailed without resolving them).
        if let Some(next) = next_dispatch
            && let Some(next_params) = next_params
            && (walks_operand || start.is_some())
        {
            self.record_for_of_iterator(
                for_of.id,
                ForOfIteratorInfo {
                    operand_type: into_iter_receiver_type,
                    in_place: in_place.map(|(walk, _)| walk),
                    start: start.map(|start| ForOfStart {
                        def: start.method_def,
                        func: start.func,
                        self_kind: start.self_kind,
                    }),
                    next_def: next.method_def,
                    next: next.func,
                    next_self_kind: next.self_kind,
                    next_params,
                    item_type,
                    iter_type,
                },
            );
        }

        // Reify rebuilds the
        // `$for_of_N: { let mut $iter = …; loop { match $iter.next() { … } } }`
        // shape from the AST + the recorded `ForOfIteratorInfo`. This walk binds
        // the loop variable (preserving the binding's real `AstId`) and walks
        // the body for its facts.
        let mut scope = ctx.enter_scope();
        self.resolve_let_pattern(
            &for_of.binding,
            item_type,
            for_of.is_mut,
            span,
            BindingSite::ForOf,
            &mut scope,
        );
        self.resolve_block(&for_of.body, &mut scope, None);
    }

    /// How the loop advances `iterable` where it is, where it is a place
    /// holding an iterator, so a `break` leaves the place where the loop
    /// stopped. A place other than a variable is held as `&mut iterable`
    /// takes it, once, where its type lets a `&mut` outlive a turn. Reports a
    /// place it cannot write. A temporary has no other holder, and is walked
    /// as it is.
    fn walks_place_in_place(
        &mut self,
        iterable: &ast::Expr,
        iterable_type: TypeId,
        ctx: &mut FunctionContext,
    ) -> Option<InPlaceWalk> {
        let is_value_iterator = iterable_type != TypeTable::ERROR
            && !self
                .tysys
                .type_table
                .borrow()
                .is_spelled_reference(iterable_type)
            && self
                .tysys
                .compiler_trait(CompilerItem::Iterator)
                .is_some_and(|trait_| {
                    self.tysys
                        .type_implements_trait(&self.annotate_ctx, iterable_type, &trait_)
                });
        if !is_value_iterator || !self.names_storage(iterable) {
            return None;
        }
        let walk = if matches!(iterable, ast::Expr::Ident(_)) {
            InPlaceWalk::EachTurn
        } else if self.borrows_in_place(iterable_type) {
            self.resolve_written(Write::Lend(iterable), ctx);
            self.refuse_unscoped_elements(iterable, ctx);
            InPlaceWalk::Held
        } else {
            if reaches_element(iterable) {
                let _ = self.emit(TypeError::CannotMutate {
                    message: "cannot walk an element whose iterator is replaced on assignment: a `&mut` to it lasts one call, so copy it out with `let mut it = …;`, or keep it in a `Shared` cell".to_string(),
                    span: iterable.span(),
                });
            }
            InPlaceWalk::EachTurn
        };
        self.record_mut_ref(iterable, ctx);
        let refusal = if self.place_roots_at_immutable_ref(iterable) {
            Some("cannot walk an iterator through an immutable reference: a loop advances the iterator it walks, so reach it through a `&mut`".to_string())
        } else {
            self.place_roots_at_immutable_binding(iterable, ctx).map(|binding| {
                format!("cannot walk immutable variable '{binding}': a loop advances the iterator it walks, so declare it `let mut`")
            })
        };
        if let Some(message) = refusal {
            let _ = self.emit(TypeError::CannotMutate {
                message,
                span: iterable.span(),
            });
        }
        Some(walk)
    }

    /// Whether `expr` names storage: a variable, what a reference points to,
    /// and a field or element of either, the reference read implicitly or
    /// not: `x`, `self.f`, `f().g[i]` where `f` returns a reference.
    fn names_storage(&self, expr: &ast::Expr) -> bool {
        let projects_storage = |base: &ast::Expr| {
            self.names_storage(base)
                || self
                    .sem
                    .types
                    .expression_types
                    .get(&base.id())
                    .is_some_and(|&ty| self.tysys.type_table.borrow().is_spelled_reference(ty))
        };
        match expr {
            ast::Expr::Ident(_) => true,
            ast::Expr::Unary(u) => u.op == ast::UnaryOp::Deref,
            ast::Expr::FieldAccess(fa) => projects_storage(&fa.expr),
            ast::Expr::Index(idx) => projects_storage(&idx.expr),
            _ => false,
        }
    }

    /// Whether an `IntoIterator` or `ForOf` (`item`) written for the reference
    /// `operand` itself says what a walk of it is. It answers first, as a
    /// reference's own impl always does. A newtype inherits its base's, a link
    /// at a time.
    fn reference_states(&self, operand: TypeId, item: CompilerItem) -> bool {
        let tt = self.tysys.type_table.borrow();
        let walk_trait = self
            .tysys
            .compiler_trait(item)
            .and_then(|fq| fq.canonical());
        tt.spelled_ref_kind(operand)
            .zip(tt.spelled_ref_pointee(operand))
            .zip(walk_trait)
            .is_some_and(|((kind, referent), trait_)| {
                std::iter::successors(Some(referent), |&link| match tt.get(link) {
                    ResolvedType::Newtype { base_type, .. } => Some(*base_type),
                    _ => None,
                })
                .map(|link| tt.fq_type_name(link))
                .filter(|name| name.binder_name().is_none())
                .any(|name| {
                    self.tysys
                        .trait_env
                        .methodful_impls_by_receiver(
                            &Receiver::RefTo(kind, name.head_only()),
                            trait_,
                        )
                        .any(|entry| {
                            self.tysys
                                .impl_reaches_instance(&self.annotate_ctx, entry, operand)
                        })
                })
            })
    }

    /// Whether a loop over `operand` keeps it as a cell and advances what it
    /// holds by a call each turn: it holds an iterator that the `&mut` the
    /// cell is stored as does not walk, since that iterator is not `RefMut`.
    fn loop_keeps_cell(&self, operand: TypeId) -> bool {
        let Some(cell_ref) = self.tysys.type_table.borrow_mut().cell_mut_ref(operand) else {
            return false;
        };
        let held = self
            .tysys
            .type_table
            .borrow()
            .spelled_ref_pointee(cell_ref)
            .expect("a `&mut`");
        self.tysys
            .compiler_trait(CompilerItem::Iterator)
            .is_some_and(|iterator| {
                let implements = |ty: TypeId| {
                    self.tysys
                        .type_implements_trait(&self.annotate_ctx, ty, &iterator)
                };
                implements(held) && !implements(cell_ref)
            })
    }

    /// The walk `for let v of &mut c` takes by index where `&mut c` states no
    /// walk of its own and `c` reads and assigns its elements at an `i32`:
    /// each element held for one turn and assigned back as the turn ends, so
    /// a write through `v` reaches `c` whatever the element's type (WEP:
    /// Writable References).
    fn index_walk(
        &mut self,
        operand: TypeId,
        span: Span,
        ctx: &mut FunctionContext,
    ) -> Option<ForOfIndexWalk> {
        let container = self
            .tysys
            .type_table
            .borrow()
            .spelled_mut_referent(operand)?;
        let states_its_walk = [CompilerItem::IntoIterator, CompilerItem::ForOf]
            .into_iter()
            .any(|item| {
                self.reference_states(operand, item)
                    && self.tysys.compiler_trait(item).is_some_and(|trait_| {
                        self.tysys
                            .type_implements_trait(&self.annotate_ctx, operand, &trait_)
                    })
            });
        let sequence = self.tysys.compiler_trait(CompilerItem::Sequence)?;
        if states_its_walk
            || !self
                .tysys
                .type_implements_trait(&self.annotate_ctx, container, &sequence)
        {
            return None;
        }
        let lookup = self.tysys.newtype_base_lookup(container);
        let (read, _) = self.index_lookup_or_newtype_base(container, lookup, |s, t| {
            s.find_index_value_trait_impl(t, Some(TypeTable::I32))
        })?;
        let (write, _) = self.index_lookup_or_newtype_base(container, lookup, |s, t| {
            s.find_index_assign_trait_impl(t, Some(TypeTable::I32))
        })?;
        let len = self
            .resolve_method_call_with(
                MethodCallInput {
                    receiver: operand,
                    receiver_ast: None,
                    method_name: "len",
                    method_id: None,
                    call_id: None,
                    defaults_site: None,
                    type_args: vec![],
                    args: &[],
                    expected_type: None,
                    span,
                    required_trait: self.tysys.required_compiler_trait(CompilerItem::Sequence),
                },
                ctx,
            )
            .dispatch?;
        let read_func = self.indexing_function_ref(&read, "index_value", span);
        let write_func = self.indexing_function_ref(&write, "index_assign", span);
        Some(ForOfIndexWalk {
            len: ForOfStart {
                def: len.method_def,
                func: len.func,
                self_kind: len.self_kind,
            },
            read: OperatorDispatch {
                function_ref: read_func,
                method_def: Some(read.method_def),
                self_kind: read.self_kind,
                arg_ref_wraps: vec![false],
                return_type: read.output_type,
                needs_deref: false,
            },
            write: OperatorDispatch {
                function_ref: write_func,
                method_def: Some(write.method_def),
                self_kind: write.self_kind,
                arg_ref_wraps: vec![false, false],
                return_type: TypeTable::UNIT,
                needs_deref: false,
            },
            item_type: self
                .tysys
                .type_table
                .borrow_mut()
                .make_mut_ref(read.output_type),
        })
    }

    /// Report a `break` or `continue` written in a for-of the compiler expands:
    /// the expansion leaves neither a loop to name. `kind` names the for-of.
    fn reject_expanded_control_flow(&self, body: &Block, kind: &str) -> bool {
        let mut finder = LoopControlFlowFinder { found: None };
        finder.visit_block(body);
        let Some((written, span)) = finder.found else {
            return false;
        };
        let _ = self.emit(TypeError::InvalidPattern {
            message: format!(
                "`{written}` is not allowed inside a {kind} for-of loop (the loop is expanded at compile time)"
            ),
            span,
        });
        true
    }

    pub(super) fn resolve_break(&mut self, break_stmt: &BreakStmt, ctx: &mut FunctionContext) {
        // Resolve the break value against the target block's expected type
        // so that literals coerce correctly (e.g. `break label: 10` when the
        // block is used as `let x: i64 = label: { ... }`).
        let expected = break_stmt.label.as_ref().and_then(|label| {
            ctx.labeled_block_targets
                .iter()
                .rev()
                .find(|t| &t.label == label)
                .and_then(|t| t.expected_type)
        });
        let value = break_stmt
            .value
            .as_ref()
            .map(|v| self.resolve_expr(v, ctx, expected));

        // Validate that the target label exists
        if let Some(label) = &break_stmt.label
            && !ctx.active_labels.iter().any(|l| l == label)
        {
            let _ = self.emit(TypeError::UnknownBreakLabel {
                label: label.clone(),
                span: break_stmt.span,
            });
        }

        // Record the branch this break contributes to its labeled block; a
        // valueless one yields unit. Scan innermost-first, matching the
        // `expected_type` lookup above and WIR `br` depth resolution.
        if let Some(label) = &break_stmt.label {
            let branch_type = value.unwrap_or(TypeTable::UNIT);
            let value_id = break_stmt.value.as_ref().map(|v| v.id());
            for target in ctx.labeled_block_targets.iter_mut().rev() {
                if &target.label == label {
                    target.break_types.push((value_id, branch_type));
                    break;
                }
            }
        }

        // Reify rebuilds the `Break` stmt.
    }

    /// Resolve a `while` or `while let` into a `loop`: the former guarded by
    /// `if !cond { break; }`, the latter by `match expr { pat => B, _ => break }`.
    /// A naked `break` / `continue` in the body already targets that synthesised
    /// loop, so unlike the C-style `for` no label re-targeting is needed.
    pub(super) fn resolve_while(&mut self, w: &WhileStmt, ctx: &mut FunctionContext) {
        // Reify rebuilds the `loop { if !cond { break }
        // B }` (or `loop { match e { pat => B, _ => break } }`) shape from the
        // `DesugarKind::While` / `WhileLetChain` tag + the AST. This walk
        // resolves the condition / scrutinees and walks the body for facts.
        match &w.condition {
            Condition::Expr(cond_expr) => {
                self.record_desugar(w.id, DesugarKind::While);
                self.resolve_condition_expr(cond_expr, ctx);
                self.resolve_block(&w.body, ctx, None);
            }
            Condition::LetChain { elements, .. } => {
                self.record_desugar(w.id, DesugarKind::WhileLetChain);
                // The else-branch (an unconditional `break`) is rebuilt by reify;
                // the body walk only binds the chain patterns and walks the
                // then-body for facts.
                let ctx = &mut ctx.enter_scope();
                self.resolve_let_chain_operands(elements, ctx);
                self.resolve_block_with_position(&w.body, ctx, None, false);
            }
        }
    }

    /// Resolve a C-style `for` as `{ init; loop { if !cond { break; } $for_N_body: { B } update; } }`,
    /// where a `continue` breaks `B`'s label so `update` still runs.
    pub(super) fn resolve_for(&mut self, f: &ForStmt, ctx: &mut FunctionContext) {
        self.record_desugar(f.id, DesugarKind::CStyleFor);
        let body_label = for_body_label(ctx.fresh_serial());

        // The outer scope holds `init`'s bindings so the loop body can see
        // them while the surrounding function cannot.
        let ctx = &mut ctx.enter_scope();

        // Reify rebuilds the C-style-for desugar
        // (`{ init; loop { if !cond { break } $for_N_body: { B } update } }`,
        // or the let-chain form, as `while` has) from the `DesugarKind::CStyleFor`
        // tag + the AST. This walk resolves `init` / the condition, binds the
        // chain's patterns, and walks the body + update for their facts.
        // Body and update are resolved here (not up-front) because in the
        // let-chain form the chain's bindings must be in scope for both — see
        // `lib/core/prelude/string.wado::String::find_char`.
        if let Some(init) = &f.init {
            self.resolve_stmt(init, ctx);
        }
        match &f.condition {
            None => {
                self.resolve_for_labeled_body(&body_label, &f.body, ctx);
                self.resolve_for_update(f.update.as_ref(), ctx);
            }
            Some(Condition::Expr(cond_expr)) => {
                self.resolve_condition_expr(cond_expr, ctx);
                self.resolve_for_labeled_body(&body_label, &f.body, ctx);
                self.resolve_for_update(f.update.as_ref(), ctx);
            }
            Some(Condition::LetChain { elements, .. }) => {
                let ctx = &mut ctx.enter_scope();
                self.resolve_let_chain_operands(elements, ctx);
                self.resolve_for_labeled_body(&body_label, &f.body, ctx);
                self.resolve_for_update(f.update.as_ref(), ctx);
            }
        }
    }

    /// Resolve a for loop's body under its continue-retarget label, which
    /// validates as a known break target inside it.
    fn resolve_for_labeled_body(
        &mut self,
        body_label: &str,
        body: &Block,
        ctx: &mut FunctionContext,
    ) {
        // Reify rebuilds the labeled body block.
        self.resolve_block(body, &mut ctx.enter_label(body_label.to_string()), None);
    }

    /// Resolve a for loop's optional update expression for its facts
    ///.
    fn resolve_for_update(&mut self, update: Option<&Expr>, ctx: &mut FunctionContext) {
        if let Some(u) = update {
            self.resolve_expr(u, ctx, None);
        }
    }
}

impl TypeSystem {
    /// [`TypeTable::peel_refs`] of `type_id`, and the reference kind a
    /// binding beneath takes under match ergonomics: any `&` downgrades `&mut`.
    pub(super) fn peel_scrutinee_refs(
        &self,
        type_id: TypeId,
        ref_binding: RefBinding,
    ) -> (TypeId, RefBinding) {
        let (kinds, matched) = self.type_table.borrow().reference_path(type_id);
        let ref_binding =
            kinds
                .into_iter()
                .fold(ref_binding, |binding, kind| match (kind, binding) {
                    (RefKind::ImmutableReference, _) => RefBinding::Ref,
                    (RefKind::Mut, RefBinding::None) => RefBinding::MutRef,
                    (RefKind::Mut, binding) => binding,
                });
        (matched, ref_binding)
    }

    /// Whether a struct pattern's qualifier declares the scrutinee's own head;
    /// an unplaced qualifier is left to its unresolved-name diagnostic.
    fn pattern_qualifier_matches(&self, site: Option<AstId>, head: StructDef) -> bool {
        let Some(written) = site.and_then(|site| self.resolutions.declared_if_walked(site)) else {
            return true;
        };
        head.decl() == Some(written)
    }
}

/// Why a pattern that tests its value can fail, read off its shape alone.
fn refutable_shape(pattern: &Pattern) -> Option<String> {
    match pattern {
        Pattern::Literal {
            value: ast::Literal::Null,
            ..
        } => Some("`null` may not match".to_string()),
        Pattern::Literal { .. } => Some("literal patterns may not match".to_string()),
        Pattern::Variant { .. } => Some(format!(
            "`{}` may not match",
            unparse_pattern_source(pattern)
        )),
        Pattern::Or(_) => Some("or-patterns may not match".to_string()),
        Pattern::Range { .. } => Some("range patterns may not match".to_string()),
        Pattern::Equal { .. } => Some("`==` patterns may not match".to_string()),
        Pattern::Ident { .. }
        | Pattern::MutIdent { .. }
        | Pattern::Wildcard
        | Pattern::Tuple(..)
        | Pattern::Struct { .. }
        | Pattern::Typed { .. }
        | Pattern::Error(_) => None,
    }
}

/// The subpatterns a pattern reaches through the scrutinee's shape; `None` for
/// one whose own checks stay sound over an ERROR scrutinee.
fn shape_checked_subpatterns(pattern: &Pattern) -> Option<Vec<&Pattern>> {
    match pattern {
        Pattern::Tuple(patterns, _) => Some(patterns.iter().collect()),
        Pattern::Struct { fields, .. } => Some(fields.iter().map(|f| &f.pattern).collect()),
        Pattern::Variant { bindings, .. } => Some(bindings.iter().collect()),
        Pattern::Ident { .. }
        | Pattern::MutIdent { .. }
        | Pattern::Wildcard
        | Pattern::Literal { .. }
        | Pattern::Range { .. }
        | Pattern::Equal { .. }
        | Pattern::Or(_)
        | Pattern::Typed { .. }
        | Pattern::Error(_) => None,
    }
}

/// Collect `(binding_name -> AstId)` from an AST `Pattern`. Used by the
/// or-pattern handler to align every alternative's `defining_ast_id` with
/// the first alternative's source node, so that LSP jump-to-def from a use
/// in the arm body lands on the first alternative's binding.
pub(super) fn collect_ast_pattern_binding_ids(
    pattern: &Pattern,
    out: &mut hashmap::IndexMap<String, AstId>,
) {
    match pattern {
        Pattern::Ident { id, name, .. } | Pattern::MutIdent { id, name, .. } => {
            out.entry(name.clone()).or_insert(*id);
        }
        Pattern::Tuple(patterns, _) => {
            for p in patterns {
                collect_ast_pattern_binding_ids(p, out);
            }
        }
        Pattern::Variant { bindings, .. } => {
            for p in bindings {
                collect_ast_pattern_binding_ids(p, out);
            }
        }
        Pattern::Struct { fields, .. } => {
            for f in fields {
                collect_ast_pattern_binding_ids(&f.pattern, out);
            }
        }
        Pattern::Or(alternatives) => {
            if let Some(first) = alternatives.first() {
                collect_ast_pattern_binding_ids(first, out);
            }
        }
        Pattern::Typed { pattern, .. } => collect_ast_pattern_binding_ids(pattern, out),
        Pattern::Wildcard
        | Pattern::Literal { .. }
        | Pattern::Range { .. }
        | Pattern::Equal { .. }
        | Pattern::Error(_) => {}
    }
}

/// The names, local indices and types a TIR pattern binds, by name. An
/// or-pattern binds what its first alternative does.
pub(super) fn collect_pattern_bindings_with_index(
    pattern: &TirPattern,
) -> Vec<(String, u32, tir::TypeId)> {
    let mut bindings = Vec::new();
    collect_pattern_bindings_with_index_inner(pattern, &mut bindings);
    bindings.sort_by(|a, b| a.0.cmp(&b.0));
    bindings
}

fn collect_pattern_bindings_with_index_inner(
    pattern: &TirPattern,
    out: &mut Vec<(String, u32, tir::TypeId)>,
) {
    match pattern {
        TirPattern::Binding {
            name,
            local_index,
            type_id,
        }
        | TirPattern::Narrow {
            name: Some(name),
            local_index,
            type_id,
            ..
        } => {
            out.push((name.clone(), *local_index, *type_id));
        }
        TirPattern::Tuple(patterns, _) => {
            for p in patterns {
                collect_pattern_bindings_with_index_inner(p, out);
            }
        }
        TirPattern::Variant { bindings, .. } => {
            for p in bindings {
                collect_pattern_bindings_with_index_inner(p, out);
            }
        }
        TirPattern::Struct { fields, .. } => {
            for f in fields {
                collect_pattern_bindings_with_index_inner(&f.pattern, out);
            }
        }
        TirPattern::Or(alternatives) => {
            collect_pattern_bindings_with_index_inner(&alternatives[0], out);
        }
        TirPattern::Wildcard
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::ConstantValue { .. }
        | TirPattern::Range { .. }
        | TirPattern::PerInstance { .. }
        | TirPattern::Narrow { name: None, .. } => {}
    }
}

/// Remap a specific `local_index` in a pattern to a new value.
pub(super) fn remap_pattern_local(pattern: &mut TirPattern, from: u32, to: u32) {
    match pattern {
        TirPattern::Binding { local_index, .. } => {
            if *local_index == from {
                *local_index = to;
            }
        }
        TirPattern::Narrow {
            local_index, test, ..
        } => {
            if *local_index == from {
                *local_index = to;
                remap_local_reads(test, from, to);
            }
        }
        TirPattern::Tuple(patterns, _) => {
            for p in patterns {
                remap_pattern_local(p, from, to);
            }
        }
        TirPattern::Variant { bindings, .. } => {
            for p in bindings {
                remap_pattern_local(p, from, to);
            }
        }
        TirPattern::Struct { fields, .. } => {
            for f in fields {
                remap_pattern_local(&mut f.pattern, from, to);
            }
        }
        TirPattern::Or(alternatives) => {
            for p in alternatives {
                remap_pattern_local(p, from, to);
            }
        }
        TirPattern::Wildcard
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::ConstantValue { .. }
        | TirPattern::Range { .. }
        | TirPattern::PerInstance { .. } => {}
    }
}

/// A primitive integer's `MIN` / `MAX` written as a pattern (`i32::MIN`), its
/// qualifier resolved at its own site: the integer type and the value. `None`
/// for anything else.
pub(super) fn primitive_int_limit(
    qualifier: Option<&Type>,
    const_name: &str,
    resolutions: &Resolutions,
) -> Option<(PrimitiveType, i128)> {
    let owner = assoc_const_owner(qualifier, resolutions)?;
    let prim = resolutions.defs().primitive(owner)?;
    let (min, max) = prim.int_range()?;
    match const_name {
        "MIN" => Some((prim, min)),
        "MAX" => Some((prim, max)),
        _ => None,
    }
}

/// The float type owning the limit `qualifier::const_name` (`f64::INFINITY`).
pub(super) fn primitive_float_limit_owner(
    qualifier: Option<&Type>,
    const_name: &str,
    resolutions: &Resolutions,
) -> Option<PrimitiveType> {
    let owner = assoc_const_owner(qualifier, resolutions)?;
    let prim = resolutions.defs().primitive(owner)?;
    FloatFormat::of(prim)?.limit(const_name).map(|_| prim)
}

/// The first statement in a for-of's body that names the loop itself. The
/// compiler expands such a loop, so no such name survives.
struct LoopControlFlowFinder {
    found: Option<(&'static str, Span)>,
}

impl AstVisitor<'_> for LoopControlFlowFinder {
    fn visit_stmt(&mut self, stmt: &Stmt) {
        if self.found.is_some() {
            return;
        }
        match stmt {
            Stmt::Break(b) if b.label.is_none() => self.found = Some(("break", b.span)),
            Stmt::Continue(c) => self.found = Some(("continue", c.span)),
            // A loop owns the `break` and `continue` its body writes. What
            // drives the loop is still the enclosing block's, so the header is
            // walked and the body is not.
            Stmt::While(w) => self.visit_condition(&w.condition),
            Stmt::For(f) => {
                if let Some(init) = &f.init {
                    self.visit_stmt(init);
                }
                if let Some(condition) = &f.condition {
                    self.visit_condition(condition);
                }
                if let Some(update) = &f.update {
                    self.visit_expr(update);
                }
            }
            Stmt::ForOf(f) => self.visit_expr(&f.iterable),
            Stmt::Loop(_) => {}
            // `return` and `task return` leave the enclosing function and
            // `break LABEL` leaves a labeled block. Expansion moves none of
            // those targets, so each is walked for what it carries.
            Stmt::Break(_)
            | Stmt::Let(_)
            | Stmt::Expr(_)
            | Stmt::Return(_)
            | Stmt::TaskReturn(_)
            | Stmt::If(_)
            | Stmt::Match(_)
            | Stmt::Assert(_)
            | Stmt::LabeledBlock(_)
            | Stmt::Item(_)
            | Stmt::Error(_) => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        if self.found.is_some() {
            return;
        }
        // A closure is a function boundary, so what it writes is its own.
        if matches!(expr, Expr::Closure(_)) {
            return;
        }
        walk_expr(self, expr);
    }

    /// A declaration written in the body carries its own bodies.
    fn visit_item(&mut self, _item: &Item) {}
}

/// Whether the place `expr` is stored in an element, rather than reached
/// through a reference.
fn reaches_element(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Index(_) => true,
        ast::Expr::FieldAccess(fa) => reaches_element(&fa.expr),
        _ => false,
    }
}
