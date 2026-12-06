//! Drop a mask whose cleared bits no reader sees. Every reader of a value is
//! asked which of its bits it reads: a byte store reads the low eight, a sum
//! reads every bit of its operands up to the highest one it reads of the sum,
//! `x >>u 8` reads the bits of `x` eight above those it reads of the result. A
//! local reads the union of its reads, taken to a fixed point over the locals
//! that feed each other. An `x & mask` read only in bits the mask keeps is `x`.
//!
//! A narrowing cast lowers to such a mask, so `buf.push(arg as u8)` stores
//! `arg` with the mask gone however many statements its value spends in a
//! local before the store.

use crate::hashmap::IndexMap;
use crate::parallel::Executor;
use crate::wir::{WirInstr, WirPackage, WirType, WirTypeDef, WirTypeId};

/// Every bit of the widest value.
const ALL: u64 = u64::MAX;

pub(super) fn drop_undemanded_masks(module: &mut WirPackage, exec: &Executor) {
    let types = &module.types;
    exec.for_each_mut(&mut module.functions, |func| {
        let Some(body) = &mut func.body else {
            return;
        };
        let mut walk = Walk {
            types,
            locals: IndexMap::default(),
            reads: IndexMap::default(),
            rewrite: false,
        };
        // A local's demand only gains bits, so this ends.
        loop {
            for instr in body.iter_mut() {
                walk.visit(instr, ALL);
            }
            if walk.reads == walk.locals {
                break;
            }
            walk.locals = std::mem::take(&mut walk.reads);
        }
        walk.rewrite = true;
        for instr in body.iter_mut() {
            walk.visit(instr, ALL);
        }
        assert!(
            walk.reads == walk.locals,
            "dropping a mask the reads did not demand must not widen them"
        );
    });
}

struct Walk<'a> {
    types: &'a [WirTypeDef],
    /// The bits each local's reads demand, as the last round found them.
    locals: IndexMap<String, u64>,
    /// This round's.
    reads: IndexMap<String, u64>,
    rewrite: bool,
}

impl Walk<'_> {
    /// What the reads found so far demand of `name`. This round's reads count
    /// too, so demand crosses a chain of copies in one round, not one per copy.
    fn local(&self, name: &str) -> u64 {
        let last = self.locals.get(name).copied().unwrap_or(0);
        last | self.reads.get(name).copied().unwrap_or(0)
    }

    /// Visit `instr`, whose readers see the bits of `demand`.
    fn visit(&mut self, instr: &mut WirInstr, demand: u64) {
        use WirInstr as I;
        match instr {
            I::LocalGet { name, .. } => match self.reads.get_mut(name.as_str()) {
                Some(read) => *read |= demand,
                None => {
                    self.reads.insert(name.clone(), demand);
                }
            },
            I::LocalSet { name, value } => {
                let demand = self.local(name);
                self.visit(value, demand);
            }
            I::LocalTee { name, value } => {
                let demand = demand | self.local(name);
                self.visit(value, demand);
            }
            I::I32And(l, r) => {
                let demand = demand & low(32);
                if let Some(kept) = self.and(l, r, demand) {
                    *instr = kept;
                    self.visit(instr, demand);
                }
            }
            I::I64And(l, r) => {
                if let Some(kept) = self.and(l, r, demand) {
                    *instr = kept;
                    self.visit(instr, demand);
                }
            }
            I::I32Or(l, r) | I::I32Xor(l, r) | I::I64Or(l, r) | I::I64Xor(l, r) => {
                self.visit(l, demand);
                self.visit(r, demand);
            }
            I::I32Add(l, r)
            | I::I32Sub(l, r)
            | I::I32Mul(l, r)
            | I::I64Add(l, r)
            | I::I64Sub(l, r)
            | I::I64Mul(l, r) => {
                self.visit(l, carried(demand));
                self.visit(r, carried(demand));
            }
            I::I32Shl(x, n) => self.shl(x, n, demand & low(32), 32),
            I::I64Shl(x, n) => self.shl(x, n, demand, 64),
            I::I32ShrU(x, n) => self.shr_u(x, n, demand & low(32), 32),
            I::I64ShrU(x, n) => self.shr_u(x, n, demand, 64),
            I::I32WrapI64(x) | I::I64ExtendI32U(x) => self.visit(x, demand & low(32)),
            I::I64ExtendI32S(x) => self.visit(x, sign_extended(demand, 32)),
            I::I32Extend8S(x) => self.visit(x, sign_extended(demand & low(32), 8)),
            I::I32Extend16S(x) => self.visit(x, sign_extended(demand & low(32), 16)),
            I::I32Store8 { addr, value, .. } => {
                self.visit(addr, ALL);
                self.visit(value, low(8));
            }
            I::I32Store16 { addr, value, .. } => {
                self.visit(addr, ALL);
                self.visit(value, low(16));
            }
            I::ArraySet {
                type_id,
                array,
                index,
                value,
            } => {
                let stored = stored(self.element(type_id));
                self.visit(array, ALL);
                self.visit(index, ALL);
                self.visit(value, stored);
            }
            I::ArrayNew { type_id, init, len } => {
                let stored = stored(self.element(type_id));
                self.visit(init, stored);
                self.visit(len, ALL);
            }
            I::ArrayNewFixed { type_id, elements } => {
                let stored = stored(self.element(type_id));
                for element in elements {
                    self.visit(element, stored);
                }
            }
            I::ArrayFill {
                type_id,
                array,
                offset,
                value,
                len,
            } => {
                let stored = stored(self.element(type_id));
                self.visit(array, ALL);
                self.visit(offset, ALL);
                self.visit(value, stored);
                self.visit(len, ALL);
            }
            I::StructSet {
                type_id,
                field_name,
                expr,
                value,
            } => {
                let WirTypeDef::Struct(def) = &self.types[type_id.index() as usize] else {
                    panic!("struct.set names a non-struct type");
                };
                let stored = stored(&def.field(field_name).ty);
                self.visit(expr, ALL);
                self.visit(value, stored);
            }
            I::StructNew { type_id, fields } => {
                // A variant case or a closure is built by `struct.new` too, its
                // layout not one this pass reads, so its fields are read whole.
                let demands: Vec<u64> = match &self.types[type_id.index() as usize] {
                    WirTypeDef::Struct(def) => {
                        assert_eq!(
                            def.fields.len(),
                            fields.len(),
                            "struct.new sets every field"
                        );
                        def.fields.iter().map(|f| stored(&f.ty)).collect()
                    }
                    _ => vec![ALL; fields.len()],
                };
                for (value, demand) in fields.iter_mut().zip(demands) {
                    self.visit(value, demand);
                }
            }
            I::Select {
                condition,
                if_true,
                if_false,
                ..
            } => {
                self.visit(condition, ALL);
                self.visit(if_true, demand);
                self.visit(if_false, demand);
            }
            other => other.for_each_child_mut(&mut |child| self.visit(child, ALL)),
        }
    }

    fn element(&self, type_id: &WirTypeId) -> &WirType {
        let WirTypeDef::Array(arr) = &self.types[type_id.index() as usize] else {
            panic!("an array instruction names a non-array type");
        };
        &arr.element_type
    }

    /// Visit the operands of `l & r`, or return the operand that replaces it
    /// when a constant mask keeps every bit of `demand`.
    fn and(&mut self, l: &mut WirInstr, r: &mut WirInstr, demand: u64) -> Option<WirInstr> {
        let (lc, rc) = (constant(l), constant(r));
        let keeps = |c: Option<u64>| c.is_some_and(|c| c & demand == demand);
        if self.rewrite {
            if keeps(rc) {
                return Some(std::mem::replace(l, WirInstr::Nop));
            }
            if keeps(lc) {
                return Some(std::mem::replace(r, WirInstr::Nop));
            }
        }
        self.visit(l, demand & rc.unwrap_or(ALL));
        self.visit(r, demand & lc.unwrap_or(ALL));
        None
    }

    fn shl(&mut self, x: &mut WirInstr, n: &mut WirInstr, demand: u64, width: i64) {
        let x_demand = match shift_amount(n, width) {
            Some(s) => demand >> s,
            None => carried(demand),
        };
        self.visit(x, x_demand);
        self.visit(n, ALL);
    }

    fn shr_u(&mut self, x: &mut WirInstr, n: &mut WirInstr, demand: u64, width: i64) {
        let width_bits = u32::try_from(width).expect("a shift is 32 or 64 bits wide");
        let x_demand = match shift_amount(n, width) {
            Some(s) => (demand << s) & low(width_bits),
            None => low(width_bits),
        };
        self.visit(x, x_demand);
        self.visit(n, ALL);
    }
}

/// The low `width` bits.
fn low(width: u32) -> u64 {
    assert!((1..=64).contains(&width), "a width is 1 to 64 bits");
    ALL >> (64 - width)
}

/// The bits of an operand of `+`, `-` or `*` that reach the bits of `demand` in
/// the result: a carry runs upward, so every bit up to the highest one read.
fn carried(demand: u64) -> u64 {
    ALL.checked_shr(demand.leading_zeros()).unwrap_or(0)
}

/// The bits of the operand of a sign extension from `width` bits that reach the
/// bits of `demand` in the result: its own low bits, and its sign bit wherever
/// a bit above them is read.
fn sign_extended(demand: u64, width: u32) -> u64 {
    let sign = if demand & !low(width) == 0 {
        0
    } else {
        1 << (width - 1)
    };
    (demand & low(width)) | sign
}

/// The bits a store to a slot of type `ty` keeps.
fn stored(ty: &WirType) -> u64 {
    ty.packed_bits().map_or(ALL, low)
}

/// The value of an integer constant, zero-extended to 64 bits.
fn constant(instr: &WirInstr) -> Option<u64> {
    match *instr {
        WirInstr::I32Const(c) => Some(u64::from(c.cast_unsigned())),
        WirInstr::I64Const(c) => Some(c.cast_unsigned()),
        _ => None,
    }
}

/// The constant amount `n` shifts a `width`-bit value by, which Wasm takes
/// modulo the width.
fn shift_amount(n: &WirInstr, width: i64) -> Option<u32> {
    let amount = match *n {
        WirInstr::I32Const(c) => i64::from(c),
        WirInstr::I64Const(c) => c,
        _ => return None,
    };
    Some(u32::try_from(amount & (width - 1)).expect("masked below the width"))
}
