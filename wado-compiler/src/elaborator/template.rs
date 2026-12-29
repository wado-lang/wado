//! Annotation pass for template string expressions, tagged and untagged.
//!
//! The body walk records facts only; reify rebuilds the shape from the AST
//! and those facts.

use crate::ast;
use crate::compiler_host::CompilerHost;
use crate::compiler_item::CompilerItem;
use crate::format_spec::{self, FormatKind};
use crate::synthesis::template::interpolation_dispatch_type;
use crate::tir::{ResolvedType, TypeId};

use super::Elaborator;
use super::types::{FunctionContext, LendTaken, TypeError};

/// What a template does with a hole's value.
#[derive(Clone, Copy)]
pub(super) enum HoleUse {
    /// An untagged template lends it to the trait that renders it.
    Rendered,
    /// A tag's argument holds it.
    Held,
}

/// Each hole's resolved type and specifier, in source order.
pub(super) struct TemplateParts {
    pub holes: Vec<(TypeId, Option<String>)>,
}

impl<H: CompilerHost> Elaborator<'_, H> {
    pub(super) fn resolve_template_string(
        &mut self,
        template: &ast::TemplateStringExpr,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let parts = self.resolve_template_parts(template, ctx, HoleUse::Rendered);
        for ((ty, spec), expr) in parts.holes.iter().zip(template.interpolations()) {
            self.check_hole_format_trait(*ty, spec.as_deref(), expr);
        }
        self.get_string_struct_type()
    }

    /// Walk each interpolation so its facts (`expression_types`, use→def
    /// edges, nested coercion / dispatch) land on `ModuleSemantics`.
    pub(super) fn resolve_template_parts(
        &mut self,
        template: &ast::TemplateStringExpr,
        ctx: &mut FunctionContext,
        hole_use: HoleUse,
    ) -> TemplateParts {
        let mut holes = Vec::new();
        for part in &template.parts {
            if let ast::TemplatePart::Interpolation { expr, format, .. } = part {
                let ty = match hole_use {
                    HoleUse::Rendered => {
                        self.resolve_expr(expr, &mut ctx.lending(expr, LendTaken::Receiver), None)
                    }
                    HoleUse::Held => self.resolve_expr(expr, ctx, None),
                };
                let ty = self.apply_infer_holes(ty);
                holes.push((ty, format.as_ref().map(|f| f.spec.clone())));
            }
        }
        TemplateParts { holes }
    }

    /// A specifier binds under any tag, whether or not the tag renders the
    /// hole, so the check reads the declared bounds rather than a call.
    pub(super) fn check_hole_format_trait(
        &mut self,
        hole_type: TypeId,
        spec: Option<&str>,
        hole: &ast::Expr,
    ) {
        let span = hole.span();
        // A malformed spec is the parser's to report.
        let kind = match spec.map(format_spec::parse) {
            None => FormatKind::Display,
            Some(Ok(spec)) => spec.kind,
            Some(Err(_)) => return,
        };
        let item = kind.trait_item();
        let method = (self.tysys.type_table.borrow().compiler_items()).trait_method_def(item);
        self.sem.types.body.hole_formats.insert(hole.id(), method);
        if kind == FormatKind::Inspect {
            return;
        }
        let receiver = interpolation_dispatch_type(
            hole_type,
            kind,
            &self.tysys.trait_env,
            &self.tysys.type_table.borrow(),
        );
        if matches!(
            self.tysys.type_table.borrow().get(receiver),
            ResolvedType::Error | ResolvedType::Unknown
        ) {
            return;
        }
        // A variable an enclosing call has yet to answer (a closure parameter
        // typed by the callee's own parameter) has no bounds to read here.
        if self.is_open_slot(receiver, &self.scope_type_param_ids()) {
            return;
        }
        let trait_ = self
            .tysys
            .compiler_trait(item)
            .expect("every format kind names a prelude trait");
        if self
            .tysys
            .type_implements_trait(&self.annotate_ctx, receiver, &trait_)
            || self.report_unmet_trait_impl_bound(receiver, &[item], None, span)
        {
            return;
        }
        let (type_name, trait_name) = {
            let tt = self.tysys.type_table.borrow();
            (
                tt.name(receiver),
                tt.compiler_items().trait_name(item).to_string(),
            )
        };
        let _ = self.emit(TypeError::TemplateHoleMissingTrait {
            type_name,
            trait_name,
            is_display: item == CompilerItem::Display,
            span,
        });
    }
}
