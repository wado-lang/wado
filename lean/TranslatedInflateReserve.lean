import TranslatedAllocatorRealloc

/-!
# `Output::reserve` grows the output's block, keeping what it holds

Where the output's block lacks the room asked for, the translated
`Output::reserve` hands out a bigger block through `builtin::realloc`, copies
the array's bytes into it, and gives the old block back. The heap's records hold
throughout, and every other block handed out keeps its bytes.
-/

namespace TranslatedInflateReserve

open Wado Translated TranslatedAllocator

/-- The size `grown` asks for: double the block, or what is needed, capped at
`i32::MAX`. -/
def grownSize (B need : Nat) : Nat := if 1073741823 < B then 2147483647 else max (B * 2) need

theorem grownSize_bounds (B need : Nat) (hB : B < 2 ^ 31) (hn : need < 2 ^ 31) :
    need ≤ grownSize B need ∧ grownSize B need < 2 ^ 31 := by
  simp only [grownSize]; split <;> omega

/-- An array's block: one handed out, or none, at address 0 with 0 bytes. -/
def Owns (mem : Mem) (P B : Nat) : Prop := (P, B) ∈ mem.blocks ∨ (P = 0 ∧ B = 0)

theorem Owns.bound {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} {P B : Nat}
    (h : Heap bs bins fr mem) (ho : Owns mem P B) : P + B ≤ mem.bytes.size ∧ P + B < 2 ^ 32 := by
  have := h.hsz
  rcases ho with ho | ⟨rfl, rfl⟩
  · have := h.block ho; omega
  · have := h.hfr; have := h.core.tiles.le; omega

theorem grown_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F P B cap more : Nat)
    (h : Heap bs bins fr mem) (hown : Owns mem P B) (hcap : cap ≤ B) (hB : B < 2 ^ 31)
    (hmore : cap + more < 2 ^ 31) (h0 : 0 < cap + more) (hF : bs.length + 33 < F)
    (hroom : fr + wide (grownSize B (cap + more)) < 2 ^ 32) :
    ∃ mem' p bs' bins' fr', «core:linear/grown» { ptr := Int32.ofNat P, bytes := Int32.ofNat B } (Int32.ofNat cap)
        (Int32.ofNat more) mem F = .ok ({ ptr := Int32.ofNat p, bytes := Int32.ofNat (grownSize B (cap + more)) }, mem') ∧
      Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide (grownSize B (cap + more)) ∧
      mem.bytes.size ≤ mem'.bytes.size ∧ mem'.blocks = (p, grownSize B (cap + more)) :: mem.blocks ∧
      cap + more ≤ grownSize B (cap + more) ∧ (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ p ∨ p + grownSize B (cap + more) ≤ q) ∧
      (∀ k, k < cap → mem'.bytes[p + k]! = mem.bytes[P + k]! ∧ mem'.written[p + k]! = mem.written[P + k]!) ∧
      mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      KeepsOthers mem mem' p := by
  obtain ⟨hGn, hG⟩ := grownSize_bounds B (cap + more) hB hmore
  have hgr : «core:linear/grown» { ptr := Int32.ofNat P, bytes := Int32.ofNat B } (Int32.ofNat cap)
      (Int32.ofNat more) = (do
        let ptr ← Builtin.realloc «core:allocator/freelist_realloc» 0 0 16 (Int32.ofNat (grownSize B (cap + more)))
        Builtin.memory_copy ptr (Int32.ofNat P) (Int32.ofNat cap)
        pure { ptr := ptr, bytes := Int32.ofNat (grownSize B (cap + more)) }) := by
    have hdiv : (WDiv.div (Int32.ofNat 2147483647) (Int32.ofNat 2) : M Int32) = pure (Int32.ofNat 1073741823) := rfl
    simp only [«core:linear/grown», «core:linear/ALIGN», pure_bind, i32_lit, gt_iff_lt,
      i32_sub 2147483647 cap (by omega), i32_lt (2147483647 - cap) more (by omega) (by omega),
      show ¬ 2147483647 - cap < more from by omega, decide_false, Bool.false_eq_true, ↓reduceIte, hdiv,
      i32_lt 1073741823 B (by omega) hB, Bool.not_true]
    by_cases hb : 1073741823 < B
    · simp only [hb, decide_true, ↓reduceIte, grownSize]
    · simp only [hb, decide_false, Bool.false_eq_true, ↓reduceIte, grownSize, i32_mul, i32_add,
        «core:prelude/numeric.wado/i32::max», Builtin.select, i32_lt (cap + more) (B * 2) (by omega) (by omega),
        pure_bind]
      by_cases hc : cap + more < B * 2
      · simp only [hc, decide_true, ↓reduceIte, show max (B * 2) (cap + more) = B * 2 from by omega]
      · simp only [hc, decide_false, Bool.false_eq_true, ↓reduceIte,
          show max (B * 2) (cap + more) = cap + more from by omega]
  have hPB' := hown.bound h
  have hsz0 := h.hsz
  obtain ⟨m1, p, bs1, bins1, fr1, hr, h1, hfr1, hbl, hpG, hsz1, hap, -, hce, hgl, hko⟩ :=
    realloc_alloc_ok mem F (grownSize B (cap + more)) h 0 16 (by omega) hG hF hroom
  rw [cast_u32_i32] at hr
  have h1sz := h1.hsz
  have h1w := h1.hwsz
  have hp := address_ofNat (show p < 2 ^ 32 by omega)
  have hPa := address_ofNat (show P < 2 ^ 32 by omega)
  have hca := address_ofNat (show cap < 2 ^ 32 by omega)
  obtain ⟨m2, hc, hb2, hw2, hbl2, hg2, hce2, hj⟩ := Builtin.memory_copy_ok (Int32.ofNat p) (Int32.ofNat P)
    (Int32.ofNat cap) m1 F (by omega) (by omega) (by omega) (.inr (by omega))
  rw [hp, hPa, hca] at hj
  have hout : ∀ j, ¬ (p ≤ j ∧ j < p + cap) → m2.bytes[j]! = m1.bytes[j]! ∧ m2.written[j]! = m1.written[j]! := by
    intro j hn
    have := hj j
    simp only [hn, ↓reduceIte] at this
    exact this
  refine ⟨m2, p, bs1, bins1, fr1, ?_, h1.touched ⟨hb2, hw2, hbl2, hg2, hce2, hout⟩ (hbl ▸ List.mem_cons_self ..)
    (Nat.le_refl p) (by omega), hfr1, by omega, hbl2 ▸ hbl, hGn, hap, fun k hk => ?_, hce2 ▸ hce, fun g hg => hg2 ▸ hgl g hg,
    fun q m hq hqp j hj1 hj2 => ?_⟩
  · rw [hgr, bind_ok _ _ _ _ _ _ hr, bind_ok _ _ _ _ _ _ hc]; rfl
  · have := hj (p + k)
    simp only [show p ≤ p + k ∧ p + k < p + cap from by omega, and_self, ↓reduceIte,
      show P + (p + k - p) = P + k from by omega] at this
    obtain ⟨e1, e2⟩ := this
    rw [e1, e2]
    rcases hown with hPB | ⟨-, rfl⟩
    · have := hap P B hPB
      exact hko P B hPB (by omega) (P + k) (by omega) (by omega)
    · omega
  · have hq' := hap q m hq
    rw [(hout j (by omega)).1, (hout j (by omega)).2]
    exact hko q m hq hqp j hj1 hj2

abbrev Arr := «core:linear/LinearArray<u8>»

theorem lengthen_eq (a : Arr) (P B cap len : Nat) (ha : a.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B })
    (hl : a.len = Int32.ofNat cap) (hcap : cap ≤ len) (hB : B < len) (hlen : len < 2 ^ 31) :
    «core:linear/core:linear/LinearArray<u8>::lengthen» a (Int32.ofNat len) = (do
      let s ← «core:linear/grown» { ptr := Int32.ofNat P, bytes := Int32.ofNat B } (Int32.ofNat cap)
        (Int32.ofNat (len - cap))
      let _ ← Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat P) (Int32.ofNat B) 16 0
      pure ((), { a with block := s, len := Int32.ofNat len })) := by
  simp (disch := omega) only [«core:linear/core:linear/LinearArray<u8>::lengthen»,
    «core:linear/core:linear/LinearArray<u8>::lengthen$unchecked», «core:linear/core:linear/LinearArray<u8>::len»,
    «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop», «core:linear/ALIGN», ha, hl, i32_le,
    i32_lt, i32_sub, hcap, hB, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, gt_iff_lt,
    bind_assoc]

/-- Lengthened past its block, an array moves to a bigger block holding its
`cap` bytes, and gives the old block back. -/
theorem lengthen_grows {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (a : Arr)
    (P B cap len : Nat) (h : Heap bs bins fr mem) (ha : a.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B })
    (hl : a.len = Int32.ofNat cap) (hown : Owns mem P B) (hcap : cap ≤ B) (hB : B < len)
    (hlen : len < 2 ^ 31) (hF : bs.length + 33 < F) (hroom : fr + wide (grownSize B len) < 2 ^ 32) :
    ∃ mem' p bs' bins' fr', «core:linear/core:linear/LinearArray<u8>::lengthen» a (Int32.ofNat len) mem F =
        .ok (((), { a with
          block := { ptr := Int32.ofNat p, bytes := Int32.ofNat (grownSize B len) }
          len := Int32.ofNat len }), mem') ∧
      Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide (grownSize B len) ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      mem'.blocks = (p, grownSize B len) :: mem.blocks.filter (·.1 != P) ∧
      len ≤ grownSize B len ∧
      (∀ k, k < cap → mem'.bytes[p + k]! = mem.bytes[P + k]! ∧ mem'.written[p + k]! = mem.written[P + k]!) ∧
      mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      ∀ q m, (q, m) ∈ mem.blocks → q ≠ P → (q + m ≤ p ∨ p + grownSize B len ≤ q) ∧
        ∀ j, q ≤ j → j < q + m → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  obtain ⟨m1, p, bs1, bins1, fr1, hg, h1, hfr1, hsz1, hbl, hGn, hap, hcp, hce, hgl, hko⟩ :=
    grown_ok mem F P B cap (len - cap) h hown hcap (by omega) (by omega) (by omega) hF
      (by rw [show cap + (len - cap) = len from by omega]; exact hroom)
  rw [show cap + (len - cap) = len from by omega] at hg hfr1 hbl hGn hap
  have hp0 : 0 < p := (h1.block (hbl ▸ List.mem_cons_self ..)).1
  rcases hown with hPB | ⟨rfl, rfl⟩
  · have hpP : p ≠ P := by have := hap P B hPB; have := h.block hPB; omega
    obtain ⟨m2, bs2, bins2, hf, h2, hbl2, hsz2, hce2, hgl2, -, hko2⟩ :=
      realloc_free_ok m1 F P B h1 (hbl ▸ List.mem_cons_of_mem _ hPB) (Int32.ofNat B) 16
    refine ⟨m2, p, bs2, bins2, fr1, ?_, h2, hfr1, by omega, ?_, hGn, fun k hk => ?_, hce2 ▸ hce,
      fun g hg' => by rw [hgl2]; exact hgl g hg', fun q m hq hqP => ⟨hap q m hq, fun j hj1 hj2 => ?_⟩⟩
    · rw [lengthen_eq a P B cap len ha hl (by omega) hB hlen, bind_ok _ _ _ _ _ _ hg, bind_ok _ _ _ _ _ _ hf]; rfl
    · rw [hbl2, hbl]
      simp [hpP]
    · rw [← (hcp k hk).1, ← (hcp k hk).2]
      exact hko2 p _ (hbl ▸ List.mem_cons_self ..) hpP (p + k) (by omega) (by omega)
    · have hqb := h.block hq
      have := hap q m hq
      rw [hko2 q m (hbl ▸ List.mem_cons_of_mem _ hq) hqP j hj1 hj2 |>.1,
        hko2 q m (hbl ▸ List.mem_cons_of_mem _ hq) hqP j hj1 hj2 |>.2]
      exact hko q m hq (by omega) j hj1 hj2
  · have hf := realloc_null_ok m1 F h1 (Int32.ofNat 0) 16
    refine ⟨m1, p, bs1, bins1, fr1, ?_, h1, hfr1, hsz1, ?_, hGn, fun k hk => by omega, hce, hgl,
      fun q m hq _ => ⟨hap q m hq, fun j hj1 hj2 =>
        hko q m hq (by have := (h.block hq).2.1; have := hap q m hq; omega) j hj1 hj2⟩⟩
    · rw [lengthen_eq a 0 0 cap len ha hl (by omega) hB hlen, bind_ok _ _ _ _ _ _ hg]
      exact bind_ok _ _ _ _ _ _ hf
    · rw [hbl, List.filter_eq_self.mpr fun x hx => by have := (h.block hx).1; simp; omega]

/-- Lengthened within its block, an array only takes the new length. -/
theorem lengthen_fits (mem : Mem) (F : Nat) (a : Arr) (P B cap len : Nat)
    (ha : a.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B }) (hl : a.len = Int32.ofNat cap)
    (hcap : cap ≤ len) (hB : len ≤ B) (hB31 : B < 2 ^ 31) :
    «core:linear/core:linear/LinearArray<u8>::lengthen» a (Int32.ofNat len) mem F =
      .ok (((), { a with len := Int32.ofNat len }), mem) := by
  simp (disch := omega) only [«core:linear/core:linear/LinearArray<u8>::lengthen»,
    «core:linear/core:linear/LinearArray<u8>::lengthen$unchecked», «core:linear/core:linear/LinearArray<u8>::len»,
    ha, hl, i32_le, i32_lt, hcap, show ¬ B < len from by omega, decide_true, decide_false, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte, pure_bind, gt_iff_lt]
  rfl

/-- The length `reserve` lengthens the output's array to: what is needed, or
double the array, capped below `i32::MAX`. -/
def reserveLen (cap L n : Nat) : Nat := max (L + n) (min cap 1073741823 * 2)

theorem reserve_eq (o : «core:zlib/Output») (cap L n : Nat) (hcap : o.bytes.len = Int32.ofNat cap)
    (hl : o.len = Int32.ofNat L) (hL : L ≤ cap) (hcap31 : cap < 2 ^ 31) (hn : L + n < 2 ^ 31) (hgrow : cap < L + n) :
    «core:zlib/core:zlib/Output::reserve» o (Int32.ofNat n) = (do
      let r ← «core:linear/core:linear/LinearArray<u8>::lengthen» o.bytes (Int32.ofNat (reserveLen cap L n))
      pure ((), { o with bytes := r.2 })) := by
  have hdiv : (WDiv.div (Int32.ofNat 2147483647) (Int32.ofNat 2) : M Int32) = pure (Int32.ofNat 1073741823) := rfl
  simp (disch := omega) only [«core:zlib/core:zlib/Output::reserve», «core:linear/core:linear/LinearArray<u8>::len»,
    hcap, hl, pure_bind, i32_lit, i32_sub, i32_lt, show cap - L < n from by omega, decide_true, ↓reduceIte, hdiv,
    i32_add, «core:prelude/numeric.wado/i32::min», «core:prelude/numeric.wado/i32::max», Builtin.select]
  have harg : (if decide (Int32.ofNat (L + n) > (if decide (cap < 1073741823) = true then Int32.ofNat cap
      else Int32.ofNat 1073741823) * Int32.ofNat 2) = true then Int32.ofNat (L + n)
      else (if decide (cap < 1073741823) = true then Int32.ofNat cap else Int32.ofNat 1073741823) * Int32.ofNat 2) =
      Int32.ofNat (reserveLen cap L n) := by
    have hd : min cap 1073741823 * 2 < 2 ^ 31 := by omega
    by_cases hc : cap < 1073741823
    · simp only [hc, decide_true, ↓reduceIte, i32_mul, gt_iff_lt, i32_lt (cap * 2) (L + n) (by omega) hn,
        reserveLen, show min cap 1073741823 = cap from by omega]
      by_cases hd : cap * 2 < L + n
      · simp only [hd, decide_true, ↓reduceIte, show max (L + n) (cap * 2) = L + n from by omega]
      · simp only [hd, decide_false, Bool.false_eq_true, ↓reduceIte, show max (L + n) (cap * 2) = cap * 2 from by omega]
    · simp only [hc, decide_false, Bool.false_eq_true, ↓reduceIte, i32_mul, gt_iff_lt,
        i32_lt (1073741823 * 2) (L + n) (by omega) hn, reserveLen, show min cap 1073741823 = 1073741823 from by omega]
      by_cases hd : 1073741823 * 2 < L + n
      · simp only [hd, decide_true, ↓reduceIte, show max (L + n) (1073741823 * 2) = L + n from by omega]
      · simp only [hd, decide_false, Bool.false_eq_true, ↓reduceIte,
          show max (L + n) (1073741823 * 2) = 1073741823 * 2 from by omega]
  rw [harg]

/-- Where the output lacks the room asked for, `reserve` lengthens its array
past what is needed, within a block of the heap that holds the array's bytes,
and keeps every other block handed out, apart from that block. Room under
4 GiB is needed only where the array outgrows its block. -/
theorem reserve_grows {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (o : «core:zlib/Output») (P B cap L n : Nat) (h : Heap bs bins fr mem)
    (hb : o.bytes.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B }) (hcap : o.bytes.len = Int32.ofNat cap)
    (hl : o.len = Int32.ofNat L) (hown : Owns mem P B) (hL : L ≤ cap) (hcB : cap ≤ B) (hB31 : B < 2 ^ 31)
    (hn : L + n < 2 ^ 31) (hgrow : cap < L + n) (hF : bs.length + 33 < F)
    (hroom : B < reserveLen cap L n → fr + wide (grownSize B (reserveLen cap L n)) < 2 ^ 32) :
    ∃ mem' P' B' bs' bins' fr', «core:zlib/core:zlib/Output::reserve» o (Int32.ofNat n) mem F =
        .ok (((), { o with bytes := { o.bytes with
          block := { ptr := Int32.ofNat P', bytes := Int32.ofNat B' }
          len := Int32.ofNat (reserveLen cap L n) } }), mem') ∧
      Heap bs' bins' fr' mem' ∧ mem.bytes.size ≤ mem'.bytes.size ∧ (P', B') ∈ mem'.blocks ∧
      L + n ≤ reserveLen cap L n ∧ reserveLen cap L n ≤ B' ∧
      B' < 2 ^ 31 ∧ (B' = B ∧ fr' = fr ∨
        B < reserveLen cap L n ∧ B' = grownSize B (reserveLen cap L n) ∧ fr' ≤ fr + wide B') ∧
      (∀ k, k < cap → mem'.bytes[P' + k]! = mem.bytes[P + k]! ∧ mem'.written[P' + k]! = mem.written[P + k]!) ∧
      mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      ∀ q m, (q, m) ∈ mem.blocks → q ≠ P → (q, m) ∈ mem'.blocks ∧ (q + m ≤ P' ∨ P' + B' ≤ q) ∧
        ∀ j, q ≤ j → j < q + m → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  have hR : L + n ≤ reserveLen cap L n ∧ reserveLen cap L n < 2 ^ 31 := by simp only [reserveLen]; omega
  rw [reserve_eq o cap L n hcap hl hL (by omega) hn hgrow]
  by_cases hfit : reserveLen cap L n ≤ B
  · have hPB : (P, B) ∈ mem.blocks := hown.resolve_right (by omega)
    refine ⟨mem, P, B, bs, bins, fr, ?_, h, Nat.le_refl _, hPB, hR.1, hfit, hB31, .inl ⟨rfl, rfl⟩, fun k _ => ⟨rfl, rfl⟩, rfl,
      fun _ _ => rfl, fun q m hq hqP => ⟨hq, h.apart hq hPB hqP, fun _ _ _ => ⟨rfl, rfl⟩⟩⟩
    rw [bind_ok _ _ _ _ _ _ (lengthen_fits mem F o.bytes P B cap _ hb hcap (by omega) hfit hB31), ← hb]
    rfl
  · obtain ⟨mem', p, bs', bins', fr', hr, h', hfr', hsz', hbl, hGn, hcp, hce, hgl, hko⟩ :=
      lengthen_grows mem F o.bytes P B cap (reserveLen cap L n) h hb hcap hown hcB (by omega) hR.2 hF
        (hroom (by omega))
    have hG := (grownSize_bounds B _ hB31 hR.2).2
    refine ⟨mem', p, grownSize B (reserveLen cap L n), bs', bins', fr', ?_, h', hsz', hbl ▸ List.mem_cons_self .., hR.1,
      hGn, hG, .inr ⟨by omega, rfl, hfr'⟩, hcp, hce, hgl,
      fun q m hq hqP => ⟨?_, (hko q m hq hqP).1, (hko q m hq hqP).2⟩⟩
    · rw [bind_ok _ _ _ _ _ _ hr]; rfl
    · rw [hbl]
      simp [hq, hqP]

/-- info: 'TranslatedInflateReserve.grown_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms grown_ok

/-- info: 'TranslatedInflateReserve.lengthen_grows' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms lengthen_grows

/-- info: 'TranslatedInflateReserve.reserve_grows' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms reserve_grows

end TranslatedInflateReserve
