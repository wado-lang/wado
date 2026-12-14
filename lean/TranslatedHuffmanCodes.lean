import TranslatedHuffmanLengths

/-!
# `gen_huffman_codes` assigns the codes of section 3.2.2
-/

open Wado Translated Zlib Canonical Encode TranslatedStep TranslatedMatcher TranslatedHuffman TranslatedHuffmanTree
  TranslatedHuffmanLimit TranslatedHuffmanBuild TranslatedBitWriter

namespace TranslatedHuffmanCodes

theorem lens_get (l : Lens) (L : Nat → Nat) (S : Nat) (h : LensHold l L S) (x : Nat) (hx : x < S) (F : Nat)
    (H : Mem → Prop) :
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat x)) (L x).toUInt8 H := by
  have hs := h.small
  have hz := h.size
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», h.used, i32_lit, i32_lt, i32_le,
    Nat.zero_le, hx, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos l.repr x (by omega), ← h.get x hx, getElem!_pos l.repr x (by omega)]
  exact Yields.pure _ _ _

/-- The lengths as the spec's decoder takes them. -/
def lensArr (L : Nat → Nat) (S : Nat) : Array Nat := ((List.range S).map L).toArray

theorem lensArr_get (L : Nat → Nat) (S x : Nat) (hx : x < S) : (lensArr L S)[x]! = L x := by
  rw [getElem!_pos _ x (by simpa [lensArr] using hx)]
  simp [lensArr]

theorem lensArr_size (L : Nat → Nat) (S : Nat) : (lensArr L S).size = S := by simp [lensArr]

theorem filter_range_length (p : Nat → Bool) (n : Nat) :
    ((List.range n).filter p).length = sumTo (fun x => if p x then 1 else 0) n := by
  induction n with
  | zero => rfl
  | succ n ih =>
    simp only [List.range_succ, List.filter_append, List.length_append, ih, sumTo]
    by_cases h : p n <;> simp [h]

/-- How many of the first `n` symbols the lengths give length `l`, read off the array. -/
theorem count_lensArr (L : Nat → Nat) (S n l : Nat) (hn : n ≤ S) :
    ((List.range n).filter ((lensArr L S)[·]! == l)).length = countOf L n l := by
  rw [filter_range_length, countOf]
  exact sumTo_congr _ _ n (fun x hx => by simp [lensArr_get L S x (by omega)])

theorem blCount_lensArr (L : Nat → Nat) (S l : Nat) (hl : 1 ≤ l) :
    blCount (lensArr L S) l = countOf L S l := by
  simp only [blCount, show l ≠ 0 by omega, ↓reduceIte, withLength, lensArr_size]
  exact count_lensArr L S S l (Nat.le_refl _)

theorem code_lensArr (L : Nat → Nat) (S s : Nat) (hs : s < S) :
    code (lensArr L S) s = firstCode (blCount (lensArr L S)) (L s) + countOf L s (L s) := by
  simp only [code, nextCode, lensArr_get L S s hs]
  rw [count_lensArr L S s (L s) (by omega)]

/-- Lengths `Huffman.check` does not call oversubscribed leave room for each
length's codes after the shorter ones'. -/
theorem code_room (lengths : Array Nat) (hleft : 0 ≤ (Huffman.ofLengths lengths).left) (l : Nat)
    (hl : l ≤ maxBits) : firstCode (blCount lengths) l + blCount lengths l ≤ 2 ^ l := by
  rw [Huffman.left, left_foldl _ (blCount lengths) (fun l _ hl => count_ofLengths lengths l hl) maxBits
    (Nat.le_refl _)] at hleft
  have hlft : 0 ≤ lft (blCount lengths) l := by
    by_cases hneg : lft (blCount lengths) l < 0
    · have := lft_neg _ l hneg (maxBits - l)
      rw [show l + (maxBits - l) = maxBits by omega] at this
      omega
    · omega
  rw [lft_blCount lengths _ (fun _ _ => rfl)] at hlft
  have : ((2 ^ l : Nat) : Int) = (2 : Int) ^ l := by simp
  omega

/-- The Kraft sum of lengths up to `m`, a length of 0 counting for nothing,
summed length by length. -/
theorem kraft_counts (L : Nat → Nat) (m : Nat) :
    ∀ n, (∀ p, p < n → L p ≤ m) →
      sumTo (fun p => if 1 ≤ L p then 2 ^ (m - L p) else 0) n = kraftTo (countOf L n) m m := by
  intro n
  induction n with
  | zero =>
    intro _
    rw [kraftTo, sumTo_congr _ (fun _ => 0) m (fun j _ => by simp [countOf, sumTo]), sumTo_zero]
    rfl
  | succ n ih =>
    intro hL
    rw [sumTo, ih (fun p hp => hL p (by omega))]
    have hn := hL n (by omega)
    have hsplit : kraftTo (countOf L (n + 1)) m m =
        kraftTo (countOf L n) m m + sumTo (fun j => if L n = j + 1 then 2 ^ (m - (j + 1)) else 0) m := by
      rw [kraftTo, kraftTo, ← sumTo_add]
      apply sumTo_congr
      intro j _
      simp only [countOf, sumTo]
      split <;> simp [Nat.add_mul]
    rw [hsplit]
    by_cases h1 : 1 ≤ L n
    · rw [sumTo_congr _ (fun j => if j = L n - 1 then 2 ^ (m - L n) else 0) m (fun j _ => by
        by_cases e : j = L n - 1
        · simp only [eq_true e, eq_true (show L n = j + 1 by omega), ↓reduceIte,
            show m - L n = m - (j + 1) by omega]
        · simp only [e, ↓reduceIte, show L n ≠ j + 1 by omega]),
        sumTo_single (L n - 1) _ m (by omega)]
      simp [h1]
    · rw [sumTo_congr _ (fun _ => 0) m (fun j _ => by simp only [show L n ≠ j + 1 by omega, ↓reduceIte]),
        sumTo_zero]
      simp [h1]

/-- What `Huffman.left` folds, as a closed form: the bit strings of length `k`
the codes up to `k` bits leave free. -/
theorem lft_kraft (c : Nat → Nat) : ∀ k, lft c k + kraftTo c k k = (2 ^ k : Nat)
  | 0 => by simp [lft, kraftTo, sumTo]
  | k + 1 => by
    have ih := lft_kraft c k
    have hk : kraftTo c (k + 1) (k + 1) = 2 * kraftTo c k k + c (k + 1) := by
      rw [kraftTo, sumTo, kraftTo, ← sumTo_mul]
      simp only [Nat.sub_self, Nat.pow_zero, Nat.mul_one]
      congr 1
      apply sumTo_congr
      intro j hj
      rw [show k + 1 - (j + 1) = k - (j + 1) + 1 by omega, Nat.pow_succ]
      rw [Nat.mul_comm 2, Nat.mul_assoc]
    rw [lft, hk, Nat.pow_succ]
    omega

/-- Lengths whose Kraft sum is exactly 1 leave no bit string free: `Huffman.check`
accepts them as a complete code. -/
theorem kraft_left (L : Nat → Nat) (S m : Nat) (hLm : ∀ x, x < S → L x ≤ m) (hm : m ≤ 15)
    (hK : sumTo (fun x => if 1 ≤ L x then 2 ^ (m - L x) else 0) S = 2 ^ m) :
    (Huffman.ofLengths (lensArr L S)).left = 0 := by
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
  rw [hK, ← Nat.pow_add, show 15 - m + m = 15 by omega, h15] at hsc
  have := lft_kraft (countOf L S) 15
  rw [hsc] at this
  rw [show maxBits = 15 from rfl]
  omega

abbrev Table := «core:prelude/list.wado/List<u32>»

/-- `l` holds the `M` numbers `v`, each below `2^32`. -/
structure U32Hold (l : Table) (v : Nat → Nat) (M : Nat) : Prop where
  used : l.used = Int32.ofNat M
  size : l.repr.size = M
  small : M < 2 ^ 30
  get : ∀ x, x < M → l.repr[x]! = UInt32.ofNat (v x)

theorem u32_get (l : Table) (v : Nat → Nat) (M : Nat) (h : U32Hold l v M) (x : Nat) (hx : x < M) (F : Nat)
    (H : Mem → Prop) :
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat x)) (UInt32.ofNat (v x)) H := by
  obtain ⟨repr, used⟩ := l
  obtain ⟨hu, hz, hs, hg⟩ := h
  simp only at hu hz hg; subst hu
  rw [← hg x hx]
  exact TranslatedCrc32.get_yields repr M hz (by omega) x F hx H

theorem u32_set (l : Table) (v : Nat → Nat) (M : Nat) (h : U32Hold l v M) (x : Nat) (hx : x < M) (w : Nat)
    (F : Nat) (H : Mem → Prop) :
    ∃ l', Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
      l (Int32.ofNat x) (UInt32.ofNat w)) ((), l') H ∧ U32Hold l' (upd v x w) M := by
  obtain ⟨repr, used⟩ := l
  obtain ⟨hu, hz, hs, hg⟩ := h
  simp only at hu hz hg; subst hu
  refine ⟨_, TranslatedCrc32.set_yields repr M hz (by omega) x F hx _ H, rfl, by simp [hz], hs, fun y hy => ?_⟩
  simp only [Array.set!_eq_setIfInBounds]
  rw [getElem!_pos _ y (by simp; omega), Array.getElem_setIfInBounds (by omega)]
  by_cases e : x = y
  · subst e; simp [upd]
  · simp only [e, ↓reduceIte, upd, show y ≠ x from fun h => e h.symm]
    rw [← getElem!_pos repr y (by omega)]; exact hg y hy

theorem u32_filled (M : Nat) (hM : M < 2 ^ 30) (F : Nat) (H : Mem → Prop) :
    ∃ l, Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u32>::filled» (Int32.ofNat M) 0) l H ∧
      U32Hold l (fun _ => 0) M :=
  ⟨_, TranslatedCrc32.filled_yields M F (by omega) H, rfl, by simp, hM, fun x hx => by simp [hx]⟩

theorem U32Hold.congr {l : Table} {v v' : Nat → Nat} {M : Nat} (h : U32Hold l v M)
    (he : ∀ x, x < M → v x = v' x) : U32Hold l v' M :=
  ⟨h.used, h.size, h.small, fun x hx => by rw [← he x hx]; exact h.get x hx⟩

theorem _root_.TranslatedHuffmanTree.IntsHold.congr {l : Ints} {v v' : Nat → Int32} {M : Nat} (h : IntsHold l v M)
    (he : ∀ x, x < M → v x = v' x) : IntsHold l v' M :=
  ⟨h.used, h.size, h.small, fun x hx => by rw [← he x hx]; exact h.get x hx⟩

theorem cast_lens (n : Nat) (h : n < 256) : n.toUInt8.toNat = n := by
  simp [Nat.toUInt8, Nat.mod_eq_of_lt h]

/-- What `gen_huffman_codes` stores for symbol `x`: its code, reversed and
packed with its length by `enc_pack`, or 0 for a symbol without one. -/
def treeCode (L : Nat → Nat) (S x : Nat) : Int32 :=
  if L x = 0 then 0 else Int32.ofNat (bitsVal (msbBits (code (lensArr L S) x) (L x)) + 65536 * L x)

/-- `gen_huffman_codes` over lengths up to `m` that `Huffman.check` does not
call oversubscribed stores each symbol's code of section 3.2.2 (`treeCode`). -/
theorem gen_huffman_codes_ok (ll : Lens) (L : Nat → Nat) (S m : Nat) (hl : LensHold ll L S)
    (hLm : ∀ x, x < S → L x ≤ m) (hm1 : 1 ≤ m) (hm : m ≤ 15) (hS : S < 2 ^ 28)
    (hleft : 0 ≤ (Huffman.ofLengths (lensArr L S)).left) (F : Nat) (hF : S + m + 40 < F) (H : Mem → Prop) :
    ∃ tl, Yields F («core:zlib/gen_huffman_codes» ll (Int32.ofNat S) (Int32.ofNat m)) tl H ∧
      IntsHold tl (treeCode L S) S := by
  let bc := blCount (lensArr L S)
  have hroom : ∀ l, l ≤ m → firstCode bc l + bc l ≤ 2 ^ l := fun l hl =>
    code_room _ hleft l (by simp only [maxBits]; omega)
  have hbc : ∀ l, 1 ≤ l → bc l = countOf L S l := fun l hl => blCount_lensArr L S l hl
  have hp15 : ∀ l, l ≤ m → 2 ^ l ≤ 2 ^ 15 := fun l hl => Nat.pow_le_pow_right (by omega) (by omega)
  suffices hs : ∃ tl, IntsHold tl (treeCode L S) S ∧
      Yields F («core:zlib/gen_huffman_codes» ll (Int32.ofNat S) (Int32.ofNat m)) tl H by
    obtain ⟨tl, h1, h2⟩ := hs; exact ⟨tl, h2, h1⟩
  have hm1' : Int32.ofNat m + 1 = Int32.ofNat (m + 1) := by simp only [i32_lit, i32_add]
  obtain ⟨cl0, hcl0, h0⟩ := ints_filled (m + 1) (by omega) 0
  simp only [«core:zlib/gen_huffman_codes», hm1', hcl0, pure_bind]
  -- Count the lengths.
  let I1 : Ints × Int32 → Prop := fun s => ∃ i, s.2 = Int32.ofNat i ∧ i ≤ S ∧ Counts s.1 (countOf L i) m
  let μ1 : Ints × Int32 → Nat := fun s => S - s.2.toBitVec.toNat
  let Q1 : Nat × (Ints × Int32) → Prop := fun r => Counts r.2.1 (countOf L S) m
  refine loop_bind_measure (cl0, Int32.ofNat 0) _ _ I1 μ1 Q1 F ?_
    ⟨0, rfl, Nat.zero_le _, h0⟩
    (by show S - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
  · rintro ⟨bl, i'⟩ ⟨i, hi', hi, hbl⟩
    simp only at hi'; subst hi'
    by_cases hiS : i < S
    · have hLi := hLm i hiS
      have hcnt := countOf_le L i (L i)
      obtain ⟨eset, hbl'⟩ := counts_put bl _ m hbl (L i) hLi (countOf L i (L i) + 1)
      rw [countOf_succ L i] at hbl'
      refine ⟨.next (_, Int32.ofNat (i + 1)), Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega, hbl'⟩, ?_⟩, ?_⟩
      · simp only [μ1]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
      · simp only [i32_lt i S (by omega) (by omega), hiS, decide_true, Bool.not_true, Bool.false_eq_true,
          ↓reduceIte]
        refine Yields.bind (lens_get ll L S hl i hiS F H) ?_
        simp only [TranslatedInflateCopy.cast_u8_i32, cast_lens (L i) (by omega),
          ints_get bl _ (m + 1) hbl (L i) (by omega), pure_bind, i32_lit, i32_add, eset]
        exact Yields.pure _ _ _
    · have hiS' : i = S := by omega
      subst hiS'
      refine ⟨.done 0 (bl, Int32.ofNat i), Or.inr ⟨0, _, rfl, hbl⟩, ?_⟩
      simp only [i32_lt i i (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _
  · rintro ⟨e', bl, i'⟩ hbl
    -- The smallest code of each length.
    obtain ⟨nc0, hync0, hnc0⟩ := u32_filled (m + 1) (by omega) F H
    refine bind_ex hync0 ?_
    obtain ⟨eset0, hbl0⟩ := counts_put bl _ m hbl 0 (Nat.zero_le _) 0
    have hc2 : ∀ l, upd (countOf L S) 0 0 l = bc l := fun l => by
      by_cases e : l = 0
      · subst e; simp [upd, bc, blCount]
      · simp only [upd, e, ↓reduceIte]; exact (hbc l (by omega)).symm
    simp only [i32_lit, eset0, pure_bind]
    let I2 : Table × UInt32 × Int32 → Prop := fun s => ∃ b, s.2.2 = Int32.ofNat b ∧ 1 ≤ b ∧ b ≤ m + 1 ∧
      s.2.1 = UInt32.ofNat (firstCode bc (b - 1)) ∧
      U32Hold s.1 (fun l => if 1 ≤ l ∧ l < b then firstCode bc l else 0) (m + 1)
    let μ2 : Table × UInt32 × Int32 → Nat := fun s => m + 1 - s.2.2.toBitVec.toNat
    let Q2 : Nat × (Table × UInt32 × Int32) → Prop := fun r =>
      U32Hold r.2.1 (fun l => if 1 ≤ l ∧ l ≤ m then firstCode bc l + countOf L 0 l else 0) (m + 1)
    refine loop_bind_measure (nc0, UInt32.ofNat 0, Int32.ofNat 1) _ _ I2 μ2 Q2 F ?_
      ⟨1, rfl, Nat.le_refl _, by omega, rfl, hnc0.congr fun l _ => by simp; omega⟩
      (by show m + 1 - (Int32.ofNat 1).toBitVec.toNat < F; rw [toNat_ofNat 1 (by omega)]; omega) _ ?_
    · rintro ⟨nc, cd, bt⟩ ⟨b, hbt, hb1, hbm, hcd, hnc⟩
      simp only at hbt hcd; subst hbt hcd
      by_cases hbm' : b ≤ m
      · have hr := hroom (b - 1) (by omega)
        have hp := hp15 (b - 1) (by omega)
        have hfc : firstCode bc b = (firstCode bc (b - 1) + bc (b - 1)) * 2 := by
          rw [show b = b - 1 + 1 by omega, firstCode]; simp
        obtain ⟨nc', eset, hnc'⟩ := u32_set nc _ (m + 1) hnc b (by omega) (firstCode bc b) F H
        refine ⟨.next (nc', UInt32.ofNat (firstCode bc b), Int32.ofNat (b + 1)),
          Or.inl ⟨_, rfl, ⟨b + 1, rfl, by omega, by omega, by simp, hnc'.congr fun l _ => ?_⟩, ?_⟩, ?_⟩
        · by_cases e : l = b
          · subst e; simp [upd]; omega
          · simp only [upd, e, ↓reduceIte]
            by_cases h : 1 ≤ l ∧ l < b
            · simp [h, show 1 ≤ l ∧ l < b + 1 by omega]
            · simp [h, show ¬ (1 ≤ l ∧ l < b + 1) by omega]
        · simp only [μ2]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · simp only [i32_le b m (by omega) (by omega), hbm', decide_true, Bool.not_true, Bool.false_eq_true,
            ↓reduceIte, i32_sub b 1 hb1, ints_get _ _ (m + 1) hbl0 (b - 1) (by omega), hc2,
            pure_bind, cast_i32_u32 (bc (b - 1)) (by omega), u32_add, u32_lit, u32_shl _ 1 (by omega),
            i32_add]
          rw [show (firstCode bc (b - 1) + bc (b - 1)) * 2 ^ 1 = firstCode bc b by rw [hfc]]
          refine Yields.bind eset ?_
          exact Yields.pure _ _ _
      · have hbe : b = m + 1 := by omega
        subst hbe
        refine ⟨.done 0 _, Or.inr ⟨0, _, rfl, hnc.congr fun l _ => ?_⟩, ?_⟩
        · by_cases h : 1 ≤ l ∧ l ≤ m
          · simp [h, show 1 ≤ l ∧ l < m + 1 by omega, countOf, sumTo]
          · simp [h, show ¬ (1 ≤ l ∧ l < m + 1) by omega]
        · simp only [i32_le (m + 1) m (by omega) (by omega), hbm', decide_false, Bool.not_false, ↓reduceIte]
          exact Yields.pure _ _ _
    · rintro ⟨e'', nc, cd, bt⟩ hnc
      -- Hand each symbol the next code of its length.
      obtain ⟨tl0, htl0, ht0⟩ := ints_filled S (by omega) (Int32.ofNat 0)
      simp only [htl0, pure_bind]
      let I3 : Table × Ints × Int32 → Prop := fun s => ∃ i, s.2.2 = Int32.ofNat i ∧ i ≤ S ∧
        U32Hold s.1 (fun l => if 1 ≤ l ∧ l ≤ m then firstCode bc l + countOf L i l else 0) (m + 1) ∧
        IntsHold s.2.1 (fun x => if x < i then treeCode L S x else 0) S
      let μ3 : Table × Ints × Int32 → Nat := fun s => S - s.2.2.toBitVec.toNat
      let Q3 : Nat × (Table × Ints × Int32) → Prop := fun r => IntsHold r.2.2.1 (treeCode L S) S
      refine loop_bind_measure (nc, tl0, Int32.ofNat 0) _ _ I3 μ3 Q3 F ?_
        ⟨0, rfl, Nat.zero_le _, hnc, ht0.congr fun x _ => by simp⟩
        (by show S - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
      · rintro ⟨nc, tl, i'⟩ ⟨i, hi', hi, hnc, htl⟩
        simp only at hi'; subst hi'
        by_cases hiS : i < S
        · have hLi := hLm i hiS
          have hmeas : S - (i + 1) < S - i := by omega
          simp only [i32_lt i S (by omega) (by omega), hiS, decide_true, Bool.not_true, Bool.false_eq_true,
            ↓reduceIte]
          have hget : ∀ (k : UInt8 → M (Step (Table × Ints × Int32))) st,
              Yields F (k (L i).toUInt8) st H → Yields F (_ >>= k) st H := fun k st hk =>
            Yields.bind (lens_get ll L S hl i hiS F H) hk
          by_cases hL0 : L i = 0
          · have hcnt : ∀ l, 1 ≤ l → countOf L (i + 1) l = countOf L i l := fun l hl => by
              simp only [countOf, sumTo, show L i ≠ l by omega, ↓reduceIte, Nat.add_zero]
            refine ⟨.next (nc, tl, Int32.ofNat (i + 1)), Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega,
              hnc.congr fun l _ => ?_, htl.congr fun x _ => ?_⟩, ?_⟩, ?_⟩
            · by_cases h : 1 ≤ l ∧ l ≤ m
              · simp [h, hcnt l h.1]
              · simp [h]
            · by_cases e : x = i
              · subst e; simp [treeCode, hL0]
              · by_cases h : x < i
                · simp [h, show x < i + 1 by omega]
                · simp [h, show ¬ x < i + 1 by omega]
            · simp only [μ3]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
            · refine hget _ _ ?_
              simp only [TranslatedInflateCopy.cast_u8_i32, bne, hL0, i32_add]
              exact Yields.pure _ _ _
          · have hL1 : 1 ≤ L i := by omega
            have hcode := code_lensArr L S i hiS
            have hfit := code_fits (lensArr L S) hleft i (by rw [lensArr_size]; exact hiS)
              (by rw [lensArr_get L S i hiS]; exact hL1) (by rw [lensArr_get L S i hiS]; simp only [maxBits]; omega)
            rw [lensArr_get L S i hiS] at hfit
            have hpL := hp15 (L i) hLi
            have hcS : countOf L (i + 1) (L i) ≤ countOf L S (L i) :=
              sumTo_prefix _ _ _ (by omega)
            have hr := hroom (L i) hLi
            rw [hbc (L i) hL1] at hr
            have hcs := countOf_succ L i
            have hci : countOf L (i + 1) (L i) = countOf L i (L i) + 1 := by
              rw [← hcs]; simp [upd]
            have hv : bitsVal (msbBits (code (lensArr L S) i) (L i)) < 2 ^ L i := by
              simpa only [msbBits_length] using bitsVal_lt (msbBits (code (lensArr L S) i) (L i))
            obtain ⟨set1, ht1⟩ := ints_set tl _ S htl i hiS (treeCode L S i)
              (fun x => if x < i + 1 then treeCode L S x else 0) (fun y _ => by
                by_cases e : y = i
                · subst e; simp
                · by_cases h : y < i
                  · simp [h, e, show y < i + 1 by omega]
                  · simp [h, e, show ¬ y < i + 1 by omega])
            obtain ⟨nc', set2, hnc'⟩ := u32_set nc _ (m + 1) hnc (L i) (by omega)
              (firstCode bc (L i) + countOf L i (L i) + 1) F H
            refine ⟨.next (nc', _, Int32.ofNat (i + 1)), Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega,
              hnc'.congr fun l _ => ?_, ht1⟩, ?_⟩, ?_⟩
            · by_cases e : l = L i
              · subst e; simp [upd, hL1, hLi, hci]; omega
              · simp only [upd, e, ↓reduceIte]
                by_cases h : 1 ≤ l ∧ l ≤ m
                · rw [← hcs]; simp [h, upd, e]
                · simp [h]
            · simp only [μ3]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
            · refine hget _ _ ?_
              simp only [TranslatedInflateCopy.cast_u8_i32, cast_lens (L i) (by omega), bne,
                i32_beq (L i) 0 (by omega) (by omega), hL0, decide_false, Bool.not_false, ↓reduceIte]
              refine Yields.bind (u32_get nc _ (m + 1) hnc (L i) (by omega) F H) ?_
              simp only [hL1, hLi, and_self, ↓reduceIte]
              rw [show firstCode bc (L i) + countOf L i (L i) = code (lensArr L S) i from hcode.symm]
              refine Yields.bind ((bi_reverse_ok F (by omega) (code (lensArr L S) i) (L i) (by omega) hL1
                (by omega)).mono fun _ _ => trivial) ?_
              rw [cast_u32_i32]
              refine Yields.bind ((enc_pack_ok F (bitsVal (msbBits (code (lensArr L S) i) (L i))) (L i) (by omega)
                (by omega)).mono fun _ _ => trivial) ?_
              rw [show Int32.ofNat (bitsVal (msbBits (code (lensArr L S) i) (L i)) + 65536 * L i) =
                treeCode L S i by simp [treeCode, hL0], set1, pure_bind]
              refine Yields.bind (u32_get nc _ (m + 1) hnc (L i) (by omega) F H) ?_
              simp only [hL1, hLi, and_self, ↓reduceIte, u32_lit, u32_add]
              refine Yields.bind set2 ?_
              simp only [i32_add]
              exact Yields.pure _ _ _
        · have hiS' : i = S := by omega
          subst hiS'
          refine ⟨.done 0 _, Or.inr ⟨0, _, rfl, htl.congr fun x hx => by simp [hx]⟩, ?_⟩
          simp only [i32_lt i i (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
          exact Yields.pure _ _ _
      · rintro ⟨e3, nc, tl, i'⟩ htl
        exact ⟨tl, htl, Yields.pure _ _ _⟩

/-- info: 'TranslatedHuffmanCodes.gen_huffman_codes_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms gen_huffman_codes_ok
/-- info: 'TranslatedHuffmanCodes.kraft_left' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms kraft_left

end TranslatedHuffmanCodes
