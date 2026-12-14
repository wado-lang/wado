import TranslatedRle
import TranslatedHuffmanLengths
import TranslatedCodeTables
import TranslatedGzipWrite

open Wado Translated Zlib Canonical Encode BlockWrite TranslatedStep TranslatedMatcher TranslatedHuffmanTree
  TranslatedHuffmanBuild TranslatedHuffmanCodes TranslatedHuffmanLimit TranslatedRle TranslatedCodeTables
  TranslatedGzipWrite

/-!
# The plan of a dynamic block

`plan_dynamic_block` builds the two codes of a dynamic block from the
frequencies of its symbols, drops the trailing unused lengths, cuts the rest
into the code length instructions of section 3.2.7, and builds the code length
code for those. Under the conditions its statement gives,
`plan_dynamic_block_ok` shows it returns without trapping, and that what it
returns (`PlanOk`) is a header `dynamicTables` reads back (`Dyn.Ok`): its codes
are those of the trees, and `rle` and `rle_extra` hold its instructions.
-/

namespace TranslatedDynamicPlan

/-- Lengths whose Kraft sum is at most 1 leave `Huffman.left` nonnegative. -/
theorem kraft_le_left (L : Nat → Nat) (S m : Nat) (hLm : ∀ x, x < S → L x ≤ m) (hm : m ≤ 15)
    (hK : sumTo (fun x => if 1 ≤ L x then 2 ^ (m - L x) else 0) S ≤ 2 ^ m) :
    0 ≤ (Huffman.ofLengths (lensArr L S)).left := by
  rw [Huffman.left, left_foldl _ (countOf L S) (fun l hl _ => by
    rw [count_ofLengths _ l (by omega), blCount_lensArr L S l hl]) maxBits (Nat.le_refl _)]
  have h15 := kraft_counts L 15 S (fun x hx => by have := hLm x hx; omega)
  have hsc : sumTo (fun x => if 1 ≤ L x then 2 ^ (15 - L x) else 0) S =
      2 ^ (15 - m) * sumTo (fun x => if 1 ≤ L x then 2 ^ (m - L x) else 0) S := by
    rw [← sumTo_mul]
    apply sumTo_congr
    intro x hx
    have := hLm x hx
    split
    · rw [← Nat.pow_add]; congr 1; omega
    · rfl
  have hle : 2 ^ (15 - m) * sumTo (fun x => if 1 ≤ L x then 2 ^ (m - L x) else 0) S ≤ 2 ^ (15 - m) * 2 ^ m :=
    Nat.mul_le_mul_left _ hK
  rw [← Nat.pow_add, show 15 - m + m = 15 by omega, ← hsc, h15] at hle
  have := lft_kraft (countOf L S) 15
  rw [show maxBits = 15 from rfl]
  omega

theorem sum_used_le (f g : Nat → Nat) (B : Nat) : ∀ S, (∀ x, x < S → g x ≤ B) →
    sumTo (fun x => if 0 < f x then g x else 0) S ≤ (TranslatedHuffmanLengths.usedTo f S).length * B
  | 0, _ => by simp [sumTo]
  | S + 1, h => by
    have ih := sum_used_le f g B S (fun x hx => h x (by omega))
    have := h S (by omega)
    rw [sumTo, TranslatedHuffmanLengths.usedTo_succ]
    by_cases hf : 0 < f S <;> simp [hf, Nat.add_mul] <;> omega

/-- The lengths `build_huffman_tree` gives leave `Huffman.left` nonnegative,
and zero over two or more used symbols. -/
theorem tree_left (f L : Nat → Nat) (S m : Nat) (hfit : ∀ x, x < S → (0 < f x ↔ 1 ≤ L x) ∧ L x ≤ m)
    (hm : m ≤ 15) (hK : 2 ≤ (TranslatedHuffmanLengths.usedTo f S).length →
      sumTo (fun x => if 0 < f x then 2 ^ (m - L x) else 0) S = 2 ^ m) :
    0 ≤ (Huffman.ofLengths (lensArr L S)).left ∧
      (2 ≤ (TranslatedHuffmanLengths.usedTo f S).length → (Huffman.ofLengths (lensArr L S)).left = 0) := by
  have hsum : sumTo (fun x => if 1 ≤ L x then 2 ^ (m - L x) else 0) S =
      sumTo (fun x => if 0 < f x then 2 ^ (m - L x) else 0) S :=
    sumTo_congr _ _ S fun x hx => by
      by_cases h : 0 < f x
      · simp [h, (hfit x hx).1.mp h]
      · have : ¬ 1 ≤ L x := fun h' => h ((hfit x hx).1.mpr h')
        simp [h, this]
  have hLm : ∀ x, x < S → L x ≤ m := fun x hx => (hfit x hx).2
  by_cases h2 : 2 ≤ (TranslatedHuffmanLengths.usedTo f S).length
  · have := kraft_left L S m hLm hm (by rw [hsum]; exact hK h2)
    exact ⟨by omega, fun _ => this⟩
  · refine ⟨kraft_le_left L S m hLm hm ?_, fun h => absurd h h2⟩
    rw [hsum]
    have := sum_used_le f (fun x => 2 ^ (m - L x)) (2 ^ m) S
      (fun x _ => Nat.pow_le_pow_right (by omega) (by omega))
    have : (TranslatedHuffmanLengths.usedTo f S).length * 2 ^ m ≤ 1 * 2 ^ m :=
      Nat.mul_le_mul_right _ (by omega)
    omega

/-- Lengths past `n` that are all zero leave the symbols of each length as they are. -/
theorem withLength_trunc (L : Nat → Nat) (n S l : Nat) (hnS : n ≤ S) (hz : ∀ x, n ≤ x → x < S → L x = 0)
    (hl : 1 ≤ l) : withLength (lensArr L n) l = withLength (lensArr L S) l := by
  simp only [withLength, lensArr_size]
  obtain ⟨k, rfl⟩ : ∃ k, S = n + k := ⟨S - n, by omega⟩
  rw [List.range_add, List.filter_append]
  have h2 : (List.map (fun x => n + x) (List.range k)).filter (fun x => (lensArr L (n + k))[x]! == l) = [] := by
    rw [List.filter_eq_nil_iff]
    intro x hx
    obtain ⟨y, hy, rfl⟩ := List.mem_map.mp hx
    rw [List.mem_range] at hy
    rw [lensArr_get L _ _ (by omega), hz _ (by omega) (by omega)]
    simp; omega
  rw [h2, List.append_nil]
  apply List.filter_congr
  intro x hx
  rw [List.mem_range] at hx
  rw [lensArr_get L _ _ hx, lensArr_get L _ _ (by omega)]

theorem ofLengths_trunc (L : Nat → Nat) (n S : Nat) (hnS : n ≤ S) (hz : ∀ x, n ≤ x → x < S → L x = 0) :
    Huffman.ofLengths (lensArr L n) = Huffman.ofLengths (lensArr L S) := by
  simp only [Huffman.ofLengths]
  congr 2
  · apply List.map_congr_left
    intro l _
    split
    · rfl
    · rw [withLength_trunc L n S l hnS hz (by omega)]
  · congr 1
    funext l
    exact withLength_trunc L n S (l + 1) hnS hz (by omega)

/-- A loop over `i` from 0 to `N`, its other state kept by `P i`. -/
theorem for_bind {σ β : Type} {H : Mem → Prop} (N : Nat) (hN : N < 2 ^ 31) (P : Nat → σ → Prop) (s0 : σ)
    (hs0 : P 0 s0) (body : σ × Int32 → M (Step (σ × Int32))) (F : Nat) (hF : N < F)
    (hstep : ∀ i s, i < N → P i s →
      ∃ s', P (i + 1) s' ∧ Yields F (body (s, Int32.ofNat i)) (.next (s', Int32.ofNat (i + 1))) H)
    (hend : ∀ s, P N s → ∃ e, Yields F (body (s, Int32.ofNat N)) (.done e (s, Int32.ofNat N)) H)
    (f : Nat × (σ × Int32) → M β) (R : β → Prop)
    (hk : ∀ e s, P N s → ∃ b, R b ∧ Yields F (f (e, (s, Int32.ofNat N))) b H) :
    ∃ b, R b ∧ Yields F (Wado.loop (s0, Int32.ofNat 0) body >>= f) b H := by
  refine loop_bind_measure (s0, Int32.ofNat 0) body f (fun st => ∃ i, i ≤ N ∧ st.2 = Int32.ofNat i ∧ P i st.1)
    (fun st => N - st.2.toBitVec.toNat) (fun r => ∃ s, r.2 = (s, Int32.ofNat N) ∧ P N s) F ?_
    ⟨0, Nat.zero_le _, rfl, hs0⟩ (by show N - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega)
    R ?_
  · rintro ⟨s, i'⟩ ⟨i, hi, hi', hp⟩
    simp only at hi' hp; subst hi'
    by_cases hiN : i < N
    · obtain ⟨s', hs', hy⟩ := hstep i s hiN hp
      refine ⟨_, Or.inl ⟨_, rfl, ⟨i + 1, by omega, rfl, hs'⟩, ?_⟩, hy⟩
      simp only; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
    · obtain rfl : i = N := by omega
      obtain ⟨e, hy⟩ := hend s hp
      exact ⟨_, Or.inr ⟨e, _, rfl, s, rfl, hp⟩, hy⟩
  · rintro ⟨e, st⟩ ⟨s, hst, hp⟩
    simp only at hst; subst hst
    exact hk e s hp

theorem encoded_data_bits_ok (lf df : Ints) (ll dl : Lens) (vL vD : Nat → Int32) (LL DL : Nat → Nat) (SL : Nat)
    (h1 : IntsHold lf vL 286) (h2 : IntsHold df vD 30) (h3 : LensHold ll LL SL) (hSL : 286 ≤ SL)
    (h4 : LensHold dl DL 30) (F : Nat) (hF : 300 < F) (H : Mem → Prop) :
    ∃ v, Yields F («core:zlib/encoded_data_bits» lf df ll dl) v H := by
  suffices hs : ∃ v, True ∧ Yields F («core:zlib/encoded_data_bits» lf df ll dl) v H by
    obtain ⟨v, _, hy⟩ := hs; exact ⟨v, hy⟩
  simp only [«core:zlib/encoded_data_bits», i32_lit]
  refine for_bind 286 (by omega) (fun _ _ => True) _ trivial _ F (by omega) ?_ ?_ _ _ ?_
  · intro i s hi _
    simp only [i32_lt i 286 (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
      ints_get lf vL 286 h1 i hi, pure_bind]
    exact ⟨_, trivial, Yields.bind (lens_get ll LL SL h3 i (by omega) _ H) (by rw [i32_add]; exact Yields.pure _ _ _)⟩
  · intro s _
    simp only [i32_lt 286 286 (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
    exact ⟨_, Yields.pure _ _ _⟩
  · intro _ s _
    simp only
    refine for_bind 29 (by omega) (fun _ _ => True) _ trivial _ F (by omega) ?_ ?_ _ _ ?_
    · intro i s hi _
      simp only [i32_lt i 29 (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        i32_add, ints_get lf vL 286 h1 (257 + i) (by omega), pure_bind]
      have y := length_extra (F - 1) H
      rw [show F - 1 + 1 = F by omega] at y
      refine ⟨?s, trivial, Yields.bind y ?h⟩
      case h =>
        rw [ints_get _ _ 29 (column_hold lengthRows 29 Row.extra (by omega)) i hi, pure_bind]
        exact Yields.pure _ _ _
    · intro s _
      simp only [i32_lt 29 29 (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
      exact ⟨_, Yields.pure _ _ _⟩
    · intro _ s _
      simp only
      refine for_bind 30 (by omega) (fun _ _ => True) _ trivial _ F (by omega) ?_ ?_ _ _ ?_
      · intro i s hi _
        simp only [i32_lt i 30 (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
          ↓reduceIte, i32_add, ints_get df vD 30 h2 i hi, pure_bind]
        have y := dist_extra (F - 1) H
        rw [show F - 1 + 1 = F by omega] at y
        refine ⟨?s2, trivial, Yields.bind (lens_get dl DL 30 h4 i hi _ H) (Yields.bind y ?h2)⟩
        case h2 =>
          rw [ints_get _ _ 30 (column_hold distanceRows 30 Row.extra (by omega)) i hi, pure_bind]
          exact Yields.pure _ _ _
      · intro s _
        simp only [i32_lt 30 30 (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
        exact ⟨_, Yields.pure _ _ _⟩
      · intro _ s _
        exact ⟨_, trivial, Yields.pure _ _ _⟩

/-- `l` holds the numbers `vs`, with room to grow. -/
structure IntsHas (l : Ints) (vs : List Int32) : Prop where
  used : l.used = Int32.ofNat vs.length
  size : vs.length ≤ l.repr.size
  cap : l.repr.size < 2 ^ 30
  get : ∀ k (hk : k < vs.length), l.repr[k]! = vs[k]

theorem ints_has_get (l : Ints) (vs : List Int32) (h : IntsHas l vs) (x : Nat) (hx : x < vs.length) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat x) = pure vs[x] := by
  have hs := h.cap
  have hz := h.size
  have hg := h.get x hx
  rw [getElem!_pos l.repr x (by omega)] at hg
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>::len», h.used, Builtin.array_get_value,
    Int32.toInt_ofNat_of_lt (show x < 2 ^ 31 by omega), Int.toNat_natCast, getElem?_pos l.repr x (by omega), hg,
    i32_lit, i32_le 0 x (by omega) (by omega), i32_lt x vs.length (by omega) (by omega), Nat.zero_le, hx,
    decide_true, Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
    i32_lt x 0 (by omega) (by omega), Nat.not_lt_zero]
  rfl

theorem ints_has_set (repr : Array Int32) (vs : List Int32) (v : Int32)
    (hd : ∀ k (hk : k < vs.length), repr[k]! = vs[k]) (hg : vs.length < repr.size) (hcap : repr.size < 2 ^ 30) :
    IntsHas ⟨repr.set! vs.length v, Int32.ofNat (vs.length + 1)⟩ (vs ++ [v]) := by
  refine ⟨by simp, by simp; omega, by simp; omega, fun k hk => ?_⟩
  simp only [List.length_append, List.length_singleton] at hk
  simp only [Array.set!_eq_setIfInBounds]
  rw [getElem!_pos _ k (by simp; omega), Array.getElem_setIfInBounds (by omega)]
  by_cases hk' : k < vs.length
  · simp only [show vs.length ≠ k by omega, ↓reduceIte, ← getElem!_pos repr k (by omega), hd k hk',
      List.getElem_append_left hk']
  · obtain rfl : k = vs.length := by omega
    simp

theorem ints_has_push (l : Ints) (vs : List Int32) (v : Int32) (h : IntsHas l vs) (hs : vs.length < 2 ^ 28) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<i32>::push» l v = pure ((), l') ∧
      IntsHas l' (vs ++ [v]) := by
  obtain ⟨hu, hsz, hcap, hd⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hsz hcap hd
  subst hu
  by_cases hg : vs.length < repr.size
  · refine ⟨⟨repr.set! vs.length v, Int32.ofNat (vs.length + 1)⟩, ?_, ints_has_set repr vs v hd hg hcap⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<i32>::push»,
      «core:prelude/array.wado/Array<i32>::len», Builtin.array_len,
      «core:prelude/array.wado/Array<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg]
  · refine ⟨⟨(copied (Array.replicate (max (repr.size * 2) 4) default) 0 repr 0 vs.length).set! vs.length v,
      Int32.ofNat (vs.length + 1)⟩, ?_, ?_⟩
    · wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<i32>::push»,
        «core:prelude/list.wado/core:prelude/list.wado/List<i32>::grow»,
        «core:prelude/array.wado/Array<i32>::len», Builtin.array_len, Builtin.array_move,
        «core:prelude/array.wado/Array<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg]
    · refine ints_has_set _ vs v (fun k hk => ?_) (by simp; omega) (by simp; omega)
      rw [copied_get _ _ _ _ _ _ (by simp; omega)]
      simp only [Nat.zero_le, Nat.zero_add, Nat.sub_zero, hk, show k < repr.size by omega, and_self, ↓reduceIte]
      exact hd k hk

/-- The loop that drops trailing zero lengths, down to `lo` of them. -/
theorem trim_bind {β : Type} {H : Mem → Prop} (ll : Lens) (L : Nat → Nat) (S lo : Nat) (hl : LensHold ll L S)
    (hL : ∀ x, x < S → L x < 256) (hlo : 1 ≤ lo) (hS : lo ≤ S) (F : Nat) (hF : S < F)
    (k : Nat × Int32 → M β) (R : β → Prop)
    (hk : ∀ e n, lo ≤ n → n ≤ S → (∀ x, n ≤ x → x < S → L x = 0) →
      ∃ b, R b ∧ Yields F (k (e, Int32.ofNat n)) b H) :
    ∃ b, R b ∧ Yields F (Wado.loop (Int32.ofNat S) (fun n =>
      if decide (n > Int32.ofNat lo) = true then
        ((«core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
            ll (n - Int32.ofNat 1) >>= fun d => pure (d == 0)) >>= fun d =>
          if (!d) = true then pure (Step.done 0 n) else pure (Step.next (n - Int32.ofNat 1)))
      else
        (pure false >>= fun d =>
          if (!d) = true then pure (Step.done 0 n) else pure (Step.next (n - Int32.ofNat 1)))) >>= k) b H := by
  have hS30 := hl.small
  refine loop_bind_measure (Int32.ofNat S) _ k
    (fun s => ∃ n, s = Int32.ofNat n ∧ lo ≤ n ∧ n ≤ S ∧ ∀ x, n ≤ x → x < S → L x = 0)
    (fun s => s.toBitVec.toNat)
    (fun r => ∃ n, r.2 = Int32.ofNat n ∧ lo ≤ n ∧ n ≤ S ∧ ∀ x, n ≤ x → x < S → L x = 0) F ?_
    ⟨S, rfl, hS, Nat.le_refl _, fun x h1 h2 => absurd h2 (by omega)⟩
    (by show (Int32.ofNat S).toBitVec.toNat < F; rw [toNat_ofNat S (by omega)]; omega) R ?_
  · rintro s ⟨n, rfl, h1, h2, hz⟩
    by_cases hn : lo < n
    · simp only [gt_iff_lt, i32_lt lo n (by omega) (by omega), hn, decide_true, ↓reduceIte,
        i32_sub n 1 (by omega), bind_assoc, pure_bind]
      have hL1 := hL (n - 1) (by omega)
      by_cases h0 : L (n - 1) = 0
      · refine ⟨_, Or.inl ⟨_, rfl, ⟨n - 1, rfl, by omega, by omega, fun x hx1 hx2 => ?_⟩, ?_⟩,
          Yields.bind (lens_get ll L S hl (n - 1) (by omega) F H) ?_⟩
        · by_cases e : x = n - 1
          · subst e; exact h0
          · exact hz x (by omega) hx2
        · show (Int32.ofNat (n - 1)).toBitVec.toNat < (Int32.ofNat n).toBitVec.toNat
          rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · simp only [h0]
          exact Yields.pure _ _ _
      · refine ⟨_, Or.inr ⟨0, _, rfl, n, rfl, h1, h2, hz⟩,
          Yields.bind (lens_get ll L S hl (n - 1) (by omega) F H) ?_⟩
        have : ((L (n - 1)).toUInt8 == 0) = false := by
          simp only [beq_eq_false_iff_ne, ne_eq]
          intro e
          have := congrArg UInt8.toNat e
          rw [toNat_toUInt8 hL1] at this
          exact h0 this
        simp only [this, Bool.not_false, ↓reduceIte]
        exact Yields.pure _ _ _
    · simp only [gt_iff_lt, i32_lt lo n (by omega) (by omega), hn, decide_false, Bool.false_eq_true,
        ↓reduceIte, pure_bind, Bool.not_false]
      exact ⟨_, Or.inr ⟨0, _, rfl, n, rfl, h1, h2, hz⟩, Yields.pure _ _ _⟩
  · rintro ⟨e, s⟩ ⟨n, hs, h1, h2, hz⟩
    simp only at hs; subst hs
    exact hk e n h1 h2 hz

theorem lens_congr {l : Lens} {L L' : Nat → Nat} {S : Nat} (h : LensHold l L S)
    (he : ∀ x, x < S → L x = L' x) : LensHold l L' S :=
  ⟨h.used, h.size, h.small, fun x hx => by rw [← he x hx]; exact h.get x hx⟩

theorem set_get (A : Array Nat) (p v s : Nat) (hs : s < A.size) :
    (A.set! p v)[s]! = if p = s then v else A[s]! := by
  rw [getElem!_pos _ s (by simp [hs]), getElem!_pos _ s hs]
  simp only [Array.set!_eq_setIfInBounds]
  exact Array.getElem_setIfInBounds hs

theorem order_lt (j : Nat) (hj : j < 19) : codeLengthOrder[j]! < 19 := by
  revert j; decide

theorem order_onto (s : Nat) (hs : s < 19) : ∃ j, j < 19 ∧ codeLengthOrder[j]! = s := by
  revert s; decide

/-- The code length code's lengths `HCLEN` sends, the first `nbl` in the order
`codeLengthOrder` gives, hold all of `B` where the rest are zero. -/
theorem clL_eq (B : Nat → Nat) (nbl : Nat) (hn : nbl ≤ 19)
    (hz : ∀ j, nbl ≤ j → j < 19 → B codeLengthOrder[j]! = 0) :
    Dyn.clL ⟨0, 0, (List.range nbl).map (fun j => B codeLengthOrder[j]!), []⟩ = lensArr B 19 := by
  have step : ∀ k, k ≤ nbl → ∀ s, s < 19 →
      ((List.range' 0 k).foldl (fun a i => a.set! codeLengthOrder[i]! ((List.range nbl).map
        (fun j => B codeLengthOrder[j]!))[i]!) (Array.replicate 19 0)).size = 19 ∧
      ((List.range' 0 k).foldl (fun a i => a.set! codeLengthOrder[i]! ((List.range nbl).map
        (fun j => B codeLengthOrder[j]!))[i]!) (Array.replicate 19 0))[s]! =
        if ∃ j, j < k ∧ codeLengthOrder[j]! = s then B s else 0 := by
    intro k
    induction k with
    | zero => intro _ s hs; simp [getElem!_pos, hs]
    | succ k ih =>
      intro hk s hs
      obtain ⟨h1, h2⟩ := ih (by omega) s hs
      rw [List.range'_concat, List.foldl_append, List.foldl_cons, List.foldl_nil, Nat.zero_add, Nat.one_mul]
      have hget : ((List.range nbl).map (fun j => B codeLengthOrder[j]!))[k]! = B codeLengthOrder[k]! := by
        rw [getElem!_pos _ k (by simp; omega)]; simp
      rw [hget]
      generalize List.foldl _ (Array.replicate 19 0) (List.range' 0 k) = A at h1 h2 ⊢
      have hok := order_lt k (by omega)
      refine ⟨by simp only [Array.set!_eq_setIfInBounds, Array.size_setIfInBounds, h1], ?_⟩
      rw [set_get A _ _ s (by omega)]
      by_cases he : codeLengthOrder[k]! = s
      · simp only [he, ↓reduceIte]
        exact (ite_eq_left_iff.mpr fun hn => absurd ⟨k, by omega, he⟩ hn).symm
      · simp only [he, ↓reduceIte, h2]
        congr 1
        apply propext
        constructor
        · rintro ⟨j, hj, hje⟩; exact ⟨j, by omega, hje⟩
        · rintro ⟨j, hj, hje⟩
          refine ⟨j, ?_, hje⟩
          have : j ≠ k := fun e => he (e ▸ hje)
          omega
  apply Array.ext
  · simp only [Dyn.clL, List.length_map, List.length_range, lensArr_size]
    exact (step nbl (Nat.le_refl _) 0 (by omega)).1
  · intro s h1 h2
    rw [lensArr_size] at h2
    rw [← getElem!_pos, ← getElem!_pos, lensArr_get B 19 s h2]
    simp only [Dyn.clL, List.length_map, List.length_range]
    rw [(step nbl (Nat.le_refl _) s h2).2]
    split
    · rfl
    · rename_i hne
      obtain ⟨j, hj, hje⟩ := order_onto s h2
      have : nbl ≤ j := Nat.le_of_not_lt fun hc => hne ⟨j, hc, hje⟩
      rw [← hje, hz j this hj]

theorem runLen_eq (v : Nat) : ∀ (l : List Nat) (n : Nat), (∀ j, j < n → l[j]? = some v) → l[n]? ≠ some v →
    runLen v l = n
  | [], 0, _, _ => rfl
  | [], n + 1, h, _ => absurd (h 0 (by omega)) (by simp)
  | x :: r, 0, _, hn => by
    simp only [List.getElem?_cons_zero, ne_eq, Option.some.injEq] at hn
    simp [runLen, hn]
  | x :: r, n + 1, h, hn => by
    have hx : x = v := by simpa using h 0 (by omega)
    simp only [runLen, hx, ↓reduceIte, Nat.add_right_cancel_iff]
    exact runLen_eq v r n (fun j hj => by simpa using h (j + 1) (by omega)) (by simpa using hn)

theorem zeroRun_length (rem : Nat) : (zeroRun rem).length ≤ rem := by
  induction rem using Nat.strongRecOn with
  | _ rem ih =>
    rw [zeroRun]
    split
    · simp
    split
    · have := ih (rem - min rem 138) (by omega); simp; omega
    split
    · simp; omega
    · have := ih (rem - 1) (by omega); simp; omega

theorem repRun_length (v rem : Nat) : (repRun v rem).length ≤ rem := by
  induction rem using Nat.strongRecOn with
  | _ rem ih =>
    rw [repRun]
    split
    · simp
    split
    · have := ih (rem - min rem 6) (by omega); simp; omega
    · have := ih (rem - 1) (by omega); simp; omega

theorem rleOps_length : ∀ l : List Nat, (rleOps l).length ≤ l.length
  | [] => by simp [rleOps]
  | v :: rest => by
    have := runLen_le v rest
    have ih := rleOps_length (rest.drop (runLen v rest))
    have hr : (runOps v (runLen v rest + 1)).length ≤ runLen v rest + 1 := by
      unfold runOps; split
      · exact zeroRun_length _
      · have := repRun_length v (runLen v rest); simp; omega
    rw [rleOps, List.length_append]
    simp only [List.length_drop, List.length_cons] at ih ⊢
    omega
termination_by l => l.length
decreasing_by simp; omega

theorem runOps_length (v k : Nat) (hk : 1 ≤ k) : (runOps v k).length ≤ k := by
  unfold runOps; split
  · exact zeroRun_length _
  · have := repRun_length v (k - 1); simp; omega

/-- One pass of the loop: the run at `c`, `k` long, then the runs after it. -/
theorem rle_step (cl : List Nat) (c k : Nat) (hc : c < cl.length) (hk : 1 ≤ k)
    (hrun : runLen cl[c] (cl.drop (c + 1)) = k - 1) :
    rleOps (cl.drop c) = runOps cl[c] k ++ rleOps (cl.drop (c + k)) := by
  rw [List.drop_eq_getElem_cons hc, rleOps, hrun, List.drop_drop, show k - 1 + 1 = k by omega,
    show c + 1 + (k - 1) = c + k by omega]

/-- The extra bits an instruction carries: its repeat count less its least. -/
def opExtra : LenOp → Nat
  | .len _ => 0
  | .rep n => n - 3
  | .zeros n => n - 3
  | .zerosLong n => n - 11

theorem zeroRun_zero : zeroRun 0 = [] := by rw [zeroRun]; simp

theorem repRun_zero (v : Nat) : repRun v 0 = [] := by rw [repRun]; simp

theorem zeroRun_long (r : Nat) (h : 11 ≤ r) :
    zeroRun r = .zerosLong (min r 138) :: zeroRun (r - min r 138) := by
  rw [zeroRun]; simp [show r ≠ 0 by omega, h]

theorem zeroRun_mid (r : Nat) (h1 : 3 ≤ r) (h2 : r < 11) : zeroRun r = [.zeros r] := by
  rw [zeroRun]; simp [show r ≠ 0 by omega, show ¬ 11 ≤ r by omega, h1]

theorem zeroRun_short (r : Nat) (h1 : 0 < r) (h2 : r < 3) : zeroRun r = .len 0 :: zeroRun (r - 1) := by
  rw [zeroRun]; simp [show r ≠ 0 by omega, show ¬ 11 ≤ r by omega, show ¬ 3 ≤ r by omega]

theorem repRun_long (v r : Nat) (h : 3 ≤ r) : repRun v r = .rep (min r 6) :: repRun v (r - min r 6) := by
  rw [repRun]; simp [show r ≠ 0 by omega, h]

theorem repRun_short (v r : Nat) (h1 : 0 < r) (h2 : r < 3) : repRun v r = .len v :: repRun v (r - 1) := by
  rw [repRun]; simp [show r ≠ 0 by omega, show ¬ 3 ≤ r by omega]

/-- The instructions' symbols, a byte each, as `rle` holds them. -/
def symBytes (ops : List LenOp) : ByteArray := bytesOf (ops.map fun o => o.sym.toUInt8)

/-- The instructions' extra values, as `rle_extra` holds them. -/
def extInts (ops : List LenOp) : List Int32 := ops.map fun o => Int32.ofNat (opExtra o)

theorem symBytes_snoc (ops : List LenOp) (o : LenOp) :
    symBytes (ops ++ [o]) = symBytes ops ++ ⟨#[o.sym.toUInt8]⟩ := by
  simp only [symBytes, List.map_append, List.map_cons, List.map_nil]
  rfl

theorem extInts_snoc (ops : List LenOp) (o : LenOp) :
    extInts (ops ++ [o]) = extInts ops ++ [Int32.ofNat (opExtra o)] := by
  simp [extInts]

theorem symBytes_size (ops : List LenOp) : (symBytes ops).size = ops.length := by
  simp [symBytes, bytesOf_size]

/-- Writing one instruction: its symbol to `rle`, its extra value to `rle_extra`. -/
theorem push_op (r1 : «core:prelude/list.wado/List<u8>») (r2 : Ints) (ops : List LenOp) (o : LenOp) (hf : Filled r1 (symBytes ops))
    (hi : IntsHas r2 (extInts ops)) (hl : ops.length < 2 ^ 28) (s : UInt8) (hs : s = o.sym.toUInt8)
    (e : Int32) (he : e = Int32.ofNat (opExtra o)) :
    ∃ r1' r2', «core:prelude/list.wado/core:prelude/list.wado/List<u8>::push» r1 s = pure ((), r1') ∧
      «core:prelude/list.wado/core:prelude/list.wado/List<i32>::push» r2 e = pure ((), r2') ∧
      Filled r1' (symBytes (ops ++ [o])) ∧ IntsHas r2' (extInts (ops ++ [o])) := by
  obtain ⟨r1', e1, h1⟩ := push_ok r1 _ s hf (by rw [symBytes_size]; exact hl)
  obtain ⟨r2', e2, h2⟩ := ints_has_push r2 _ e hi (by simp [extInts]; exact hl)
  refine ⟨r1', r2', e1, e2, ?_, ?_⟩
  · rw [symBytes_snoc, ← hs]; exact h1
  · rw [extInts_snoc, ← he]; exact h2

theorem filled_len (l : «core:prelude/list.wado/List<u8>») (d : ByteArray) (h : Filled l d) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len» l = pure (Int32.ofNat d.size) := by
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», h.rep.hu]

theorem filled_get (l : «core:prelude/list.wado/List<u8>») (d : ByteArray) (h : Filled l d) (k : Nat)
    (hk : k < d.size) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat k) = pure d[k]! := by
  have hs := h.rep.h30
  have hz := h.rep.hsz
  have hc := h.cap
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», h.rep.hu, i32_lit, i32_lt, i32_le,
    Nat.zero_le, hk, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos l.repr k (by omega), ← h.rep.hd k hk, getElem!_pos l.repr k (by omega)]
  rfl

theorem symBytes_get (ops : List LenOp) (k : Nat) (hk : k < ops.length) :
    (symBytes ops)[k]! = ops[k].sym.toUInt8 := by
  rw [symBytes, bytesOf_get, getElem!_pos _ k (by simpa using hk)]
  simp

theorem bl_order_eq : «core:zlib/BL_ORDER» =
    pure ⟨#[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15], 19⟩ := rfl

theorem bl_order_hold : IntsHold ⟨#[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15], 19⟩
    (fun j => Int32.ofNat codeLengthOrder[j]!) 19 :=
  ⟨rfl, rfl, by decide, by decide⟩

theorem u8_beq (a b : Nat) (ha : a ≤ 15) (hb : b ≤ 15) : (a.toUInt8 == b.toUInt8) = decide (a = b) := by
  by_cases e : a = b
  · subst e; simp
  · have : a.toUInt8 ≠ b.toUInt8 := fun h => e (by
      have := congrArg UInt8.toNat h; rwa [toNat_toUInt8 (v := a) (by omega), toNat_toUInt8 (v := b) (by omega)] at this)
    simp [e, this]

theorem two_le_length {l : List Nat} {a b : Nat} (ha : a ∈ l) (hb : b ∈ l) (hab : a ≠ b) : 2 ≤ l.length := by
  match l with
  | [] => simp at ha
  | [x] => simp at ha hb; omega
  | _ :: _ :: _ => simp

theorem countOf_one (L : Nat → Nat) (S x0 : Nat) (hx0 : x0 < S) (h1 : L x0 = 1)
    (hz : ∀ x, x < S → x ≠ x0 → L x = 0) (b : Nat) (hb : 1 ≤ b) : countOf L S b = if b = 1 then 1 else 0 := by
  unfold countOf
  split
  · rename_i e; subst e
    rw [sumTo_congr _ (fun x => if x = x0 then 1 else 0) S (fun x hx => ?_), sumTo_single x0 1 S hx0]
    by_cases e : x = x0
    · subst e; simp [h1]
    · simp [e, hz x hx e]
  · rw [sumTo_congr _ (fun _ => 0) S (fun x hx => ?_), sumTo_zero]
    by_cases e : x = x0
    · subst e; simp only [h1]; split <;> omega
    · simp only [hz x hx e]; split <;> omega

/-- One code of one bit: what section 3.2.7 allows a distance code that is used once. -/
theorem one_code (L : Nat → Nat) (S x0 : Nat) (hx0 : x0 < S) (h1 : L x0 = 1)
    (hz : ∀ x, x < S → x ≠ x0 → L x = 0) :
    (Huffman.ofLengths (lensArr L S)).used = 1 ∧ (Huffman.ofLengths (lensArr L S)).count[1]! = 1 := by
  have hc := countOf_one L S x0 hx0 h1 hz
  constructor
  · simp only [Huffman.used, Huffman.ofLengths, List.size_toArray, List.length_flatMap]
    rw [List.map_congr_left (g := fun l => if l = 0 then 1 else 0) fun l _ => by
      have := blCount_lensArr L S (l + 1) (by omega)
      simp only [blCount, show l + 1 ≠ 0 by omega, ↓reduceIte] at this
      rw [this, hc (l + 1) (by omega)]; simp]
    decide
  · rw [count_ofLengths _ 1 (by decide), blCount_lensArr L S 1 (by omega), hc 1 (by omega)]; rfl

theorem extract_lensArr (C : Nat → Nat) (T a n : Nat) (h : a + n ≤ T) :
    ((List.range T).map C).toArray.extract a (a + n) = lensArr (fun x => C (a + x)) n := by
  apply Array.ext
  · simp [lensArr]; omega
  · intro i h1 h2
    simp [lensArr]

theorem lensArr_congr (L L' : Nat → Nat) (S : Nat) (h : ∀ x, x < S → L x = L' x) : lensArr L S = lensArr L' S := by
  simp only [lensArr]
  congr 1
  exact List.map_congr_left fun x hx => h x (List.mem_range.mp hx)

/-- How many of the instructions before `i` send the symbol `x`. -/
def symCount (ops : List LenOp) (i x : Nat) : Nat := (ops.take i).countP fun o => o.sym == x

/-- What `write_dynamic_block` needs of a plan: a header `d` the decoder reads
back, whose codes are those of the trees `LL`, `DL` and `BL`, and the
instructions and counts it writes. -/
abbrev PlanFor (p : «core:zlib/DynamicPlan») (fL fD : Nat → Nat) (d : Dyn) (LL DL BL : Nat → Nat) : Prop :=
    d.Ok ∧ d.litL = lensArr LL d.hlit ∧ d.distL = lensArr DL d.hdist ∧ d.clL = lensArr BL 19 ∧
    (∀ x, x < 286 → (0 < fL x ↔ 1 ≤ LL x) ∧ LL x ≤ 15) ∧ (∀ x, d.hlit ≤ x → x < 286 → LL x = 0) ∧
    (∀ x, x < 30 → (0 < fD x → 1 ≤ DL x) ∧ DL x ≤ 15) ∧ (∀ x, d.hdist ≤ x → x < 30 → DL x = 0) ∧ d.hdist ≤ 30 ∧
    IntsHold p.lit_tree (treeCode LL 286) 286 ∧ IntsHold p.dist_tree (treeCode DL 30) 30 ∧
    IntsHold p.bl_tree (treeCode BL 19) 19 ∧ LensHold p.bl_lengths BL 19 ∧
    Filled p.rle (symBytes d.ops) ∧ IntsHas p.rle_extra (extInts d.ops) ∧
    p.nlit = Int32.ofNat d.hlit ∧ p.ndist = Int32.ofNat d.hdist ∧ p.nbl = Int32.ofNat d.cl.length ∧
    d.cl = (List.range d.cl.length).map (fun j => BL codeLengthOrder[j]!)

/-- A plan for some header and trees. -/
def PlanOk (p : «core:zlib/DynamicPlan») (fL fD : Nat → Nat) : Prop :=
  ∃ (d : Dyn) (LL DL BL : Nat → Nat), PlanFor p fL fD d LL DL BL

/-- Whether every distance frequency below `i` is zero. -/
abbrev NoDist (fD : Nat → Nat) (i : Nat) : Prop := ∀ j, j < i → fD j = 0

/-- The distance frequencies `build_huffman_tree` sees: one use of code 0 where
there are none. -/
def forcedD (fD : Nat → Nat) (x : Nat) : Nat := if NoDist fD 30 ∧ x = 0 then 1 else fD x

theorem forcedD_of (fD : Nat → Nat) (h : ¬ NoDist fD 30) (x : Nat) : forcedD fD x = fD x := by
  unfold forcedD
  exact ite_eq_right_iff.mpr fun e => absurd e.1 h

theorem forcedD_no (fD : Nat → Nat) (h : NoDist fD 30) (x : Nat) : forcedD fD x = if x = 0 then 1 else fD x := by
  unfold forcedD
  by_cases e : x = 0
  · simp only [e, and_true, ↓reduceIte]
    exact ite_eq_left_iff.mpr fun hn => absurd h hn
  · simp only [e, and_false, ↓reduceIte]

theorem forcedD_used (fD : Nat → Nat) : ∃ x, x < 30 ∧ 0 < forcedD fD x := by
  by_cases h : NoDist fD 30
  · exact ⟨0, by omega, by rw [forcedD_no fD h]; simp⟩
  · have : ∃ j, j < 30 ∧ fD j ≠ 0 := Classical.byContradiction fun hn =>
      h fun j hj => Classical.byContradiction fun e => hn ⟨j, hj, e⟩
    obtain ⟨j, hj, e⟩ := this
    exact ⟨j, hj, by rw [forcedD_of fD h]; omega⟩

theorem forcedD_le (fD : Nat → Nat) (x : Nat) (h : fD x < 2 ^ 30) : forcedD fD x < 2 ^ 30 := by
  unfold forcedD; split <;> omega

theorem forcedD_pos (fD : Nat → Nat) (x : Nat) (h : 0 < fD x) : 0 < forcedD fD x := by
  unfold forcedD; split <;> omega

/-- `plan_dynamic_block`, over literal/length frequencies that use 256 and one
other symbol at least, returns a plan whose header `dynamicTables` reads back,
and the distance frequencies as they were. -/
theorem plan_dynamic_block_ok (lf df : Ints) (fL fD : Nat → Nat)
    (hl : IntsHold lf (fun x => Int32.ofNat (fL x)) 286) (hd : IntsHold df (fun x => Int32.ofNat (fD x)) 30)
    (hfL : ∀ x, x < 286 → fL x < 2 ^ 30) (hfD : ∀ x, x < 30 → fD x < 2 ^ 30) (h256 : 0 < fL 256)
    (h2 : 2 ≤ (TranslatedHuffmanLengths.usedTo fL 286).length) (F : Nat) (hF : 10 ^ 7 < F) (H : Mem → Prop) :
    ∃ p df', Yields F («core:zlib/plan_dynamic_block» lf df) (p, df') H ∧ PlanOk p fL fD ∧
      IntsHold df' (fun x => Int32.ofNat (fD x)) 30 := by
  suffices hs : ∃ r, (PlanOk r.1 fL fD ∧ IntsHold r.2 (fun x => Int32.ofNat (fD x)) 30) ∧
      Yields F («core:zlib/plan_dynamic_block» lf df) r H by
    obtain ⟨⟨p, df'⟩, ⟨h1, h2⟩, hy⟩ := hs
    exact ⟨p, df', hy, h1, h2⟩
  simp (config := { zeta := false }) only [«core:zlib/plan_dynamic_block», i32_lit]
  refine for_bind 30 (by omega) (fun i b => (b = true ↔ NoDist fD i)) true (by simp [NoDist]) _ F (by omega)
    ?_ ?_ _ _ ?_
  · intro i b hi hb
    simp only [i32_lt i 30 (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
      ints_get df _ 30 hd i hi, pure_bind, gt_iff_lt, i32_lt 0 (fD i) (by omega) (by have := hfD i hi; omega),
      i32_add]
    by_cases h0 : 0 < fD i
    · refine ⟨false, ⟨fun h => absurd h (by decide), fun h => absurd (h i (by omega)) (by omega)⟩, ?_⟩
      simp only [h0, decide_true, ↓reduceIte]
      exact Yields.pure _ _ _
    · refine ⟨b, ⟨fun h => fun j hj => ?_, fun h => hb.mpr fun j hj => h j (by omega)⟩, ?_⟩
      · by_cases e : j = i
        · subst e; omega
        · exact hb.mp h j (by omega)
      · simp only [h0, decide_false, Bool.false_eq_true, ↓reduceIte]
        exact Yields.pure _ _ _
  · intro b _
    simp only [i32_lt 30 30 (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
    exact ⟨_, Yields.pure _ _ _⟩
  · intro _ forced hforced
    cases forced <;> simp only [Bool.false_eq_true, ↓reduceIte]
    case' false =>
      have hno : ¬ NoDist fD 30 := fun h => absurd (hforced.mpr h) Bool.false_ne_true
      have hdfx : IntsHold df (fun x => Int32.ofNat (forcedD fD x)) 30 :=
        hd.congr fun x _ => by rw [forcedD_of fD hno x]
      generalize df = dfx at hdfx ⊢
    case' true =>
      have hno : NoDist fD 30 := hforced.mp rfl
      obtain ⟨e1, hdfx⟩ := ints_set df _ 30 hd 0 (by omega) (Int32.ofNat 1)
        (fun x => Int32.ofNat (forcedD fD x)) (fun y _ => by rw [forcedD_no fD hno y]; split <;> rfl)
      rw [e1, pure_bind]
      generalize ({ df with repr := df.repr.set! 0 (Int32.ofNat 1) } : Ints) = dfx at hdfx ⊢
    all_goals
      obtain ⟨ll, LL, ey1, hLL, hfitL, hKL, -⟩ := TranslatedHuffmanLengths.build_huffman_tree_ok lf fL 286 286 15
        hl (Nat.le_refl _) (fun x hx => by have := hfL x hx; omega) (by omega) (by omega) (by omega) (by omega)
        (by omega) ⟨256, by omega, h256⟩ F (by omega) H
      refine bind_ex ey1 ?_
      obtain ⟨dl, DL, ey2, hDL, hfitD, hKD, h1D⟩ := TranslatedHuffmanLengths.build_huffman_tree_ok dfx (forcedD fD)
        30 30 15 hdfx (Nat.le_refl _) (fun x hx => by have := forcedD_le fD x (hfD x hx); omega) (by omega)
        (by omega) (by omega) (by omega) (by omega) (forcedD_used fD) F (by omega) H
      refine bind_ex ey2 ?_
    case' true =>
      obtain ⟨e2, hdfr⟩ := ints_set dfx _ 30 hdfx 0 (by omega) (Int32.ofNat 0)
        (fun x => Int32.ofNat (fD x)) (fun y _ => by
          rw [forcedD_no fD hno y]; split
          · rename_i e; subst e; rw [hno 0 (by omega)]
          · rfl)
      rw [e2, pure_bind]
      generalize ({ dfx with repr := dfx.repr.set! 0 (Int32.ofNat 0) } : Ints) = dfr at hdfr ⊢
    case' false =>
      have hdfr : IntsHold dfx (fun x => Int32.ofNat (fD x)) 30 :=
        hdfx.congr fun x _ => by rw [forcedD_of fD hno x]
      generalize dfx = dfr at hdfr ⊢
    all_goals
      have hlitL := tree_left fL LL 286 15 hfitL (by omega) hKL
      have hdistL := tree_left (forcedD fD) DL 30 15 hfitD (by omega) hKD
      obtain ⟨lt, eyl, hlt⟩ := gen_huffman_codes_ok ll LL 286 15 hLL (fun x hx => (hfitL x hx).2) (by omega)
        (by omega) (by omega) hlitL.1 F (by omega) H
      refine bind_ex eyl ?_
      obtain ⟨dt, eyd, hdt⟩ := gen_huffman_codes_ok dl DL 30 15 hDL (fun x hx => (hfitD x hx).2) (by omega)
        (by omega) (by omega) hdistL.1 F (by omega) H
      refine bind_ex eyd ?_
      refine trim_bind ll LL 286 257 hLL (fun x hx => by have := (hfitL x hx).2; omega) (by omega) (by omega)
        F (by omega) _ _ ?_
      intro _ nlit hn1 hn2 hzL
      refine trim_bind dl DL 30 1 hDL (fun x hx => by have := (hfitD x hx).2; omega) (by omega) (by omega)
        F (by omega) _ _ ?_
      intro _ ndist hd1 hd2 hzD
      simp only [i32_add]
      obtain ⟨c0, ec0, hc0⟩ := lens_init (nlit + ndist) (by omega)
      rw [ec0, pure_bind]
      refine for_bind nlit (by omega) (fun i c => LensHold c (fun x => if x < i then LL x else 0) (nlit + ndist))
        c0 (lens_congr hc0 fun x _ => by simp) _ F (by omega) ?_ ?_ _ _ ?_
      · intro i c hi hc
        simp only [i32_lt i nlit (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
          ↓reduceIte, i32_add]
        obtain ⟨es, hs⟩ := lens_set c _ _ hc i (by omega) (LL i)
        refine ⟨_, lens_congr hs fun x _ => ?_, Yields.bind (lens_get ll LL 286 hLL i (by omega) F H) ?_⟩
        · simp only [upd]
          by_cases e : x = i
          · simp [e]
          · by_cases hx : x < i
            · simp [e, hx, show x < i + 1 by omega]
            · simp [e, hx, show ¬ x < i + 1 by omega]
        · rw [es, pure_bind]
          exact Yields.pure _ _ _
      · intro c _
        simp only [i32_lt nlit nlit (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
        exact ⟨_, Yields.pure _ _ _⟩
      intro _ c1 hc1
      simp only
      refine for_bind ndist (by omega) (fun i c => LensHold c (fun x => if x < nlit then LL x else
        if x < nlit + i then DL (x - nlit) else 0) (nlit + ndist)) c1 (lens_congr hc1 fun x _ => by
          by_cases h : x < nlit <;> simp [h]) _ F (by omega) ?_ ?_ _ _ ?_
      · intro i c hi hc
        simp only [i32_lt i ndist (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
          ↓reduceIte, i32_add]
        obtain ⟨es, hs⟩ := lens_set c _ _ hc (nlit + i) (by omega) (DL i)
        refine ⟨_, lens_congr hs fun x _ => ?_, Yields.bind (lens_get dl DL 30 hDL i (by omega) F H) ?_⟩
        · simp only [upd]
          by_cases e : x = nlit + i
          · simp [e, show ¬ nlit + i < nlit by omega]
          · by_cases hx : x < nlit
            · simp [e, hx]
            · by_cases hx' : x < nlit + i
              · simp [e, hx, hx', show x < nlit + (i + 1) by omega]
              · simp [e, hx, hx', show ¬ x < nlit + (i + 1) by omega]
        · rw [es, pure_bind]
          exact Yields.pure _ _ _
      · intro c _
        simp only [i32_lt ndist ndist (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
        exact ⟨_, Yields.pure _ _ _⟩
      intro _ cm hcm
      simp only
      generalize hCdef : (fun x => if x < nlit then LL x else if x < nlit + ndist then DL (x - nlit) else 0) = C
        at hcm
      have hC15 : ∀ x, C x ≤ 15 := fun x => by
        rw [← hCdef]; simp only
        split
        · have := (hfitL x (by omega)).2; omega
        · split
          · have := (hfitD (x - nlit) (by omega)).2; omega
          · omega
      generalize hT : nlit + ndist = T at hcm
      have hT316 : T ≤ 316 := by omega
      have hcl_len : ((List.range T).map C).length = T := by simp
      have hcl_get : ∀ j, j < T → ((List.range T).map C)[j]? = some (C j) := fun j hj => by simp [hj]
      generalize hcl : (List.range T).map C = cl at hcl_len hcl_get
      have hr0 : «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2514>>::from»
          #[] = pure ⟨#[], 0⟩ := rfl
      have he0 : «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2514>>::from»
          #[] = pure ⟨#[], 0⟩ := rfl
      rw [hr0, pure_bind, he0, pure_bind]
      refine loop_bind_measure (⟨#[], 0⟩, ⟨#[], 0⟩, Int32.ofNat 0) _ _
        (fun s => ∃ c done, s.2.2 = Int32.ofNat c ∧ c ≤ T ∧ Filled s.1 (symBytes done) ∧
          IntsHas s.2.1 (extInts done) ∧
          done ++ rleOps (cl.drop c) = rleOps cl ∧ done.length ≤ c)
        (fun s => T - s.2.2.toBitVec.toNat)
        (fun r => Filled r.2.1 (symBytes (rleOps cl)) ∧ IntsHas r.2.2.1 (extInts (rleOps cl))) F ?_
        ⟨0, [], rfl, Nat.zero_le _, ⟨⟨rfl, fun _ h => absurd h (by simp [symBytes, bytesOf, ByteArray.size]),
          by simp [symBytes, bytesOf, ByteArray.size], by simp [symBytes, bytesOf, ByteArray.size]⟩, by simp⟩,
          ⟨rfl, Nat.zero_le _, by simp, fun _ h => absurd h (by simp [extInts])⟩,
          by simp, Nat.le_refl _⟩
        (by show T - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
      · rintro ⟨rle, ext, ci⟩ ⟨c, done, hci, hcT, hrle, hext, hdone, hdl⟩
        simp only at hci hrle hext; subst hci
        by_cases hc : c < T
        · simp only [i32_lt c T (by omega) (by omega), hc, decide_true, Bool.not_true, Bool.false_eq_true,
            ↓reduceIte]
          refine bind_ex (lens_get cm C T hcm c hc F H) ?_
          refine loop_bind_measure (Int32.ofNat 1) _ _
            (fun s => ∃ k, s = Int32.ofNat k ∧ 1 ≤ k ∧ c + k ≤ T ∧ ∀ j, 1 ≤ j → j < k → C (c + j) = C c)
            (fun s => T - s.toBitVec.toNat)
            (fun r => ∃ k, r.2 = Int32.ofNat k ∧ 1 ≤ k ∧ c + k ≤ T ∧ (∀ j, 1 ≤ j → j < k → C (c + j) = C c) ∧
              (c + k = T ∨ C (c + k) ≠ C c)) F ?_
            ⟨1, rfl, Nat.le_refl _, by omega, fun j h1 h2 => absurd h2 (by omega)⟩
            (by show T - (Int32.ofNat 1).toBitVec.toNat < F; rw [toNat_ofNat 1 (by omega)]; omega) _ ?_
          · rintro s ⟨k, rfl, hk1, hkT, hrun⟩
            simp only [i32_add, i32_lt (c + k) T (by omega) (by omega)]
            by_cases hck : c + k < T
            · simp only [hck, decide_true, ↓reduceIte, bind_assoc, pure_bind]
              by_cases he : C (c + k) = C c
              · refine ⟨_, Or.inl ⟨_, rfl, ⟨k + 1, rfl, by omega, by omega, fun j h1 h2 => ?_⟩, ?_⟩,
                  Yields.bind (lens_get cm C T hcm (c + k) hck F H) ?_⟩
                · by_cases e : j = k
                  · subst e; exact he
                  · exact hrun j h1 (by omega)
                · show T - (Int32.ofNat (k + 1)).toBitVec.toNat < T - (Int32.ofNat k).toBitVec.toNat
                  rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
                · simp only [u8_beq _ _ (hC15 _) (hC15 _), he, decide_true, Bool.not_true, Bool.false_eq_true,
                    ↓reduceIte]
                  exact Yields.pure _ _ _
              · refine ⟨_, Or.inr ⟨0, _, rfl, k, rfl, hk1, hkT, hrun, Or.inr he⟩,
                  Yields.bind (lens_get cm C T hcm (c + k) hck F H) ?_⟩
                simp only [u8_beq _ _ (hC15 _) (hC15 _), he, decide_false, Bool.not_false, ↓reduceIte]
                exact Yields.pure _ _ _
            · simp only [hck, decide_false, Bool.false_eq_true, ↓reduceIte, pure_bind, Bool.not_false]
              exact ⟨_, Or.inr ⟨0, _, rfl, k, rfl, hk1, hkT, hrun, Or.inl (by omega)⟩, Yields.pure _ _ _⟩
          rintro ⟨_, cnt⟩ ⟨k, hcnt, hk1, hkT, hrunk, hend⟩
          simp only at hcnt; subst hcnt
          have hclc : cl[c]'(by omega) = C c := by
            have := hcl_get c hc; rw [List.getElem?_eq_getElem (by omega)] at this; simpa using this
          have hrun : runLen (C c) (cl.drop (c + 1)) = k - 1 := by
            refine runLen_eq (C c) _ (k - 1) (fun j hj => ?_) ?_
            · rw [List.getElem?_drop, show c + 1 + j = c + (j + 1) by omega, hcl_get _ (by omega),
                hrunk (j + 1) (by omega) (by omega)]
            · rw [List.getElem?_drop, show c + 1 + (k - 1) = c + k by omega]
              by_cases hck : c + k < T
              · rw [hcl_get _ hck]
                rcases hend with e | e
                · omega
                · simpa using e
              · rw [List.getElem?_eq_none (by omega)]; simp
          have hstep := rle_step cl c k (by omega) hk1 (by rw [hclc]; exact hrun)
          rw [hclc] at hstep
          have hlen : (done ++ runOps (C c) k).length ≤ c + k := by
            have := runOps_length (C c) k hk1; simp; omega
          have hnext : done ++ runOps (C c) k ++ rleOps (cl.drop (c + k)) = rleOps cl := by
            rw [List.append_assoc, ← hstep, hdone]
          have hμ : T - (Int32.ofNat c + Int32.ofNat k).toBitVec.toNat < T - (Int32.ofNat c).toBitVec.toNat := by
            rw [i32_add, toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
          by_cases hv0 : C c = 0
          · have hz : ((C c).toUInt8 == 0) = true := by rw [hv0]; rfl
            have hro : runOps (C c) k = zeroRun k := by simp only [runOps, hv0, ↓reduceIte]
            simp only [hz, ↓reduceIte]
            refine loop_bind_measure _ _ _
              (fun x => ∃ r pre, x.2.2 = Int32.ofNat r ∧ zeroRun k = pre ++ zeroRun r ∧
                Filled x.1 (symBytes (done ++ pre)) ∧ IntsHas x.2.1 (extInts (done ++ pre)) ∧ pre.length + r ≤ k)
              (fun x => x.2.2.toBitVec.toNat)
              (fun r => Filled r.2.1 (symBytes (done ++ runOps (C c) k)) ∧
                IntsHas r.2.2.1 (extInts (done ++ runOps (C c) k)))
              F ?_ ⟨k, [], rfl, rfl, by simpa using hrle, by simpa using hext, by simp⟩
              (by show (Int32.ofNat k).toBitVec.toNat < F; rw [toNat_ofNat k (by omega)]; omega) _ ?_
            · rintro ⟨r1, r2, rem⟩ ⟨r, pre, hr, hpre, hf, hi, hl⟩
              simp only at hr hf hi; subst hr
              by_cases hr0 : r = 0
              · subst hr0
                simp only [gt_iff_lt, i32_lt 0 0 (by omega) (by omega), Nat.lt_irrefl, decide_false,
                  Bool.not_false, ↓reduceIte]
                refine ⟨_, Or.inr ⟨0, _, rfl, ?_⟩, Yields.pure _ _ _⟩
                rw [hro, hpre, zeroRun_zero, List.append_nil]
                exact ⟨hf, hi⟩
              simp only [gt_iff_lt, i32_lt 0 r (by omega) (by omega), show 0 < r by omega, decide_true,
                Bool.not_true, Bool.false_eq_true, ↓reduceIte, ge_iff_le, i32_le 11 r (by omega) (by omega)]
              by_cases h11 : 11 ≤ r
              · simp only [h11, decide_true, ↓reduceIte, i32_min r 138 (by omega) (by omega), pure_bind]
                obtain ⟨r1', r2', e1, e2, hf', hi'⟩ := push_op r1 r2 _ (.zerosLong (min r 138)) hf hi
                  (by simp; omega) 18 rfl (Int32.ofNat (min r 138) - Int32.ofNat 11)
                  (by rw [i32_sub _ _ (by omega)]; rfl)
                rw [e1, pure_bind, e2, pure_bind]
                refine ⟨_, Or.inl ⟨_, rfl, ⟨r - min r 138, pre ++ [.zerosLong (min r 138)],
                  by show Int32.ofNat r - Int32.ofNat (min r 138) = _; rw [i32_sub _ _ (by omega)],
                  by rw [hpre, zeroRun_long r h11]; simp, by simpa using hf', by simpa using hi',
                  by simp; omega⟩, ?_⟩, Yields.pure _ _ _⟩
                show (Int32.ofNat r - Int32.ofNat (min r 138)).toBitVec.toNat < (Int32.ofNat r).toBitVec.toNat
                rw [i32_sub _ _ (by omega), toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
              simp only [h11, decide_false, Bool.false_eq_true, ↓reduceIte, i32_le 3 r (by omega) (by omega)]
              by_cases h3 : 3 ≤ r
              · simp only [h3, decide_true, ↓reduceIte]
                obtain ⟨r1', r2', e1, e2, hf', hi'⟩ := push_op r1 r2 _ (.zeros r) hf hi
                  (by simp; omega) 17 rfl (Int32.ofNat r - Int32.ofNat 3) (by rw [i32_sub _ _ (by omega)]; rfl)
                rw [e1, pure_bind, e2, pure_bind]
                refine ⟨_, Or.inl ⟨_, rfl, ⟨0, pre ++ [.zeros r], rfl,
                  by rw [hpre, zeroRun_mid r h3 (by omega), zeroRun_zero]; simp, by simpa using hf',
                  by simpa using hi', by simp; omega⟩, ?_⟩, Yields.pure _ _ _⟩
                show (Int32.ofNat 0).toBitVec.toNat < (Int32.ofNat r).toBitVec.toNat
                rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
              simp only [h3, decide_false, Bool.false_eq_true, ↓reduceIte]
              obtain ⟨r1', r2', e1, e2, hf', hi'⟩ := push_op r1 r2 _ (.len 0) hf hi (by simp; omega) 0 rfl (Int32.ofNat 0) rfl
              rw [e1, pure_bind, e2, pure_bind]
              refine ⟨_, Or.inl ⟨_, rfl, ⟨r - 1, pre ++ [.len 0],
                by show Int32.ofNat r - Int32.ofNat 1 = _; rw [i32_sub _ _ (by omega)],
                by rw [hpre, zeroRun_short r (by omega) (by omega)]; simp, by simpa using hf',
                by simpa using hi', by simp; omega⟩, ?_⟩, Yields.pure _ _ _⟩
              show (Int32.ofNat r - Int32.ofNat 1).toBitVec.toNat < (Int32.ofNat r).toBitVec.toNat
              rw [i32_sub _ _ (by omega), toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
            · rintro ⟨e, r1, r2, rem⟩ ⟨hf, hi⟩
              refine ⟨_, Or.inl ⟨_, rfl, ?_, ?_⟩, Yields.pure _ _ _⟩
              · exact ⟨c + k, done ++ runOps (C c) k, i32_add c k, by omega, hf, hi, hnext, hlen⟩
              · exact hμ
          · have hz : ((C c).toUInt8 == 0) = false := by
              have := u8_beq (C c) 0 (hC15 c) (by omega); simp only [hv0, decide_false] at this; exact this
            have hro : runOps (C c) k = .len (C c) :: repRun (C c) (k - 1) := by
              simp only [runOps, hv0, ↓reduceIte]
            simp only [hz, Bool.false_eq_true, ↓reduceIte]
            obtain ⟨r1', r2', e1, e2, hf', hi'⟩ := push_op rle ext done (.len (C c)) hrle hext (by omega) (C c).toUInt8 rfl
              (Int32.ofNat 0) rfl
            rw [e1, pure_bind, e2, pure_bind]
            refine loop_bind_measure _ _ _
              (fun x => ∃ r pre, x.2.2 = Int32.ofNat r ∧ repRun (C c) (k - 1) = pre ++ repRun (C c) r ∧
                Filled x.1 (symBytes (done ++ .len (C c) :: pre)) ∧
                IntsHas x.2.1 (extInts (done ++ .len (C c) :: pre)) ∧ pre.length + r ≤ k - 1)
              (fun x => x.2.2.toBitVec.toNat)
              (fun r => Filled r.2.1 (symBytes (done ++ runOps (C c) k)) ∧
                IntsHas r.2.2.1 (extInts (done ++ runOps (C c) k)))
              F ?_ ⟨k - 1, [], by show Int32.ofNat k - Int32.ofNat 1 = _; rw [i32_sub _ _ hk1], rfl,
                by simpa using hf', by simpa using hi', by simp⟩
              (by show (Int32.ofNat k - Int32.ofNat 1).toBitVec.toNat < F
                  rw [i32_sub _ _ hk1, toNat_ofNat _ (by omega)]; omega) _ ?_
            · rintro ⟨r1, r2, rem⟩ ⟨r, pre, hr, hpre, hf, hi, hl⟩
              simp only at hr hf hi; subst hr
              by_cases hr0 : r = 0
              · subst hr0
                simp only [gt_iff_lt, i32_lt 0 0 (by omega) (by omega), Nat.lt_irrefl, decide_false,
                  Bool.not_false, ↓reduceIte]
                refine ⟨_, Or.inr ⟨0, _, rfl, ?_⟩, Yields.pure _ _ _⟩
                rw [hro, hpre, repRun_zero, List.append_nil]
                exact ⟨hf, hi⟩
              simp only [gt_iff_lt, i32_lt 0 r (by omega) (by omega), show 0 < r by omega, decide_true,
                Bool.not_true, Bool.false_eq_true, ↓reduceIte, ge_iff_le, i32_le 3 r (by omega) (by omega)]
              by_cases h3 : 3 ≤ r
              · simp only [h3, decide_true, ↓reduceIte, i32_min r 6 (by omega) (by omega), pure_bind]
                obtain ⟨r1', r2', e1, e2, hf', hi'⟩ := push_op r1 r2 _ (.rep (min r 6)) hf hi
                  (by simp; omega) 16 rfl (Int32.ofNat (min r 6) - Int32.ofNat 3)
                  (by rw [i32_sub _ _ (by omega)]; rfl)
                rw [e1, pure_bind, e2, pure_bind]
                refine ⟨_, Or.inl ⟨_, rfl, ⟨r - min r 6, pre ++ [.rep (min r 6)],
                  by show Int32.ofNat r - Int32.ofNat (min r 6) = _; rw [i32_sub _ _ (by omega)],
                  by rw [hpre, repRun_long _ r h3]; simp, by simpa using hf', by simpa using hi',
                  by simp; omega⟩, ?_⟩, Yields.pure _ _ _⟩
                show (Int32.ofNat r - Int32.ofNat (min r 6)).toBitVec.toNat < (Int32.ofNat r).toBitVec.toNat
                rw [i32_sub _ _ (by omega), toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
              simp only [h3, decide_false, Bool.false_eq_true, ↓reduceIte]
              obtain ⟨r1', r2', e1, e2, hf', hi'⟩ := push_op r1 r2 _ (.len (C c)) hf hi (by simp; omega) (C c).toUInt8 rfl
                (Int32.ofNat 0) rfl
              rw [e1, pure_bind, e2, pure_bind]
              refine ⟨_, Or.inl ⟨_, rfl, ⟨r - 1, pre ++ [.len (C c)],
                by show Int32.ofNat r - Int32.ofNat 1 = _; rw [i32_sub _ _ (by omega)],
                by rw [hpre, repRun_short _ r (by omega) (by omega)]; simp, by simpa using hf',
                by simpa using hi', by simp; omega⟩, ?_⟩, Yields.pure _ _ _⟩
              show (Int32.ofNat r - Int32.ofNat 1).toBitVec.toNat < (Int32.ofNat r).toBitVec.toNat
              rw [i32_sub _ _ (by omega), toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
            · rintro ⟨e, r1, r2, rem⟩ ⟨hf, hi⟩
              refine ⟨_, Or.inl ⟨_, rfl, ?_, ?_⟩, Yields.pure _ _ _⟩
              · exact ⟨c + k, done ++ runOps (C c) k, i32_add c k, by omega, hf, hi, hnext, hlen⟩
              · exact hμ
        · obtain rfl : c = T := by omega
          simp only [i32_lt c c (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
          refine ⟨_, Or.inr ⟨0, _, rfl, ?_⟩, Yields.pure _ _ _⟩
          have : cl.drop c = [] := by simp [hcl_len]
          rw [this, show rleOps [] = [] by simp [rleOps], List.append_nil] at hdone
          rw [← hdone]
          exact ⟨hrle, hext⟩
      · rintro ⟨e, rle, ext, ci⟩ ⟨hrle, hext⟩
        simp only at hrle hext ⊢
        have hcl16 : ∀ x ∈ cl, x < 16 := by
          intro x hx; rw [← hcl] at hx; obtain ⟨y, -, rfl⟩ := List.mem_map.mp hx; have := hC15 y; omega
        have hsym := rle_sym_lt cl hcl16
        have hopsT : (rleOps cl).length ≤ T := hcl_len ▸ rleOps_length cl
        generalize hops : rleOps cl = ops at hrle hext hsym hopsT
        obtain ⟨f0, ef0, hf0⟩ := ints_filled 19 (by omega) (Int32.ofNat 0)
        rw [ef0, pure_bind]
        simp only [filled_len rle _ hrle, pure_bind, symBytes_size]
        refine for_bind ops.length (by omega) (fun i f => IntsHold f (fun x => Int32.ofNat (symCount ops i x)) 19)
          f0 (hf0.congr fun x _ => by simp [symCount]) _ F (by omega) ?_ ?_ _ _ ?_
        · intro i f hi hf
          simp only [i32_lt i ops.length (by omega) (by omega), hi, decide_true, Bool.not_true,
            Bool.false_eq_true, ↓reduceIte]
          have hsi := hsym ops[i] (List.getElem_mem hi)
          have hcast : (Wado.cast ops[i].sym.toUInt8 : Int32) = Int32.ofNat ops[i].sym := by
            rw [TranslatedInflateCopy.cast_u8_i32, toNat_toUInt8 (by omega)]
          obtain ⟨es, hs⟩ := ints_set f _ 19 hf ops[i].sym (by omega)
            (Int32.ofNat (symCount ops i ops[i].sym) + Int32.ofNat 1)
            (fun x => Int32.ofNat (symCount ops (i + 1) x)) (fun y _ => by
              simp only [symCount, List.take_add_one, List.getElem?_eq_getElem hi, Option.toList_some,
                List.countP_append, List.countP_singleton]
              by_cases e : y = ops[i].sym
              · subst e; simp
              · simp [e, Ne.symm e])
          · refine ⟨_, hs, ?_⟩
            rw [filled_get rle _ hrle i (by rw [symBytes_size]; exact hi), pure_bind, symBytes_get ops i hi, hcast, ints_get f _ 19 hf _ (by omega), pure_bind, es, pure_bind]
            simp only [i32_add]
            exact Yields.pure _ _ _
        · intro f _
          simp only [i32_lt ops.length ops.length (by omega) (by omega), Nat.lt_irrefl, decide_false,
            Bool.not_false, ↓reduceIte]
          exact ⟨_, Yields.pure _ _ _⟩
        intro _ fb hfb
        simp only [show symCount ops ops.length = fun x => ops.countP fun o => o.sym == x by
          funext x; simp [symCount]] at hfb
        generalize hfB : (fun x => ops.countP fun o => o.sym == x) = fB
        replace hfb : IntsHold fb (fun x => Int32.ofNat (fB x)) 19 := hfb.congr fun x _ => by rw [← hfB]
        have hpos : ∀ op ∈ ops, 0 < fB op.sym := fun op hop => by
          rw [← hfB]; exact List.countP_pos_iff.mpr ⟨op, hop, by simp⟩
        have hfB_le : ∀ x, fB x ≤ ops.length := fun x => by rw [← hfB]; exact List.countP_le_length
        have hv : ∃ v ∈ cl, v ≠ 0 := ⟨C 256, by
          have := hcl_get 256 (by omega); exact List.mem_of_getElem? this, by
          have := (hfitL 256 (by omega)).1.mp h256; rw [← hCdef]; simp only [show 256 < nlit by omega,
            ↓reduceIte]; omega⟩
        obtain ⟨a, b, hab, ⟨oa, hoa, rfl⟩, ⟨ob, hob, rfl⟩⟩ := rle_two cl hcl16 hv (by omega)
        rw [hops] at hoa hob
        have hused2 : 2 ≤ (TranslatedHuffmanLengths.usedTo fB 19).length :=
          two_le_length ((TranslatedHuffmanLengths.mem_usedTo _ _ _).mpr ⟨hsym oa hoa, hpos oa hoa⟩)
            ((TranslatedHuffmanLengths.mem_usedTo _ _ _).mpr ⟨hsym ob hob, hpos ob hob⟩) hab
        rw [show «core:zlib/MAX_BL_BITS» = pure (Int32.ofNat 7) from rfl, pure_bind]
        obtain ⟨bl, BL, eyb, hBL, hfitB, hKB, -⟩ := TranslatedHuffmanLengths.build_huffman_tree_ok fb fB 19 19 7
          hfb (Nat.le_refl _) (fun x _ => by have := hfB_le x; omega) (by omega) (by omega) (by omega)
          (by decide) (by decide) ⟨oa.sym, hsym oa hoa, hpos oa hoa⟩ F (by omega) H
        refine bind_ex eyb ?_
        rw [pure_bind]
        have hleftB := tree_left fB BL 19 7 hfitB (by omega) hKB
        obtain ⟨bt, eyt, hbt⟩ := gen_huffman_codes_ok bl BL 19 7 hBL (fun x hx => (hfitB x hx).2) (by omega)
          (by omega) (by omega) hleftB.1 F (by omega) H
        refine bind_ex eyt ?_
        have u8_beqB : ∀ x, x < 19 → ((BL x).toUInt8 == 0) = decide (BL x = 0) := fun x hx =>
          u8_beq (BL x) 0 (by have := (hfitB x hx).2; omega) (by omega)
        refine loop_bind_measure (Int32.ofNat 19) _ _
          (fun s => ∃ j, s = Int32.ofNat j ∧ 4 ≤ j ∧ j ≤ 19 ∧ ∀ t, j ≤ t → t < 19 → BL codeLengthOrder[t]! = 0)
          (fun s => s.toBitVec.toNat)
          (fun r => ∃ j, r.2 = Int32.ofNat j ∧ 4 ≤ j ∧ j ≤ 19 ∧ ∀ t, j ≤ t → t < 19 → BL codeLengthOrder[t]! = 0)
          F ?_ ⟨19, rfl, by omega, by omega, fun t h1 h2 => absurd h2 (by omega)⟩
          (by show (Int32.ofNat 19).toBitVec.toNat < F; rw [toNat_ofNat 19 (by omega)]; omega) _ ?_
        · rintro s ⟨j, rfl, h4, h19, hz⟩
          simp only [gt_iff_lt, i32_lt 4 j (by omega) (by omega)]
          by_cases hj : 4 < j
          · simp only [hj, decide_true, ↓reduceIte, bl_order_eq, pure_bind, i32_sub j 1 (by omega),
              ints_get _ _ 19 bl_order_hold (j - 1) (by omega), bind_assoc]
            have ho := order_lt (j - 1) (by omega)
            by_cases hb : BL codeLengthOrder[j - 1]! = 0
            · refine ⟨_, Or.inl ⟨_, rfl, ⟨j - 1, rfl, by omega, by omega, fun t h1 h2 => ?_⟩, ?_⟩,
                Yields.bind (lens_get bl BL 19 hBL _ ho F H) ?_⟩
              · by_cases e : t = j - 1
                · subst e; exact hb
                · exact hz t (by omega) h2
              · show (Int32.ofNat (j - 1)).toBitVec.toNat < (Int32.ofNat j).toBitVec.toNat
                rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
              · simp only [hb]
                exact Yields.pure _ _ _
            · refine ⟨_, Or.inr ⟨0, _, rfl, j, rfl, h4, h19, hz⟩, Yields.bind (lens_get bl BL 19 hBL _ ho F H) ?_⟩
              simp only [u8_beqB _ ho, hb, decide_false, Bool.not_false, ↓reduceIte]
              exact Yields.pure _ _ _
          · simp only [hj, decide_false, Bool.false_eq_true, ↓reduceIte, Bool.not_false]
            exact ⟨_, Or.inr ⟨0, _, rfl, j, rfl, h4, h19, hz⟩, Yields.pure _ _ _⟩
        rintro ⟨_, nb⟩ ⟨nbl, hnb, h4, h19, hzB⟩
        simp only at hnb; subst hnb
        refine for_bind ops.length (by omega) (fun _ _ => True) _ trivial _ F (by omega) ?_ ?_ _ _ ?_
        · intro i s hi _
          simp only [i32_lt i ops.length (by omega) (by omega), hi, decide_true, Bool.not_true,
            Bool.false_eq_true, ↓reduceIte]
          have hsi := hsym ops[i] (List.getElem_mem hi)
          have hcast : (Wado.cast ops[i].sym.toUInt8 : Int32) = Int32.ofNat ops[i].sym := by
            rw [TranslatedInflateCopy.cast_u8_i32, toNat_toUInt8 (by omega)]
          rw [filled_get rle _ hrle i (by rw [symBytes_size]; exact hi), pure_bind, symBytes_get ops i hi, hcast,
            ints_get bt _ 19 hbt _ (by omega), pure_bind]
          simp only [«core:zlib/enc_len», pure_bind, i32_add]
          repeat' split
          all_goals exact ⟨_, trivial, Yields.pure _ _ _⟩
        · intro s _
          simp only [i32_lt ops.length ops.length (by omega) (by omega), Nat.lt_irrefl, decide_false,
            Bool.not_false, ↓reduceIte]
          exact ⟨_, Yields.pure _ _ _⟩
        intro _ bits _
        obtain ⟨v, eyv⟩ := encoded_data_bits_ok lf dfr ll dl _ _ LL DL 286 ‹IntsHold lf _ 286› hdfr hLL (Nat.le_refl _) hDL F
          (by omega) H
        refine ⟨_, ⟨?_, hdfr⟩, Yields.bind eyv (Yields.pure _ _ _)⟩
        have hcBL : ∀ op ∈ rleOps cl, HasCode (lensArr BL 19) op.sym := fun op hop => by
          rw [hops] at hop
          have hs := hsym op hop
          refine ⟨by rw [lensArr_size]; exact hs, ?_, ?_⟩ <;> rw [lensArr_get _ _ _ hs]
          · exact (hfitB _ hs).1.mp (hpos op hop)
          · have := (hfitB _ hs).2; simp only [maxBits]; omega
        obtain ⟨hopsOk, hfold⟩ := rle_opsOk (lensArr BL 19) cl hcl16 hcBL
        rw [hcl_len, hops, ← hT] at hopsOk
        rw [hops] at hfold
        let d : Dyn := ⟨nlit, ndist, (List.range nbl).map (fun j => BL codeLengthOrder[j]!), ops⟩
        have hclL : d.clL = lensArr BL 19 := clL_eq BL nbl h19 hzB
        have hlens : d.lengths = ((List.range T).map C).toArray := by
          simp only [Dyn.lengths, d]; rw [hfold, ← hcl]
        have hlitA : d.litL = lensArr LL nlit := by
          have := extract_lensArr C T 0 nlit (by omega)
          simp only [Nat.zero_add] at this
          simp only [Dyn.litL, hlens]; rw [this]
          exact lensArr_congr _ _ _ fun x hx => by rw [← hCdef]; simp [hx]
        have hdistA : d.distL = lensArr DL ndist := by
          simp only [Dyn.distL, hlens, d]; rw [extract_lensArr C T nlit ndist (by omega)]
          exact lensArr_congr _ _ _ fun x hx => by
            rw [← hCdef]; simp [show ¬ nlit + x < nlit by omega, show nlit + x < nlit + ndist by omega]
        have hdistC : (Huffman.ofLengths d.distL).used ≠ 0 → Complete (Huffman.ofLengths d.distL) true := by
          intro _
          rw [hdistA, ofLengths_trunc DL ndist 30 hd2 hzD]
          by_cases h2D : 2 ≤ (TranslatedHuffmanLengths.usedTo (forcedD fD) 30).length
          · exact ⟨hdistL.1, Or.inl (hdistL.2 h2D)⟩
          obtain ⟨x0, hx0, hf0⟩ := forcedD_used fD
          have hm0 := (TranslatedHuffmanLengths.mem_usedTo _ _ _).mpr ⟨hx0, hf0⟩
          have hone : (TranslatedHuffmanLengths.usedTo (forcedD fD) 30).length = 1 := by
            have := List.length_pos_of_mem hm0; omega
          have hz : ∀ x, x < 30 → x ≠ x0 → DL x = 0 := fun x hx e => by
            have : ¬ 0 < forcedD fD x := fun hp => h2D (two_le_length
              ((TranslatedHuffmanLengths.mem_usedTo _ _ _).mpr ⟨hx, hp⟩) hm0 e)
            have := (hfitD x hx).1; omega
          obtain ⟨hu, hc1⟩ := one_code DL 30 x0 hx0 (h1D hone x0 hx0 hf0) hz
          exact ⟨hdistL.1, Or.inr ⟨rfl, hu, hc1⟩⟩
        refine ⟨d, LL, DL, BL, ⟨show 257 ≤ nlit by omega, show nlit ≤ 286 by omega, show 1 ≤ ndist by omega,
          show ndist ≤ 32 by omega, by simp [d]; omega, by simp [d]; omega,
          ?_, ?_, ?_, ?_, ?_, ?_, hdistC⟩, hlitA, hdistA, hclL, hfitL, hzL,
          fun x hx => ⟨fun h => (hfitD x hx).1.mp (forcedD_pos fD x h), (hfitD x hx).2⟩, hzD, hd2,
          hlt, hdt, hbt, hBL, hrle, hext, rfl, rfl, by simp [d], by simp [d]⟩
        · intro x hx
          simp only [d, List.mem_map, List.mem_range] at hx
          obtain ⟨j, hj, rfl⟩ := hx
          have := (hfitB _ (order_lt j (by omega))).2; omega
        · rw [hclL]; exact ⟨hleftB.1, Or.inl (hleftB.2 hused2)⟩
        · rw [hclL]; exact hopsOk
        · rw [hlitA]
          refine ⟨by rw [lensArr_size]; omega, ?_, ?_⟩ <;> rw [lensArr_get _ _ _ (by omega)]
          · exact (hfitL 256 (by omega)).1.mp h256
          · have := (hfitL 256 (by omega)).2; simp only [maxBits]; omega
        · rw [hlitA, ofLengths_trunc LL nlit 286 hn2 hzL]; exact ⟨hlitL.1, Or.inl (hlitL.2 h2)⟩
        · rw [hdistA, ofLengths_trunc DL ndist 30 hd2 hzD]; exact hdistL.1

/-- info: 'TranslatedDynamicPlan.plan_dynamic_block_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms plan_dynamic_block_ok

end TranslatedDynamicPlan
