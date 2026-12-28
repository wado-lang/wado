//! Call-site translation — function reference resolution, builtin intrinsic
//! lowering, indirect calls through canonical closures, and closure-to-
//! canonical conversion.
//!
//! These methods are part of `FunctionTranslator`; see `translate.rs` for
//! the struct definition and the primary translation dispatch.

use std::array;

use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::{
    BACKED_HANDLE_CLASS_FIELD, CELL_FIELD, ExternHostQuery, MangledName, cm_import_alias,
};
use crate::rarity::Mark;
use crate::tir::TypeId;
use crate::type_table::TypeTable;
use crate::wir::{WirFieldIdx, WirInstr, WirMemoryRef, WirType, WirTypeDef, WirTypeId};

use super::context::{CLOSURE_ENV_FIELD, CLOSURE_FUNC_FIELD, WirContext};
use super::primitive_ops::{FloatWidth, Narrowing};
use super::translate::{FunctionTranslator, LabelEntry, local_get, local_set};
use super::types::ResourceField;
use crate::lower::plan::value_copy;
use crate::lower::wide_int_literal::{WideIntCtor, classify_ctor};
use crate::nir;
use crate::nir::FuncId;
use crate::nir_arena::{ArenaCallArg, Body, ExprKind, Operand};
use crate::nir_package::AmbientStream;
use crate::primitive::PrimitiveType;
use crate::tir::ResolvedType;
use crate::wir::WirFuncId;
use crate::wir_build::translate::ref_binding_needs_boxing;

/// The compile-time constant of a SIMD lane operand, promoted into the
/// function's value pool. The elaborator has already rejected anything else.
fn operand_lane_const(body: &Body, op: Operand) -> u8 {
    let Some(lane) = body.operand_const_int(op) else {
        panic!("SIMD lane index survived elaboration unfolded")
    };
    lane as u8
}

/// The load of a `prim` at its own width. WIR has no float load, so a float
/// reinterprets the integer of its width, the bytes `fN.load` reads.
fn memory_load(memory: WirMemoryRef, prim: PrimitiveType, addr: Box<WirInstr>) -> WirInstr {
    use PrimitiveType as P;
    match prim {
        P::I8 => WirInstr::I32Load8S {
            memory,
            offset: 0,
            align: 0,
            addr,
        },
        P::U8 => WirInstr::I32Load8U {
            memory,
            offset: 0,
            align: 0,
            addr,
        },
        P::I16 => WirInstr::I32Load16S {
            memory,
            offset: 0,
            align: 1,
            addr,
        },
        P::U16 | P::F16 | P::Bf16 => WirInstr::I32Load16U {
            memory,
            offset: 0,
            align: 1,
            addr,
        },
        P::I32 | P::U32 => WirInstr::I32Load {
            memory,
            offset: 0,
            align: 2,
            addr,
        },
        P::F32 => WirInstr::F32ReinterpretI32(Box::new(memory_load(memory, P::I32, addr))),
        P::I64 | P::U64 => WirInstr::I64Load {
            memory,
            offset: 0,
            align: 3,
            addr,
        },
        P::F64 => WirInstr::F64ReinterpretI64(Box::new(memory_load(memory, P::I64, addr))),
        P::V128 => WirInstr::V128Load {
            memory,
            offset: 0,
            align: 4,
            addr,
        },
        P::Bool | P::Char => unreachable!("`{}` is not `AnyBits`", prim.as_str()),
    }
}

/// The store [`memory_load`] reads back.
fn memory_store(
    memory: WirMemoryRef,
    prim: PrimitiveType,
    addr: Box<WirInstr>,
    value: Box<WirInstr>,
) -> WirInstr {
    use PrimitiveType as P;
    match prim {
        P::I8 | P::U8 => WirInstr::I32Store8 {
            memory,
            offset: 0,
            align: 0,
            addr,
            value,
        },
        P::I16 | P::U16 | P::F16 | P::Bf16 => WirInstr::I32Store16 {
            memory,
            offset: 0,
            align: 1,
            addr,
            value,
        },
        P::I32 | P::U32 => WirInstr::I32Store {
            memory,
            offset: 0,
            align: 2,
            addr,
            value,
        },
        P::F32 => memory_store(
            memory,
            P::I32,
            addr,
            Box::new(WirInstr::I32ReinterpretF32(value)),
        ),
        P::I64 | P::U64 => WirInstr::I64Store {
            memory,
            offset: 0,
            align: 3,
            addr,
            value,
        },
        P::F64 => memory_store(
            memory,
            P::I64,
            addr,
            Box::new(WirInstr::I64ReinterpretF64(value)),
        ),
        P::V128 => WirInstr::V128Store {
            memory,
            offset: 0,
            align: 4,
            addr,
            value,
        },
        P::Bool | P::Char => unreachable!("`{}` is not `AnyBits`", prim.as_str()),
    }
}

/// Mechanical builtin shapes — each evaluates its operand expressions
/// left-to-right (operand order matters: `translate_operand` can register
/// locals and literals) and wraps them in the given `WirInstr` variant.
macro_rules! unary {
    ($self:expr, $args:expr, $variant:path) => {{
        let a = $self.translate_operand($args[0].expr);
        $variant(Box::new(a))
    }};
}

macro_rules! binary {
    ($self:expr, $args:expr, $variant:path) => {{
        let a = $self.translate_operand($args[0].expr);
        let b = $self.translate_operand($args[1].expr);
        $variant(Box::new(a), Box::new(b))
    }};
}

macro_rules! ternary {
    ($self:expr, $args:expr, $variant:path) => {{
        let a = $self.translate_operand($args[0].expr);
        let b = $self.translate_operand($args[1].expr);
        let c = $self.translate_operand($args[2].expr);
        $variant(Box::new(a), Box::new(b), Box::new(c))
    }};
}

/// SIMD lane access — the lane index is a compile-time constant operand.
macro_rules! extract_lane {
    ($self:expr, $args:expr, $variant:path) => {{
        let lane = operand_lane_const($self.body, $args[0].expr);
        let a = $self.translate_operand($args[1].expr);
        $variant(lane, Box::new(a))
    }};
}

macro_rules! replace_lane {
    ($self:expr, $args:expr, $variant:path) => {{
        let lane = operand_lane_const($self.body, $args[0].expr);
        let a = $self.translate_operand($args[1].expr);
        let v = $self.translate_operand($args[2].expr);
        $variant(lane, Box::new(a), Box::new(v))
    }};
}

/// The instruction of an [`Intrinsic`] that `WirInstr` names alike, by the shape
/// of its operands, or `None` for any other.
macro_rules! named_alike {
    ($self:expr, $intrinsic:expr, $args:expr; $($shape:ident { $($op:ident)* })*) => {
        match $intrinsic {
            $($(Intrinsic::$op => Some($shape!($self, $args, WirInstr::$op)),)*)*
            _ => None,
        }
    };
}

/// The wide-integer builtins whose Wasm instruction pushes two i64s.
/// A `let [lo, hi] = …` over one of these binds the pair straight into the
/// binding locals (`pattern_match::try_bind_multivalue_builtin`); only a use in
/// expression position falls back to the tuple struct
/// [`FunctionTranslator::wrap_multivalue_i64`] builds.
pub(super) const MULTIVALUE_I64_BUILTINS: [Intrinsic; 4] = [
    Intrinsic::I64Add128,
    Intrinsic::I64Sub128,
    Intrinsic::I64MulWideU,
    Intrinsic::I64MulWideS,
];

/// How many Wasm results each of [`MULTIVALUE_I64_BUILTINS`] pushes.
pub(super) const MULTIVALUE_I64_RESULTS: usize = 2;

impl FunctionTranslator<'_, '_> {
    /// Translate one of [`MULTIVALUE_I64_BUILTINS`] to its bare two-result
    /// Wasm instruction, with no tuple struct around it.
    pub(super) fn translate_multivalue_i64_builtin(
        &mut self,
        intrinsic: Intrinsic,
        args: &[ArenaCallArg],
    ) -> WirInstr {
        let mut operand = |i: usize| Box::new(self.translate_operand(args[i].expr));
        match intrinsic {
            Intrinsic::I64Add128 => {
                WirInstr::I64Add128(operand(0), operand(1), operand(2), operand(3))
            }
            Intrinsic::I64Sub128 => {
                WirInstr::I64Sub128(operand(0), operand(1), operand(2), operand(3))
            }
            Intrinsic::I64MulWideU => WirInstr::I64MulWideU(operand(0), operand(1)),
            Intrinsic::I64MulWideS => WirInstr::I64MulWideS(operand(0), operand(1)),
            other => panic!("not a multi-value i64 builtin: {other}"),
        }
    }

    /// Wrap a multi-value [i64, i64] instruction in a tuple struct.
    /// The Wasm instruction pushes two i64s on the stack; we capture them
    /// into freshly declared locals via `MultiValueLocalBind`, then build
    /// a `StructNew` reading the locals back as the struct fields.
    fn wrap_multivalue_i64(&mut self, instr: WirInstr, result_type_id: TypeId) -> WirInstr {
        let type_id = self.ref_type_id(result_type_id);
        let lo = self.temp("mv_lo", WirType::I64);
        let hi = self.temp("mv_hi", WirType::I64);
        WirInstr::Seq(vec![
            WirInstr::MultiValueLocalBind {
                instr: Box::new(instr),
                locals: vec![Some(lo), Some(hi)],
            },
            WirInstr::StructNew {
                type_id,
                fields: vec![local_get(lo, &WirType::I64), local_get(hi, &WirType::I64)],
            },
        ])
    }

    /// Resolve a TIR `FunctionRef` to a `WirFuncId`.
    pub(super) fn resolve_function_ref(&self, func_ref: &nir::FunctionRef) -> Option<WirFuncId> {
        let module_source = &func_ref.module_source;
        let name = &func_ref.name;

        // Try direct name lookup
        let fq = MangledName::in_module(module_source, name);
        if let Some(id) = self.ctx.func_map.get(&fq) {
            return Some(id.clone());
        }
        // Try with method info
        if let Some(method_info) = &func_ref.method_info {
            let mangled = method_info.to_mangled_name();
            let fq2 = MangledName::in_module(module_source, &mangled);
            if let Some(id) = self.ctx.func_map.get(&fq2) {
                return Some(id.clone());
            }
        }
        None
    }

    /// Resolve a call target, preferring the stamped canonical `func_id` (a
    /// direct id→`WirFuncId` lookup, no name reconstruction) and falling back to
    /// [`Self::resolve_function_ref`] on the callee `descriptor` for an imported
    /// callee — imports are not entered into `funcid_map`, so the name path
    /// resolves them. `descriptor` is the record-derived [`Self::callee_descriptor`],
    /// not a node field (the call node carries no `FunctionRef`).
    pub(super) fn resolve_call(
        &self,
        descriptor: &nir::FunctionRef,
        func_id: FuncId,
    ) -> Option<WirFuncId> {
        if let Some(wid) = self.ctx.funcid_map.get(&func_id) {
            return Some(wid.clone());
        }
        self.resolve_function_ref(descriptor)
    }

    /// The callee's identity descriptor (`module_source`, `name`,
    /// `monomorph_info`, `method_info`) used for builtin / canonical dispatch and
    /// diagnostics. Reads it from the function record by `func_id` — the single
    /// source of truth (`FuncId == store position`, Phase 4), and the sole callee
    /// reference now that the call node carries no `FunctionRef`.
    pub(super) fn callee_descriptor(&self, func_id: FuncId) -> nir::FunctionRef {
        use cranelift_entity::EntityRef;
        let rec = self.ctx.package.functions[func_id.index()].borrow();
        nir::FunctionRef::from_resolved(&rec, rec.module_source.clone())
    }

    /// The 128-bit pattern a constant `i128` / `u128` operand denotes, or `None`
    /// for an operand that is not a literal. Two shapes reach here for one
    /// source literal: the constructor call `lower::wide_int_literal` emits, and
    /// the struct literal the inliner leaves once it has inlined that
    /// constructor — matching only one would answer differently per `-O` level.
    fn operand_const_wide_int(&self, op: Operand) -> Option<i128> {
        match &self.body.exprs[op.as_expr()?].kind {
            ExprKind::Call { func_id, args, .. } => {
                let ctor = classify_ctor(self.type_table, &self.callee_descriptor(*func_id).name)?;
                let halves: Vec<u64> = args
                    .iter()
                    .map(|a| self.body.operand_const_int(a.expr))
                    .collect::<Option<_>>()?;
                Some(ctor.compose(&halves))
            }
            ExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } => {
                self.type_table.wide_int_item(*struct_type)?;
                let half = |index: u32| {
                    let field = fields.iter().find(|f| f.field_index == index)?;
                    self.body.operand_const_int(field.value)
                };
                Some(WideIntCtor::FromPair.compose(&[half(0)?, half(1)?]))
            }
            _ => None,
        }
    }

    /// For `builtin::array_clone::<T>(arr)` whose `arr` is typed as
    /// `BuiltinArray(elem)`, the `$value_copy$` helper to invoke on every
    /// element when `elem` is itself value-typed. `None` for a primitive
    /// element, where Wasm GC's plain `array.set` is already a deep copy.
    fn array_element_copy(&self, src_type_id: TypeId) -> Option<WirFuncId> {
        let ty = self.type_table.peel_spelled_refs(src_type_id);
        let elem = match self.type_table.get(ty) {
            ResolvedType::BuiltinArray(elem) => *elem,
            _ => return None,
        };
        if !value_copy::needs_value_copy(elem, self.type_table) {
            return None;
        }
        // Falling back to the bulk clone would answer a deep copy with a
        // shallow `array.copy`, aliasing every element.
        let helper = self
            .ctx
            .package
            .value_copy_helpers
            .get(elem, self.type_table)
            .unwrap_or_else(|| {
                panic!(
                    "no value-copy helper for array element {}",
                    self.type_table.mangle_type_arg_for_generic(elem)
                )
            });
        Some(self.ctx.funcid_map.get(helper).cloned().unwrap_or_else(|| {
            panic!(
                "the value-copy helper for array element {} reached WIR build with no function",
                self.type_table.mangle_type_arg_for_generic(elem)
            )
        }))
    }

    fn translate_array_ref_operand(
        &mut self,
        args: &[ArenaCallArg],
    ) -> (WirTypeId, WirInstr, TypeId) {
        let src_expr = args[0].expr;
        let src = self.translate_operand(src_expr);
        let src_type_id = self.operand_type_id(src_expr);
        (self.ref_type_id(src_type_id), src, src_type_id)
    }

    /// A fresh array of `src`'s type holding its first `len` elements (all of
    /// them by default). A primitive element copies in bulk; a value-typed one
    /// goes through its `$value_copy$` helper, `element_copy`, one at a time.
    fn build_array_clone(
        &mut self,
        type_id: WirTypeId,
        src: WirInstr,
        len: Option<WirInstr>,
        element_copy: Option<WirFuncId>,
    ) -> WirInstr {
        // One set per clone: the `len` operand can hold a clone of this same
        // type, and it runs between this one's `src` store and its copy.
        let is_prefix = len.is_some();
        let ref_ty = WirType::Ref {
            type_id: type_id.clone(),
            nullable: false,
        };
        let src_local = self.temp("array_clone_src", ref_ty.clone());
        let dst_local = self.temp("array_clone_dst", ref_ty.clone());
        let len_local = self.temp("array_clone_len", WirType::I32);

        let src_get = local_get(src_local, &ref_ty);
        let dst_get = local_get(dst_local, &ref_ty);
        let len_get = local_get(len_local, &WirType::I32);

        let len = len.unwrap_or_else(|| WirInstr::ArrayLen(Box::new(src_get.clone())));
        let mut seq = vec![
            local_set(src_local, src),
            local_set(len_local, len),
            local_set(
                dst_local,
                WirInstr::ArrayNewDefault {
                    type_id: type_id.clone(),
                    len: Box::new(len_get.clone()),
                },
            ),
        ];
        match element_copy {
            None => seq.push(WirInstr::ArrayCopy {
                dest_type_id: type_id.clone(),
                src_type_id: type_id,
                dest: Box::new(dst_get.clone()),
                dest_offset: Box::new(WirInstr::I32Const(0)),
                src: Box::new(src_get),
                src_offset: Box::new(WirInstr::I32Const(0)),
                len: Box::new(len_get),
            }),
            Some(element_copy) => {
                // Named for the dump, where it is the one sign of a deep copy.
                let label = if is_prefix {
                    "$array_clone_deep_prefix"
                } else {
                    "$array_clone_deep"
                };
                seq.extend(self.deep_clone_loop(
                    label,
                    type_id,
                    [&src_get, &dst_get],
                    [WirInstr::I32Const(0), len_get],
                    element_copy,
                ));
            }
        }
        seq.push(dst_get);
        WirInstr::Seq(seq)
    }

    /// `dst[i] = element_copy(src[i])` for each `start <= i < end`, a null
    /// element copied as it is.
    fn deep_clone_loop(
        &mut self,
        label: &str,
        type_id: WirTypeId,
        [src, dst]: [&WirInstr; 2],
        [start, end]: [WirInstr; 2],
        element_copy: WirFuncId,
    ) -> [WirInstr; 2] {
        // `array.get` reads a ref element as nullable, and a `List<T>`'s
        // backing array is sized to its capacity, so the slots past `used`
        // hold `array.new_default`'s null. Keep it rather than hand it to the
        // helper, which takes a non-null ref.
        let elem_ty = self.array_element_wir_type(&type_id).as_nullable();
        let i_local = self.temp("array_clone_i", WirType::I32);
        let elem_local = self.temp("array_clone_elem", elem_ty.clone());
        let i = local_get(i_local, &WirType::I32);
        let elem = local_get(elem_local, &elem_ty);
        let copied = WirInstr::If {
            condition: Box::new(WirInstr::RefIsNull(Box::new(elem.clone()))),
            result: Some(elem_ty.clone()),
            then_body: vec![elem.clone()],
            else_body: Some(vec![WirInstr::Call {
                func_id: element_copy,
                args: vec![WirInstr::RefAsNonNull(Box::new(elem))],
            }]),
        };
        let body = vec![
            WirInstr::BrIf {
                depth: 1,
                condition: Box::new(WirInstr::I32GeS(Box::new(i.clone()), Box::new(end))),
            },
            local_set(
                elem_local,
                WirInstr::ArrayGet {
                    type_id: type_id.clone(),
                    array: Box::new(src.clone()),
                    index: Box::new(i.clone()),
                    result_ty: elem_ty,
                },
            ),
            WirInstr::ArraySet {
                type_id,
                array: Box::new(dst.clone()),
                index: Box::new(i.clone()),
                value: Box::new(copied),
            },
            local_set(
                i_local,
                WirInstr::I32Add(Box::new(i), Box::new(WirInstr::I32Const(1))),
            ),
            WirInstr::Br { depth: 0 },
        ];
        [
            local_set(i_local, start),
            WirInstr::Block {
                label: Some(label.to_string()),
                result: None,
                body: vec![WirInstr::Loop { label: None, body }],
            },
        ]
    }

    /// Each of `args`, evaluated in order into a fresh local of the type
    /// `tys` gives it, for a lowering that reads an operand twice: the
    /// declarations, and a read of each local.
    fn spill_operands<const N: usize>(
        &mut self,
        args: &[ArenaCallArg],
        tys: [WirType; N],
    ) -> (Vec<WirInstr>, [WirInstr; N]) {
        let mut seq = Vec::with_capacity(N);
        let reads = std::array::from_fn(|i| {
            let local = self.temp("builtin_arg", tys[i].clone());
            let value = self.translate_operand(args[i].expr);
            seq.push(local_set(local, value));
            local_get(local, &tys[i])
        });
        (seq, reads)
    }

    /// `arr[i] = element_copy(arr[i])` for the `len` elements from `offset`:
    /// what turns the shared elements a bulk `array.copy` / `array.fill` left
    /// into values of their own.
    fn copy_elements_in_place(
        &mut self,
        type_id: WirTypeId,
        [arr, offset, len]: [WirInstr; 3],
        element_copy: WirFuncId,
    ) -> [WirInstr; 2] {
        let end = WirInstr::I32Add(Box::new(offset.clone()), Box::new(len));
        self.deep_clone_loop(
            "$array_copy_deep",
            type_id,
            [&arr, &arr],
            [offset, end],
            element_copy,
        )
    }

    /// The primitive a `T: AnyBits` builtin's one type argument lowers as. A
    /// newtype is erased to its base by now, and a `flags` type to `u32`.
    fn any_bits_primitive(&self, type_args: &[TypeId]) -> PrimitiveType {
        let [ty] = type_args else {
            panic!("an `AnyBits` builtin takes one type argument, got {type_args:?}");
        };
        self.type_table
            .primitive_head(*ty)
            .expect("the elaborator admits only a primitive as `AnyBits`")
    }

    /// Translate a call to a builtin.
    ///
    /// Returns `Some(instr)` for instruction-builtins (Wasm instructions),
    /// `None` for import-builtins (handled as regular function calls).
    pub(super) fn translate_builtin_call(
        &mut self,
        intrinsic: Intrinsic,
        args: &[ArenaCallArg],
        type_args: &[TypeId],
        result_type_id: TypeId,
    ) -> Option<WirInstr> {
        // Mechanical numeric / SIMD intrinsics map onto a fixed `WirInstr`
        // shape with no surrounding context; they are tabulated in
        // `translate_mechanical_builtin`. Everything left here needs
        // type/context lookups, multi-value wrapping, or special lowering.
        if let Some(instr) = self.translate_mechanical_builtin(intrinsic, args) {
            return Some(instr);
        }

        if let Some(mark) = Mark::of_intrinsic(intrinsic) {
            return Some(WirInstr::Rare(mark));
        }
        if intrinsic == Intrinsic::NarrowExact {
            let value = args[0].expr;
            return Some(self.translate_cast(
                value,
                self.operand_type_id(value),
                result_type_id,
                Narrowing::Exact,
            ));
        }
        if intrinsic == Intrinsic::SizeOf {
            let width = self
                .any_bits_primitive(type_args)
                .any_bits_width()
                .expect("the elaborator admits only an `AnyBits` type argument");
            return Some(WirInstr::I32Const(
                i32::try_from(width).expect("a primitive is a few bytes wide"),
            ));
        }
        let memory = match intrinsic {
            Intrinsic::Memory64Load
            | Intrinsic::Memory64Store
            | Intrinsic::Memory64Size
            | Intrinsic::Memory64Grow
            | Intrinsic::Memory64Fill => WirMemoryRef::Memory64,
            _ => WirMemoryRef::Main,
        };
        let access = match intrinsic {
            Intrinsic::I32Load | Intrinsic::I32Store => Some(PrimitiveType::I32),
            Intrinsic::I32Load8U | Intrinsic::I32Store8 => Some(PrimitiveType::U8),
            Intrinsic::I32Load8S => Some(PrimitiveType::I8),
            Intrinsic::I32Load16U | Intrinsic::I32Store16 => Some(PrimitiveType::U16),
            Intrinsic::I32Load16S => Some(PrimitiveType::I16),
            Intrinsic::I64Load | Intrinsic::I64Store => Some(PrimitiveType::I64),
            Intrinsic::F32Load | Intrinsic::F32Store => Some(PrimitiveType::F32),
            Intrinsic::F64Load | Intrinsic::F64Store => Some(PrimitiveType::F64),
            Intrinsic::V128Load | Intrinsic::V128Store => Some(PrimitiveType::V128),
            Intrinsic::Load
            | Intrinsic::Store
            | Intrinsic::Memory64Load
            | Intrinsic::Memory64Store => Some(self.any_bits_primitive(type_args)),
            _ => None,
        };
        if let Some(prim) = access {
            let addr = Box::new(self.translate_operand(args[0].expr));
            return Some(if let Some(value) = args.get(1) {
                let value = Box::new(self.translate_operand(value.expr));
                memory_store(memory, prim, addr, value)
            } else {
                memory_load(memory, prim, addr)
            });
        }
        let copy = {
            use WirMemoryRef::{Main, Memory64};
            match intrinsic {
                Intrinsic::MemoryCopy => Some([Main, Main]),
                Intrinsic::Memory64Copy => Some([Memory64, Memory64]),
                Intrinsic::CopyToMemory64 => Some([Memory64, Main]),
                Intrinsic::CopyFromMemory64 => Some([Main, Memory64]),
                _ => None,
            }
        };
        if let Some([dst_memory, src_memory]) = copy {
            let dst = self.translate_operand(args[0].expr);
            let src = self.translate_operand(args[1].expr);
            let len = self.translate_operand(args[2].expr);
            return Some(WirInstr::MemoryCopy {
                dst_memory,
                src_memory,
                dst: Box::new(dst),
                src: Box::new(src),
                len: Box::new(len),
            });
        }

        match intrinsic {
            Intrinsic::ArrayNew => {
                // array.new_default: creates a new array of the given element type
                let len = self.translate_operand(args[0].expr);
                Some(WirInstr::ArrayNewDefault {
                    type_id: self.ref_type_id(result_type_id),
                    len: Box::new(len),
                })
            }
            Intrinsic::ArrayGetValue => {
                let arr = self.translate_operand(args[0].expr);
                let idx = self.translate_operand(args[1].expr);
                let array_type_id = self.operand_type_id(args[0].expr);
                let type_id = self.ref_type_id(array_type_id);
                let get = WirInstr::ArrayGet {
                    result_ty: self.array_element_wir_type(&type_id),
                    type_id,
                    array: Box::new(arr),
                    index: Box::new(idx),
                };
                Some(match self.element_box(array_type_id) {
                    Some(element_box) => self.unbox_slot(get, element_box),
                    None => get,
                })
            }
            Intrinsic::FieldSlot => {
                let holder = self.translate_operand(args[0].expr);
                let type_id = self.ref_type_id(self.operand_type_id(args[0].expr));
                let field_index = self
                    .body
                    .operand_const_int(args[1].expr)
                    .expect("`field_slot` takes a constant field index");
                let field =
                    self.field_index(&type_id, &self.nir_field_name(&type_id, field_index as u32));
                Some(self.ctx.struct_get(type_id, field, holder))
            }
            Intrinsic::ArrayGetRef | Intrinsic::ArrayGetRefMut => {
                let arr = self.translate_operand(args[0].expr);
                let idx = self.translate_operand(args[1].expr);
                let type_id = self.ref_type_id(self.operand_type_id(args[0].expr));
                let elem_ty = self.array_element_wir_type(&type_id);
                let get = WirInstr::ArrayGet {
                    type_id,
                    array: Box::new(arr),
                    index: Box::new(idx),
                    result_ty: elem_ty.clone(),
                };
                let result_wir = self.wir_type(result_type_id);
                if ref_binding_needs_boxing(&result_wir, &elem_ty)
                    && let WirType::Ref {
                        type_id: box_tid, ..
                    } = result_wir
                {
                    Some(self.struct_new(box_tid, vec![get]))
                } else {
                    Some(get)
                }
            }
            Intrinsic::ArraySet => {
                let array_type_id = self.operand_type_id(args[0].expr);
                let type_id = self.ref_type_id(array_type_id);
                let arr = self.translate_operand(args[0].expr);
                let idx = self.translate_operand(args[1].expr);
                let val = self.translate_operand(args[2].expr);
                if let Some(element_box) = self.element_box(array_type_id) {
                    return Some(self.store_boxed_element(type_id, [arr, idx, val], element_box));
                }
                Some(WirInstr::ArraySet {
                    type_id,
                    array: Box::new(arr),
                    index: Box::new(idx),
                    value: Box::new(val),
                })
            }
            Intrinsic::ArrayCopy | Intrinsic::ArrayMove => {
                let array_type_id = self.operand_type_id(args[0].expr);
                let type_id = self.ref_type_id(array_type_id);
                let element_copy = match intrinsic {
                    Intrinsic::ArrayCopy => self.array_element_copy(array_type_id),
                    _ => None,
                };
                let Some(element_copy) = element_copy else {
                    let [dst, dst_offset, src, src_offset, len] =
                        std::array::from_fn(|i| self.translate_operand(args[i].expr));
                    return Some(WirInstr::ArrayCopy {
                        dest_type_id: type_id.clone(),
                        src_type_id: type_id,
                        dest: Box::new(dst),
                        dest_offset: Box::new(dst_offset),
                        src: Box::new(src),
                        src_offset: Box::new(src_offset),
                        len: Box::new(len),
                    });
                };
                let array_ty = WirType::Ref {
                    type_id: type_id.clone(),
                    nullable: false,
                };
                let (mut seq, [dst, dst_offset, src, src_offset, len]) = self.spill_operands(
                    args,
                    [
                        array_ty.clone(),
                        WirType::I32,
                        array_ty,
                        WirType::I32,
                        WirType::I32,
                    ],
                );
                seq.push(WirInstr::ArrayCopy {
                    dest_type_id: type_id.clone(),
                    src_type_id: type_id.clone(),
                    dest: Box::new(dst.clone()),
                    dest_offset: Box::new(dst_offset.clone()),
                    src: Box::new(src),
                    src_offset: Box::new(src_offset),
                    len: Box::new(len.clone()),
                });
                seq.extend(self.copy_elements_in_place(
                    type_id,
                    [dst, dst_offset, len],
                    element_copy,
                ));
                Some(WirInstr::Seq(seq))
            }
            Intrinsic::ArrayClone | Intrinsic::ArrayClonePrefix => {
                let (type_id, src, src_type_id) = self.translate_array_ref_operand(args);
                let len = args.get(1).map(|arg| self.translate_operand(arg.expr));
                let element_copy = self.array_element_copy(src_type_id);
                Some(self.build_array_clone(type_id, src, len, element_copy))
            }
            Intrinsic::ArrayCloneShallow => {
                // The demote pass retargets `array_clone` / `array_clone_prefix`
                // calls here by id, keeping the call-site args — so a second
                // arg, when present, is the prefix length to preserve.
                let (type_id, src, _) = self.translate_array_ref_operand(args);
                let len = args.get(1).map(|arg| self.translate_operand(arg.expr));
                Some(self.build_array_clone(type_id, src, len, None))
            }
            Intrinsic::ArrayFill => {
                let array_type_id = self.operand_type_id(args[0].expr);
                let type_id = self.ref_type_id(array_type_id);
                let Some(element_copy) = self.array_element_copy(array_type_id) else {
                    let [arr, offset, value, len] =
                        std::array::from_fn(|i| self.translate_operand(args[i].expr));
                    return Some(WirInstr::ArrayFill {
                        type_id,
                        array: Box::new(arr),
                        offset: Box::new(offset),
                        value: Box::new(value),
                        len: Box::new(len),
                    });
                };
                let array_ty = WirType::Ref {
                    type_id: type_id.clone(),
                    nullable: false,
                };
                let element_ty = self.array_element_wir_type(&type_id);
                let (mut seq, [arr, offset, value, len]) =
                    self.spill_operands(args, [array_ty, WirType::I32, element_ty, WirType::I32]);
                seq.push(WirInstr::ArrayFill {
                    type_id: type_id.clone(),
                    array: Box::new(arr.clone()),
                    offset: Box::new(offset.clone()),
                    value: Box::new(value),
                    len: Box::new(len.clone()),
                });
                seq.extend(self.copy_elements_in_place(type_id, [arr, offset, len], element_copy));
                Some(WirInstr::Seq(seq))
            }
            Intrinsic::ArrayRelease => Some(self.translate_array_release(args)),

            Intrinsic::V128Const => Some(WirInstr::V128Const(
                self.operand_const_wide_int(args[0].expr)
                    .expect("a v128 bit pattern must be an i128 / u128 literal"),
            )),
            Intrinsic::MemorySize | Intrinsic::Memory64Size => {
                Some(WirInstr::MemorySize { memory })
            }
            Intrinsic::MemoryGrow | Intrinsic::Memory64Grow => Some(WirInstr::MemoryGrow {
                memory,
                delta: Box::new(self.translate_operand(args[0].expr)),
            }),
            Intrinsic::HeapBase => Some(WirInstr::I32Const(self.ctx.package.heap_base())),
            Intrinsic::MemoryFill | Intrinsic::Memory64Fill => {
                let dst = self.translate_operand(args[0].expr);
                let value = self.translate_operand(args[1].expr);
                let len = self.translate_operand(args[2].expr);
                Some(WirInstr::MemoryFill {
                    memory,
                    dst: Box::new(dst),
                    value: Box::new(value),
                    len: Box::new(len),
                })
            }
            Intrinsic::Unreachable => Some(WirInstr::Unreachable),
            Intrinsic::Select => {
                let cond = self.translate_operand(args[0].expr);
                let a = self.translate_operand(args[1].expr);
                let b = self.translate_operand(args[2].expr);
                Some(WirInstr::Select {
                    condition: Box::new(cond),
                    if_true: Box::new(a),
                    if_false: Box::new(b),
                    ty: Some(self.wir_type(result_type_id)),
                })
            }

            // A reference lowered to the scalar it reads compares by value.
            Intrinsic::RefEq => Some(
                match self
                    .ctx
                    .type_id_to_wir_type(self.type_table, self.operand_type_id(args[0].expr))
                {
                    WirType::I32 => binary!(self, args, WirInstr::I32Eq),
                    WirType::I64 => binary!(self, args, WirInstr::I64Eq),
                    _ => binary!(self, args, WirInstr::RefEq),
                },
            ),

            _ if MULTIVALUE_I64_BUILTINS.contains(&intrinsic) => {
                let instr = self.translate_multivalue_i64_builtin(intrinsic, args);
                Some(self.wrap_multivalue_i64(instr, result_type_id))
            }

            Intrinsic::I32AsChar => Some(self.translate_operand(args[0].expr)),

            Intrinsic::ResourceHandle => {
                assert!(
                    self.is_handle_box(self.operand_type_id(args[0].expr)),
                    "`AffineResource` bounds `resource_handle` to an affine resource"
                );
                let resource = self.translate_operand(args[0].expr);
                Some(self.host_handle_of(resource))
            }
            Intrinsic::ResourceBackedBy => {
                let value = self.translate_operand(args[0].expr);
                if !self.type_table.is_extern_handle(type_args[0]) {
                    return Some(self.backed_box_of(value));
                }
                let class = self
                    .type_table
                    .narrowing_classes(type_args[0])
                    .map_or(0, |classes| i32::from(classes.lo));
                let backed = self.ctx.backed_handle().clone();
                Some(WirInstr::ExternExternalize {
                    type_id: backed.clone(),
                    expr: Box::new(self.struct_new(backed, vec![WirInstr::I32Const(class), value])),
                })
            }
            Intrinsic::ExternHandleIsBacked => {
                let handle = self.translate_operand(args[0].expr);
                Some(self.is_backed_handle(handle))
            }
            Intrinsic::ResourceIsBackedBy => {
                let backing = self.backing_struct(type_args[1]);
                if !self.type_table.is_extern_handle(type_args[0]) {
                    let object = self.translate_operand(args[0].expr);
                    return Some(WirInstr::RefTest {
                        type_id: backing,
                        nullable: false,
                        expr: Box::new(self.resource_field(object, ResourceField::Backing)),
                    });
                }
                let handle = self.extern_handle_behind(args[0].expr);
                let (mut seq, handle) = self.spill(handle, WirType::EXTERN, "backed_handle");
                seq.push(WirInstr::If {
                    condition: Box::new(self.is_backed_handle(handle.clone())),
                    result: Some(WirType::Bool),
                    then_body: vec![WirInstr::RefTest {
                        type_id: backing,
                        nullable: false,
                        expr: Box::new(self.backing_of(handle)),
                    }],
                    else_body: Some(vec![WirInstr::I32Const(0)]),
                });
                Some(WirInstr::Seq(seq))
            }
            Intrinsic::ResourceBacking => {
                let held = if self.type_table.is_extern_handle(type_args[0]) {
                    let handle = self.extern_handle_behind(args[0].expr);
                    self.backing_of(handle)
                } else {
                    let object = self.translate_operand(args[0].expr);
                    self.resource_field(object, ResourceField::Backing)
                };
                Some(WirInstr::RefCast {
                    type_id: self.backing_struct(type_args[1]),
                    nullable: false,
                    expr: Box::new(held),
                })
            }
            Intrinsic::ExternHandleBackedClass => {
                let handle = self.translate_operand(args[0].expr);
                Some(self.backed_handle_field(handle, BACKED_HANDLE_CLASS_FIELD, WirType::I32))
            }
            Intrinsic::ExternHandleSameBacking => {
                let [a, b] = [0, 1].map(|i| {
                    let handle = self.translate_operand(args[i].expr);
                    Box::new(self.behind_backed_handle(handle))
                });
                Some(WirInstr::RefEq(a, b))
            }
            Intrinsic::ClosureAsExtern => {
                let closure = self.translate_operand(args[0].expr);
                if self.diverges(args[0].expr) {
                    return Some(closure);
                }
                let (_, closure_struct) =
                    self.canonical_closure_types_of(self.operand_type_id(args[0].expr));
                Some(WirInstr::ExternExternalize {
                    type_id: closure_struct,
                    expr: Box::new(closure),
                })
            }
            Intrinsic::ExternAsClosure => {
                let handle = self.translate_operand(args[0].expr);
                let (_, closure_struct) = self.canonical_closure_types_of(result_type_id);
                Some(WirInstr::RefCast {
                    type_id: closure_struct,
                    nullable: false,
                    expr: Box::new(WirInstr::ExternInternalize(Box::new(handle))),
                })
            }
            Intrinsic::ExternHandleHostClass => {
                Some(self.ask_extern_host(ExternHostQuery::ClassOf, args))
            }
            Intrinsic::ExternHandleHostSame => {
                Some(self.ask_extern_host(ExternHostQuery::Same, args))
            }
            Intrinsic::ExternPromiseWait => {
                Some(self.ask_extern_host(ExternHostQuery::PromiseWait, args))
            }
            Intrinsic::SwapHandles => {
                let box_ty = self.wir_type(self.operand_type_id(args[0].expr));
                let (mut seq, [a, b]) = self.spill_operands(args, [box_ty.clone(), box_ty]);
                for field in ResourceField::ALL {
                    let (spill, held) =
                        self.spill(self.resource_field(a.clone(), field), field.ty(), "held");
                    seq.extend(spill);
                    seq.push(self.set_resource_field(
                        a.clone(),
                        field,
                        self.resource_field(b.clone(), field),
                    ));
                    seq.push(self.set_resource_field(b.clone(), field, held));
                }
                Some(WirInstr::Seq(seq))
            }
            Intrinsic::ZeroHandle => {
                let resource = self.translate_operand(args[0].expr);
                Some(self.zero_handle(resource))
            }

            _ if let Some(stream) = AmbientStream::of_write_intrinsic(intrinsic) => {
                let write = stream.write_operation(&self.ctx.package.cm_interface_registry);
                let key = MangledName::wasi_import(&cm_import_alias(&write));
                let func_id = self.ctx.func_map.get(&key).cloned().expect(
                    "DCE imports the stream an ambient builtin writes once it is reachable",
                );
                let rx = self.translate_operand(args[0].expr);
                let call = WirInstr::Call {
                    func_id,
                    args: vec![self.host_handle_of(rx)],
                };
                Some(self.handle_box_of(call))
            }

            _ => None,
        }
    }

    /// A call of the import that answers `query` about the host objects `args`.
    /// A program calling no web import holds no such object, and imports
    /// nothing to ask about one.
    fn ask_extern_host(&mut self, query: ExternHostQuery, args: &[ArenaCallArg]) -> WirInstr {
        assert_eq!(
            args.len(),
            query.objects() + usize::from(query.takes_address())
        );
        if !self.ctx.has_extern_import {
            return WirInstr::Unreachable;
        }
        let func_id = self.ctx.ensure_extern_host_query(query);
        WirInstr::Call {
            func_id,
            args: args
                .iter()
                .map(|arg| self.translate_operand(arg.expr))
                .collect(),
        }
    }

    /// The cell each element of an `Array<T>` or `List<T>` of
    /// `sequence_type_id` is held in, where `TypeTable::slot_box` names one.
    pub(super) fn element_box(&self, sequence_type_id: TypeId) -> Option<WirTypeId> {
        let sequence = self.type_table.peel_spelled_refs(sequence_type_id);
        let element = match self.type_table.get(sequence) {
            ResolvedType::BuiltinArray(element) => *element,
            _ => self.type_table.list_element(sequence)?,
        };
        self.ctx.slot_box(self.type_table, element)
    }

    /// The value the slot box `boxed` holds, or null for a slot a move
    /// emptied.
    pub(super) fn unbox_slot(&mut self, boxed: WirInstr, slot_box: WirTypeId) -> WirInstr {
        let box_ty = WirType::Ref {
            type_id: slot_box.clone(),
            nullable: true,
        };
        let value = self.field_index(&slot_box, CELL_FIELD);
        let value_ty = self.cell_value_type(&slot_box).as_nullable();
        let (mut seq, read) = self.spill(boxed, box_ty, "slot_box");
        seq.push(WirInstr::If {
            condition: Box::new(WirInstr::RefIsNull(Box::new(read.clone()))),
            result: Some(value_ty.clone()),
            then_body: vec![value_ty.default_value()],
            else_body: Some(vec![WirInstr::StructGet {
                type_id: slot_box,
                field: value,
                expr: Box::new(read),
                result_ty: value_ty,
            }]),
        });
        WirInstr::Seq(seq)
    }

    /// The type of what the cell struct `cell` holds.
    fn cell_value_type(&self, cell: &WirTypeId) -> WirType {
        self.struct_field_wir_type(cell, self.field_index(cell, CELL_FIELD))
    }

    /// The box a slot of WIR type `slot_ty` holds a `type_id` in. The slot's
    /// own type decides, not `type_id` alone: a box's `value` holds the value
    /// itself.
    pub(super) fn held_box(&self, slot_ty: &WirType, type_id: TypeId) -> Option<WirTypeId> {
        let slot_box = self.ctx.slot_box(self.type_table, type_id)?;
        matches!(slot_ty, WirType::Ref { type_id, .. } if *type_id == slot_box).then_some(slot_box)
    }

    /// The value a read of a slot of WIR type `slot_ty` and type `type_id`
    /// yields from `held`: unboxed where the slot holds it in a box.
    pub(super) fn read_slot(
        &mut self,
        held: WirInstr,
        slot_ty: &WirType,
        type_id: TypeId,
    ) -> WirInstr {
        match self.held_box(slot_ty, type_id) {
            Some(slot_box) => self.unbox_slot(held, slot_box),
            None => held,
        }
    }

    /// `operands`, already translated, spilled to locals in order, as reads of
    /// them.
    fn spill_instrs<const N: usize>(
        &mut self,
        operands: [(WirInstr, WirType); N],
        seq: &mut Vec<WirInstr>,
    ) -> [WirInstr; N] {
        operands.map(|(operand, ty)| {
            let (spill, read) = self.spill(operand, ty, "slot_store");
            seq.extend(spill);
            read
        })
    }

    /// Store `value` into the slot box `current` reads: into the box, so a
    /// reference to the slot sees it, or, for a slot a move emptied, as a new
    /// box, which `install` puts in the slot.
    fn store_into_slot_box(
        &mut self,
        current: WirInstr,
        value: WirInstr,
        slot_box: WirTypeId,
        install: impl FnOnce(WirInstr) -> WirInstr,
        seq: &mut Vec<WirInstr>,
    ) {
        let box_ty = WirType::Ref {
            type_id: slot_box.clone(),
            nullable: true,
        };
        let [held] = self.spill_instrs([(current, box_ty)], seq);
        seq.push(WirInstr::If {
            condition: Box::new(WirInstr::RefIsNull(Box::new(held.clone()))),
            result: None,
            then_body: vec![install(
                self.struct_new(slot_box.clone(), vec![value.clone()]),
            )],
            else_body: Some(vec![WirInstr::StructSet {
                field: self.field_index(&slot_box, CELL_FIELD),
                type_id: slot_box,
                expr: Box::new(held),
                value: Box::new(value),
            }]),
        });
    }

    /// `array_set` of a boxed element writes into the element's box.
    pub(super) fn store_boxed_element(
        &mut self,
        type_id: WirTypeId,
        [array, index, value]: [WirInstr; 3],
        element_box: WirTypeId,
    ) -> WirInstr {
        // Nullable: a parameter's reference is, and `array.get` traps on null.
        let array_ty = WirType::Ref {
            type_id: type_id.clone(),
            nullable: true,
        };
        let value_ty = self.cell_value_type(&element_box);
        let mut seq = Vec::new();
        let [arr, idx, value] = self.spill_instrs(
            [(array, array_ty), (index, WirType::I32), (value, value_ty)],
            &mut seq,
        );
        let current = WirInstr::ArrayGet {
            type_id: type_id.clone(),
            array: Box::new(arr.clone()),
            index: Box::new(idx.clone()),
            result_ty: self.array_element_wir_type(&type_id),
        };
        let install = |boxed| WirInstr::ArraySet {
            type_id,
            array: Box::new(arr),
            index: Box::new(idx),
            value: Box::new(boxed),
        };
        self.store_into_slot_box(current, value, element_box, install, &mut seq);
        WirInstr::Seq(seq)
    }

    /// A store into a boxed field writes into the field's box.
    pub(super) fn store_boxed_field(
        &mut self,
        type_id: WirTypeId,
        field: WirFieldIdx,
        [receiver, value]: [WirInstr; 2],
        field_box: WirTypeId,
    ) -> WirInstr {
        let receiver_ty = WirType::Ref {
            type_id: type_id.clone(),
            nullable: true,
        };
        let value_ty = self.cell_value_type(&field_box);
        let mut seq = Vec::new();
        let [receiver, value] =
            self.spill_instrs([(receiver, receiver_ty), (value, value_ty)], &mut seq);
        let current = self
            .ctx
            .struct_get(type_id.clone(), field, receiver.clone());
        let install = |boxed| WirInstr::StructSet {
            type_id,
            field,
            expr: Box::new(receiver),
            value: Box::new(boxed),
        };
        self.store_into_slot_box(current, value, field_box, install, &mut seq);
        WirInstr::Seq(seq)
    }

    /// `fields`, the values [`Self::translate_args_erasing_unit`] left of
    /// `operands`, each as its field of the struct `struct_id` holds it.
    pub(super) fn as_slots(
        &self,
        fields: Vec<WirInstr>,
        operands: &[Operand],
        struct_id: &WirTypeId,
    ) -> Vec<WirInstr> {
        let kept: Vec<TypeId> = operands
            .iter()
            .map(|&op| self.operand_type_id(op))
            .filter(|&ty| !self.is_stackless_type(ty) || self.type_table.is_never(ty))
            .collect();
        assert_eq!(kept.len(), fields.len());
        let WirTypeDef::Struct(st) = &self.ctx.types[struct_id.index() as usize] else {
            unreachable!("a struct literal builds a struct");
        };
        fields
            .into_iter()
            .zip(kept)
            .zip(&st.fields)
            .map(|((field, ty), slot)| self.as_slot(field, &slot.ty, ty))
            .collect()
    }

    /// `value`, of type `type_id`, as a slot of WIR type `slot_ty` holds it:
    /// in a new box where it holds one.
    pub(super) fn as_slot(&self, value: WirInstr, slot_ty: &WirType, type_id: TypeId) -> WirInstr {
        match self.held_box(slot_ty, type_id) {
            Some(slot_box) => self.struct_new(slot_box, vec![value]),
            None => value,
        }
    }

    /// `array_release` nulls a reference element's slots. A reference-free
    /// element holds nothing the collector traces, so only the operands an
    /// effect keeps are evaluated.
    fn translate_array_release(&mut self, args: &[ArenaCallArg]) -> WirInstr {
        let type_id = self.ref_type_id(self.operand_type_id(args[0].expr));
        let elem = self.array_element_wir_type(&type_id);
        if !elem.is_reference() {
            let effects: Vec<WirInstr> = args
                .iter()
                .filter(|a| matches!(a.expr, Operand::Expr(_)))
                .map(|a| WirInstr::Drop(Box::new(self.translate_operand(a.expr))))
                .collect();
            return WirInstr::Seq(effects);
        }
        let arr = self.translate_operand(args[0].expr);
        let offset = self.translate_operand(args[1].expr);
        let len = self.translate_operand(args[2].expr);
        WirInstr::ArrayFill {
            type_id,
            array: Box::new(arr),
            offset: Box::new(offset),
            value: Box::new(elem.default_value()),
            len: Box::new(len),
        }
    }

    /// Lower a mechanical numeric or SIMD intrinsic: evaluate the operands
    /// and wrap them in a fixed `WirInstr` variant. Returns `None` for any
    /// other so `translate_builtin_call` can handle the context-dependent
    /// builtins.
    fn translate_mechanical_builtin(
        &mut self,
        intrinsic: Intrinsic,
        args: &[ArenaCallArg],
    ) -> Option<WirInstr> {
        let alike = named_alike!(self, intrinsic, args;
            unary {
                ArrayLen BlackBox
                F32Abs F32Ceil F32Floor F32Trunc F32Nearest F32Sqrt
                F64Abs F64Ceil F64Floor F64Trunc F64Nearest F64Sqrt
                I32Eqz I32Clz I32Ctz I32Popcnt I64Clz I64Ctz I64Popcnt
                I64ReinterpretF64 F64ReinterpretI64 I32ReinterpretF32 F32ReinterpretI32
                V128Not V128AnyTrue
                I8x16Splat I8x16Neg I8x16Abs I8x16AllTrue I8x16Bitmask I8x16Popcnt
                I16x8Splat I16x8Neg I16x8Abs I16x8AllTrue I16x8Bitmask
                I16x8ExtendLowI8x16S I16x8ExtendHighI8x16S
                I16x8ExtendLowI8x16U I16x8ExtendHighI8x16U
                I32x4Splat I32x4Neg I32x4Abs I32x4AllTrue I32x4Bitmask
                I32x4ExtendLowI16x8S I32x4ExtendHighI16x8S
                I32x4ExtendLowI16x8U I32x4ExtendHighI16x8U
                I32x4TruncSatF32x4S I32x4TruncSatF32x4U
                I32x4TruncSatF64x2SZero I32x4TruncSatF64x2UZero
                I32x4RelaxedTruncF32x4S I32x4RelaxedTruncF32x4U
                I32x4RelaxedTruncF64x2SZero I32x4RelaxedTruncF64x2UZero
                I64x2Splat I64x2Neg I64x2Abs I64x2AllTrue I64x2Bitmask
                I64x2ExtendLowI32x4S I64x2ExtendHighI32x4S
                I64x2ExtendLowI32x4U I64x2ExtendHighI32x4U
                F32x4Splat F32x4Neg F32x4Sqrt F32x4Abs
                F32x4Ceil F32x4Floor F32x4Trunc F32x4Nearest
                F32x4ConvertI32x4S F32x4ConvertI32x4U F32x4DemoteF64x2Zero
                F64x2Splat F64x2Neg F64x2Sqrt F64x2Abs
                F64x2Ceil F64x2Floor F64x2Trunc F64x2Nearest
                F64x2ConvertLowI32x4S F64x2ConvertLowI32x4U F64x2PromoteLowF32x4
            }
            binary {
                F32Min F32Max F32Copysign F64Min F64Max F64Copysign
                I32And V128And V128Or V128Xor
                I8x16Add I8x16Sub I8x16Eq I8x16Ne
                I8x16LtS I8x16GtS I8x16LeS I8x16GeS I8x16LtU I8x16GtU I8x16LeU I8x16GeU
                I8x16Shl I8x16ShrS I8x16ShrU I8x16Swizzle I8x16RelaxedSwizzle
                I8x16AddSatS I8x16AddSatU I8x16SubSatS I8x16SubSatU
                I8x16MinS I8x16MinU I8x16MaxS I8x16MaxU I8x16AvgrU
                I8x16NarrowI16x8S I8x16NarrowI16x8U
                I16x8Add I16x8Sub I16x8Mul I16x8Eq I16x8Ne
                I16x8LtS I16x8GtS I16x8LeS I16x8GeS I16x8LtU I16x8GtU I16x8LeU I16x8GeU
                I16x8Shl I16x8ShrS I16x8ShrU
                I16x8AddSatS I16x8AddSatU I16x8SubSatS I16x8SubSatU
                I16x8MinS I16x8MinU I16x8MaxS I16x8MaxU I16x8AvgrU
                I16x8NarrowI32x4S I16x8NarrowI32x4U
                I16x8RelaxedQ15mulrS I16x8RelaxedDotI8x16I7x16S
                I32x4Add I32x4Sub I32x4Mul I32x4Eq I32x4Ne
                I32x4LtS I32x4GtS I32x4LeS I32x4GeS I32x4LtU I32x4GtU I32x4LeU I32x4GeU
                I32x4Shl I32x4ShrS I32x4ShrU
                I32x4MinS I32x4MinU I32x4MaxS I32x4MaxU I32x4DotI16x8S
                I64x2Add I64x2Sub I64x2Mul I64x2Eq I64x2Ne
                I64x2LtS I64x2GtS I64x2LeS I64x2GeS I64x2Shl I64x2ShrS I64x2ShrU
                F32x4Add F32x4Sub F32x4Mul F32x4Div
                F32x4Eq F32x4Ne F32x4Lt F32x4Gt F32x4Le F32x4Ge
                F32x4Min F32x4Max F32x4RelaxedMin F32x4RelaxedMax
                F64x2Add F64x2Sub F64x2Mul F64x2Div
                F64x2Eq F64x2Ne F64x2Lt F64x2Gt F64x2Le F64x2Ge
                F64x2Min F64x2Max F64x2RelaxedMin F64x2RelaxedMax
            }
            ternary {
                V128Bitselect
                I8x16RelaxedLaneselect I16x8RelaxedLaneselect
                I32x4RelaxedLaneselect I64x2RelaxedLaneselect
                F32x4RelaxedMadd F32x4RelaxedNmadd F64x2RelaxedMadd F64x2RelaxedNmadd
                I32x4RelaxedDotI8x16I7x16AddS
            }
            extract_lane {
                I8x16ExtractLaneS I8x16ExtractLaneU I16x8ExtractLaneS I16x8ExtractLaneU
                I32x4ExtractLane I64x2ExtractLane F32x4ExtractLane F64x2ExtractLane
            }
            replace_lane {
                I8x16ReplaceLane I16x8ReplaceLane I32x4ReplaceLane I64x2ReplaceLane
                F32x4ReplaceLane F64x2ReplaceLane
            }
        );
        if alike.is_some() {
            return alike;
        }
        Some(match intrinsic {
            Intrinsic::F32IsNan => {
                let x = self.translate_operand(args[0].expr);
                self.float_is_nan(FloatWidth::F32, x)
            }
            Intrinsic::F64IsNan => {
                let x = self.translate_operand(args[0].expr);
                self.float_is_nan(FloatWidth::F64, x)
            }
            Intrinsic::F32Ieee754Eq => binary!(self, args, WirInstr::F32Eq),
            Intrinsic::F32Ieee754Ne => binary!(self, args, WirInstr::F32Ne),
            Intrinsic::F32Ieee754Lt => binary!(self, args, WirInstr::F32Lt),
            Intrinsic::F32Ieee754Le => binary!(self, args, WirInstr::F32Le),
            Intrinsic::F32Ieee754Gt => binary!(self, args, WirInstr::F32Gt),
            Intrinsic::F32Ieee754Ge => binary!(self, args, WirInstr::F32Ge),
            Intrinsic::F64Ieee754Eq => binary!(self, args, WirInstr::F64Eq),
            Intrinsic::F64Ieee754Ne => binary!(self, args, WirInstr::F64Ne),
            Intrinsic::F64Ieee754Lt => binary!(self, args, WirInstr::F64Lt),
            Intrinsic::F64Ieee754Le => binary!(self, args, WirInstr::F64Le),
            Intrinsic::F64Ieee754Gt => binary!(self, args, WirInstr::F64Gt),
            Intrinsic::F64Ieee754Ge => binary!(self, args, WirInstr::F64Ge),
            Intrinsic::IsUninitialized => {
                let mut a = self.translate_operand(args[0].expr);
                // The point of the read is to observe the `null` placeholder,
                // so it is typed nullable — otherwise codegen narrows it with
                // `ref.as_non_null` and traps before the test can run.
                if let WirInstr::GlobalGet { result_ty, .. } = &mut a {
                    result_ty.set_nullable();
                }
                WirInstr::RefIsNull(Box::new(a))
            }
            Intrinsic::IsMoved => unary!(self, args, WirInstr::RefIsNull),
            // Synthesis expands a `drop` of what holds a resource, and a
            // `forget` never runs one: what reaches here is only evaluated.
            Intrinsic::Drop | Intrinsic::Forget => unary!(self, args, WirInstr::Drop),
            // A half and its `u16` share a representation, so the cast is the
            // operand. Wasm has no half precision value type to convert to.
            Intrinsic::U16ReinterpretF16
            | Intrinsic::F16ReinterpretU16
            | Intrinsic::U16ReinterpretBf16
            | Intrinsic::Bf16ReinterpretU16 => self.translate_operand(args[0].expr),
            Intrinsic::I8x16Shuffle => {
                let lanes = array::from_fn(|i| operand_lane_const(self.body, args[i].expr));
                let a = self.translate_operand(args[16].expr);
                let b = self.translate_operand(args[17].expr);
                WirInstr::I8x16Shuffle(lanes, Box::new(a), Box::new(b))
            }
            Intrinsic::V128Andnot => binary!(self, args, WirInstr::V128AndNot),
            Intrinsic::I16x8ExtmulLowI8x16S => binary!(self, args, WirInstr::I16x8ExtMulLowI8x16S),
            Intrinsic::I16x8ExtmulHighI8x16S => {
                binary!(self, args, WirInstr::I16x8ExtMulHighI8x16S)
            }
            Intrinsic::I16x8ExtmulLowI8x16U => binary!(self, args, WirInstr::I16x8ExtMulLowI8x16U),
            Intrinsic::I16x8ExtmulHighI8x16U => {
                binary!(self, args, WirInstr::I16x8ExtMulHighI8x16U)
            }
            Intrinsic::I16x8ExtaddPairwiseI8x16S => {
                unary!(self, args, WirInstr::I16x8ExtAddPairwiseI8x16S)
            }
            Intrinsic::I16x8ExtaddPairwiseI8x16U => {
                unary!(self, args, WirInstr::I16x8ExtAddPairwiseI8x16U)
            }
            Intrinsic::I16x8Q15mulrSatS => binary!(self, args, WirInstr::I16x8Q15MulrSatS),
            Intrinsic::I32x4ExtmulLowI16x8S => binary!(self, args, WirInstr::I32x4ExtMulLowI16x8S),
            Intrinsic::I32x4ExtmulHighI16x8S => {
                binary!(self, args, WirInstr::I32x4ExtMulHighI16x8S)
            }
            Intrinsic::I32x4ExtmulLowI16x8U => binary!(self, args, WirInstr::I32x4ExtMulLowI16x8U),
            Intrinsic::I32x4ExtmulHighI16x8U => {
                binary!(self, args, WirInstr::I32x4ExtMulHighI16x8U)
            }
            Intrinsic::I32x4ExtaddPairwiseI16x8S => {
                unary!(self, args, WirInstr::I32x4ExtAddPairwiseI16x8S)
            }
            Intrinsic::I32x4ExtaddPairwiseI16x8U => {
                unary!(self, args, WirInstr::I32x4ExtAddPairwiseI16x8U)
            }
            Intrinsic::I64x2ExtmulLowI32x4S => binary!(self, args, WirInstr::I64x2ExtMulLowI32x4S),
            Intrinsic::I64x2ExtmulHighI32x4S => {
                binary!(self, args, WirInstr::I64x2ExtMulHighI32x4S)
            }
            Intrinsic::I64x2ExtmulLowI32x4U => binary!(self, args, WirInstr::I64x2ExtMulLowI32x4U),
            Intrinsic::I64x2ExtmulHighI32x4U => {
                binary!(self, args, WirInstr::I64x2ExtMulHighI32x4U)
            }
            Intrinsic::F32x4Pmin => binary!(self, args, WirInstr::F32x4PMin),
            Intrinsic::F32x4Pmax => binary!(self, args, WirInstr::F32x4PMax),
            Intrinsic::F64x2Pmin => binary!(self, args, WirInstr::F64x2PMin),
            Intrinsic::F64x2Pmax => binary!(self, args, WirInstr::F64x2PMax),
            _ => return None,
        })
    }

    /// The canonical function type and closure struct every closure of the
    /// function type `fn_type_id` shares, by signature.
    fn canonical_closure_types_of(&self, fn_type_id: TypeId) -> (WirTypeId, WirTypeId) {
        let ResolvedType::Function {
            params,
            return_type,
            ..
        } = self.type_table.get(fn_type_id)
        else {
            panic!(
                "[WIR] expected a function type, got {:?}",
                self.type_table.get(fn_type_id)
            );
        };
        let (param_wirs, result_wirs) =
            self.ctx
                .canonical_signature(self.type_table, params, *return_type);
        let key = WirContext::canonical_closure_key(&param_wirs, &result_wirs);
        let Some((fn_type, closure_struct, _)) = self.ctx.canonical_closure_types.get(&key) else {
            panic!("[WIR] canonical closure type not registered for signature {key:?}");
        };
        (fn_type.clone(), closure_struct.clone())
    }

    /// Translate `IndirectCall { callee, args }` to `call_ref` through canonical closure.
    pub(super) fn translate_indirect_call(
        &mut self,
        callee: Operand,
        args: &[Operand],
        result_type: TypeId,
    ) -> WirInstr {
        // A call with a value is held in a `Block` with everything it
        // evaluates, so a break out of the callee or an argument counts it.
        let in_block = result_type != TypeTable::UNIT && !self.type_table.is_never(result_type);
        if in_block {
            self.label_stack.push(LabelEntry::ANONYMOUS);
        }
        let callee_wir = self.translate_operand(callee);
        let callee_ty = self.operand_type_id(callee);
        let (fn_type_id, closure_struct_type_id) = self.canonical_closure_types_of(callee_ty);

        // Nullable, so a callee read from a nullable slot is not narrowed: the
        // `struct.get`s that read it trap on null themselves.
        let callee_ref_type = WirType::Ref {
            type_id: closure_struct_type_id.clone(),
            nullable: true,
        };
        let temp = self.temp("indirect_call", callee_ref_type.clone());

        // A function type absent from `fn_closure_types` lowers to
        // `structref`, and casts down to the closure of its signature.
        let callee_closure = if self.ctx.fn_closure_types.contains_key(&callee_ty) {
            callee_wir
        } else {
            WirInstr::RefCast {
                type_id: closure_struct_type_id.clone(),
                nullable: false,
                expr: Box::new(callee_wir),
            }
        };
        let mut stmts = vec![local_set(temp, callee_closure)];

        // Build args: env, then user args
        let env_arg = self.ctx.struct_get(
            closure_struct_type_id.clone(),
            self.field_index(&closure_struct_type_id, CLOSURE_ENV_FIELD),
            local_get(temp, &callee_ref_type),
        );

        // Erase unit args from the call while preserving their evaluation
        // (mirrors the direct-call convention). The prelude runs after the
        // callee's own evaluation (the temp set above) and before the call,
        // keeping callee-then-args order; `env_arg` reads the immutable temp,
        // so leaving it inline cannot observe the prelude's effects.
        let (arg_prelude, user_args) = self.translate_args_erasing_unit(args, false);
        if in_block {
            self.label_stack.pop();
        }
        stmts.extend(arg_prelude);
        let mut call_args = vec![env_arg];
        call_args.extend(user_args);

        // func_ref = struct.get $closure "func"
        let func_field = self.field_index(&closure_struct_type_id, CLOSURE_FUNC_FIELD);
        let func_ref = self.ctx.struct_get(
            closure_struct_type_id,
            func_field,
            local_get(temp, &callee_ref_type),
        );

        let call_ref = WirInstr::CallRef {
            type_id: fn_type_id,
            func_ref: Box::new(func_ref),
            args: call_args,
        };

        stmts.push(call_ref);
        if in_block {
            let result_wir = self.ctx.type_id_to_wir_type(self.type_table, result_type);
            WirInstr::Block {
                label: None,
                result: Some(result_wir),
                body: stmts,
            }
        } else {
            WirInstr::Seq(stmts)
        }
    }

    /// Translate `ClosureToCanonical` — convert a functor struct to canonical closure.
    pub(super) fn translate_closure_to_canonical(
        &mut self,
        functor: Operand,
        functor_id: u32,
        target_fn_type: TypeId,
        closure_module: &ModuleSource,
    ) -> WirInstr {
        let functor_instr = self.translate_operand(functor);

        // Look up the canonical closure struct type for the target function type
        let fn_resolved = self.type_table.get(target_fn_type);
        let (param_types, return_type) = match fn_resolved {
            ResolvedType::Function {
                params,
                return_type,
                ..
            } => (params.clone(), *return_type),
            other => panic!(
                "[WIR] translate_closure_to_canonical: expected Function type, got {other:?} (target_fn_type={target_fn_type:?})"
            ),
        };

        let (param_wirs, result_wirs) =
            self.ctx
                .canonical_signature(self.type_table, &param_types, return_type);

        // Get canonical closure type and its inspectable schema flag.
        let key = WirContext::canonical_closure_key(&param_wirs, &result_wirs);
        let (struct_type_id, is_inspectable) = if let Some((_, stid, ins)) =
            self.ctx.canonical_closure_types.get(&key)
        {
            (stid.clone(), *ins)
        } else {
            panic!(
                "[WIR] translate_closure_to_canonical: canonical closure type not registered for signature {key:?}"
            );
        };

        // Look up the pre-registered wrapper triple for this functor.
        // Use closure_module (the module where the closure was defined) for the lookup,
        // not self.module_source (which may differ after cross-module inlining).
        let functor_key = (closure_module.clone(), functor_id);
        let wrappers = if let Some(w) = self.ctx.closure_wrapper_funcs.get(&functor_key) {
            w.clone()
        } else {
            panic!(
                "[WIR] translate_closure_to_canonical: closure wrappers not registered for {functor_key:?}"
            );
        };

        // Build `CanonicalClosure_K`, field order matching
        // `WirContext::get_or_create_canonical_closure_type`: the inspectable
        // layout `{ env, inspect, func }`, whose prefix is the shared
        // `$canonical_inspectable_base`, or the slim `{ env, func }` a build
        // that never inspects a closure stays on.
        let mut fields = vec![functor_instr];
        if is_inspectable {
            let inspect_id = wrappers
                .inspect
                .expect("inspectable canonical closure missing inspect wrapper");
            fields.push(WirInstr::RefFunc {
                func_id: inspect_id,
            });
        }
        fields.push(WirInstr::RefFunc {
            func_id: wrappers.call,
        });
        self.struct_new(struct_type_id, fields)
    }
}
