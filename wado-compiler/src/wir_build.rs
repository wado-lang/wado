//! WIR build — translates linked TIR (`NirPackage`) into a `WirPackage`.
//!
//! Pipeline: `NirPackage` → `build_wir_package` → `WirPackage`
//!
//! Emission (`WirPackage` → Wasm bytes) is handled by `codegen`.

use crate::const_eval::truncate_int;
use crate::name::INLINE_REF_EAGER_MAX_BYTES;
use crate::nir_arena::PackedData;
use crate::nir_package::NirPackage;
use crate::primitive::PrimitiveType;
use crate::wir::{WirInstr, WirPackage};
use crate::wir_optimize::array::{ConstOperand, data_promotion_pays};
use crate::world_registry::WorldSurface;

/// Whether a `PackedArray` is built by `array.new_fixed` rather than from a data
/// segment, which `const_object_globalization` must predict alike.
#[must_use]
pub(crate) fn packed_array_is_eager(
    data: &PackedData,
    string_inline_max_bytes: usize,
    prefer_fixed: bool,
) -> bool {
    let len = data.bytes.len();
    if data.as_bytes().is_some() {
        return len == 0
            || len <= string_inline_max_bytes
            || (prefer_fixed && len <= INLINE_REF_EAGER_MAX_BYTES);
    }
    let operand_bytes = packed_element_consts(data)
        .map(|c| ConstOperand::of(&c).encoded_bytes())
        .sum();
    !data_promotion_pays(data.len(), data.width(), operand_bytes)
}

/// Each element of `data` as the constant `array.new_fixed` takes for it.
pub(crate) fn packed_element_consts(data: &PackedData) -> impl Iterator<Item = WirInstr> + '_ {
    data.element_bits().map(|bits| match data.elem {
        PrimitiveType::F32 => WirInstr::F32Const(f32::from_bits(bits as u32)),
        PrimitiveType::F64 => WirInstr::F64Const(f64::from_bits(bits)),
        PrimitiveType::I64 | PrimitiveType::U64 => WirInstr::I64Const(bits.cast_signed()),
        prim => WirInstr::I32Const(truncate_int(bits, prim) as i32),
    })
}

mod calls;
pub mod component_imports;
pub mod component_plan;
mod context;
mod functions;
mod pattern_match;
mod primitive_ops;
mod task_handlers;
mod translate;
mod types;

pub use context::DEFINED_FUNC_BASE;
pub(crate) use types::ResourceField;

/// Build a `WirPackage` from a linked `NirPackage`.
pub fn build_wir_package(package: &NirPackage) -> WirPackage {
    let mut ctx = context::WirContext::new(package);

    // Copy wasm_module attributes (already collected during link)
    ctx.wasm_module_sources
        .clone_from(&package.wasm_module_sources);

    // Step 1: Register all types
    types::register_types(&mut ctx);

    // Step 2: Collect and register all functions
    functions::collect_functions(&mut ctx);

    // Step 2.5: Register canonical closure wrapper functions
    translate::register_closure_wrappers(&mut ctx);

    // Step 3: Translate function bodies. Auto-derived
    // `fn(..)^Inspect` dispatch stubs (kind
    // `FnCanonicalDispatch`) get their indirect-call body supplied
    // here directly — see `translate_function_bodies`.
    translate::translate_function_bodies(&mut ctx);

    // Step 3.5: Have each task keep its own effect handlers
    task_handlers::keep_handlers_per_task(&mut ctx);

    // Step 4: Build the final WirPackage
    let mut wir = ctx.into_wir_package();

    // Step 5: Resolve the categorized CM import plan now that `needed_canonicals`
    // is final — both the NIR facts (`used_wasi_functions`, the registry) and
    // the WIR canonical intrinsics (transmission sources) are available here, so
    // this is the single place with the full picture. Codegen reads the plan to
    // decide membership per phase; the WIT producer reads the flat list.
    wir.import_plan = component_imports::resolve_import_plan(package, &wir.needed_canonicals);
    wir.world_surface = WorldSurface {
        imports: component_imports::imported_cm_interface_fqs(package, &wir.import_plan),
    };
    wir
}
