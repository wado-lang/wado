//! TIR traversal: `TirMutVisitor` to mutate, `TirRefVisitor` to analyse,
//! `TirOptVisitor` to mutate with change tracking. Plus a few shared TIR queries.

use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::tir::{
    FunctionKind, MonomorphInfo, TirBlock, TirExpr, TirExprKind, TirFunction, TirGlobal, TirLocal,
    TirPattern, TirStmt, TirStmtKind, TirStruct, TirTypeParam, TirVariantDecl, TypeId,
    capture_source_locals,
};

/// Trait for mutable traversal of TIR trees.
///
/// Override `visit_*` methods to add custom logic at specific nodes.
/// Call the corresponding `walk_*` method within your override to recurse into children.
/// The default implementations simply delegate to `walk_*`.
///
/// The walks hand every `TypeId` a node holds to [`Self::visit_type_id`]. They
/// destructure each node in full, so a field added to the TIR fails to compile
/// here until the walk visits it.
pub trait TirMutVisitor {
    fn visit_type_id(&mut self, _type_id: &mut TypeId) {}
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.walk_expr(expr);
    }
    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        self.walk_stmt(stmt);
    }
    fn visit_block(&mut self, block: &mut TirBlock) {
        self.walk_block(block);
    }
    fn visit_pattern(&mut self, pattern: &mut TirPattern) {
        self.walk_pattern(pattern);
    }

    fn visit_type_ids(&mut self, type_ids: &mut [TypeId]) {
        for type_id in type_ids {
            self.visit_type_id(type_id);
        }
    }

    /// [`Self::walk_expr`], stopping at a closure body, whose locals and jumps
    /// are its own frame's.
    fn walk_expr_in_frame(&mut self, expr: &mut TirExpr) {
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
        }
    }

    /// The function's signature, locals and body.
    fn walk_function(&mut self, func: &mut TirFunction) {
        let TirFunction {
            name: _,
            def_id: _,
            module_source: _,
            visibility: _,
            is_export: _,
            is_async: _,
            type_params,
            impl_type_params,
            effect_params: _,
            impl_effect_params: _,
            impl_origin: _,
            monomorph_info,
            method_info: _,
            params,
            return_type,
            task_return_type,
            effects: _,
            immediates: _,
            declared: _,
            body,
            span: _,
            local_count: _,
            locals,
            address_taken_locals: _,
            walks: _,
            is_cm_binding: _,
            is_cm_export: _,
            inline_hint: _,
            compiler_item: _,
            optimizer_callee: _,
            export_name: _,
            allocator_tag: _,
            kind,
        } = func;
        self.walk_type_params(type_params);
        self.walk_type_params(impl_type_params);
        if let Some(info) = monomorph_info {
            self.walk_monomorph_info(info);
        }
        for param in params {
            self.visit_type_id(&mut param.type_id);
        }
        self.visit_type_id(return_type);
        if let Some(task_return_type) = task_return_type {
            self.visit_type_id(task_return_type);
        }
        self.walk_locals(locals);
        match kind {
            FunctionKind::ValueCopy { type_id } => self.visit_type_id(type_id),
            FunctionKind::FnCanonicalDispatch {
                arity: _,
                return_type,
            } => self.visit_type_id(return_type),
            FunctionKind::Regular
            | FunctionKind::UncheckedTwin { of: _ }
            | FunctionKind::DefaultHolder { of: _, index: _ }
            | FunctionKind::TraitDefault { of: _ }
            | FunctionKind::ContractReport
            | FunctionKind::Dispatcher { slot: _ } => {}
        }
        if let Some(body) = body {
            self.visit_block(body);
        }
    }

    fn walk_global(&mut self, global: &mut TirGlobal) {
        self.visit_type_id(&mut global.ty);
        self.visit_expr(global.init.slot_expr_mut());
    }

    fn walk_struct(&mut self, decl: &mut TirStruct) {
        let TirStruct {
            def: _,
            type_args,
            name: _,
            module_source: _,
            visibility: _,
            type_params,
            monomorph_info,
            fields,
            span: _,
            wire_name_policy: _,
            doc: _,
        } = decl;
        self.visit_type_ids(type_args);
        self.walk_type_params(type_params);
        if let Some(info) = monomorph_info {
            self.walk_monomorph_info(info);
        }
        for field in fields {
            self.visit_type_id(&mut field.type_id);
            if let Some(default) = &mut field.default_expr {
                self.visit_expr(default);
            }
        }
    }

    fn walk_variant_decl(&mut self, decl: &mut TirVariantDecl) {
        let TirVariantDecl {
            def: _,
            name: _,
            module_source: _,
            visibility: _,
            type_params,
            cases,
            span: _,
            wire_name_policy: _,
            wire_tag: _,
            doc: _,
        } = decl;
        self.walk_type_params(type_params);
        for case in cases {
            self.visit_type_id(&mut case.payload);
        }
    }

    fn walk_type_params(&mut self, type_params: &mut [TirTypeParam]) {
        for param in type_params {
            if let Some(default) = &mut param.default {
                self.visit_type_id(default);
            }
        }
    }

    fn walk_monomorph_info(&mut self, info: &mut MonomorphInfo) {
        let MonomorphInfo {
            generic_name: _,
            impl_type_args,
            method_type_args,
        } = info;
        self.visit_type_ids(impl_type_args);
        self.visit_type_ids(method_type_args);
    }

    fn walk_locals(&mut self, locals: &mut [TirLocal]) {
        for local in locals {
            self.visit_type_id(&mut local.type_id);
        }
    }

    fn walk_block(&mut self, block: &mut TirBlock) {
        for stmt in &mut block.stmts {
            self.visit_stmt(stmt);
        }
    }

    fn walk_stmt(&mut self, stmt: &mut TirStmt) {
        match &mut stmt.kind {
            TirStmtKind::Let {
                name: _,
                local_index: _,
                is_mut: _,
                type_id,
                value,
                storage: _,
            } => {
                self.visit_type_id(type_id);
                if let Some(value) = value {
                    self.visit_expr(value);
                }
            }
            TirStmtKind::Expr(expr) => {
                self.visit_expr(expr);
            }
            TirStmtKind::Return { value } => {
                if let Some(expr) = value {
                    self.visit_expr(expr);
                }
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_block);
                if let Some(else_blk) = else_block {
                    self.visit_block(else_blk);
                }
            }
            TirStmtKind::Loop { body } => {
                self.visit_block(body);
            }
            TirStmtKind::Break { label: _, value } => {
                if let Some(v) = value {
                    self.visit_expr(v);
                }
            }
            TirStmtKind::Continue => {}
            TirStmtKind::LabeledBlock { label: _, block } => {
                self.visit_block(block);
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                self.visit_pattern(pattern);
                self.visit_expr(value);
            }
            TirStmtKind::TaskReturn { value } => self.visit_expr(value),
            TirStmtKind::Yield { value, leave } => {
                self.visit_expr(value);
                self.visit_block(leave);
            }
            TirStmtKind::WalkLoop {
                call,
                lent: _,
                body,
            } => {
                self.visit_expr(call);
                self.visit_block(body);
            }
            TirStmtKind::LeaveWalk { lent: _ } => {}
            TirStmtKind::VariadicForOf {
                iterable,
                binding_name: _,
                binding_local: _,
                is_mut: _,
                body,
                destructured: _,
                unique_id: _,
                by_ref: _,
                is_enumerate: _,
                walk: _,
                moves: _,
            } => {
                self.visit_expr(iterable);
                self.visit_block(body);
            }
        }
    }

    fn walk_pattern(&mut self, pattern: &mut TirPattern) {
        match pattern {
            TirPattern::Wildcard | TirPattern::Literal(_) => {}
            TirPattern::Binding {
                name: _,
                local_index: _,
                type_id,
            } => self.visit_type_id(type_id),
            TirPattern::Tuple(patterns, _) => {
                for p in patterns {
                    self.visit_pattern(p);
                }
            }
            TirPattern::Variant {
                enum_type,
                variant_name: _,
                case_index: _,
                bindings,
                payload_type,
                span: _,
            } => {
                self.visit_type_id(enum_type);
                self.visit_type_id(payload_type);
                for binding in bindings {
                    self.visit_pattern(binding);
                }
            }
            TirPattern::Enum {
                enum_type,
                case_name: _,
                case_index: _,
            } => self.visit_type_id(enum_type),
            TirPattern::Range {
                start: _,
                end: _,
                inclusive: _,
                is_unsigned: _,
            } => {}
            TirPattern::PerInstance {
                pattern: _,
                scrutinee_type,
                span: _,
            } => self.visit_type_id(scrutinee_type),
            TirPattern::ConstantValue { expr } => self.visit_expr(expr),
            TirPattern::Narrow {
                name: _,
                local_index: _,
                type_id,
                test,
                shown: _,
            } => {
                self.visit_type_id(type_id);
                self.visit_expr(test);
            }
            TirPattern::Struct {
                struct_type,
                fields,
                has_rest: _,
                span: _,
            } => {
                self.visit_type_id(struct_type);
                for field in fields {
                    self.visit_pattern(&mut field.pattern);
                }
            }
            TirPattern::Or(alternatives) => {
                for p in alternatives {
                    self.visit_pattern(p);
                }
            }
        }
    }

    fn walk_expr(&mut self, expr: &mut TirExpr) {
        self.visit_type_id(&mut expr.type_id);
        match &mut expr.kind {
            TirExprKind::IntLiteral { value: _, repr: _ }
            | TirExprKind::FloatLiteral { value: _, repr: _ }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::Local { index: _, name: _ }
            | TirExprKind::GlobalVarGet {
                module_source: _,
                name: _,
            }
            | TirExprKind::Capture { index: _, name: _ } => {}
            TirExprKind::FuncRef {
                module_source: _,
                name: _,
                type_args,
                template: _,
            } => self.visit_type_ids(type_args),
            TirExprKind::EnumConstruct {
                enum_type,
                case_index: _,
                case_name: _,
            } => self.visit_type_id(enum_type),
            TirExprKind::GlobalVarSet {
                module_source: _,
                name: _,
                value,
            } => {
                self.visit_expr(value);
            }
            TirExprKind::Binary { left, op: _, right } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            TirExprKind::Convert {
                expr: inner,
                target_type,
            } => {
                self.visit_type_id(target_type);
                self.visit_expr(inner);
            }
            TirExprKind::Reinterpret { expr: inner } => self.visit_expr(inner),
            TirExprKind::TypePackExpansion {
                call_expr,
                pack_type_id,
                walk: _,
            } => {
                self.visit_type_id(pack_type_id);
                self.visit_expr(call_expr);
            }
            TirExprKind::VariantPayload {
                expr: inner,
                case_index: _,
                payload_type,
            } => {
                self.visit_type_id(payload_type);
                self.visit_expr(inner);
            }
            TirExprKind::Unary { op: _, expr: inner }
            | TirExprKind::Move { expr: inner }
            | TirExprKind::ListViewOf { value: inner, .. }
            | TirExprKind::Widen { value: inner }
            | TirExprKind::FieldAccess {
                expr: inner,
                field_index: _,
            }
            | TirExprKind::TupleSpread { expr: inner }
            | TirExprKind::TupleZip { expr: inner }
            | TirExprKind::TupleLen { expr: inner }
            | TirExprKind::VariantTag { expr: inner }
            | TirExprKind::VariantTest {
                expr: inner,
                case_index: _,
                case_name: _,
            } => {
                self.visit_expr(inner);
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                binding_name: _,
                binding_local: _,
                destructure,
                body,
                unique_id: _,
                is_enumerate: _,
                walk: _,
            } => {
                self.visit_expr(iterable);
                for stmt in destructure {
                    self.visit_stmt(stmt);
                }
                self.visit_expr(body);
            }
            TirExprKind::Assign { target, value }
            | TirExprKind::Index {
                expr: target,
                index: value,
            } => {
                self.visit_expr(target);
                self.visit_expr(value);
            }
            TirExprKind::Call {
                func,
                type_args,
                args,
            } => {
                if let Some(info) = &mut func.monomorph_info {
                    self.walk_monomorph_info(info);
                }
                self.visit_type_ids(type_args);
                for arg in args {
                    self.visit_expr(&mut arg.expr);
                }
            }
            TirExprKind::CmRawCall { target: _, args } => {
                for arg in args {
                    self.visit_expr(arg);
                }
            }
            TirExprKind::Block(block) => {
                self.visit_block(block);
            }
            TirExprKind::LabeledBlock {
                label: _,
                block,
                result_type,
            } => {
                self.visit_type_id(result_type);
                self.visit_block(block);
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_branch);
                if let Some(else_blk) = else_branch {
                    self.visit_block(else_blk);
                }
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.visit_expr(scrutinee);
                for arm in arms {
                    self.visit_pattern(&mut arm.pattern);
                    if let Some(guard) = &mut arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&mut arm.body);
                }
            }
            TirExprKind::StructLiteral {
                struct_type,
                struct_name: _,
                fields,
            } => {
                self.visit_type_id(struct_type);
                for field in fields {
                    self.visit_expr(&mut field.value);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for elem in elements {
                    self.visit_expr(elem);
                }
            }
            TirExprKind::Closure {
                params,
                body,
                captures,
                functor_id: _,
                address_taken_locals: _,
                body_locals,
            } => {
                self.walk_locals(params);
                for capture in captures {
                    self.visit_type_id(&mut capture.type_id);
                }
                self.walk_locals(body_locals);
                self.visit_expr(body);
            }
            TirExprKind::VariantConstruct {
                variant_type,
                case_index: _,
                case_name: _,
                payload,
            } => {
                self.visit_type_id(variant_type);
                if let Some(payload_expr) = payload {
                    self.visit_expr(payload_expr);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.visit_expr(callee);
                for arg in args {
                    self.visit_expr(arg);
                }
            }
            TirExprKind::WithHandler {
                bindings,
                body,
                result_type,
            } => {
                self.visit_type_id(result_type);
                for binding in bindings {
                    self.visit_type_ids(&mut binding.trait_type_args);
                    self.visit_type_id(&mut binding.handler_type);
                    self.visit_expr(&mut binding.handler);
                }
                self.visit_block(body);
            }
            TirExprKind::ContextSlot { slot: _ } => {}
            TirExprKind::WithContext { installs, body } => {
                for install in installs {
                    self.visit_expr(&mut install.record);
                }
                self.visit_block(body);
            }
        }
    }
}

/// Trait for immutable traversal of TIR trees.
///
/// Like `TirMutVisitor` but takes `&TirExpr`/`&TirStmt` instead of `&mut`.
/// The visitor itself can be `&mut self` to accumulate results (e.g., collecting
/// instantiation sites).
pub trait TirRefVisitor {
    fn visit_expr(&mut self, expr: &TirExpr) {
        self.walk_expr(expr);
    }
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.walk_stmt(stmt);
    }
    fn visit_block(&mut self, block: &TirBlock) {
        self.walk_block(block);
    }
    fn visit_pattern(&mut self, pattern: &TirPattern) {
        self.walk_pattern(pattern);
    }

    fn walk_block(&mut self, block: &TirBlock) {
        for stmt in &block.stmts {
            self.visit_stmt(stmt);
        }
    }

    /// [`Self::walk_expr`], stopping at a closure body. A closure numbers its
    /// locals in its own frame, so a walk that reads the enclosing body's
    /// locals must stop here and read the captures instead — walking on would
    /// both invent slots this body never named and miss the ones it did.
    fn walk_expr_in_frame(&mut self, expr: &TirExpr) {
        if matches!(expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        self.walk_expr(expr);
    }

    fn walk_pattern(&mut self, pattern: &TirPattern) {
        match pattern {
            TirPattern::Wildcard | TirPattern::Binding { .. } | TirPattern::Literal(_) => {}
            TirPattern::Tuple(patterns, _) => {
                for p in patterns {
                    self.visit_pattern(p);
                }
            }
            TirPattern::Variant { bindings, .. } => {
                for binding in bindings {
                    self.visit_pattern(binding);
                }
            }
            TirPattern::Enum { .. } | TirPattern::Range { .. } | TirPattern::PerInstance { .. } => {
            }
            TirPattern::ConstantValue { expr } => self.visit_expr(expr),
            TirPattern::Narrow { test, .. } => self.visit_expr(test),
            TirPattern::Struct { fields, .. } => {
                for field in fields {
                    self.visit_pattern(&field.pattern);
                }
            }
            TirPattern::Or(alternatives) => {
                for p in alternatives {
                    self.visit_pattern(p);
                }
            }
        }
    }

    fn walk_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let { value, .. } => {
                if let Some(value) = value {
                    self.visit_expr(value);
                }
            }
            TirStmtKind::Expr(expr) => {
                self.visit_expr(expr);
            }
            TirStmtKind::Return { value } => {
                if let Some(expr) = value {
                    self.visit_expr(expr);
                }
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_block);
                if let Some(else_blk) = else_block {
                    self.visit_block(else_blk);
                }
            }
            TirStmtKind::Loop { body } => {
                self.visit_block(body);
            }
            TirStmtKind::Break { value, .. } => {
                if let Some(v) = value {
                    self.visit_expr(v);
                }
            }
            TirStmtKind::Continue => {}
            TirStmtKind::LabeledBlock { block, .. } => {
                self.visit_block(block);
            }
            TirStmtKind::LetDestructure { pattern, value, .. } => {
                self.visit_pattern(pattern);
                self.visit_expr(value);
            }
            TirStmtKind::TaskReturn { value } => self.visit_expr(value),
            TirStmtKind::Yield { value, leave } => {
                self.visit_expr(value);
                self.visit_block(leave);
            }
            TirStmtKind::WalkLoop { call, body, .. } => {
                self.visit_expr(call);
                self.visit_block(body);
            }
            TirStmtKind::LeaveWalk { .. } => {}
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                self.visit_expr(iterable);
                self.visit_block(body);
            }
        }
    }

    fn walk_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::Local { .. }
            | TirExprKind::FuncRef { .. }
            | TirExprKind::GlobalVarGet { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::EnumConstruct { .. } => {}
            TirExprKind::GlobalVarSet { value, .. } => {
                self.visit_expr(value);
            }
            TirExprKind::Binary { left, right, .. } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            TirExprKind::Unary { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner }
            | TirExprKind::Move { expr: inner }
            | TirExprKind::ListViewOf { value: inner, .. }
            | TirExprKind::Widen { value: inner }
            | TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::TupleSpread { expr: inner }
            | TirExprKind::TupleZip { expr: inner }
            | TirExprKind::TupleLen { expr: inner }
            | TirExprKind::TypePackExpansion {
                call_expr: inner, ..
            }
            | TirExprKind::VariantTag { expr: inner }
            | TirExprKind::VariantTest { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. } => {
                self.visit_expr(inner);
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                destructure,
                body,
                ..
            } => {
                self.visit_expr(iterable);
                for stmt in destructure {
                    self.visit_stmt(stmt);
                }
                self.visit_expr(body);
            }
            TirExprKind::Assign { target, value }
            | TirExprKind::Index {
                expr: target,
                index: value,
            } => {
                self.visit_expr(target);
                self.visit_expr(value);
            }
            TirExprKind::Call { args, .. } => {
                for arg in args {
                    self.visit_expr(&arg.expr);
                }
            }
            TirExprKind::CmRawCall { args, .. } => {
                for arg in args {
                    self.visit_expr(arg);
                }
            }
            TirExprKind::Block(block) | TirExprKind::LabeledBlock { block, .. } => {
                self.visit_block(block);
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_branch);
                if let Some(else_blk) = else_branch {
                    self.visit_block(else_blk);
                }
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.visit_expr(scrutinee);
                for arm in arms {
                    self.visit_pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&arm.body);
                }
            }
            TirExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    self.visit_expr(&field.value);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for elem in elements {
                    self.visit_expr(elem);
                }
            }
            TirExprKind::Closure { body, .. } => {
                self.visit_expr(body);
            }
            TirExprKind::VariantConstruct { payload, .. } => {
                if let Some(payload_expr) = payload {
                    self.visit_expr(payload_expr);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.visit_expr(callee);
                for arg in args {
                    self.visit_expr(arg);
                }
            }
            TirExprKind::WithHandler { bindings, body, .. } => {
                for binding in bindings {
                    self.visit_expr(&binding.handler);
                }
                self.visit_block(body);
            }
            TirExprKind::ContextSlot { .. } => {}
            TirExprKind::WithContext { installs, body } => {
                for install in installs {
                    self.visit_expr(&install.record);
                }
                self.visit_block(body);
            }
        }
    }
}

/// Trait for visiting and transforming TIR nodes in optimization passes.
///
/// All methods return `true` if any changes were made.
/// Default implementations walk children recursively via the free functions
/// `opt_walk_block`, `opt_walk_stmt`, and `opt_walk_expr`.
pub trait TirOptVisitor {
    /// Visit a statement. Override to add statement-level transformation logic.
    /// Call `opt_walk_stmt(self, stmt)` to recurse into children.
    fn visit_stmt(&mut self, stmt: &mut TirStmt) -> bool
    where
        Self: Sized,
    {
        opt_walk_stmt(self, stmt)
    }

    /// Visit an expression. Override to add custom transformation logic.
    /// Call `opt_walk_expr(self, expr)` to recurse into children.
    fn visit_expr(&mut self, expr: &mut TirExpr) -> bool
    where
        Self: Sized,
    {
        opt_walk_expr(self, expr)
    }

    /// Visit a block. Override for block-level transformations (e.g., stmt removal).
    /// Call `opt_walk_block(self, block)` to recurse into children.
    fn visit_block(&mut self, block: &mut TirBlock) -> bool
    where
        Self: Sized,
    {
        opt_walk_block(self, block)
    }

    /// Visit a pattern. Override to rewrite pattern bindings or constants.
    /// Call `opt_walk_pattern(self, pattern)` to recurse into children.
    fn visit_pattern(&mut self, pattern: &mut TirPattern) -> bool
    where
        Self: Sized,
    {
        opt_walk_pattern(self, pattern)
    }
}

/// Walk a pattern's children. Bindings, literals, enum tags, and ranges are
/// leaves; nested patterns inside `Tuple` / `Variant` / `Struct` / `Or` are
/// visited recursively, and the `expr` of a `ConstantValue` pattern flows
/// back through `visit_expr`.
pub fn opt_walk_pattern(visitor: &mut impl TirOptVisitor, pattern: &mut TirPattern) -> bool {
    let mut changed = false;
    match pattern {
        TirPattern::Wildcard
        | TirPattern::Binding { .. }
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::Range { .. }
        | TirPattern::PerInstance { .. } => {}
        TirPattern::Tuple(patterns, _) | TirPattern::Or(patterns) => {
            for p in patterns {
                changed |= visitor.visit_pattern(p);
            }
        }
        TirPattern::Variant { bindings, .. } => {
            for p in bindings {
                changed |= visitor.visit_pattern(p);
            }
        }
        TirPattern::Struct { fields, .. } => {
            for f in fields {
                changed |= visitor.visit_pattern(&mut f.pattern);
            }
        }
        TirPattern::ConstantValue { expr } | TirPattern::Narrow { test: expr, .. } => {
            changed |= visitor.visit_expr(expr);
        }
    }
    changed
}

/// Walk all statements in a block, visiting each recursively.
pub fn opt_walk_block(visitor: &mut impl TirOptVisitor, block: &mut TirBlock) -> bool {
    let mut changed = false;
    for stmt in &mut block.stmts {
        changed |= visitor.visit_stmt(stmt);
    }
    changed
}

/// Walk a statement's children.
pub fn opt_walk_stmt(visitor: &mut impl TirOptVisitor, stmt: &mut TirStmt) -> bool {
    match &mut stmt.kind {
        TirStmtKind::Let { value, .. } => value.as_mut().is_some_and(|v| visitor.visit_expr(v)),
        TirStmtKind::LetDestructure { pattern, value, .. } => {
            let mut changed = visitor.visit_pattern(pattern);
            changed |= visitor.visit_expr(value);
            changed
        }
        TirStmtKind::Expr(expr) => visitor.visit_expr(expr),
        TirStmtKind::Return { value } | TirStmtKind::Break { value, .. } => {
            value.as_mut().is_some_and(|v| visitor.visit_expr(v))
        }
        TirStmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            let mut changed = visitor.visit_expr(condition);
            changed |= visitor.visit_block(then_block);
            if let Some(eb) = else_block {
                changed |= visitor.visit_block(eb);
            }
            changed
        }
        TirStmtKind::Loop { body } => visitor.visit_block(body),
        TirStmtKind::LabeledBlock { block, .. } => visitor.visit_block(block),
        TirStmtKind::Continue | TirStmtKind::LeaveWalk { .. } => false,
        TirStmtKind::TaskReturn { value } => visitor.visit_expr(value),
        TirStmtKind::Yield { value, leave } => {
            let mut changed = visitor.visit_expr(value);
            changed |= visitor.visit_block(leave);
            changed
        }
        TirStmtKind::WalkLoop { call, body, .. } => {
            let mut changed = visitor.visit_expr(call);
            changed |= visitor.visit_block(body);
            changed
        }
        TirStmtKind::VariadicForOf { iterable, body, .. } => {
            let mut changed = visitor.visit_expr(iterable);
            changed |= visitor.visit_block(body);
            changed
        }
    }
}

/// Walk all children of an expression.
pub fn opt_walk_expr(visitor: &mut impl TirOptVisitor, expr: &mut TirExpr) -> bool {
    let mut changed = false;
    match &mut expr.kind {
        TirExprKind::Binary { left, right, .. } => {
            changed |= visitor.visit_expr(left);
            changed |= visitor.visit_expr(right);
        }
        TirExprKind::Unary { expr: inner, .. }
        | TirExprKind::FieldAccess { expr: inner, .. }
        | TirExprKind::TupleSpread { expr: inner }
        | TirExprKind::TupleZip { expr: inner }
        | TirExprKind::TupleLen { expr: inner }
        | TirExprKind::TypePackExpansion {
            call_expr: inner, ..
        }
        | TirExprKind::Convert { expr: inner, .. }
        | TirExprKind::Reinterpret { expr: inner }
        | TirExprKind::Move { expr: inner }
        | TirExprKind::ListViewOf { value: inner, .. }
        | TirExprKind::Widen { value: inner }
        | TirExprKind::VariantTag { expr: inner }
        | TirExprKind::VariantTest { expr: inner, .. }
        | TirExprKind::VariantPayload { expr: inner, .. } => {
            changed |= visitor.visit_expr(inner);
        }
        TirExprKind::VariadicTupleComprehension {
            iterable,
            destructure,
            body,
            ..
        } => {
            changed |= visitor.visit_expr(iterable);
            for stmt in destructure {
                changed |= visitor.visit_stmt(stmt);
            }
            changed |= visitor.visit_expr(body);
        }
        TirExprKind::Assign { target, value } => {
            changed |= visitor.visit_expr(target);
            changed |= visitor.visit_expr(value);
        }
        TirExprKind::Index { expr: inner, index } => {
            changed |= visitor.visit_expr(inner);
            changed |= visitor.visit_expr(index);
        }
        TirExprKind::Call { args, .. } => {
            for arg in args {
                changed |= visitor.visit_expr(&mut arg.expr);
            }
        }
        TirExprKind::CmRawCall { args, .. } => {
            for arg in args {
                changed |= visitor.visit_expr(arg);
            }
        }
        TirExprKind::IndirectCall { callee, args } => {
            changed |= visitor.visit_expr(callee);
            for arg in args {
                changed |= visitor.visit_expr(arg);
            }
        }
        TirExprKind::Block(block) | TirExprKind::LabeledBlock { block, .. } => {
            changed |= visitor.visit_block(block);
        }
        TirExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            changed |= visitor.visit_expr(condition);
            changed |= visitor.visit_block(then_branch);
            if let Some(eb) = else_branch {
                changed |= visitor.visit_block(eb);
            }
        }
        TirExprKind::Match { expr: inner, arms } => {
            changed |= visitor.visit_expr(inner);
            for arm in arms {
                changed |= visitor.visit_pattern(&mut arm.pattern);
                if let Some(guard) = &mut arm.guard {
                    changed |= visitor.visit_expr(guard);
                }
                changed |= visitor.visit_expr(&mut arm.body);
            }
        }
        TirExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                changed |= visitor.visit_expr(&mut field.value);
            }
        }
        TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
            for elem in elements {
                changed |= visitor.visit_expr(elem);
            }
        }
        TirExprKind::VariantConstruct { payload, .. } => {
            if let Some(p) = payload {
                changed |= visitor.visit_expr(p);
            }
        }
        TirExprKind::Closure { body, .. } => {
            changed |= visitor.visit_expr(body);
        }
        TirExprKind::GlobalVarSet { value, .. } => {
            changed |= visitor.visit_expr(value);
        }
        // Leaf nodes
        TirExprKind::Local { .. }
        | TirExprKind::FuncRef { .. }
        | TirExprKind::GlobalVarGet { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::IntLiteral { .. }
        | TirExprKind::FloatLiteral { .. }
        | TirExprKind::StringLiteral(_)
        | TirExprKind::BytesLiteral(_)
        | TirExprKind::BoolLiteral(_)
        | TirExprKind::CharLiteral(_)
        | TirExprKind::Null
        | TirExprKind::Unit
        | TirExprKind::EnumConstruct { .. } => {}
        TirExprKind::WithHandler { bindings, body, .. } => {
            for binding in bindings {
                changed |= visitor.visit_expr(&mut binding.handler);
            }
            changed |= visitor.visit_block(body);
        }
        TirExprKind::ContextSlot { .. } => {}
        TirExprKind::WithContext { installs, body } => {
            for install in installs {
                changed |= visitor.visit_expr(&mut install.record);
            }
            changed |= visitor.visit_block(body);
        }
    }
    changed
}

/// Check if any `break` statement in the block targets the given label.
///
/// Recursively traverses all TIR node types to avoid missing breaks nested
/// inside expressions like `VariantConstruct`, `TupleLiteral`, `StructLiteral`, etc.
pub fn block_has_break_to(label: &str, block: &TirBlock) -> bool {
    block.stmts.iter().any(|s| stmt_has_break_to(label, s))
}

pub fn stmt_has_break_to(label: &str, stmt: &TirStmt) -> bool {
    match &stmt.kind {
        TirStmtKind::Break {
            label: Some(l),
            value,
        } => l == label || value.as_ref().is_some_and(|v| expr_has_break_to(label, v)),
        TirStmtKind::Break { value, .. } => {
            value.as_ref().is_some_and(|v| expr_has_break_to(label, v))
        }
        TirStmtKind::Let { value, .. } => {
            value.as_ref().is_some_and(|v| expr_has_break_to(label, v))
        }
        TirStmtKind::LetDestructure { value, .. } => expr_has_break_to(label, value),
        TirStmtKind::Expr(expr) => expr_has_break_to(label, expr),
        TirStmtKind::Return { value } => {
            value.as_ref().is_some_and(|v| expr_has_break_to(label, v))
        }
        TirStmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            expr_has_break_to(label, condition)
                || block_has_break_to(label, then_block)
                || else_block
                    .as_ref()
                    .is_some_and(|b| block_has_break_to(label, b))
        }
        TirStmtKind::Loop { body } | TirStmtKind::LabeledBlock { block: body, .. } => {
            block_has_break_to(label, body)
        }
        TirStmtKind::Continue | TirStmtKind::LeaveWalk { .. } => false,
        TirStmtKind::TaskReturn { value } => expr_has_break_to(label, value),
        TirStmtKind::Yield { value, leave } => {
            expr_has_break_to(label, value) || block_has_break_to(label, leave)
        }
        TirStmtKind::WalkLoop { call, body, .. } => {
            expr_has_break_to(label, call) || block_has_break_to(label, body)
        }
        TirStmtKind::VariadicForOf { iterable, body, .. } => {
            expr_has_break_to(label, iterable) || block_has_break_to(label, body)
        }
    }
}

pub fn expr_has_break_to(label: &str, expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::Block(block) | TirExprKind::LabeledBlock { block, .. } => {
            block_has_break_to(label, block)
        }
        TirExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            expr_has_break_to(label, condition)
                || block_has_break_to(label, then_branch)
                || else_branch
                    .as_ref()
                    .is_some_and(|b| block_has_break_to(label, b))
        }
        TirExprKind::Match { expr, arms } => {
            expr_has_break_to(label, expr)
                || arms.iter().any(|arm| {
                    arm.guard
                        .as_ref()
                        .is_some_and(|g| expr_has_break_to(label, g))
                        || expr_has_break_to(label, &arm.body)
                })
        }
        TirExprKind::Binary { left, right, .. } => {
            expr_has_break_to(label, left) || expr_has_break_to(label, right)
        }
        TirExprKind::VariadicTupleComprehension { iterable, body, .. } => {
            expr_has_break_to(label, iterable) || expr_has_break_to(label, body)
        }
        TirExprKind::Unary { expr, .. }
        | TirExprKind::Convert { expr, .. }
        | TirExprKind::Reinterpret { expr }
        | TirExprKind::Move { expr }
        | TirExprKind::ListViewOf { value: expr, .. }
        | TirExprKind::Widen { value: expr }
        | TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::TupleSpread { expr }
        | TirExprKind::TupleZip { expr }
        | TirExprKind::TupleLen { expr }
        | TirExprKind::TypePackExpansion {
            call_expr: expr, ..
        }
        | TirExprKind::VariantTag { expr }
        | TirExprKind::VariantTest { expr, .. }
        | TirExprKind::VariantPayload { expr, .. } => expr_has_break_to(label, expr),
        TirExprKind::Index { expr, index }
        | TirExprKind::Assign {
            target: expr,
            value: index,
        } => expr_has_break_to(label, expr) || expr_has_break_to(label, index),
        TirExprKind::VariantConstruct { payload, .. } => payload
            .as_ref()
            .is_some_and(|p| expr_has_break_to(label, p)),
        TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
            elements.iter().any(|e| expr_has_break_to(label, e))
        }
        TirExprKind::StructLiteral { fields, .. } => {
            fields.iter().any(|f| expr_has_break_to(label, &f.value))
        }
        TirExprKind::Call { args, .. } => args.iter().any(|a| expr_has_break_to(label, &a.expr)),
        TirExprKind::CmRawCall { args, .. } => args.iter().any(|a| expr_has_break_to(label, a)),
        TirExprKind::IndirectCall { callee, args } => {
            expr_has_break_to(label, callee) || args.iter().any(|a| expr_has_break_to(label, a))
        }
        TirExprKind::Closure { body, .. } => expr_has_break_to(label, body),
        TirExprKind::GlobalVarSet { value, .. } => expr_has_break_to(label, value),
        // Leaf nodes
        TirExprKind::Local { .. }
        | TirExprKind::FuncRef { .. }
        | TirExprKind::GlobalVarGet { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::IntLiteral { .. }
        | TirExprKind::FloatLiteral { .. }
        | TirExprKind::StringLiteral(_)
        | TirExprKind::BytesLiteral(_)
        | TirExprKind::BoolLiteral(_)
        | TirExprKind::CharLiteral(_)
        | TirExprKind::Null
        | TirExprKind::Unit
        | TirExprKind::EnumConstruct { .. } => false,
        TirExprKind::WithHandler { body, .. } => block_has_break_to(label, body),
        TirExprKind::ContextSlot { .. } | TirExprKind::WithContext { .. } => false,
    }
}

/// Call `f` on each value the block `expr` evaluates to: its tail, and for a
/// labeled block each `break` naming it.
pub fn for_each_block_result(expr: &TirExpr, f: &mut dyn FnMut(&TirExpr)) {
    let (block, label) = match &expr.kind {
        TirExprKind::Block(block) => (block, None),
        TirExprKind::LabeledBlock { label, block, .. } => (block, Some(label.as_str())),
        _ => unreachable!("only a block has results"),
    };
    if let Some(tail) = block.tail_expr() {
        f(tail);
    }
    if let Some(label) = label {
        BreakValues { label, f }.visit_block(block);
    }
}

struct BreakValues<'a> {
    label: &'a str,
    f: &'a mut dyn FnMut(&TirExpr),
}

impl TirRefVisitor for BreakValues<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Break {
                label: Some(label),
                value,
            } if label == self.label => {
                if let Some(value) = value {
                    (self.f)(value);
                }
            }
            // A nested block reusing the label takes its breaks.
            TirStmtKind::LabeledBlock { label, .. } if label == self.label => {}
            _ => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::LabeledBlock { label, .. } if label == self.label => {}
            _ => self.walk_expr_in_frame(expr),
        }
    }
}

struct Reads(IndexSet<u32>);

impl TirRefVisitor for Reads {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                self.0.insert(*index);
            }
            TirExprKind::Closure { captures, .. } => {
                self.0.extend(capture_source_locals(captures));
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// The locals of the frame at hand that `expr` names, those a closure captures
/// included.
pub fn mentioned_locals(expr: &TirExpr) -> IndexSet<u32> {
    let mut reads = Reads(IndexSet::default());
    reads.visit_expr(expr);
    reads.0
}

/// [`mentioned_locals`] over statements.
pub fn mentioned_locals_in(stmts: &[TirStmt]) -> IndexSet<u32> {
    let mut reads = Reads(IndexSet::default());
    for stmt in stmts {
        reads.visit_stmt(stmt);
    }
    reads.0
}

/// Collects the locals a frame declares without a value, each with its type.
#[derive(Default)]
pub struct DeferredLocals(pub IndexMap<u32, TypeId>);

impl TirRefVisitor for DeferredLocals {
    fn visit_expr(&mut self, expr: &TirExpr) {
        self.walk_expr_in_frame(expr);
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            type_id,
            value: None,
            ..
        } = stmt.kind
        {
            self.0.insert(local_index, type_id);
        }
        self.walk_stmt(stmt);
    }
}

/// Shift every local index a namespace owns — reads, `Let`s and bindings — so
/// its body fits a frame already holding `offset` locals.
pub fn shift_locals(expr: &mut TirExpr, offset: u32) {
    remap_locals(expr, |index| index + offset);
}

/// Renumber every local index a namespace owns — reads, `Let`s and bindings —
/// by `map`.
pub fn remap_locals(expr: &mut TirExpr, map: impl Fn(u32) -> u32) {
    RemapLocals { map }.visit_expr(expr);
}

/// Renumber every local index `pattern` binds or reads by `map`.
pub fn remap_pattern_locals(pattern: &mut TirPattern, map: impl Fn(u32) -> u32) {
    RemapLocals { map }.visit_pattern(pattern);
}

/// [`remap_locals`] over a block.
pub fn remap_block_locals(block: &mut TirBlock, map: impl Fn(u32) -> u32) {
    RemapLocals { map }.visit_block(block);
}

struct RemapLocals<F> {
    map: F,
}

impl<F: Fn(u32) -> u32> TirMutVisitor for RemapLocals<F> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Local { index, .. } => *index = (self.map)(*index),
            // A closure body numbers from its own zero, so it is left alone —
            // but its captures name locals out here, and move with them.
            TirExprKind::Closure { captures, .. } => {
                for capture in captures.iter_mut() {
                    capture.source = capture.source.map_local(&self.map);
                }
            }
            TirExprKind::VariadicTupleComprehension { binding_local, .. } => {
                *binding_local = (self.map)(*binding_local);
                self.walk_expr(expr);
            }
            _ => self.walk_expr(expr),
        }
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        if let TirStmtKind::Let { local_index, .. }
        | TirStmtKind::VariadicForOf {
            binding_local: local_index,
            ..
        }
        | TirStmtKind::WalkLoop {
            lent: local_index, ..
        }
        | TirStmtKind::LeaveWalk { lent: local_index } = &mut stmt.kind
        {
            *local_index = (self.map)(*local_index);
        }
        self.walk_stmt(stmt);
    }

    fn visit_pattern(&mut self, pattern: &mut TirPattern) {
        if let Some(local_index) = pattern.declared_local_index_mut() {
            *local_index = (self.map)(*local_index);
        }
        self.walk_pattern(pattern);
    }
}

/// Point every read of local `from` in `expr` at `to`.
pub fn remap_local_reads(expr: &mut TirExpr, from: u32, to: u32) {
    RemapLocalReads { from, to }.visit_expr(expr);
}

struct RemapLocalReads {
    from: u32,
    to: u32,
}

impl TirMutVisitor for RemapLocalReads {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Local { index, .. } = &mut expr.kind
            && *index == self.from
        {
            *index = self.to;
        }
        self.walk_expr(expr);
    }
}

/// Apply a visitor to all function bodies in a project.
pub fn visit_project_functions(
    project: &mut FlatPackage,
    visitor: &mut impl TirOptVisitor,
) -> bool {
    let mut changed = false;
    for func_rc in &project.functions {
        let mut func = func_rc.borrow_mut();
        if let Some(ref mut body) = func.body {
            changed |= visitor.visit_block(body);
        }
    }
    changed
}
