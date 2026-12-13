import TranslatedInflateReserve

/-!
# `InflateState::new` hands out the table block

`InflateState::new` hands out the block of `ENOUGH` table entries and fills it
with zeros by copying the bytes it has written past themselves, doubling each
pass. Its lengths and work arrays are GC arrays of zeros.
-/

open Wado Translated TranslatedAllocator TranslatedInflateReserve

namespace TranslatedInflateNew

theorem Touched.trans {a w : Nat} {m1 m2 m3 : Mem} (h1 : Touched a w m1 m2) (h2 : Touched a w m2 m3) :
    Touched a w m1 m3 := by
  obtain ⟨a1, a2, a3, a4, a5, aj⟩ := h1
  obtain ⟨b1, b2, b3, b4, b5, bj⟩ := h2
  exact ⟨b1.trans a1, b2.trans a2, b3.trans a3, b4.trans a4, b5.trans a5,
    fun j hj => ⟨(bj j hj).1.trans (aj j hj).1, (bj j hj).2.trans (aj j hj).2⟩⟩

theorem Touched.widen {a w a' w' : Nat} {m1 m2 : Mem} (h : Touched a w m1 m2) (h1 : a' ≤ a)
    (h2 : a + w ≤ a' + w') : Touched a' w' m1 m2 := by
  obtain ⟨a1, a2, a3, a4, a5, aj⟩ := h
  exact ⟨a1, a2, a3, a4, a5, fun j hj => aj j (by omega)⟩

set_option linter.unusedVariables false in
/-- A pass of `filled`'s loop: the bytes written so far copied past
themselves. -/
def fillBody (ptr total written : Int32) : M (Step Int32) := do
  let mut written := written
  if (!(decide (written < total))) then
    return .done 0 (written)
  let more : Int32 := (← «core:prelude/numeric.wado/i32::min» written (total - written))
  let _ := (← (Wado.Builtin.memory_copy (ptr + written) ptr more))
  written := (written + more)
  return .next (written)

theorem filled_eq (len value : Int32) :
    «core:linear/core:linear/LinearArray<i32>::filled$unchecked» len value = (do
      let array ← «core:linear/core:linear/LinearArray<i32>::unwritten$unchecked» len
      if len == 0 then return array
      let ((), array) ← «core:linear/core:linear/LinearArray<i32>::set$unchecked» array 0 value
      let written ← Builtin.size_of (α := Int32)
      let _ ← Wado.loop written (fillBody array.block.ptr array.block.bytes)
      return array) := by
  rfl

theorem Touched.refl (a w : Nat) (m : Mem) : Touched a w m m :=
  ⟨rfl, rfl, rfl, rfl, rfl, fun _ _ => ⟨rfl, rfl⟩⟩

/-- The `x` bytes from `Q` hold the word `V` over and over, least significant
byte first, and are written. -/
def Repeats (Q x V : Nat) (mem : Mem) : Prop :=
  ∀ j, j < x → mem.bytes[Q + j]! = UInt8.ofNat (V / 256 ^ (j % 4)) ∧ mem.written[Q + j]! = 1

/-- `filled`'s loop over a block of `T` bytes at `Q`, whose first word is `V`,
writes only within it and leaves `V` in every word of it. -/
theorem fill_loop (Q T V : Nat) (m1 : Mem) (F : Nat) (hQ : Q + T ≤ m1.bytes.size)
    (hw : m1.written.size = m1.bytes.size) (hQ32 : Q + T < 2 ^ 32) (hT : T < 2 ^ 31) (h4 : 4 ≤ T)
    (hT4 : T % 4 = 0) (hF : T < F) (hr : Repeats Q 4 V m1) :
    Reaches F (Wado.loop (Int32.ofNat 4) (fillBody (Int32.ofNat Q) (Int32.ofNat T))) (fun m => m = m1)
      (fun _ m => Touched Q T m1 m ∧ Repeats Q T V m) := by
  refine (loop_measure _ (fun n w m => ∃ x, w = Int32.ofNat x ∧ 4 ≤ x ∧ x ≤ T ∧ x % 4 = 0 ∧ n = T - x ∧
      Touched Q T m1 m ∧ Repeats Q x V m)
    (fun _ m => Touched Q T m1 m ∧ Repeats Q T V m) F ?_ (T - 4) _ (by omega)).mono
    (fun m h => ⟨4, rfl, Nat.le_refl _, h4, rfl, rfl, h ▸ Touched.refl Q T m1, h ▸ hr⟩) (fun _ _ h => h)
  intro n w m ⟨x, hwx, hx4, hxT, hx0, hn, ht, hrx⟩
  subst hwx hn
  have hsz := ht.1
  have hwsz := ht.2.1
  by_cases hx : x < T
  · have hmin : («core:prelude/numeric.wado/i32::min» (Int32.ofNat x) (Int32.ofNat T - Int32.ofNat x) : M Int32) =
        pure (Int32.ofNat (min x (T - x))) := by
      simp only [«core:prelude/numeric.wado/i32::min», Builtin.select, i32_sub T x (by omega),
        i32_lt x (T - x) (by omega) (by omega)]
      by_cases h : x < T - x
      · simp only [h, decide_true, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h)]
      · simp only [h, decide_false, Bool.false_eq_true, ↓reduceIte, Nat.min_eq_right (Nat.le_of_not_lt h)]
    have hQx := address_ofNat (show Q + x < 2 ^ 32 by omega)
    have hQa := address_ofNat (show Q < 2 ^ 32 by omega)
    have hma := address_ofNat (show min x (T - x) < 2 ^ 32 by omega)
    obtain ⟨m2, hc, hb2, hw2, hbl2, hg2, hce2, hj⟩ := Builtin.memory_copy_ok (Int32.ofNat (Q + x)) (Int32.ofNat Q)
      (Int32.ofNat (min x (T - x))) m F (by rw [hQx, hma]; omega) (by rw [hQa, hma]; omega)
      (by rw [hQx, hma]; omega) (.inr (by rw [hQa, hma]; omega))
    rw [hQx, hQa, hma] at hj
    refine ⟨.next (Int32.ofNat (x + min x (T - x))), m2, ?_, T - (x + min x (T - x)), by omega,
      x + min x (T - x), rfl, by omega, by omega, by omega, rfl,
      Touched.trans ht ⟨hb2, hw2, hbl2, hg2, hce2, fun j hn => ?_⟩, fun j hj' => ?_⟩
    · simp only [fillBody, i32_lt x T (by omega) (by omega), hx, decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte, hmin, pure_bind, i32_add]
      rw [bind_ok _ _ _ _ _ _ hc]
      rfl
    · have := hj j
      simp only [show ¬ (Q + x ≤ j ∧ j < Q + x + min x (T - x)) by omega, ↓reduceIte] at this
      exact this
    · have := hj (Q + j)
      by_cases hjx : j < x
      · simp only [show ¬ (Q + x ≤ Q + j ∧ Q + j < Q + x + min x (T - x)) by omega, ↓reduceIte] at this
        rw [this.1, this.2]
        exact hrx j hjx
      · simp only [show Q + x ≤ Q + j ∧ Q + j < Q + x + min x (T - x) by omega, and_self, ↓reduceIte,
          show Q + (Q + j - (Q + x)) = Q + (j - x) by omega] at this
        rw [this.1, this.2, show j % 4 = (j - x) % 4 by omega]
        exact hrx (j - x) (by omega)
  · refine ⟨.done 0 (Int32.ofNat x), m, ?_, ht, show T = x by omega ▸ hrx⟩
    simp only [fillBody, i32_lt x T (by omega) (by omega), hx, decide_false, Bool.not_false, ↓reduceIte]
    rfl

/-- The block of `n` words `filled` hands out at `Q`. -/
def filledAt (Q n : Nat) : «core:linear/LinearArray<i32>» :=
  { block := { ptr := Int32.ofNat Q, bytes := Int32.ofNat (n * 4) }, len := Int32.ofNat n }

/-- `filled` of `n` words of `v` hands out a block of `n * 4` bytes, apart from
every other block, holding `v` in every word, and keeps the heap's records and
every other block's contents. -/
theorem filled_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F n : Nat) (v : Int32)
    (h : Heap bs bins fr mem) (hn0 : 0 < n) (hn : n < 2 ^ 29) (hF : bs.length + 33 < F) (hF2 : n * 4 < F)
    (hroom : fr + wide (n * 4) < 2 ^ 32) :
    ∃ mem' Q bs' bins' fr', «core:linear/core:linear/LinearArray<i32>::filled» (Int32.ofNat n) v mem F =
        .ok (filledAt Q n, mem') ∧ Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide (n * 4) ∧
      mem'.blocks = (Q, n * 4) :: mem.blocks ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ Q ∨ Q + n * 4 ≤ q) ∧ mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      KeepsOthers mem mem' Q ∧ Repeats Q (n * 4) (Bits.toNat v) mem' := by
  obtain ⟨m1, Q, bs1, bins1, fr1, hr, h1, hfr1, hbl, hQ, hsz1, hap, -, hce, hgl, hko⟩ :=
    realloc_alloc_ok mem F (n * 4) h 0 16 (by omega) (by omega) hF hroom
  rw [cast_u32_i32] at hr
  have h1sz := h1.hsz
  have h1w := h1.hwsz
  have hQ32 : Q + n * 4 < 2 ^ 32 := (h1.block (hbl ▸ List.mem_cons_self ..)).2.2.2
  have hQa := address_ofNat (show Q < 2 ^ 32 by omega)
  have hun : («core:linear/core:linear/LinearArray<i32>::unwritten$unchecked» (Int32.ofNat n) : M _) mem F =
      .ok (filledAt Q n, m1) := by
    simp only [«core:linear/core:linear/LinearArray<i32>::unwritten$unchecked», Builtin.size_of, «core:linear/ALIGN»,
      pure_bind, i32_lit, show Bits.width Int32 = 4 from rfl, i32_mul, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    have hr' : Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0) (Int32.ofNat 16)
        (Int32.ofNat (n * 4)) mem F = .ok (Int32.ofNat Q, m1) := hr
    rw [bind_ok _ _ _ _ _ _ hr']
    rfl
  obtain ⟨m2, hs, s1, s2, s3, s4, s5, sj⟩ := Builtin.store_ok (Int32.ofNat Q + Int32.ofNat 0 * Int32.ofNat 4)
    v m1 F (by rw [i32_mul, i32_add, Nat.zero_mul, Nat.add_zero, hQa]; show Q + 4 ≤ _; omega)
    (by rw [i32_mul, i32_add, Nat.zero_mul, Nat.add_zero, hQa]; show Q + 4 ≤ _; omega)
  rw [i32_mul, i32_add, Nat.zero_mul, Nat.add_zero, hQa] at sj
  have ht2 : Touched Q (n * 4) m1 m2 := ⟨s1, s2, s3, s4, s5, fun j hn => by
    have := sj j
    simp only [show ¬ (Q ≤ j ∧ j < Q + Bits.width Int32) by show ¬ (Q ≤ j ∧ j < Q + 4); omega, ↓reduceIte] at this
    exact this⟩
  have hr2 : Repeats Q 4 (Bits.toNat v) m2 := fun j hj => by
    have := sj (Q + j)
    simp only [show Q ≤ Q + j ∧ Q + j < Q + Bits.width Int32 by show Q ≤ Q + j ∧ Q + j < Q + 4; omega, and_self,
      ↓reduceIte, Nat.add_sub_cancel_left] at this
    rw [Nat.mod_eq_of_lt hj]
    exact this
  obtain ⟨a, m3, hl, ht3, hr3⟩ := fill_loop Q (n * 4) (Bits.toNat v) m2 F (by omega) (by omega) hQ32 (by omega)
    (by omega) (by omega) hF2 hr2 m2 rfl
  have ht := Touched.trans ht2 ht3
  refine ⟨m3, Q, bs1, bins1, fr1, ?_, h1.touched ht (hbl ▸ List.mem_cons_self ..) (Nat.le_refl Q) (Nat.le_refl _),
    hfr1, ht.2.2.1 ▸ hbl, by have := ht.1; omega, hap, ht.2.2.2.2.1 ▸ hce, fun g hg => ht.2.2.2.1 ▸ hgl g hg,
    fun q m hq hqQ j hj1 hj2 => ?_, hr3⟩
  · have hdiv : (WDiv.div (Int32.ofNat 2147483647) (Int32.ofNat 4) : M Int32) = pure (Int32.ofNat 536870911) := rfl
    simp only [«core:linear/core:linear/LinearArray<i32>::filled», Builtin.size_of, show Bits.width Int32 = 4 from rfl,
      i32_lit, hdiv, pure_bind, i32_le 0 n (by decide) (by omega), i32_le n 536870911 (by omega) (by decide),
      Nat.zero_le, show n ≤ 536870911 by omega, decide_true,
      Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, filled_eq]
    rw [bind_ok _ _ _ _ _ _ hun]
    simp only [i32_beq n 0 (by omega) (by decide), show n ≠ 0 by omega, decide_false, Bool.false_eq_true,
      ↓reduceIte]
    have hs' : Builtin.store (Int32.ofNat Q + Int32.ofNat 0 * Int32.ofNat 4) v m1 F = .ok ((), m2) := hs
    rw [bind_ok _ _ _ _ _ _ (show «core:linear/core:linear/LinearArray<i32>::set$unchecked» (filledAt Q n)
      (Int32.ofNat 0) v m1 F = .ok (((), filledAt Q n), m2) by
        simp only [«core:linear/core:linear/LinearArray<i32>::set$unchecked», Builtin.size_of, filledAt, pure_bind,
          show Bits.width Int32 = 4 from rfl]
        rw [bind_ok _ _ _ _ _ _ hs']
        rfl)]
    simp only [filledAt]
    rw [bind_ok _ _ _ _ _ _ hl]
    rfl
  · have hq' := hap q m hq
    rw [(ht.2.2.2.2.2 j (by omega)).1, (ht.2.2.2.2.2 j (by omega)).2]
    exact hko q m hq hqQ j hj1 hj2

/-- info: 'TranslatedInflateNew.filled_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms filled_ok

/-- The table block `filled` hands out at `Q`. -/
def codesAt (Q : Nat) : «core:linear/LinearArray<i32>» :=
  { block := { ptr := Int32.ofNat Q, bytes := Int32.ofNat 5800 }, len := Int32.ofNat 1450 }

/-- `filled` hands out a block of 1450 entries, apart from every other block,
and keeps the heap's records and every other block's contents. -/
theorem codes_filled_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F) (hroom : fr + wide 5800 < 2 ^ 32) :
    ∃ mem' Q bs' bins' fr', «core:linear/core:linear/LinearArray<i32>::filled» (Int32.ofNat 1450) 0 mem F =
        .ok (codesAt Q, mem') ∧ Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide 5800 ∧
      mem'.blocks = (Q, 5800) :: mem.blocks ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ Q ∨ Q + 5800 ≤ q) ∧ mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      KeepsOthers mem mem' Q := by
  obtain ⟨mem', Q, bs', bins', fr', hf, rest⟩ := filled_ok mem F 1450 0 h (by decide) (by decide) hF hF2 hroom
  exact ⟨mem', Q, bs', bins', fr', hf, rest.1, rest.2.1, rest.2.2.1, rest.2.2.2.1, rest.2.2.2.2.1,
    rest.2.2.2.2.2.1, rest.2.2.2.2.2.2.1, rest.2.2.2.2.2.2.2.1⟩

/-- The state `InflateState::new` makes, its table block at `Q`. -/
def newState (next «end» : Int32) (Q : Nat) : «core:zlib/InflateState» :=
  { next, «end», hold := 0, bits := 0, codes := codesAt Q, lencode_off := 0, distcode_off := 0, lenbits := 0,
    distbits := 0, lens := { repr := Array.replicate 320 0, used := Int32.ofNat 320 },
    work := { repr := Array.replicate 288 0, used := Int32.ofNat 288 } }

/-- `InflateState::new` hands out the table block as `filled` does. -/
theorem new_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (next «end» : Int32)
    (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F) (hroom : fr + wide 5800 < 2 ^ 32) :
    ∃ mem' Q bs' bins' fr', «core:zlib/core:zlib/InflateState::new» next «end» mem F = .ok (newState next «end» Q, mem') ∧
      Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide 5800 ∧
      mem'.blocks = (Q, 5800) :: mem.blocks ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ Q ∨ Q + 5800 ≤ q) ∧ mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      KeepsOthers mem mem' Q := by
  obtain ⟨mem', Q, bs', bins', fr', hf, rest⟩ := codes_filled_ok mem F h hF hF2 hroom
  refine ⟨mem', Q, bs', bins', fr', ?_, rest⟩
  have hf' : «core:linear/core:linear/LinearArray<i32>::filled» (Int32.ofNat (852 + 598)) (Int32.ofNat 0) mem F =
      .ok (codesAt Q, mem') := hf
  simp only [«core:zlib/core:zlib/InflateState::new», «core:zlib/ENOUGH», «core:zlib/$init$ENOUGH»,
    «core:zlib/ENOUGH_LENS», «core:zlib/ENOUGH_DISTS», pure_bind, i32_lit, i32_add]
  rw [bind_ok _ _ _ _ _ _ hf']
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u16>::filled», Builtin.array_new,
    show ¬ Int32.ofNat 320 < 0 by decide, show ¬ Int32.ofNat 288 < 0 by decide, ↓reduceIte,
    show (Int32.ofNat 320).toInt.toNat = 320 from rfl, show (Int32.ofNat 288).toInt.toNat = 288 from rfl,
    pure_bind, Builtin.array_fill, Array.size_replicate, Builtin.inside_whole 320 (by decide),
    Builtin.inside_whole 288 (by decide), show (default : UInt16) = 0 from rfl,
    show ∀ x : UInt16, Slot.write x = x from fun _ => rfl, fill_replicate]
  rfl

/-- info: 'TranslatedInflateNew.new_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms new_ok

end TranslatedInflateNew
