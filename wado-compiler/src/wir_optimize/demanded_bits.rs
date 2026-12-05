//! Drop a mask whose cleared bits no reader sees. Every reader of a value is
//! asked how many of its low bits it reads: a byte store reads eight, a sum
//! reads as many low bits of each operand as of the sum, `x >>u 8` reads eight
//! more of `x` than of the result. A local reads as many as its widest read,
//! taken to a fixed point over the locals that feed each other. An `x & mask`
//! read only in the bits the mask keeps is `x`.
//!
//! A narrowing cast lowers to such a mask, so `buf.push(arg as u8)` stores
//! `arg` with the mask gone however many statements its value spends in a
//! local before the store.

use crate::hashmap::IndexMap;
use crate::parallel::Executor;
use crate::wir::{WirInstr, WirPackage, WirTypeDef};

/// Every bit of the widest value.
const ALL: u32 = 64;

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
        // A local's demand only grows, up to `ALL`, so this ends.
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
    });
}

struct Walk<'a> {
    types: &'a [WirTypeDef],
    /// The low bits each local's reads demand, as the last round found them.
    locals: IndexMap<String, u32>,
    /// This round's.
    reads: IndexMap<String, u32>,
    rewrite: bool,
}

impl Walk<'_> {
    fn local(&self, name: &str) -> u32 {
        self.locals.get(name).copied().unwrap_or(0)
    }

    /// Visit `instr`, whose readers see its low `bits`.
    fn visit(&mut self, instr: &mut WirInstr, bits: u32) {
        use WirInstr as I;
        match instr {
            I::LocalGet { name, .. } => {
                let read = self.reads.entry(name.clone()).or_insert(0);
                *read = (*read).max(bits);
            }
            I::LocalSet { name, value } => {
                let bits = self.local(name);
                self.visit(value, bits);
            }
            I::LocalTee { name, value } => {
                let bits = bits.max(self.local(name));
                self.visit(value, bits);
            }
            I::I32And(..) | I::I64And(..) => {
                let width = if matches!(instr, I::I32And(..)) {
                    32
                } else {
                    64
                };
                let (I::I32And(l, r) | I::I64And(l, r)) = instr else {
                    unreachable!("matched above");
                };
                if self.rewrite
                    && let Some(kept) = unmasked(l, r, bits.min(width))
                {
                    *instr = kept;
                    return self.visit(instr, bits);
                }
                let (lb, rb) = (mask_reach(r, bits), mask_reach(l, bits));
                self.visit(l, lb);
                self.visit(r, rb);
            }
            I::I32Or(l, r)
            | I::I32Xor(l, r)
            | I::I32Add(l, r)
            | I::I32Sub(l, r)
            | I::I32Mul(l, r)
            | I::I64Or(l, r)
            | I::I64Xor(l, r)
            | I::I64Add(l, r)
            | I::I64Sub(l, r)
            | I::I64Mul(l, r) => {
                self.visit(l, bits);
                self.visit(r, bits);
            }
            I::I32Shl(..) | I::I64Shl(..) => {
                let x_bits = match shift_amount(instr) {
                    Some(s) => bits.saturating_sub(s),
                    None => bits,
                };
                let (I::I32Shl(x, n) | I::I64Shl(x, n)) = instr else {
                    unreachable!("matched above");
                };
                self.visit(x, x_bits);
                self.visit(n, ALL);
            }
            I::I32ShrU(..) | I::I64ShrU(..) => {
                let x_bits = match shift_amount(instr) {
                    Some(_) if bits == 0 => 0,
                    Some(s) => bits.saturating_add(s).min(ALL),
                    None => ALL,
                };
                let (I::I32ShrU(x, n) | I::I64ShrU(x, n)) = instr else {
                    unreachable!("matched above");
                };
                self.visit(x, x_bits);
                self.visit(n, ALL);
            }
            I::I32WrapI64(x) | I::I64ExtendI32U(x) | I::I64ExtendI32S(x) => {
                self.visit(x, bits.min(32));
            }
            I::I32Extend8S(x) => self.visit(x, bits.min(8)),
            I::I32Extend16S(x) => self.visit(x, bits.min(16)),
            I::I32Store8 { addr, value, .. } => {
                self.visit(addr, ALL);
                self.visit(value, 8);
            }
            I::I32Store16 { addr, value, .. } => {
                self.visit(addr, ALL);
                self.visit(value, 16);
            }
            I::ArraySet {
                type_id,
                array,
                index,
                value,
            } => {
                let WirTypeDef::Array(arr) = &self.types[type_id.index() as usize] else {
                    panic!("array.set names a non-array type");
                };
                let stored = arr.element_type.packed_bits().unwrap_or(ALL);
                self.visit(array, ALL);
                self.visit(index, ALL);
                self.visit(value, stored);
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
                let stored = def.field(field_name).ty.packed_bits().unwrap_or(ALL);
                self.visit(expr, ALL);
                self.visit(value, stored);
            }
            I::Select {
                condition,
                if_true,
                if_false,
                ..
            } => {
                self.visit(condition, ALL);
                self.visit(if_true, bits);
                self.visit(if_false, bits);
            }
            other => other.for_each_child_mut(&mut |child| self.visit(child, ALL)),
        }
    }
}

/// The constant amount a shift shifts by, which Wasm takes modulo the width.
fn shift_amount(shift: &WirInstr) -> Option<u32> {
    use WirInstr as I;
    let (width, n) = match shift {
        I::I32Shl(_, n) | I::I32ShrU(_, n) => (32, n),
        I::I64Shl(_, n) | I::I64ShrU(_, n) => (64, n),
        _ => unreachable!("a shift"),
    };
    let amount = match **n {
        I::I32Const(c) => i64::from(c),
        I::I64Const(c) => c,
        _ => return None,
    };
    Some(u32::try_from(amount & (width - 1)).expect("masked below the width"))
}

/// How many low bits of `x` an `x & mask` read in its low `bits` reads: those
/// below the mask's highest set bit, where the mask is a constant.
fn mask_reach(mask: &WirInstr, bits: u32) -> u32 {
    let highest = match *mask {
        WirInstr::I32Const(c) => c.cast_unsigned().bit_width(),
        WirInstr::I64Const(c) => c.cast_unsigned().bit_width(),
        _ => return bits,
    };
    bits.min(highest)
}

/// The operand of `l & r` where the other is a constant whose low `bits`, at
/// most the `&`'s width, are all set, so the `&` changes none of the bits read.
fn unmasked(l: &mut WirInstr, r: &mut WirInstr, bits: u32) -> Option<WirInstr> {
    let low = u64::MAX.checked_shr(ALL - bits).unwrap_or(0);
    let keeps = |mask: &WirInstr| match *mask {
        WirInstr::I32Const(c) => u64::from(c.cast_unsigned()) & low == low,
        WirInstr::I64Const(c) => c.cast_unsigned() & low == low,
        _ => false,
    };
    let kept = if keeps(r) {
        l
    } else if keeps(l) {
        r
    } else {
        return None;
    };
    Some(std::mem::replace(kept, WirInstr::Nop))
}
