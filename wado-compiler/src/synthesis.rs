//! TIR synthesis: the functions user code cannot express — auto-derived `Eq` /
//! `Ord` for enums, `Inspect` / `Display` fallback impls, a template shape's
//! per-hole formatting bridge, and Component Model import / export adapters.
//! What emits a trait call runs pre-monomorphize, so the call resolves to a
//! concrete implementation there. What needs concrete types, a type's reflect
//! bridges or a worker's entries, runs after it.

pub mod affine_drop;
pub mod cm_binding;
pub mod common;
pub mod effect_dispatch;
pub mod handler_context;
mod host_calls;
pub mod list_view;
pub mod reflect_bridge;
pub mod serde_synth;
pub mod template;
pub mod traits;
pub mod widen;
pub mod worker_entries;

use std::sync::Arc;

use crate::compiler_host::Code;
use crate::module_source::ModuleSource;
use crate::package::Package;
use crate::token::Span;
use cm_binding::CmCallSites;

/// A synthesis failure, at the declaration it concerns where one is known.
#[derive(Debug)]
pub struct SynthesisError {
    pub code: Code,
    pub message: String,
    pub span: Option<Span>,
    /// The module `span` is in. `None` reports it against the entry module.
    pub module: Option<Box<ModuleSource>>,
}

impl SynthesisError {
    /// An unsupported construct at `span` in the entry module.
    pub fn at(span: Span, message: String) -> Self {
        Self {
            code: Code::UnsupportedFeature,
            message,
            span: Some(span),
            module: None,
        }
    }
}

impl From<String> for SynthesisError {
    fn from(message: String) -> Self {
        Self {
            code: Code::UnsupportedFeature,
            message,
            span: None,
            module: None,
        }
    }
}

impl From<SynthesisError> for Vec<SynthesisError> {
    fn from(error: SynthesisError) -> Self {
        vec![error]
    }
}

/// The five reflection kinds' metadata (WEP 2026-06-13 §1, §3b–d). Driven by
/// the declarations themselves, not by demand, so it runs exactly once: a
/// second run would re-emit every member function.
fn synthesize_reflect_metadata(project: &mut Package) {
    traits::synthesize_reflect(project);
    traits::synthesize_reflect_variant(project);
    traits::synthesize_reflect_enum(project);
    traits::synthesize_reflect_flags(project);
    traits::synthesize_reflect_newtype(project);
    traits::synthesize_reflect_template(project);
}

/// Run pre-monomorphize synthesis phases on the project.
///
/// Execution order:
/// 1. Reflection metadata — `Reflect{Struct,Variant,Enum,Flags,Newtype}`, which
///    the auto-derived bodies dispatch through
/// 2. Traits — generates `Eq`/`Ord` for enums, `Inspect`/`Display` for all types
/// 3. Template shapes — each shape's `$hole_fmt` bridge into the format traits
/// 4. CM bindings — generates Component Model boundary adapters
pub fn synthesize(project: Package) -> Result<Package, Vec<SynthesisError>> {
    let mut project = project;

    // Reflection metadata first: an auto-derived body dispatches through the
    // `Reflect*` blankets, and `blanket_dispatch_for` can only project a
    // blanket's `Members` / `FieldTypes` pack once the kind's synthesis has
    // registered it. Emitting a body before that leaves the call naming a
    // per-type impl that never exists. Nothing here reads what the later
    // passes produce — the targets come from the declarations.
    synthesize_reflect_metadata(&mut project);

    let mut project = traits::synthesize_traits(project);

    serde_synth::synthesize_serde(&mut project);

    // Drain `Default` after serde: `Deserialize` bodies record `Field::default()`
    // requests later than `synthesize_traits`' snapshot (WEP 2026-06-25).
    traits::synthesize_defaults(&mut project);

    // After traits synthesis, which generates the impls a hole renders
    // through, and before monomorphization, which resolves the calls.
    let trait_env = project.trait_env.clone();
    for module in project.tir_modules.values_mut() {
        let tt = module.type_table.clone();
        template::synthesize_hole_fmt_helpers(module, &tt, &trait_env);
        list_view::expand_list_views(module, &tt, &trait_env);
    }

    // Effect-dispatch wrapper synthesis and call-site rewriting run before
    // cm_binding, so a user resource call is intercepted at its pre-cm_binding
    // `cm_name`-tagged shape and routed to the dispatch wrapper, whose fallback
    // emits that same shape for cm_binding to rewrite uniformly. `WithHandler`
    // desugars ahead of drop elaboration, so a handler held by value drops
    // after the `with` restores the handler it shadowed, on every path out.
    let registry = Arc::clone(&project.cm_interface_registry);
    let call_sites = CmCallSites::new(&registry, &project);
    let project = effect_dispatch::synthesize_pre_cm_binding(project, &call_sites)
        .map_err(SynthesisError::from)?;

    // Insert the drop of every affine value that never moves. Runs before
    // CM-binding synthesis, whose rewrite of resource method calls would
    // obscure the reference-vs-transfer distinction.
    let mut project = project;
    affine_drop::elaborate_affine_drops(&mut project);
    effect_dispatch::rewrite_resource_drops(&project);

    // Before CM bindings, which export `respond`.
    worker_entries::synthesize_worker_export(&mut project);

    let project = cm_binding::generate_adapters(project, &call_sites)?;
    Ok(project)
}
