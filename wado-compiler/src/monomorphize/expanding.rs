//! Generic functions whose instances would never end, judged on the reached
//! templates as written, whether or not anything instantiates them.

use crate::elaborator::ExpandingSteps;
use crate::tir::{TemplateId, TirExpr};
use crate::tir_visitor::TirRefVisitor;
use crate::type_table::TypeTable;

use super::Templates;
use super::func_inst::instance_substitution;
use super::state::{ExpandingTemplate, Monomorphizer};

impl Monomorphizer {
    /// The reached templates refused by [`ExpandingSteps`] over the type
    /// arguments each call in a template body gives its callee's parameters.
    pub(super) fn expanding_templates(
        &self,
        templates: &Templates,
        type_table: &mut TypeTable,
    ) -> Vec<ExpandingTemplate> {
        let mut steps = ExpandingSteps::default();
        let reached = (templates.by_id.iter())
            .filter(|(id, _)| self.functions.reached_templates.contains(*id));
        for (id, func_rc) in reached {
            let func = func_rc.borrow();
            let Some(body) = &func.body else {
                continue;
            };
            StepWriter {
                mono: self,
                templates,
                type_table,
                writer: id,
                steps: &mut steps,
            }
            .visit_block(body);
        }
        steps
            .refused()
            .into_iter()
            .map(|id| {
                let func = templates
                    .get(id)
                    .expect("a writer is a registered template")
                    .borrow();
                ExpandingTemplate {
                    module_source: func.module_source.clone(),
                    name: func.name.clone(),
                    span: func.span,
                }
            })
            .collect()
    }
}

/// Records the steps the calls in one template's body write.
struct StepWriter<'a, 't> {
    mono: &'a Monomorphizer,
    templates: &'t Templates,
    type_table: &'a mut TypeTable,
    writer: &'t TemplateId,
    steps: &'a mut ExpandingSteps<&'t TemplateId>,
}

impl TirRefVisitor for StepWriter<'_, '_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let Some(key) = self
            .mono
            .call_instance(expr, self.templates, self.type_table)
        {
            let (callee_id, callee) = key
                .template
                .as_ref()
                .and_then(|id| self.templates.by_id.get_key_value(id))
                .expect("an instance names a registered template");
            let callee = callee.borrow();
            let substitution = instance_substitution(&callee, &key, self.type_table);
            for (to, arg) in substitution.into_iter().flatten() {
                (self.steps).write(self.writer, self.type_table, (callee_id, to), arg);
            }
        }
        self.walk_expr(expr);
    }
}
