//! Annotation of a tagged template literal (WEP 2026-01-10): the tag called
//! on the anonymous type the template's shape mints.

use crate::ast;
use crate::compiler_host::CompilerHost;
use crate::tir::{TemplateHole, TemplateShape, TypeId};
use crate::type_table::TypeTable;

use super::Elaborator;
use super::template::HoleUse;
use super::types::{FunctionContext, TypeError};
use crate::tir::StructDef;
use crate::token::Span;

impl<H: CompilerHost> Elaborator<'_, H> {
    pub(super) fn resolve_tagged_template(
        &mut self,
        tagged: &ast::TaggedTemplateExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let Some(shape) = self.resolve_template_shape(&tagged.template, ctx) else {
            return TypeTable::ERROR;
        };

        let template_ty = self.template_type_of(shape, tagged.id, tagged.span);
        self.sem.types.template_types.insert(tagged.id, template_ty);

        // A closure-typed binding would resolve as an indirect call, which
        // reify cannot build the template into.
        if let ast::Expr::Ident(ident) = &tagged.tag
            && self.callee_value(ident, ctx).is_some()
        {
            return self.emit_not_a_tag(&tagged.tag);
        }

        let call = ast::CallExpr {
            id: tagged.id,
            callee: tagged.tag.clone(),
            type_args: Vec::new(),
            args: Vec::new(),
            has_trailing_comma: false,
            span: tagged.span,
        };
        let reported = self.logger.offered_error_count();
        let result = self.resolve_call_with_pretyped_args(
            &call,
            ctx,
            expected_type,
            Some(vec![template_ty]),
        );

        // Reify rebuilds the call from the dispatch fact. A call without one
        // either reported why or was a variant case, which is silent.
        if !self
            .sem
            .types
            .static_method_dispatch
            .contains_key(&tagged.id)
        {
            if self.logger.offered_error_count() == reported {
                return self.emit_not_a_tag(&tagged.tag);
            }
            return TypeTable::ERROR;
        }
        result
    }

    fn emit_not_a_tag(&self, tag: &ast::Expr) -> TypeId {
        let _ = self.emit(TypeError::TemplateTagNotCallable { span: tag.span() });
        TypeTable::ERROR
    }

    /// The template's shape, or `None` where a hole cannot be a member of one:
    /// an error or an undecided inference variable.
    fn resolve_template_shape(
        &mut self,
        template: &ast::TemplateStringExpr,
        ctx: &mut FunctionContext,
    ) -> Option<TemplateShape> {
        let parts = self.resolve_template_parts(template, ctx, HoleUse::Held);
        let mut sound = true;
        let holes: Vec<TemplateHole> = parts
            .holes
            .into_iter()
            .zip(template.interpolations())
            .map(|((ty, spec), expr)| {
                // An inadmissible hole's own error says what the trait check
                // would say again.
                if self.hole_type_admissible(ty, expr.span()) {
                    self.check_hole_format_trait(ty, spec.as_deref(), expr);
                } else {
                    sound = false;
                }
                TemplateHole { ty, spec }
            })
            .collect();
        sound.then_some(TemplateShape {
            holes,
            quote: template.quote,
        })
    }

    /// Whether `ty` can be a hole of a shape: decided. One mentioning the
    /// enclosing item's type parameters or packs makes the shape open.
    fn hole_type_admissible(&self, ty: TypeId, span: Span) -> bool {
        if ty == TypeTable::ERROR || ty == TypeTable::UNKNOWN {
            return false;
        }
        if self.type_has_infer_hole(ty) {
            let _ = self.emit(TypeError::CannotInferType {
                message: "cannot infer the type of this template hole; annotate the value"
                    .to_string(),
                span,
            });
            return false;
        }
        true
    }

    /// The anonymous type `shape` denotes, minted on its first sighting in
    /// this module. It holds the effect rows of its holes as solved so far: a
    /// variable there would part each closure's shape from every other's.
    pub(super) fn template_type_of(
        &mut self,
        mut shape: TemplateShape,
        defined_at: ast::AstId,
        span: Span,
    ) -> TypeId {
        let (id, name, fields, existing) = {
            let mut tt = self.tysys.type_table.borrow_mut();
            for hole in &mut shape.holes {
                hole.ty = tt.peek_effect_rows_in(hole.ty);
            }
            let id = tt.intern_template_shape(self.current_module_source.clone(), shape);
            let existing = tt.find_struct_type(StructDef::Anon(id));
            (
                id,
                tt.anon_struct_mangle(id),
                tt.anon_shape_struct_fields(id),
                existing,
            )
        };
        match existing {
            Some(ty) => ty,
            None => self.mint_anonymous_struct(id, &name, &fields, defined_at, span),
        }
    }
}
