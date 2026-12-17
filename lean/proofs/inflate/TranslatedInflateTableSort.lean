import TranslatedInflateTablePre

/-!
# The sorted symbols are the model's code sequence

The sort places the symbols of length `L` in a block of `c L` slots from
`offOf c L`, in symbol order. So the `i`-th sorted length is that of the block
holding `i`, `blk c i`, and the lengths `blk c` are what `Codes` asks of the
main loop's code sequence.
-/

open Wado Translated TranslatedInflateTable TranslatedInflateTableRun TranslatedInflateTablePre
open Zlib.Canonical (lft)

namespace TranslatedInflateTableSort

/-! ## Blocks -/

theorem offOf_succ (c : Nat → Nat) (L : Nat) (h : 1 ≤ L) : offOf c (L + 1) = offOf c L + c L := by
  simp only [offOf, show L ≠ 0 by omega, ↓reduceIte]

theorem offOf_one (c : Nat → Nat) : offOf c 1 = 0 := by simp [offOf]

theorem offOf_mono (c : Nat → Nat) : ∀ d L, offOf c L ≤ offOf c (L + d)
  | 0, _ => Nat.le_refl _
  | d + 1, L => by
    have ih := offOf_mono c d L
    have e : offOf c (L + d) ≤ offOf c (L + d + 1) := by simp only [offOf]; split <;> omega
    rw [show L + (d + 1) = L + d + 1 by omega]
    omega

theorem offOf_le (c : Nat → Nat) (a b : Nat) (h : a ≤ b) : offOf c a ≤ offOf c b := by
  have := offOf_mono c (b - a) a
  rwa [show a + (b - a) = b by omega] at this

/-- The blocks of lengths from 1 do not overlap. -/
theorem blk_unique (c : Nat → Nat) (i L L' : Nat)
    (h : offOf c L ≤ i ∧ i < offOf c (L + 1)) (h' : offOf c L' ≤ i ∧ i < offOf c (L' + 1)) : L = L' := by
  rcases Nat.lt_trichotomy L L' with hl | hl | hl
  · have := offOf_le c (L + 1) L' (by omega); omega
  · exact hl
  · have := offOf_le c (L' + 1) L (by omega); omega

/-- The block from `L` on that holds `i`, searching `f` more lengths. -/
def blkFrom (c : Nat → Nat) (i : Nat) : Nat → Nat → Nat
  | L, 0 => L
  | L, f + 1 => if i < offOf c (L + 1) then L else blkFrom c i (L + 1) f

/-- The length of the block that holds slot `i`. -/
def blk (c : Nat → Nat) (i : Nat) : Nat := blkFrom c i 1 14

theorem blkFrom_spec (c : Nat → Nat) (i : Nat) (hi : i < offOf c 16) :
    ∀ f L, 1 ≤ L → L + f = 15 → offOf c L ≤ i →
      1 ≤ blkFrom c i L f ∧ blkFrom c i L f ≤ 15 ∧ offOf c (blkFrom c i L f) ≤ i ∧ i < offOf c (blkFrom c i L f + 1)
  | 0, L, h1, hf, hL => by
    simp only [blkFrom]
    rw [show L = 15 by omega] at hL ⊢
    exact ⟨by omega, by omega, hL, hi⟩
  | f + 1, L, h1, hf, hL => by
    simp only [blkFrom]
    split
    · exact ⟨h1, by omega, hL, by assumption⟩
    · exact blkFrom_spec c i hi f (L + 1) (by omega) (by omega) (by omega)

theorem blk_spec (c : Nat → Nat) (i : Nat) (hi : i < offOf c 16) :
    1 ≤ blk c i ∧ blk c i ≤ 15 ∧ offOf c (blk c i) ≤ i ∧ i < offOf c (blk c i + 1) :=
  blkFrom_spec c i hi 14 1 (Nat.le_refl _) rfl (by rw [offOf_one]; omega)

theorem blk_eq (c : Nat → Nat) (i L : Nat) (hi : i < offOf c 16)
    (h : offOf c L ≤ i ∧ i < offOf c (L + 1)) : blk c i = L := by
  obtain ⟨b1, -, b2, b3⟩ := blk_spec c i hi
  exact blk_unique c i _ L ⟨b2, b3⟩ h

theorem blk_mono (c : Nat → Nat) (m : Nat) (hm : m = offOf c 16) : Mono (blk c) m := by
  intro i hi
  obtain ⟨-, -, a2, -⟩ := blk_spec c i (by omega)
  obtain ⟨b1, -, -, b3⟩ := blk_spec c (i + 1) (by omega)
  by_cases h : blk c (i + 1) < blk c i
  · have := offOf_le c (blk c (i + 1) + 1) (blk c i) (by omega); omega
  · omega

/-- What `rem` counts, where the lengths equal to `k` are those of an interval. -/
theorem rem_interval (l : Nat → Nat) (m k a b : Nat) (hb : b ≤ m)
    (hl : ∀ i, i < m → (l i = k ↔ a ≤ i ∧ i < b)) : ∀ d j, m = j + d → rem l m j k = b - max a j
  | 0, j, h => by rw [show j = m by omega, rem_end]; omega
  | d + 1, j, h => by
    rw [rem_succ l m j k (by omega), rem_interval l m k a b hb hl d (j + 1) (by omega)]
    have := hl j (by omega)
    by_cases e : l j = k
    · simp only [e, ↓reduceIte]; omega
    · simp only [e, ↓reduceIte]; omega

theorem blk_rem (c : Nat → Nat) (m : Nat) (hm : m = offOf c 16) (hc16 : ∀ k, 16 ≤ k → c k = 0) :
    ∀ k, 1 ≤ k → c k = rem (blk c) m 0 k := by
  intro k hk
  by_cases h16 : k ≤ 15
  · have hb : offOf c (k + 1) ≤ m := by rw [hm]; exact offOf_le c _ _ (by omega)
    rw [rem_interval (blk c) m k (offOf c k) (offOf c (k + 1)) hb
      (fun i hi => ⟨fun e => by obtain ⟨-, -, b2, b3⟩ := blk_spec c i (by omega); rw [e] at b2 b3; exact ⟨b2, b3⟩,
        fun h => blk_eq c i k (by omega) h⟩) m 0 (by omega), offOf_succ c k hk]
    omega
  · rw [hc16 k (by omega)]
    by_cases hr : 0 < rem (blk c) m 0 k
    · obtain ⟨j, -, hj, e⟩ := rem_pos (blk c) m k m 0 (by omega) hr
      have := (blk_spec c j (by omega)).2.1; omega
    · omega

/-- The longest length is the last block's. -/
theorem down_eq (c : Nat → Nat) (b : Nat) (hb1 : 1 ≤ b) (hcb : c b ≠ 0) :
    ∀ K, b ≤ K → (∀ L, b < L → L ≤ K → c L = 0) → down c K = b := by
  intro K
  induction K with
  | zero => intro h; omega
  | succ K ih =>
    intro hK hz
    by_cases e : b = K + 1
    · subst e; simp only [down, hcb, ne_eq, not_false_eq_true, ↓reduceIte]
    · simp only [down, hz (K + 1) (by omega) (Nat.le_refl _), ne_eq, not_true_eq_false, ↓reduceIte]
      exact ih (by omega) (fun L h1 h2 => hz L h1 (by omega))

/-- The shortest length is the first block's. -/
theorem up_eq (c : Nat → Nat) (mx b : Nat) (hb : b ≤ mx) (hcb : c b ≠ 0) :
    ∀ d j, b = j + d → (∀ L, j ≤ L → L < b → c L = 0) → up c mx j = b
  | 0, j, h, _ => by
    rw [up]
    simp only [show ¬ (j < mx ∧ c j = 0) by rw [← show b = j by omega]; omega, ↓reduceIte]
    omega
  | d + 1, j, h, hz => by
    rw [up]
    simp only [show j < mx ∧ c j = 0 from ⟨by omega, hz j (Nat.le_refl _) (by omega)⟩, and_self, ↓reduceIte]
    exact up_eq c mx b hb hcb d (j + 1) (by omega) (fun L h1 h2 => hz L (by omega) h2)

theorem blk_last (c : Nat → Nat) (m : Nat) (hm : m = offOf c 16) (hpos : 0 < m) :
    blk c (m - 1) = down c 15 := by
  obtain ⟨b1, b15, b2, b3⟩ := blk_spec c (m - 1) (by omega)
  rw [offOf_succ c _ b1] at b3
  refine (down_eq c _ b1 (by omega) 15 b15 (fun L h1 h2 => ?_)).symm
  have e1 := offOf_le c (blk c (m - 1) + 1) L (by omega)
  have e2 := offOf_le c (L + 1) 16 (by omega)
  rw [offOf_succ c _ b1] at e1
  rw [offOf_succ c _ (by omega)] at e2
  omega

theorem blk_first (c : Nat → Nat) (m : Nat) (hm : m = offOf c 16) (hpos : 0 < m) :
    up c (down c 15) 1 = blk c 0 := by
  obtain ⟨b1, -, b2, b3⟩ := blk_spec c 0 (by omega)
  rw [offOf_succ c _ b1] at b3
  have hmono := (blk_mono c m hm).le (m - 1) 0 (by omega)
  rw [Nat.zero_add, blk_last c m hm hpos] at hmono
  refine up_eq c _ _ hmono (by omega) (blk c 0 - 1) 1 (by omega) (fun L h1 h2 => ?_)
  have := offOf_le c (L + 1) (blk c 0) (by omega)
  rw [offOf_succ c _ h1] at this
  omega

/-- Counts the Kraft check accepts as complete, read as block lengths, are a
complete code sequence with the longest length last. -/
theorem blk_codes (c : Nat → Nat) (m : Nat) (hm : m = offOf c 16) (hpos : 0 < m)
    (hc16 : ∀ k, 16 ≤ k → c k = 0) (hok : ∀ D, D ≤ 15 → 0 ≤ lft c D) (hzero : lft c 15 = 0)
    (ent : Nat → Nat × Nat) (R ts : Nat) :
    Codes ⟨blk c, ent, down c 15, R, ts⟩ m ∧ seqCode (blk c) (m - 1) + 1 = 2 ^ down c 15 := by
  have hmono := blk_mono c m hm
  have h1 : ∀ i, i < m → 1 ≤ blk c i := fun i hi => (blk_spec c i (by omega)).1
  have h15 : ∀ i, i < m → blk c i ≤ 15 := fun i hi => (blk_spec c i (by omega)).2.1
  have hc := blk_rem c m hm hc16
  have hlast := blk_last c m hm hpos
  refine ⟨⟨hpos, hmono, h1 0 hpos, hlast, fits_of_kraft hmono c h1 h15 hc hok⟩, ?_⟩
  rw [← hlast]
  exact full_of_kraft hmono hpos c h1 hc (h15 _ (by omega)) hzero

/-! ## The sort -/

theorem cntOf_mono (la : Array UInt16) (lo k : Nat) : ∀ d i, cntOf la lo i k ≤ cntOf la lo (i + d) k
  | 0, _ => Nat.le_refl _
  | d + 1, i => by
    have := cntOf_mono la lo k d i
    rw [show i + (d + 1) = i + d + 1 by omega, cntOf_succ]
    split <;> omega

theorem cntOf_lt (la : Array UInt16) (lo s n : Nat) (hs : s < n) :
    cntOf la lo s la[lo + s]!.toNat < cntOf la lo n la[lo + s]!.toNat := by
  have := cntOf_mono la lo la[lo + s]!.toNat (n - (s + 1)) (s + 1)
  rw [show s + 1 + (n - (s + 1)) = n by omega, cntOf_succ] at this
  simp only [↓reduceIte] at this
  omega

theorem cntOf_hit (la : Array UInt16) (lo L r : Nat) :
    ∀ n, r < cntOf la lo n L → ∃ s, s < n ∧ la[lo + s]!.toNat = L ∧ cntOf la lo s L = r
  | 0, h => by simp [cntOf] at h
  | n + 1, h => by
    rw [cntOf_succ] at h
    by_cases hr : r < cntOf la lo n L
    · obtain ⟨s, h1, h2, h3⟩ := cntOf_hit la lo L r n hr
      exact ⟨s, by omega, h2, h3⟩
    · by_cases e : la[lo + n]!.toNat = L
      · simp only [e, ↓reduceIte] at h
        exact ⟨n, by omega, e, by omega⟩
      · simp only [e, ↓reduceIte] at h; omega

theorem offOf_cnt_succ (la : Array UInt16) (lo n : Nat) : ∀ K, offOf (cntOf la lo (n + 1)) K =
    offOf (cntOf la lo n) K + if 1 ≤ la[lo + n]!.toNat ∧ la[lo + n]!.toNat < K then 1 else 0
  | 0 => by simp [offOf]
  | K + 1 => by
    have ih := offOf_cnt_succ la lo n K
    simp only [offOf, ih, cntOf_succ]
    by_cases hK : K = 0
    · subst hK; simp; omega
    · simp only [hK, ↓reduceIte]
      by_cases e : la[lo + n]!.toNat = K
      · simp only [e, ↓reduceIte, Nat.lt_irrefl, and_false, Nat.lt_succ_self, and_true]
        split <;> omega
      · simp only [e, ↓reduceIte]
        split <;> split <;> omega

/-- The sorted symbols are among the `n` the sort reads. -/
theorem offOf_cnt_le (la : Array UInt16) (lo : Nat) : ∀ n K, offOf (cntOf la lo n) K ≤ n
  | 0, K => by
    have : ∀ K, offOf (cntOf la lo 0) K = 0 := by
      intro K
      induction K with
      | zero => rfl
      | succ K ih => simp [offOf, ih, cntOf]
    rw [this]; exact Nat.le_refl _
  | n + 1, K => by
    rw [offOf_cnt_succ]
    have := offOf_cnt_le la lo n K
    split <;> omega

/-- Where the sort places symbol `s`. -/
def pos (la : Array UInt16) (lo n s : Nat) : Nat :=
  offOf (cntOf la lo n) la[lo + s]!.toNat + cntOf la lo s la[lo + s]!.toNat

theorem pos_block (la : Array UInt16) (lo n s : Nat) (hs : s < n) (h1 : 1 ≤ la[lo + s]!.toNat) :
    offOf (cntOf la lo n) la[lo + s]!.toNat ≤ pos la lo n s ∧
      pos la lo n s < offOf (cntOf la lo n) (la[lo + s]!.toNat + 1) := by
  have := cntOf_lt la lo s n hs
  rw [offOf_succ _ _ h1]
  simp only [pos]
  omega

theorem pos_ne (la : Array UInt16) (lo n s t : Nat) (hst : s < t) (ht : t < n)
    (hs1 : 1 ≤ la[lo + s]!.toNat) (ht1 : 1 ≤ la[lo + t]!.toNat) : pos la lo n s ≠ pos la lo n t := by
  intro e
  have bs := pos_block la lo n s (by omega) hs1
  have bt := pos_block la lo n t ht ht1
  have hL := blk_unique _ (pos la lo n s) _ _ bs (e ▸ bt)
  have := cntOf_lt la lo s t hst
  simp only [pos, hL] at e
  rw [hL] at this
  omega

theorem get_set! (a : Array UInt16) (i j : Nat) (v : UInt16) (hj : j < a.size) :
    (a.set! i v)[j]! = if i = j then v else a[j]! := by
  simp only [Array.set!]
  rw [getElem!_pos _ _ (by simpa using hj), Array.getElem_setIfInBounds hj, getElem!_pos a j hj]

/-- A symbol keeps the slot the sort put it in. -/
theorem workArr_pos (la wa0 : Array UInt16) (lo n s : Nat)
    (hs1 : 1 ≤ la[lo + s]!.toNat) (hn : pos la lo n s < wa0.size) :
    ∀ j, s < j → j ≤ n → (workArr la lo (cntOf la lo n) wa0 j)[pos la lo n s]! = UInt16.ofNat s := by
  intro j
  induction j with
  | zero => intro h; omega
  | succ j ih =>
    intro hj hjn
    have hsz : pos la lo n s < (workArr la lo (cntOf la lo n) wa0 j).size := by rw [workArr_size]; exact hn
    by_cases e : s = j
    · subst e
      simp only [workArr, show la[lo + s]!.toNat ≠ 0 by omega, ↓reduceIte]
      rw [get_set! _ _ _ _ hsz]
      simp [pos]
    · simp only [workArr]
      split
      · exact ih (by omega) (by omega)
      · rw [get_set! _ _ _ _ hsz]
        have hne := pos_ne la lo n s j (by omega) (by omega) hs1 (by omega)
        simp only [pos] at hne ⊢
        simp only [Ne.symm hne, ↓reduceIte]
        exact ih (by omega) (by omega)

/-- The `i`-th sorted symbol has the length of the block holding `i`, and as
many smaller symbols of that length come before it as `i` is into the block. -/
theorem sorted_rank (la wa0 : Array UInt16) (lo n i : Nat) (hn : n < 2 ^ 16)
    (hi : i < offOf (cntOf la lo n) 16) (hw : offOf (cntOf la lo n) 16 ≤ wa0.size) :
    (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat < n ∧
      la[lo + (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat]!.toNat = blk (cntOf la lo n) i ∧
      cntOf la lo (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat (blk (cntOf la lo n) i) =
        i - offOf (cntOf la lo n) (blk (cntOf la lo n) i) := by
  obtain ⟨b1, -, b2, b3⟩ := blk_spec _ i hi
  rw [offOf_succ _ _ b1] at b3
  obtain ⟨s, hs, hL, hr⟩ := cntOf_hit la lo (blk (cntOf la lo n) i) (i - offOf (cntOf la lo n) (blk (cntOf la lo n) i))
    n (by omega)
  have hp : pos la lo n s = i := by simp only [pos, hL, hr]; omega
  have := workArr_pos la wa0 lo n s (by omega) (by omega) n hs (Nat.le_refl _)
  rw [hp] at this
  rw [this, UInt16.toNat_ofNat', Nat.mod_eq_of_lt (by omega)]
  exact ⟨hs, hL, hr⟩

theorem sorted_at (la wa0 : Array UInt16) (lo n i : Nat) (hn : n < 2 ^ 16)
    (hi : i < offOf (cntOf la lo n) 16) (hw : offOf (cntOf la lo n) 16 ≤ wa0.size) :
    (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat < n ∧
      la[lo + (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat]!.toNat = blk (cntOf la lo n) i :=
  (sorted_rank la wa0 lo n i hn hi hw).imp_right And.left

end TranslatedInflateTableSort
