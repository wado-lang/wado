import TranslatedInflateReserve

/-!
# `InflateState::new` hands out the table block

`InflateState::new` has `filled` hand out the block of `ENOUGH` table entries,
filled with zeros. Its lengths and work arrays are GC arrays of zeros.
-/

open Wado Translated TranslatedAllocator TranslatedInflateReserve TranslatedLinear

namespace TranslatedInflateNew

/-- The table block `InflateState::new` has `filled` hand out at `Q`. -/
abbrev codesAt (Q : Nat) : «core:linear/LinearArray<i32>» := filledAt Q 1450

/-- The state `InflateState::new` makes, its table block at `Q`. -/
def newState (next «end» : Int32) (Q : Nat) : «core:deflate/InflateState» :=
  { next, «end», hold := 0, bits := 0, codes := codesAt Q, lencode_off := 0, distcode_off := 0, lenbits := 0,
    distbits := 0, fixed := false, lens := { repr := Array.replicate 320 0, used := Int32.ofNat 320 },
    work := { repr := Array.replicate 288 0, used := Int32.ofNat 288 } }

/-- `InflateState::new` hands out the table block as `filled` does. -/
theorem new_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (next «end» : Int32)
    (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F) (hroom : fr + wide 5800 < 2 ^ 32) :
    ∃ mem' Q bs' bins' fr', «core:deflate/core:deflate/InflateState::new» next «end» mem F = .ok (newState next «end» Q, mem') ∧
      Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide 5800 ∧
      mem'.blocks = (Q, 5800) :: mem.blocks ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ Q ∨ Q + 5800 ≤ q) ∧ mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      KeepsOthers mem mem' Q ∧ ((∃ b ∈ bs, b.used = false ∧ wide 5800 ≤ b.size) → fr' = fr) := by
  obtain ⟨mem', Q, bs', bins', fr', hf, r1, r2, r3, r4, r5, r6, r7, r8, -, r9⟩ :=
    filled_ok mem F 1450 0 h (by decide) (by decide) hF hF2 hroom
  refine ⟨mem', Q, bs', bins', fr', ?_, r1, r2, r3, r4, r5, r6, r7, r8, r9⟩
  have hf' : «core:linear/core:linear/LinearArray<i32>::filled» (Int32.ofNat (852 + 598)) (Int32.ofNat 0) mem F =
      .ok (codesAt Q, mem') := hf
  simp only [«core:deflate/core:deflate/InflateState::new», «core:deflate/ENOUGH», «core:deflate/$init$ENOUGH»,
    «core:deflate/ENOUGH_LENS», «core:deflate/ENOUGH_DISTS», pure_bind, i32_lit, i32_add]
  rw [bind_ok _ _ _ _ _ _ hf']
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u16>::filled», Builtin.array_new,
    show ¬ Int32.ofNat 320 < 0 by decide, show ¬ Int32.ofNat 288 < 0 by decide, ↓reduceIte,
    show (Int32.ofNat 320).toInt.toNat = 320 from rfl, show (Int32.ofNat 288).toInt.toNat = 288 from rfl,
    pure_bind, Builtin.array_fill, Array.size_replicate, Builtin.inside_whole 320 (by decide),
    Builtin.inside_whole 288 (by decide), show (default : UInt16) = 0 from rfl,
    show ∀ x : UInt16, Slot.write x = x from fun _ => rfl, fill_replicate]
  rfl

end TranslatedInflateNew
