//! Expands [`TirExprKind::ListViewOf`], a call argument converted to the
//! `&ListView<T>` parameter it meets, into `&ListArg::<T>::lowered(&value)`,
//! and builds the function that converts so for a dependency calling a handler.
//! Both run before drop elaboration, so the view is a temporary that drops where
//! its statement ends, freeing any block the conversion copied.

use std::cell::RefCell;
use std::rc::Rc;

use crate::compiler_item::CompilerItem;
use crate::elaborator::trait_env::TraitEnv;
use crate::module_source::ModuleSource;
use crate::synthesis::common::{
    block, entry_call, local_ref, locals_from_params, ref_expr, return_stmt, synth_span,
};
use crate::synthesis::traits::trait_call_on_type;
use crate::tir::{TirExpr, TirExprKind, TirFunction, TirModule, TypeId};
use crate::tir_visitor::{TirOptVisitor, opt_walk_expr};
use crate::token::Span;
use crate::type_table::TypeTable;

pub fn expand_list_views(
    module: &mut TirModule,
    tt: &Rc<RefCell<TypeTable>>,
    trait_env: &TraitEnv,
) {
    let mut expander = ListViewExpander {
        tt,
        trait_env,
        module_source: &module.module_source,
    };
    for func_rc in &module.functions {
        if let Some(body) = &mut func_rc.borrow_mut().body {
            expander.visit_block(body);
        }
    }
}

struct ListViewExpander<'a> {
    tt: &'a Rc<RefCell<TypeTable>>,
    trait_env: &'a TraitEnv,
    module_source: &'a ModuleSource,
}

impl TirOptVisitor for ListViewExpander<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) -> bool {
        let changed = opt_walk_expr(self, expr);
        let kind = std::mem::replace(&mut expr.kind, TirExprKind::Unit);
        let TirExprKind::ListViewOf { value, answering } = kind else {
            expr.kind = kind;
            return changed;
        };
        let rewritten = list_view_ref(
            *value,
            answering,
            expr.type_id,
            self.trait_env,
            self.module_source,
            &mut self.tt.borrow_mut(),
            expr.span,
        );
        expr.rewrite(rewritten);
        true
    }
}

/// `&ListArg::<T>::lowered(&value)`, for `view_ref` the `&ListView<T>` it is
/// typed as and `answering` the type whose impl answers.
fn list_view_ref(
    value: TirExpr,
    answering: TypeId,
    view_ref: TypeId,
    trait_env: &TraitEnv,
    module_source: &ModuleSource,
    tt: &mut TypeTable,
    span: Span,
) -> TirExpr {
    let element = tt
        .list_view_ref_element(view_ref)
        .expect("a conversion is typed as the `&ListView<T>` it meets");
    let view = tt.make_list_view(element);
    let list_arg = tt.compiler_trait_fq(CompilerItem::ListArg);
    let lowered = trait_call_on_type(
        value,
        answering,
        &list_arg,
        &[element],
        "lowered",
        view,
        vec![],
        false,
        trait_env,
        module_source,
        tt,
        span,
    );
    ref_expr(lowered, view_ref, span)
}

/// A function calling `callee` with a `List<T>` for each `&ListView<T>` it
/// takes, or `None` where it takes none.
pub fn lending_function(
    callee: &TirFunction,
    name: String,
    tt: &mut TypeTable,
    trait_env: &TraitEnv,
) -> Option<TirFunction> {
    let mut params = callee.params.clone();
    if !params
        .iter()
        .any(|param| tt.list_view_ref_element(param.type_id).is_some())
    {
        return None;
    }
    let args = params
        .iter_mut()
        .map(|param| {
            let view_ref = param.type_id;
            let Some(element) = tt.list_view_ref_element(view_ref) else {
                return local_ref(param.local_index, &param.name, param.type_id).moved();
            };
            param.type_id = tt.make_list(element);
            list_view_ref(
                local_ref(param.local_index, &param.name, param.type_id),
                param.type_id,
                view_ref,
                trait_env,
                &callee.module_source,
                tt,
                synth_span(),
            )
        })
        .collect();
    let call = entry_call(
        &callee.name,
        args,
        callee.return_type,
        callee.module_source.clone(),
    );
    Some(TirFunction {
        name,
        locals: locals_from_params(&params),
        local_count: params.len() as u32,
        params,
        body: Some(block(vec![return_stmt(Some(call))])),
        is_dispatch_wrapper: false,
        ..callee.clone()
    })
}
