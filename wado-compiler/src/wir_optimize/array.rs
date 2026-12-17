//! List optimization passes for WIR, over the `ArrayNewFixed` that list literals
//! already reach WIR as: promoting one of constants to `ArrayNewData` where
//! packing encodes smaller than inline operands, and splitting one past the
//! threshold into `array.new_default` + sets, which helper functions make where
//! the elements are too large for one.

use crate::hashmap::IndexMap;
use crate::name::minted_name;
use crate::wir::{
    WirData, WirFuncId, WirFuncType, WirFunction, WirInstr, WirLocalId, WirLocals, WirMeta,
    WirName, WirPackage, WirType, WirTypeDef, WirTypeId,
};
use crate::wir_optimize::util::is_same_free_read;
use crate::wir_visitor::WirMutVisitor;

/// Minimum element count to trigger `array.new_data` promotion. Arrays with
/// fewer constant elements keep using `array.new_fixed` whatever their
/// elements encode to — below this the fixed form's per-array overhead is what
/// dominates, not the operands.
pub(crate) const ARRAY_NEW_DATA_THRESHOLD: usize = 128;

/// One `array.new_fixed` operand as the emitter will encode it.
#[derive(Clone, Copy)]
pub(crate) enum ConstOperand {
    I32(i32),
    I64(i64),
    F32,
    F64,
}

impl ConstOperand {
    /// The operand a constant instruction is.
    pub(crate) fn of(instr: &WirInstr) -> Self {
        match instr {
            WirInstr::I32Const(v) => Self::I32(*v),
            WirInstr::I64Const(v) => Self::I64(*v),
            WirInstr::F32Const(_) => Self::F32,
            WirInstr::F64Const(_) => Self::F64,
            other => panic!("[WIR] packed array element is not a constant: {other:?}"),
        }
    }

    /// Encoded size: the `T.const` opcode byte plus its immediate — signed
    /// LEB128 for the integer forms, a fixed 4 / 8 bytes for the float ones.
    pub(crate) fn encoded_bytes(self) -> usize {
        let immediate = match self {
            Self::I32(v) => signed_leb128_len(i64::from(v)),
            Self::I64(v) => signed_leb128_len(v),
            Self::F32 => 4,
            Self::F64 => 8,
        };
        1 + immediate
    }
}

fn signed_leb128_len(mut value: i64) -> usize {
    let mut len = 0;
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        len += 1;
        let sign_bit_set = byte & 0x40 != 0;
        if (value == 0 && !sign_bit_set) || (value == -1 && sign_bit_set) {
            return len;
        }
    }
}

/// Whether packing `count` elements of `elem_width` bytes into a passive data
/// segment beats leaving them as inline `array.new_fixed` operands. A segment
/// stores full width while an operand is LEB128-compressed, so a `List<i32>` of
/// small values *grows* when promoted — and loses eager-const status besides.
/// Past [`ARRAY_NEW_FIXED_LIMIT`] the alternative is the larger split sequence.
pub(crate) fn data_promotion_pays(
    count: usize,
    elem_width: usize,
    fixed_operand_bytes: usize,
) -> bool {
    count >= ARRAY_NEW_DATA_THRESHOLD
        && (count > ARRAY_NEW_FIXED_LIMIT || count * elem_width < fixed_operand_bytes)
}

/// Promote constant primitive `ArrayNewFixed` to `ArrayNewData`.
///
/// When all elements of an `ArrayNewFixed` are compile-time constants of a
/// primitive type, and packing them encodes smaller than the inline operands
/// ([`data_promotion_pays`]), packs the values into a passive data segment and
/// replaces the instruction with `ArrayNewData`.
pub(super) fn promote_constant_arrays_to_data(module: &mut WirPackage) {
    // Collect element types for array type defs so we can look them up without
    // borrowing `module.types` while mutating other fields.
    let array_elem_types: Vec<Option<WirType>> = module
        .types
        .iter()
        .map(|td| {
            if let WirTypeDef::Array(a) = td {
                Some(a.element_type.clone())
            } else {
                None
            }
        })
        .collect();

    let mut visitor = PromoteConstantArrays {
        array_elem_types: &array_elem_types,
        data: &mut module.data,
    };
    for func in &mut module.functions {
        if let Some(body) = &mut func.body {
            for instr in body.iter_mut() {
                visitor.visit_instr(instr);
            }
        }
    }

    // Also check global initializers (e.g., `global ITEMS: List<i32> = [1,2,3]`).
    for global in &mut module.globals {
        visitor.visit_instr(&mut global.init);
    }
}

struct PromoteConstantArrays<'a> {
    array_elem_types: &'a [Option<WirType>],
    data: &'a mut Vec<WirData>,
}

impl WirMutVisitor for PromoteConstantArrays<'_> {
    fn visit_instr(&mut self, instr: &mut WirInstr) {
        // Recurse into children first (bottom-up).
        self.walk_instr(instr);

        // Check if THIS instruction is an eligible ArrayNewFixed.
        if let WirInstr::ArrayNewFixed { type_id, elements } = instr
            && elements.len() >= ARRAY_NEW_DATA_THRESHOLD
        {
            let arr_type_idx = type_id.index() as usize;
            if let Some(Some(elem_type)) = self.array_elem_types.get(arr_type_idx)
                && let Some(bytes) = try_pack_constant_elements(elem_type, elements)
                && data_promotion_pays(
                    elements.len(),
                    element_byte_width(elem_type).expect("packed elements have a width"),
                    fixed_operand_bytes(elements),
                )
            {
                let data_index = u32::try_from(self.data.len()).expect("too many data segments");
                let len = i32::try_from(elements.len()).expect("array length fits i32");
                self.data.push(WirData {
                    bytes,
                    offset: None, // passive segment
                });
                *instr = WirInstr::ArrayNewData {
                    type_id: type_id.clone(),
                    data_index,
                    offset: Box::new(WirInstr::I32Const(0)),
                    len: Box::new(WirInstr::I32Const(len)),
                };
            }
        }
    }
}

/// What `elements` cost as inline `array.new_fixed` operands. Only reached for
/// an element list `try_pack_constant_elements` already accepted, so every
/// element is one of the constant forms.
fn fixed_operand_bytes(elements: &[WirInstr]) -> usize {
    elements
        .iter()
        .map(|e| ConstOperand::of(e).encoded_bytes())
        .sum()
}

/// Try to pack all elements into a byte buffer for `array.new_data`.
///
/// Returns `Some(bytes)` if every element is a compile-time constant matching
/// the expected element type. Returns `None` if any element is non-constant
/// or the element type is not a packable primitive.
fn try_pack_constant_elements(element_type: &WirType, elements: &[WirInstr]) -> Option<Vec<u8>> {
    let byte_width = element_byte_width(element_type)?;
    let mut bytes = Vec::with_capacity(elements.len() * byte_width);

    for elem in elements {
        encode_constant_element(element_type, elem, &mut bytes)?;
    }

    Some(bytes)
}

/// Returns the storage byte width for a primitive element type in a data segment,
/// or `None` for non-primitive types.
fn element_byte_width(ty: &WirType) -> Option<usize> {
    match ty {
        WirType::I8 | WirType::U8 | WirType::Bool => Some(1),
        WirType::I16 | WirType::U16 => Some(2),
        WirType::I32
        | WirType::U32
        | WirType::Char
        | WirType::Enum { .. }
        | WirType::Flags { .. } => Some(4),
        WirType::I64 | WirType::U64 => Some(8),
        WirType::F32 => Some(4),
        WirType::F64 => Some(8),
        _ => None,
    }
}

/// Encode a single constant WIR instruction into little-endian bytes.
/// Returns `None` if the instruction is not a matching constant.
fn encode_constant_element(
    element_type: &WirType,
    instr: &WirInstr,
    bytes: &mut Vec<u8>,
) -> Option<()> {
    match (element_type, instr) {
        // 1-byte types: i8, u8, bool (stored as I32Const in WIR)
        (WirType::I8 | WirType::U8 | WirType::Bool, WirInstr::I32Const(v)) => {
            bytes.push(v.cast_unsigned() as u8);
        }
        // 2-byte types: i16, u16 (stored as I32Const in WIR)
        (WirType::I16 | WirType::U16, WirInstr::I32Const(v)) => {
            bytes.extend_from_slice(&(v.cast_unsigned() as u16).to_le_bytes());
        }
        // 4-byte i32 types: i32, u32, char, enum, flags
        (
            WirType::I32
            | WirType::U32
            | WirType::Char
            | WirType::Enum { .. }
            | WirType::Flags { .. },
            WirInstr::I32Const(v),
        ) => {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        // 8-byte i64 types: i64, u64
        (WirType::I64 | WirType::U64, WirInstr::I64Const(v)) => {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        // f32
        (WirType::F32, WirInstr::F32Const(v)) => {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        // f64
        (WirType::F64, WirInstr::F64Const(v)) => {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        _ => return None,
    }
    Some(())
}

/// Maximum element count for `array.new_fixed`. Arrays larger than this are
/// rewritten to `array.new_default` + individual `array.set` instructions.
///
/// `array.new_fixed N` requires all N element values on the Wasm operand stack
/// simultaneously, which causes pathological JIT compilation times in Cranelift's
/// register allocator for large N (e.g. 8 000+ elements → minutes of JIT time).
/// The `array.set` form consumes each value immediately, keeping stack depth low.
pub(crate) const ARRAY_NEW_FIXED_LIMIT: usize = 256;

/// Most WIR nodes of elements one function sets into a split array. Past it,
/// runs of elements are set by helper functions instead: Cranelift's register
/// allocator runs superlinear in a function whose array reference stays live
/// across every element's allocations, and the one function compiles on one
/// thread: a literal of 4 000 small structs took ten times the compile time it
/// takes in chunks.
pub(crate) const ARRAY_INIT_CHUNK_NODES: usize = 2048;

/// Rewrite every `ArrayNewFixed` past [`ARRAY_NEW_FIXED_LIMIT`] elements, or
/// [`is_outlined`], into an `ArrayNewDefault` +
/// `ArraySet` sequence, naming locals from a module-level counter. Global
/// initializers are skipped: none of those instructions is a valid Wasm
/// constant, so a const array literal keeps `array.new_fixed` while a dynamic
/// one is reached inside `$initialize_module`.
pub(super) fn split_large_array_literals(module: &mut WirPackage) {
    let mut split = SplitLargeArrays {
        counter: 0,
        local_uses: Vec::new(),
        locals: WirLocals::default(),
        meta: None,
        chunks: Chunks {
            first_function: module.defined_func_index(module.functions.len()),
            first_type: module.types.len(),
            functions: Vec::new(),
            types: IndexMap::default(),
        },
    };
    for func in &mut module.functions {
        if let Some(body) = &mut func.body {
            if !body.iter().any(holds_split) {
                continue;
            }
            split.local_uses = vec![0; func.locals.len()];
            for instr in body.iter() {
                count_local_uses(instr, &mut split.local_uses);
            }
            split.meta = Some(func.meta.clone());
            split.locals = std::mem::take(&mut func.locals);
            for instr in body.iter_mut() {
                split.visit_instr(instr);
            }
            func.locals = std::mem::take(&mut split.locals);
        }
    }
    module.types.extend(
        split
            .chunks
            .types
            .into_values()
            .map(|(_, ft)| WirTypeDef::Func(ft)),
    );
    module.functions.extend(split.chunks.functions);
}

struct SplitLargeArrays {
    counter: u32,
    /// How often each local of the function being visited is named, by
    /// [`WirLocalId::index`], before this pass minted any.
    local_uses: Vec<usize>,
    /// The locals of the function being visited.
    locals: WirLocals,
    meta: Option<WirMeta>,
    chunks: Chunks,
}

/// The helper functions that set runs of a split array's elements, and their
/// types, one per array type, appended to the package after the pass.
struct Chunks {
    /// The `WirFuncId` index the first helper takes.
    first_function: u32,
    first_type: usize,
    functions: Vec<WirFunction>,
    types: IndexMap<WirTypeId, (WirTypeId, WirFuncType)>,
}

impl WirMutVisitor for SplitLargeArrays {
    fn visit_instr(&mut self, instr: &mut WirInstr) {
        // Recurse into children first (bottom-up).
        self.walk_instr(instr);

        if is_split(instr) {
            let outlined = is_outlined(instr);
            self.rewrite_large_array_new_fixed(instr, outlined);
        }
    }
}

/// Whether `instr` is a list literal whose elements helper functions build. A
/// literal of constants is left to `const_global`, which makes it a global's
/// constant initializer, as `needs_lazy_guard` predicts by its count alone.
fn is_outlined(instr: &WirInstr) -> bool {
    let WirInstr::ArrayNewFixed { elements, .. } = instr else {
        return false;
    };
    !instr.is_const_expressible()
        && elements.iter().map(node_count).sum::<usize>() > ARRAY_INIT_CHUNK_NODES
}

/// Whether `instr` is a list literal the pass splits.
fn is_split(instr: &WirInstr) -> bool {
    matches!(instr, WirInstr::ArrayNewFixed { elements, .. } if elements.len() > ARRAY_NEW_FIXED_LIMIT)
        || is_outlined(instr)
}

/// Whether the pass splits some literal in `instr`. A split only grows the
/// literals around it, so none is split where no literal qualifies as written.
fn holds_split(instr: &WirInstr) -> bool {
    let mut found = is_split(instr);
    instr.for_each_child(&mut |child| found = found || holds_split(child));
    found
}

impl SplitLargeArrays {
    /// Rewrite a single `ArrayNewFixed` into
    /// `Seq([LocalSet(ArrayNewDefault), ArraySet* | Call*, LocalGet])`.
    ///
    /// The resulting `Seq` is a value-producing sequence: the last instruction
    /// (`LocalGet`) leaves the array reference on the stack, making this a
    /// drop-in replacement. Where `outlined`, helper functions set the elements
    /// they can.
    fn rewrite_large_array_new_fixed(&mut self, instr: &mut WirInstr, outlined: bool) {
        let WirInstr::ArrayNewFixed { type_id, elements } = std::mem::replace(instr, WirInstr::Nop)
        else {
            unreachable!("the visitor matched an ArrayNewFixed");
        };

        self.counter += 1;
        let len = i32::try_from(elements.len()).expect("array length fits i32");
        let raw_ref_type = WirType::Ref {
            type_id: type_id.clone(),
            nullable: true,
        };
        let arr_local = self.locals.add(
            minted_name("wir_arr_init", self.counter),
            raw_ref_type.clone(),
        );
        let mut seq = Vec::with_capacity(elements.len() + 2);
        seq.push(WirInstr::LocalSet {
            local: arr_local,
            value: Box::new(WirInstr::ArrayNewDefault {
                type_id: type_id.clone(),
                len: Box::new(WirInstr::I32Const(len)),
            }),
        });
        let array = WirInstr::LocalGet {
            local: arr_local,
            result_ty: raw_ref_type,
        };
        let mut run: Vec<(usize, WirInstr)> = Vec::new();
        let mut run_nodes = 0;
        for (i, elem) in elements.into_iter().enumerate() {
            if !(outlined && self.is_closed(&elem)) {
                self.flush_run(&type_id, &array, &mut run, &mut seq);
                run_nodes = 0;
                seq.push(array_set(&type_id, array.clone(), i, elem));
                continue;
            }
            run_nodes += node_count(&elem);
            run.push((i, elem));
            if run_nodes >= ARRAY_INIT_CHUNK_NODES {
                self.flush_run(&type_id, &array, &mut run, &mut seq);
                run_nodes = 0;
            }
        }
        self.flush_run(&type_id, &array, &mut run, &mut seq);
        // The local is declared nullable — a non-null ref local cannot be declared
        // without an initializer — but it is assigned before this read, and the
        // `ArrayNewFixed` this replaces was non-null. A consumer expecting a
        // non-null field (`List { repr, … }`) would otherwise reject the split.
        seq.push(WirInstr::RefAsNonNull(Box::new(array)));

        *instr = WirInstr::Seq(seq);
    }

    /// Whether `elem` can be built in another function: it leaves only by
    /// falling through, and every local it names is no parameter and named
    /// nowhere else in the function.
    fn is_closed(&self, elem: &WirInstr) -> bool {
        if elem.leaves(0) {
            return false;
        }
        // A local this pass minted is named only where it minted it.
        let mut uses = vec![0; self.locals.len()];
        count_local_uses(elem, &mut uses);
        uses.iter().enumerate().all(|(local, &n)| {
            n == 0
                || (local >= self.locals.param_count()
                    && self.local_uses.get(local).is_none_or(|&all| all == n))
        })
    }

    /// Move `run` into a new helper function that sets each element into the
    /// array it takes, and call it from `seq`.
    fn flush_run(
        &mut self,
        type_id: &WirTypeId,
        array: &WirInstr,
        run: &mut Vec<(usize, WirInstr)>,
        seq: &mut Vec<WirInstr>,
    ) {
        if run.is_empty() {
            return;
        }
        let WirInstr::LocalGet {
            result_ty: array_ty,
            ..
        } = array
        else {
            unreachable!("a split array is held in a local");
        };
        let chunks = &mut self.chunks;
        let type_serial = chunks.types.len();
        let next_type = chunks.first_type + type_serial;
        let func_type = chunks
            .types
            .entry(type_id.clone())
            .or_insert_with(|| {
                let name = minted_name("array_init_chunk_type", type_serial);
                let ft = WirFuncType {
                    name: WirName { fq: name.clone() },
                    params: vec![array_ty.clone()],
                    results: Vec::new(),
                };
                (
                    WirTypeId::new(
                        u32::try_from(next_type).expect("type index fits u32"),
                        name.into(),
                    ),
                    ft,
                )
            })
            .0
            .clone();
        self.counter += 1;
        let param = minted_name("array_init", self.counter);
        let mut locals = WirLocals::with_params([(param, array_ty.clone())]);
        let param_get = WirInstr::LocalGet {
            local: WirLocals::param_id(0),
            result_ty: array_ty.clone(),
        };
        // Each local an element names moves with it into the helper.
        let mut moved: Vec<Option<WirLocalId>> = vec![None; self.locals.len()];
        let body: Vec<WirInstr> = run
            .drain(..)
            .map(|(i, mut elem)| {
                elem.for_each_local_in_tree_mut(&mut |local| {
                    *local = *moved[local.index()].get_or_insert_with(|| {
                        locals.add(self.locals.name(*local), self.locals.ty(*local).clone())
                    });
                });
                array_set(type_id, param_get.clone(), i, elem)
            })
            .collect();
        let serial = u32::try_from(chunks.functions.len()).expect("function count fits u32");
        let index = chunks.first_function + serial;
        let name = minted_name("array_init_chunk", serial);
        seq.push(WirInstr::Call {
            func_id: WirFuncId::new(index, name.as_str().into()),
            args: vec![array.clone()],
        });
        chunks.functions.push(WirFunction {
            name: WirName { fq: name },
            type_id: func_type,
            locals,
            body: Some(body),
            meta: self.meta.clone().expect("a function is being visited"),
            generic_origin: None,
            effects: Vec::new(),
            retains: Vec::new(),
            compiler_item: None,
            export_name: None,
        });
    }
}

fn array_set(type_id: &WirTypeId, array: WirInstr, index: usize, value: WirInstr) -> WirInstr {
    WirInstr::ArraySet {
        type_id: type_id.clone(),
        array: Box::new(array),
        index: Box::new(WirInstr::I32Const(
            i32::try_from(index).expect("array index fits i32"),
        )),
        value: Box::new(value),
    }
}

fn node_count(instr: &WirInstr) -> usize {
    let mut count = 1;
    instr.for_each_child(&mut |child| count += node_count(child));
    count
}

/// Count each local `instr` names, by a read or a write, by
/// [`WirLocalId::index`].
fn count_local_uses(instr: &WirInstr, uses: &mut [usize]) {
    for local in instr.local_read().into_iter().chain(instr.local_writes()) {
        uses[local.index()] += 1;
    }
    instr.for_each_child(&mut |child| count_local_uses(child, uses));
}

/// Drop an `ArrayFill` that re-writes `array.new_default`'s zeros: the inlined
/// `List::filled(n, <zero scalar>)` shape leaves
/// `a = array.new_default(n); array.fill(a, 0, 0, n)` — a second pass over
/// memory the allocation already zero-initialized. Matched only when the fill
/// provably cannot trap (offset 0, length equal to the construction length)
/// and every operand is pure, so removal changes no observable behavior.
pub(super) fn elide_zero_fill_of_fresh_arrays(module: &mut WirPackage) {
    for func in &mut module.functions {
        if let Some(body) = &mut func.body {
            let mut elider = ZeroFillElider;
            elider.visit_body(body);
        }
    }
}

struct ZeroFillElider;

impl WirMutVisitor for ZeroFillElider {
    fn visit_body(&mut self, body: &mut Vec<WirInstr>) {
        self.walk_body(body);
        for p in 0..body.len().saturating_sub(1) {
            let WirInstr::LocalSet { local, value } = &body[p] else {
                continue;
            };
            let WirInstr::ArrayNewDefault { len: new_len, .. } = value.as_ref() else {
                continue;
            };
            if fill_is_redundant(&body[p + 1], *local, new_len) {
                body[p + 1] = WirInstr::Nop;
            }
        }
    }
}

/// `array.fill(<local>, 0, <zero scalar>, <new_len>)` — a fill whose target is
/// the just-created array, whose range is exactly the construction length, and
/// whose value the allocation already holds.
///
/// The two statements are adjacent and the first only writes the array local,
/// so a length read in both yields the same value.
fn fill_is_redundant(instr: &WirInstr, local: WirLocalId, new_len: &WirInstr) -> bool {
    let WirInstr::ArrayFill {
        array,
        offset,
        value,
        len,
        ..
    } = instr
    else {
        return false;
    };
    peel_ref_as_non_null(array).local_read() == Some(local)
        && matches!(offset.as_ref(), WirInstr::I32Const(0))
        && is_zero_scalar_const(value)
        && is_same_free_read(new_len, len)
}

fn peel_ref_as_non_null(instr: &WirInstr) -> &WirInstr {
    match instr {
        WirInstr::RefAsNonNull(inner) => inner.as_ref(),
        other => other,
    }
}

/// The zero every `array.new_default` element already holds. Float zeros must
/// be `+0.0` bit-exact — filling with `-0.0` writes a different bit pattern.
fn is_zero_scalar_const(instr: &WirInstr) -> bool {
    match instr {
        WirInstr::I32Const(v) => *v == 0,
        WirInstr::I64Const(v) => *v == 0,
        WirInstr::F32Const(v) => v.to_bits() == 0,
        WirInstr::F64Const(v) => v.to_bits() == 0,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The operand sizes the profitability comparison rests on, against the
    /// `T.const` encoding the emitter produces.
    #[test]
    fn const_operand_encoded_sizes() {
        assert_eq!(ConstOperand::I32(0).encoded_bytes(), 2);
        assert_eq!(ConstOperand::I32(63).encoded_bytes(), 2);
        assert_eq!(ConstOperand::I32(64).encoded_bytes(), 3);
        assert_eq!(ConstOperand::I32(-64).encoded_bytes(), 2);
        assert_eq!(ConstOperand::I32(-65).encoded_bytes(), 3);
        assert_eq!(ConstOperand::I32(8191).encoded_bytes(), 3);
        assert_eq!(ConstOperand::I32(8192).encoded_bytes(), 4);
        assert_eq!(ConstOperand::I32(i32::MAX).encoded_bytes(), 6);
        assert_eq!(ConstOperand::I64(i64::MAX).encoded_bytes(), 11);
        assert_eq!(ConstOperand::F32.encoded_bytes(), 5);
        assert_eq!(ConstOperand::F64.encoded_bytes(), 9);
    }

    fn operand_bytes(count: usize, operand: ConstOperand) -> usize {
        count * operand.encoded_bytes()
    }

    #[test]
    fn promotion_pays_only_when_packing_is_smaller() {
        let n = ARRAY_NEW_DATA_THRESHOLD;
        // `u8`: one packed byte against at least two inline.
        assert!(data_promotion_pays(
            n,
            1,
            operand_bytes(n, ConstOperand::I32(200))
        ));
        // `i32` of small values: four packed bytes against three inline.
        assert!(!data_promotion_pays(
            n,
            4,
            operand_bytes(n, ConstOperand::I32(182))
        ));
        // `i32` of values needing a four-byte LEB: five inline.
        assert!(data_promotion_pays(
            n,
            4,
            operand_bytes(n, ConstOperand::I32(3_000_000))
        ));
        // `f64`: eight packed bytes against nine inline.
        assert!(data_promotion_pays(
            n,
            8,
            operand_bytes(n, ConstOperand::F64)
        ));
        // `i64` of small values: eight packed bytes against three inline.
        assert!(!data_promotion_pays(
            n,
            8,
            operand_bytes(n, ConstOperand::I64(7))
        ));
    }

    #[test]
    fn below_the_threshold_never_promotes() {
        let n = ARRAY_NEW_DATA_THRESHOLD - 1;
        assert!(!data_promotion_pays(
            n,
            1,
            operand_bytes(n, ConstOperand::I32(200))
        ));
    }

    /// Past the fixed limit the alternative is the `array.new_default` +
    /// `array.set` build sequence, so packing wins even when it is larger.
    #[test]
    fn past_the_fixed_limit_promotion_always_pays() {
        let n = ARRAY_NEW_FIXED_LIMIT + 1;
        assert!(data_promotion_pays(
            n,
            8,
            operand_bytes(n, ConstOperand::I64(7))
        ));
    }
}
