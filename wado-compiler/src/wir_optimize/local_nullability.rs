//! Local nullability: Wasm lets a non-defaultable local be read only after a
//! write earlier in the same block or an enclosing one, and forgets that write
//! at the end of each `block`, `loop` and `if` arm. A non-null reference local
//! every read of which such a write dominates keeps its type. Any other is
//! declared nullable, and each read of it that expects a non-null value gets an
//! explicit `RefAsNonNull`.

use crate::wir::{WirFunction, WirInstr, WirLocalId, WirLocals, WirPackage};
use crate::wir_optimize::util::for_each_nullable_ref_operand;
use crate::wir_visitor::{WirMutVisitor, WirRefVisitor};

use super::util::Bits;

/// Declare nullable each non-null reference local read before Wasm's
/// structural rule sees it written, narrowing its non-null reads explicitly.
pub(super) fn relax_unset_nonnull_locals(module: &mut WirPackage) {
    for func in &mut module.functions {
        relax_unset_nonnull_locals_in(func);
    }
}

/// [`relax_unset_nonnull_locals`] over one function.
pub(super) fn relax_unset_nonnull_locals_in(func: &mut WirFunction) {
    let WirFunction {
        body: Some(body),
        locals,
        ..
    } = func
    else {
        return;
    };
    // A parameter holds its argument from the entry.
    let mut candidates = Bits::new(locals.len());
    for (local, decl) in locals.declared() {
        if decl.ty.is_nonnull_ref() {
            candidates.insert(local.index());
        }
    }
    let mut scan = InitScan {
        candidates: &candidates,
        locals,
        initialized: Bits::new(locals.len()),
        demoted: Bits::new(locals.len()),
        undo: Vec::new(),
    };
    scan.walk_body(body);
    let demoted = scan.demoted;
    if demoted.iter().next().is_none() {
        return;
    }
    for local in demoted.iter() {
        let ty = locals.ty_mut(locals.id(local));
        *ty = ty.clone().as_nullable();
    }
    Relax {
        demoted: &demoted,
        locals,
    }
    .walk_body(body);
}

/// Walks a body in evaluation order, tracking which candidates Wasm considers
/// written at each point.
struct InitScan<'a> {
    candidates: &'a Bits,
    locals: &'a WirLocals,
    initialized: Bits,
    demoted: Bits,
    /// Candidates written, in order, so leaving a scope forgets its writes.
    undo: Vec<usize>,
}

impl InitScan<'_> {
    fn write(&mut self, local: WirLocalId) {
        let i = local.index();
        if self.candidates.contains(i) && !self.initialized.contains(i) {
            self.initialized.insert(i);
            self.undo.push(i);
        }
    }

    fn scoped(&mut self, body: &[WirInstr]) {
        let mark = self.undo.len();
        self.walk_body(body);
        for i in self.undo.drain(mark..) {
            self.initialized.remove(i);
        }
    }
}

impl WirRefVisitor for InitScan<'_> {
    fn visit_instr(&mut self, instr: &WirInstr) {
        match instr {
            WirInstr::Block { body, .. } | WirInstr::Loop { body, .. } => self.scoped(body),
            WirInstr::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                self.visit_instr(condition);
                self.scoped(then_body);
                if let Some(else_body) = else_body {
                    self.scoped(else_body);
                }
            }
            _ => {
                if let WirInstr::LocalSet { local, value } | WirInstr::LocalTee { local, value } =
                    instr
                {
                    assert!(
                        !(matches!(**value, WirInstr::RefNull { .. })
                            && self.candidates.contains(local.index())),
                        "[WIR] `ref.null` written to the non-null local `{}`",
                        self.locals.name(*local)
                    );
                }
                self.walk_instr(instr);
                if let Some(local) = instr.local_read()
                    && self.candidates.contains(local.index())
                    && !self.initialized.contains(local.index())
                {
                    self.demoted.insert(local.index());
                }
                for local in instr.local_writes() {
                    self.write(local);
                }
            }
        }
    }
}

/// Rewrites a body for its demoted locals, children first so a read's wrapper
/// meets the parent that may already narrow it or not need it.
struct Relax<'a> {
    demoted: &'a Bits,
    /// The function's locals, the demoted ones already nullable.
    locals: &'a WirLocals,
}

impl Relax<'_> {
    fn accesses_demoted(&self, instr: &WirInstr) -> bool {
        matches!(instr, WirInstr::LocalGet { local, .. } | WirInstr::LocalTee { local, .. }
            if self.demoted.contains(local.index()))
    }
}

impl WirMutVisitor for Relax<'_> {
    fn visit_instr(&mut self, instr: &mut WirInstr) {
        self.walk_instr(instr);
        // The narrowing is static only: a demoted local is never read unset at
        // run time, so an operand that accepts null needs none.
        for_each_nullable_ref_operand(instr, self.locals, |operand| {
            if let WirInstr::RefAsNonNull(access) = operand
                && self.accesses_demoted(access)
            {
                *operand = std::mem::replace(&mut **access, WirInstr::Nop);
            }
        });
        match instr {
            WirInstr::LocalGet { local, result_ty }
                if self.demoted.contains(local.index()) && result_ty.is_nonnull_ref() =>
            {
                *result_ty = result_ty.clone().as_nullable();
                narrow(instr);
            }
            WirInstr::LocalTee { local, .. } if self.demoted.contains(local.index()) => {
                narrow(instr);
            }
            WirInstr::RefAsNonNull(inner) if matches!(**inner, WirInstr::RefAsNonNull(_)) => {
                *instr = std::mem::replace(&mut **inner, WirInstr::Nop);
            }
            _ => {}
        }
    }
}

fn narrow(instr: &mut WirInstr) {
    let read = std::mem::replace(instr, WirInstr::Nop);
    *instr = WirInstr::RefAsNonNull(Box::new(read));
}
