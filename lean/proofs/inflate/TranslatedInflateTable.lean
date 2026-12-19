import TranslatedInflateBits

/-!
# A model of `inflate_table`'s main loop holds each canonical code's entry where its bits index

A Huffman code is read most significant bit first (RFC 1951 section 3.1.1),
and the bit buffer holds the first bit read in its least significant bit, so
the table is indexed by a code with its bits reversed: `rev`. `inflate_table`
walks the codes in canonical order and keeps the next one reversed in `huff`,
which it steps with `bincr`, an increment that carries from the most
significant bit down.
-/

open Wado Translated Zlib.Canonical TranslatedInflateBits

namespace TranslatedInflateTable

/-! ## Reversed codes -/

/-- The low `k` bits of `c`, in reverse order. -/
def rev : Nat → Nat → Nat
  | 0, _ => 0
  | k + 1, c => rev k (c / 2) + c % 2 * 2 ^ k

theorem rev_lt : ∀ k c, rev k c < 2 ^ k
  | 0, _ => by simp [rev]
  | k + 1, c => by
    have := rev_lt k (c / 2)
    have : c % 2 * 2 ^ k ≤ 1 * 2 ^ k := Nat.mul_le_mul_right _ (by omega)
    rw [rev, Nat.pow_succ]; omega

/-- A code shifted to a longer length, as section 3.2.2's step 2 does, reverses
to the same index. -/
theorem rev_shift : ∀ d k c, rev (k + d) (c * 2 ^ d) = rev k c
  | 0, k, c => by simp
  | d + 1, k, c => by
    rw [← Nat.add_assoc, rev, Nat.pow_succ, ← Nat.mul_assoc, Nat.mul_div_cancel _ (by decide),
      Nat.mul_mod_left, Nat.zero_mul, Nat.add_zero, rev_shift d k c]

/-- The reversed code's low `r` bits are its first `r` bits, reversed. -/
theorem rev_low : ∀ d r c, rev (r + d) c % 2 ^ r = rev r (c / 2 ^ d)
  | 0, r, c => by simp [Nat.mod_eq_of_lt (rev_lt r c)]
  | d + 1, r, c => by
    rw [← Nat.add_assoc, rev, Nat.pow_add, Nat.mul_comm (2 ^ r), ← Nat.mul_assoc, Nat.add_mul_mod_self_right,
      rev_low d r (c / 2), Nat.div_div_eq_div_mul, ← Nat.pow_succ']

/-- The first bit of a code is the last of its reversal. -/
theorem rev_succ' : ∀ k c, rev (k + 1) c = 2 * rev k (c % 2 ^ k) + c / 2 ^ k % 2
  | 0, c => by simp [rev]
  | k + 1, c => by
    have h1 : c % 2 ^ (k + 1) / 2 = c / 2 % 2 ^ k := by
      rw [Nat.pow_succ', Nat.mod_mul_right_div_self]
    have h2 : c % 2 ^ (k + 1) % 2 = c % 2 := by
      rw [Nat.pow_succ', Nat.mod_mul_right_mod]
    have h3 : c / 2 / 2 ^ k = c / 2 ^ (k + 1) := by
      rw [Nat.div_div_eq_div_mul, ← Nat.pow_succ']
    rw [rev, rev_succ' k (c / 2), show rev (k + 1) (c % 2 ^ (k + 1)) =
      rev k (c % 2 ^ (k + 1) / 2) + c % 2 ^ (k + 1) % 2 * 2 ^ k from rfl, h1, h2, h3, Nat.pow_succ]
    have : c % 2 * (2 ^ k * 2) = 2 * (c % 2 * 2 ^ k) := by
      rw [Nat.mul_comm (2 ^ k) 2, ← Nat.mul_assoc, Nat.mul_comm (c % 2) 2, Nat.mul_assoc]
    omega

theorem rev_rev : ∀ k c, rev k (rev k c) = c % 2 ^ k
  | 0, c => by simp [rev, Nat.mod_one]
  | k + 1, c => by
    have hr := rev_lt k (c % 2 ^ k)
    have hb : c / 2 ^ k % 2 < 2 := Nat.mod_lt _ (by decide)
    rw [rev_succ' k c, rev, show (2 * rev k (c % 2 ^ k) + c / 2 ^ k % 2) / 2 = rev k (c % 2 ^ k) by omega,
      show (2 * rev k (c % 2 ^ k) + c / 2 ^ k % 2) % 2 = c / 2 ^ k % 2 by omega, rev_rev k, Nat.mod_mod,
      Nat.pow_succ, Nat.mod_mul, Nat.mul_comm (2 ^ k), Nat.add_comm]

/-- What the bit buffer holds is the code it starts with, reversed. -/
theorem lsb_readMsb (data : ByteArray) (pos : Nat) : ∀ n, lsb data pos n = rev n (readMsb data pos n)
  | 0 => rfl
  | n + 1 => by
    have := bitAt_lt data (pos + n)
    rw [lsb, ← readMsb_succ, rev, lsb_readMsb data pos n,
      show (readMsb data pos n * 2 + bitAt data (pos + n)) / 2 = readMsb data pos n by omega,
      show (readMsb data pos n * 2 + bitAt data (pos + n)) % 2 = bitAt data (pos + n) by omega]

/-! ## Codes in canonical order

`inflate_table` takes the symbols sorted by length and then by value, the order
section 3.2.2 hands out codes in, so the `i`-th code is one past the one before,
shifted to its own length. -/

/-- The `i`-th code, where `l i` is the `i`-th length. -/
def seqCode (l : Nat → Nat) : Nat → Nat
  | 0 => 0
  | i + 1 => (seqCode l i + 1) * 2 ^ (l (i + 1) - l i)

/-- The first `m` lengths do not decrease. -/
def Mono (l : Nat → Nat) (m : Nat) : Prop := ∀ i, i + 1 < m → l i ≤ l (i + 1)

theorem Mono.le {l : Nat → Nat} {m : Nat} (h : Mono l m) : ∀ d i, i + d < m → l i ≤ l (i + d)
  | 0, _, _ => Nat.le_refl _
  | d + 1, i, hi => Nat.le_trans (h.le d i (by omega)) (h (i + d) (by omega))

/-- No code is a prefix of a later one: a later code, cut to an earlier one's
length, is past it. -/
theorem seqCode_gap {l : Nat → Nat} {m : Nat} (hm : Mono l m) (i : Nat) :
    ∀ d, i + d + 1 < m → (seqCode l i + 1) * 2 ^ (l (i + d + 1) - l i) ≤ seqCode l (i + d + 1)
  | 0, _ => by simp [seqCode]
  | d + 1, h => by
    have ih := seqCode_gap hm i d (by omega)
    have h1 : l i ≤ l (i + d + 1) := hm.le (d + 1) i (by omega)
    have h2 := hm (i + d + 1) (by omega)
    rw [show i + (d + 1) + 1 = i + d + 1 + 1 by omega, seqCode,
      show l (i + d + 1 + 1) - l i = (l (i + d + 1) - l i) + (l (i + d + 1 + 1) - l (i + d + 1)) by omega,
      Nat.pow_add, ← Nat.mul_assoc]
    exact Nat.mul_le_mul_right _ (Nat.le_trans ih (Nat.le_succ _))

/-- The codes cut the `M`-bit strings into consecutive runs, one per code: the
`i`-th is the strings that start with it. -/
theorem seqCode_cover {l : Nat → Nat} (M : Nat) :
    ∀ m, Mono l (m + 1) → (∀ i, i ≤ m → l i ≤ M) →
      ∀ v, v < (seqCode l m + 1) * 2 ^ (M - l m) →
        ∃ i, i ≤ m ∧ seqCode l i * 2 ^ (M - l i) ≤ v ∧ v < (seqCode l i + 1) * 2 ^ (M - l i)
  | 0, _, _, v, hv => ⟨0, Nat.le_refl _, by simp [seqCode], hv⟩
  | m + 1, hm, hM, v, hv => by
    have hlo : seqCode l (m + 1) * 2 ^ (M - l (m + 1)) = (seqCode l m + 1) * 2 ^ (M - l m) := by
      have h1 := hm m (by omega)
      have h2 := hM (m + 1) (Nat.le_refl _)
      rw [seqCode, Nat.mul_assoc, ← Nat.pow_add]
      congr 2; omega
    by_cases hlt : v < (seqCode l m + 1) * 2 ^ (M - l m)
    · obtain ⟨i, hi, h⟩ := seqCode_cover M m (fun i hi => hm i (by omega)) (fun i hi => hM i (by omega)) v hlt
      exact ⟨i, by omega, h⟩
    · exact ⟨m + 1, Nat.le_refl _, by omega, hv⟩

/-- The slots at depth `D` the codes from the `j`-th to the `m`-th take, those
no longer than `D`: `2 ^ (D - l)` for a code of length `l`. -/
def kraft (l : Nat → Nat) (m j D : Nat) : Nat :=
  if j < m then (if l j ≤ D then 2 ^ (D - l j) else 0) + kraft l m (j + 1) D else 0
termination_by m - j

theorem kraft_succ (l : Nat → Nat) (m j D : Nat) (h : j < m) :
    kraft l m j D = (if l j ≤ D then 2 ^ (D - l j) else 0) + kraft l m (j + 1) D := by
  rw [kraft]; simp [h]

theorem kraft_end (l : Nat → Nat) (m j D : Nat) (h : m ≤ j) : kraft l m j D = 0 := by
  rw [kraft]; simp; omega

/-- The codes before the `j`-th fill depth `D` up to where the `j`-th starts:
the codes from the `j`-th take what the codes from the first take, less that. -/
theorem kraft_tele {l : Nat → Nat} {m : Nat} (hm : Mono l m) (D : Nat) :
    ∀ j, j < m → l j ≤ D → kraft l m j D + seqCode l j * 2 ^ (D - l j) = kraft l m 0 D
  | 0, _, _ => by simp [seqCode]
  | j + 1, hj, hD => by
    have h1 := hm j hj
    have ih := kraft_tele hm D j (by omega) (by omega)
    rw [kraft_succ l m j D (by omega)] at ih
    simp only [show l j ≤ D by omega, ↓reduceIte] at ih
    rw [← ih, seqCode, Nat.mul_assoc, ← Nat.pow_add,
      show l (j + 1) - l j + (D - l (j + 1)) = D - l j by omega, Nat.add_mul, Nat.one_mul]
    omega

/-! ## The backwards increment -/

/-- `inflate_table`'s step from one reversed code of `k` bits to the next:
find the highest clear bit, set it and clear those above it, or give 0 where
every bit is set. -/
def bincr (h : Nat) : Nat → Nat
  | 0 => 0
  | k + 1 => if h / 2 ^ k % 2 = 0 then h % 2 ^ k + 2 ^ k else bincr (h % 2 ^ k) k

theorem bincr_rev : ∀ k c, c < 2 ^ k → bincr (rev k c) k = if c + 1 < 2 ^ k then rev k (c + 1) else 0
  | 0, c, h => by simp at h; simp [bincr, h]
  | k + 1, c, h => by
    have hr := rev_lt k (c / 2)
    have hp := Nat.two_pow_pos k
    rw [Nat.pow_succ] at h ⊢
    have hlo : (rev k (c / 2) + c % 2 * 2 ^ k) % 2 ^ k = rev k (c / 2) := by
      rw [Nat.add_mul_mod_self_right, Nat.mod_eq_of_lt hr]
    have hhi : (rev k (c / 2) + c % 2 * 2 ^ k) / 2 ^ k % 2 = c % 2 := by
      rw [Nat.add_mul_div_right _ _ hp, Nat.div_eq_of_lt hr, Nat.zero_add, Nat.mod_mod]
    rw [rev, bincr, hlo, hhi, rev]
    rcases Nat.mod_two_eq_zero_or_one c with h2 | h2
    · simp only [h2, ↓reduceIte, show c + 1 < 2 ^ k * 2 by omega,
        show (c + 1) / 2 = c / 2 by omega, show (c + 1) % 2 = 1 by omega, Nat.one_mul]
    · rw [bincr_rev k (c / 2) (by omega)]
      simp only [h2, Nat.one_ne_zero, ↓reduceIte, show (c + 1) / 2 = c / 2 + 1 by omega,
        show (c + 1) % 2 = 0 by omega, Nat.zero_mul, Nat.add_zero]
      by_cases hc : c / 2 + 1 < 2 ^ k
      · simp [hc, show c + 1 < 2 ^ k * 2 by omega]
      · simp [hc, show ¬ c + 1 < 2 ^ k * 2 by omega]

/-! ## The main loop, as a function

`inflate_table`'s main loop takes one pass per code, in canonical order. A pass
fills the code's entries, steps `huff` to the next code and, where that code is
the first of its root index past the root table's bits, opens a sub-table and
points the root entry at it. `step` is one pass over the loop's locals, with
the table as a function from index to the word it holds. -/

/-- How many of the codes from the `i`-th to the `m`-th are `k` bits long: the
`count[k]` the loop has not yet taken a code from. -/
def rem (l : Nat → Nat) (m i k : Nat) : Nat :=
  if i < m then (if l i = k then 1 else 0) + rem l m (i + 1) k else 0
termination_by m - i

theorem rem_succ (l : Nat → Nat) (m i k : Nat) (h : i < m) :
    rem l m i k = (if l i = k then 1 else 0) + rem l m (i + 1) k := by
  rw [rem]; simp [h]

theorem rem_end (l : Nat → Nat) (m k : Nat) : rem l m m k = 0 := by
  rw [rem]; simp

theorem rem_pos (l : Nat → Nat) (m k : Nat) : ∀ d i, m = i + d → 0 < rem l m i k → ∃ j, i ≤ j ∧ j < m ∧ l j = k
  | 0, i, hm, h => by subst hm; rw [rem_end] at h; omega
  | d + 1, i, hm, h => by
    rw [rem_succ l m i k (by omega)] at h
    by_cases hl : l i = k
    · exact ⟨i, Nat.le_refl _, by omega, hl⟩
    · simp only [hl, ↓reduceIte, Nat.zero_add] at h
      obtain ⟨j, h1, h2, h3⟩ := rem_pos l m k d (i + 1) (by omega) h
      exact ⟨j, by omega, h2, h3⟩

/-- A later code, cut to `D` bits, is past an earlier one cut to them, by one
at the earlier one's own length. -/
theorem seqCode_div_lt {l : Nat → Nat} {m : Nat} (hm : Mono l m) (j i D : Nat) (hji : j < i) (hi : i < m)
    (hD : D ≤ l j) : (seqCode l j + 1) / 2 ^ (l j - D) ≤ seqCode l i / 2 ^ (l i - D) := by
  have hg := seqCode_gap hm j (i - j - 1) (by omega)
  rw [show j + (i - j - 1) + 1 = i by omega] at hg
  have hl : l j ≤ l i := by simpa [show j + (i - j) = i by omega] using hm.le (i - j) j (by omega)
  have hsplit : 2 ^ (l i - D) = 2 ^ (l i - l j) * 2 ^ (l j - D) := by rw [← Nat.pow_add]; congr 1; omega
  rw [hsplit, ← Nat.div_div_eq_div_mul]
  exact Nat.div_le_div_right ((Nat.le_div_iff_mul_le (Nat.two_pow_pos _)).mpr hg)

theorem seqCode_div_mono {l : Nat → Nat} {m : Nat} (hm : Mono l m) (j i D : Nat) (hji : j ≤ i) (hi : i < m)
    (hD : D ≤ l j) : seqCode l j / 2 ^ (l j - D) ≤ seqCode l i / 2 ^ (l i - D) := by
  rcases Nat.eq_or_lt_of_le hji with h | h
  · subst h; exact Nat.le_refl _
  · exact Nat.le_trans (Nat.div_le_div_right (Nat.le_succ _)) (seqCode_div_lt hm j i D h hi hD)

theorem kraft_zero (l : Nat → Nat) (m D : Nat) :
    ∀ d k, m = k + d → (∀ j, k ≤ j → j < m → D < l j) → kraft l m k D = 0
  | 0, k, h, _ => kraft_end _ _ _ _ (by omega)
  | d + 1, k, h, hl => by
    rw [kraft_succ _ _ _ _ (by omega), kraft_zero l m D d (k + 1) (by omega) (fun j h1 h2 => hl j (by omega) h2)]
    simp only [show ¬ l k ≤ D from Nat.not_le.mpr (hl k (Nat.le_refl _) (by omega)), ↓reduceIte]

/-- The codes no longer than `D` fill depth `D` up to where a longer code
starts, cut to `D` bits, and exactly there for the first longer one. -/
theorem kraft_front {l : Nat → Nat} {m : Nat} (hm : Mono l m) (D : Nat) :
    ∀ i, i < m → D < l i → kraft l m 0 D ≤ seqCode l i / 2 ^ (l i - D) ∧
      ((i = 0 ∨ l (i - 1) ≤ D) → kraft l m 0 D = seqCode l i / 2 ^ (l i - D))
  | 0, hi, hD => by
    have hz := kraft_zero l m D m 0 (by omega) (fun j _ hj => Nat.lt_of_lt_of_le hD (by simpa using hm.le j 0 (by omega)))
    simp [hz, seqCode]
  | i + 1, hi, hD => by
    by_cases hle : l i ≤ D
    · have ht := kraft_tele hm D i (by omega) hle
      have hz := kraft_zero l m D (m - (i + 1)) (i + 1) (by omega)
        (fun j h1 h2 => Nat.lt_of_lt_of_le hD (by
          simpa [show i + 1 + (j - (i + 1)) = j by omega] using hm.le (j - (i + 1)) (i + 1) (by omega)))
      rw [kraft_succ _ _ _ _ (by omega), hz] at ht
      simp only [hle, ↓reduceIte, Nat.add_zero] at ht
      have hm1 := hm i hi
      have he : seqCode l (i + 1) / 2 ^ (l (i + 1) - D) = (seqCode l i + 1) * 2 ^ (D - l i) := by
        rw [seqCode, show l (i + 1) - l i = (D - l i) + (l (i + 1) - D) by omega, Nat.pow_add, ← Nat.mul_assoc,
          Nat.mul_div_cancel _ (Nat.two_pow_pos _)]
      have : kraft l m 0 D = (seqCode l i + 1) * 2 ^ (D - l i) := by rw [← ht, Nat.add_mul, Nat.one_mul]; omega
      rw [he, this]
      exact ⟨Nat.le_refl _, fun _ => rfl⟩
    · obtain ⟨ih, -⟩ := kraft_front hm D i (by omega) (by omega)
      refine ⟨Nat.le_trans ih (seqCode_div_mono hm i (i + 1) D (by omega) hi (by omega)), fun h => ?_⟩
      simp only [Nat.add_sub_cancel] at h
      omega

/-- A depth's slot count steps to the next depth: each slot splits in two, and
the codes of the next length take one each. -/
theorem kraft_step (l : Nat → Nat) (m D : Nat) :
    ∀ d j, m = j + d → kraft l m j (D + 1) = 2 * kraft l m j D + rem l m j (D + 1)
  | 0, j, h => by
    rw [kraft_end _ _ _ _ (by omega), kraft_end _ _ _ _ (by omega), h, Nat.add_zero, rem_end]
  | d + 1, j, h => by
    rw [kraft_succ l m j (D + 1) (by omega), kraft_succ l m j D (by omega), rem_succ _ _ _ _ (by omega),
      kraft_step l m D d (j + 1) (by omega)]
    by_cases h1 : l j ≤ D
    · simp only [h1, show l j ≤ D + 1 by omega, show l j ≠ D + 1 by omega, ↓reduceIte,
        show D + 1 - l j = D - l j + 1 by omega, Nat.pow_succ]
      omega
    · by_cases h2 : l j = D + 1
      · simp only [h2, Nat.le_refl, ↓reduceIte, Nat.sub_self, Nat.pow_zero,
          show ¬ D + 1 ≤ D by omega]; omega
      · simp only [h1, h2, show ¬ l j ≤ D + 1 by omega, ↓reduceIte]; omega

/-! ## Runs: the codes under one root index -/

/-- The first `R` bits of the `i`-th code. -/
def pre (l : Nat → Nat) (R i : Nat) : Nat := seqCode l i / 2 ^ (l i - R)

/-- The `k`-th code is the first longer than `R` bits under its root index. -/
def Opens (l : Nat → Nat) (R k : Nat) : Prop :=
  R < l k ∧ (k = 0 ∨ l (k - 1) ≤ R ∨ pre l R (k - 1) ≠ pre l R k)

theorem pre_mono {l : Nat → Nat} {m : Nat} (hm : Mono l m) (R j i : Nat) (hji : j ≤ i) (hi : i < m)
    (hR : R ≤ l j) : pre l R j ≤ pre l R i :=
  seqCode_div_mono hm j i R hji hi hR

/-- The first code under its root index starts that index's subtree. -/
theorem opens_aligned {l : Nat → Nat} {m : Nat} (hm : Mono l m) (R k : Nat) (hk : k < m)
    (ho : Opens l R k) : seqCode l k = pre l R k * 2 ^ (l k - R) := by
  obtain ⟨hR, h0 | hle | hne⟩ := ho
  · subst h0; simp [pre, seqCode]
  · obtain ⟨j, rfl⟩ : ∃ j, k = j + 1 := ⟨k - 1, by
      rcases Nat.eq_zero_or_pos k with h | h
      · subst h; simp at hle; omega
      · omega⟩
    simp only [Nat.add_sub_cancel] at hle
    have hm1 := hm j hk
    have hc : seqCode l (j + 1) = (seqCode l j + 1) * 2 ^ (R - l j) * 2 ^ (l (j + 1) - R) := by
      rw [seqCode, Nat.mul_assoc, ← Nat.pow_add]; congr 2; omega
    rw [pre, hc, Nat.mul_div_cancel _ (Nat.two_pow_pos _)]
  · obtain ⟨j, rfl⟩ : ∃ j, k = j + 1 := ⟨k - 1, by
      rcases Nat.eq_zero_or_pos k with h | h
      · subst h; exact absurd rfl hne
      · omega⟩
    simp only [Nat.add_sub_cancel] at hne
    have hm1 := hm j hk
    by_cases hlj : l j ≤ R
    · have hc : seqCode l (j + 1) = (seqCode l j + 1) * 2 ^ (R - l j) * 2 ^ (l (j + 1) - R) := by
        rw [seqCode, Nat.mul_assoc, ← Nat.pow_add]; congr 2; omega
      rw [pre, hc, Nat.mul_div_cancel _ (Nat.two_pow_pos _)]
    have hsplit : 2 ^ (l (j + 1) - R) = 2 ^ (l (j + 1) - l j) * 2 ^ (l j - R) := by
      rw [← Nat.pow_add]; congr 1; omega
    have hpk : pre l R (j + 1) = (seqCode l j + 1) / 2 ^ (l j - R) := by
      rw [pre, seqCode, hsplit, ← Nat.div_div_eq_div_mul, Nat.mul_div_cancel _ (Nat.two_pow_pos _)]
    have hdvd : (seqCode l j + 1) % 2 ^ (l j - R) = 0 := by
      have hne' : seqCode l j / 2 ^ (l j - R) ≠ (seqCode l j + 1) / 2 ^ (l j - R) := by
        rw [← hpk]; exact hne
      have hq := Nat.two_pow_pos (l j - R)
      generalize 2 ^ (l j - R) = q at hne' hq ⊢
      have h1 := Nat.div_add_mod (seqCode l j) q
      have h2 := Nat.div_add_mod (seqCode l j + 1) q
      have h3 := Nat.mod_lt (seqCode l j) hq
      have hle : seqCode l j / q ≤ (seqCode l j + 1) / q := Nat.div_le_div_right (Nat.le_succ _)
      have hlt : seqCode l j / q + 1 ≤ (seqCode l j + 1) / q := by omega
      have := Nat.mul_le_mul_left q hlt
      rw [Nat.mul_succ] at this
      omega
    rw [hpk, seqCode, hsplit, Nat.mul_comm (2 ^ (l (j + 1) - l j)), ← Nat.mul_assoc,
      Nat.div_mul_cancel (Nat.dvd_of_mod_eq_zero hdvd)]

/-- The codes under one root index lie together. -/
theorem run_between {l : Nat → Nat} {m : Nat} (hm : Mono l m) (R j i i' : Nat) (h1 : j ≤ i) (h2 : i ≤ i')
    (hi' : i' < m) (hR : R < l j) (hp : pre l R j = pre l R i') : R < l i ∧ pre l R i = pre l R j := by
  have hl : l j ≤ l i := by simpa [show j + (i - j) = i by omega] using hm.le (i - j) j (by omega)
  have a := pre_mono hm R j i h1 (by omega) (by omega)
  have b := pre_mono hm R i i' h2 hi' (by omega)
  exact ⟨by omega, by omega⟩

/-- The last code under the `k`-th code's root index. -/
def runEnd (l : Nat → Nat) (m R k : Nat) : Nat :=
  if k + 1 < m ∧ R < l (k + 1) ∧ pre l R (k + 1) = pre l R k then runEnd l m R (k + 1) else k
termination_by m - k

theorem runEnd_spec {l : Nat → Nat} {m : Nat} (hm : Mono l m) (R : Nat) :
    ∀ d k, m = k + 1 + d → R < l k →
      k ≤ runEnd l m R k ∧ runEnd l m R k < m ∧ R < l (runEnd l m R k) ∧
        pre l R (runEnd l m R k) = pre l R k ∧
        ∀ i, k ≤ i → i < m → R < l i → pre l R i = pre l R k → i ≤ runEnd l m R k
  | d, k, hmk, hR => by
    rw [runEnd]
    split
    · rename_i hc
      obtain ⟨hk1, hR1, hp1⟩ := hc
      obtain ⟨a, b, c, e, f⟩ := runEnd_spec hm R (d - 1) (k + 1) (by omega) hR1
      refine ⟨by omega, b, c, e.trans hp1, fun i h1 h2 h3 h4 => ?_⟩
      rcases Nat.eq_or_lt_of_le h1 with h | h
      · omega
      · exact f i h h2 h3 (h4.trans hp1.symm)
    · rename_i hc
      refine ⟨Nat.le_refl _, by omega, hR, rfl, fun i h1 h2 h3 h4 => ?_⟩
      refine Nat.le_of_not_lt fun hlt => hc ?_
      obtain ⟨a, b⟩ := run_between hm R k (k + 1) i (by omega) (by omega) h2 hR h4.symm
      exact ⟨by omega, a, b⟩
termination_by d => d

/-- Where some code is longer than `D`, a first one is. -/
theorem first_longer (l : Nat → Nat) (m D : Nat) (h : ∃ i, i < m ∧ D < l i) :
    ∃ i, (i < m ∧ D < l i) ∧ (i = 0 ∨ l (i - 1) ≤ D) := by
  obtain ⟨i, hi⟩ := h
  induction i with
  | zero => exact ⟨0, hi, Or.inl rfl⟩
  | succ i ih =>
    by_cases hle : l i ≤ D
    · exact ⟨i + 1, hi, Or.inr hle⟩
    · exact ih ⟨by omega, by omega⟩

/-- The index bits of a sub-table: the fewest, from `curr`, whose codes left to
take fill it. -/
def subBits (cnt : Nat → Nat) (drop M curr : Nat) (left : Int) : Nat :=
  if curr + drop < M then
    if left - cnt (curr + drop) ≤ 0 then curr
    else subBits cnt drop M (curr + 1) ((left - cnt (curr + drop)) * 2)
  else curr
termination_by M - (curr + drop)

/-- A sub-table's index bits are its longest code's length less the root
table's bits.

The sub-table opens at the `k0`-th code, the first whose first `R` bits are
`P`, a code `R` bits long cut from the tree; `X` is the longest length among the
codes that start with `P`. At depth `R + d`, `subBits` holds the slots of the
sub-table those codes have not yet taken. -/
theorem subBits_run {l : Nat → Nat} {m : Nat} (hm : Mono l m)
    (hfull : ∀ D, (∀ i, i < m → l i ≤ D) → kraft l m 0 D = 2 ^ D)
    (M R k0 P X : Nat) (hk0 : k0 < m) (hR : R < l k0) (hP : seqCode l k0 = P * 2 ^ (l k0 - R))
    (hPR : P < 2 ^ R) (hXM : X ≤ M)
    (hX : ∃ i, i < m ∧ R < l i ∧ seqCode l i / 2 ^ (l i - R) = P ∧ l i = X)
    (hXmax : ∀ i, i < m → R < l i → seqCode l i / 2 ^ (l i - R) = P → l i ≤ X) :
    subBits (rem l m k0) R M (l k0 - R) (2 ^ (l k0 - R)) = X - R := by
  have hpk0 : seqCode l k0 / 2 ^ (l k0 - R) = P := by rw [hP, Nat.mul_div_cancel _ (Nat.two_pow_pos _)]
  have hlk0 : l k0 ≤ X := hXmax k0 hk0 hR hpk0
  -- The slots of depth `R + d` the sub-table's codes leave, against the
  -- frontier of every code at that depth.
  have hfront : ∀ d, l k0 ≤ R + d → kraft l m k0 (R + d) + P * 2 ^ d = kraft l m 0 (R + d) := by
    intro d hd
    have := kraft_tele hm (R + d) k0 hk0 hd
    rw [hP, Nat.mul_assoc, ← Nat.pow_add, show l k0 - R + (R + d - l k0) = d by omega] at this
    exact this
  have hstop : ∀ d, l k0 ≤ R + d → R + d ≤ X → (2 ^ d ≤ kraft l m k0 (R + d) ↔ R + d = X) := by
    intro d hd hdX
    rw [← Nat.add_le_add_iff_right (n := P * 2 ^ d), hfront d hd,
      show 2 ^ d + P * 2 ^ d = (P + 1) * 2 ^ d by rw [Nat.add_mul, Nat.one_mul, Nat.add_comm]]
    constructor
    · intro hge
      refine Nat.le_antisymm hdX (Nat.not_lt.mp fun hne => ?_)
      obtain ⟨i, hi, hRi, hpi, hli⟩ := hX
      obtain ⟨hle, -⟩ := kraft_front hm (R + d) i hi (by omega)
      have hlt : seqCode l i / 2 ^ (l i - (R + d)) < (P + 1) * 2 ^ d := by
        rw [Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _), Nat.mul_assoc, ← Nat.pow_add,
          show d + (l i - (R + d)) = l i - R by omega, ← hpi, Nat.mul_comm]
        exact Nat.lt_mul_div_succ _ (Nat.two_pow_pos _)
      omega
    · intro hDX
      by_cases hex : ∃ i, i < m ∧ R + d < l i
      · obtain ⟨i, hi, hfirst⟩ := first_longer l m (R + d) hex
        obtain ⟨-, heq⟩ := kraft_front hm (R + d) i hi.1 hi.2
        rw [heq hfirst]
        have hik : k0 < i := by
          refine Nat.lt_of_not_le fun hc => ?_
          have := hm.le (k0 - i) i (by omega)
          rw [show i + (k0 - i) = k0 by omega] at this
          omega
        have hpre : P + 1 ≤ seqCode l i / 2 ^ (l i - R) := by
          have hmono := seqCode_div_mono hm k0 i R (by omega) hi.1 (by omega)
          rw [hpk0] at hmono
          rcases Nat.eq_or_lt_of_le hmono with h | h
          · have := hXmax i hi.1 (by omega) h.symm; omega
          · exact h
        have hsplit : 2 ^ (l i - R) = 2 ^ (l i - (R + d)) * 2 ^ d := by
          rw [← Nat.pow_add]; congr 1; omega
        rw [hsplit, ← Nat.div_div_eq_div_mul] at hpre
        exact (Nat.le_div_iff_mul_le (Nat.two_pow_pos _)).mp hpre
      · rw [hfull (R + d) (fun i hi => Nat.not_lt.mp fun h => hex ⟨i, hi, h⟩), Nat.pow_add]
        exact Nat.mul_le_mul_right _ (by omega)
  -- Walk `d` up from the first code's length to `X`.
  have hwalk : ∀ n d (left : Int), X = R + d + n → l k0 ≤ R + d →
      left = (2 ^ d : Nat) - 2 * (kraft l m k0 (R + d - 1) : Int) →
      subBits (rem l m k0) R M d left = X - R := by
    intro n
    induction n with
    | zero =>
      intro d left hXd hd hleft
      rw [subBits]
      by_cases hM : d + R < M
      · have hs := kraft_step l m (R + d - 1) (m - k0) k0 (by omega)
        rw [show R + d - 1 + 1 = d + R by omega] at hs
        have := (hstop d hd (by omega)).mpr (by omega)
        rw [show R + d = d + R by omega] at this
        have hle : left - (rem l m k0 (d + R) : Int) ≤ 0 := by rw [hleft]; omega
        simp only [hM, hle, ↓reduceIte]
        omega
      · simp only [hM, ↓reduceIte]; omega
    | succ n ih =>
      intro d left hXd hd hleft
      rw [subBits]
      have hM : d + R < M := by omega
      have hs := kraft_step l m (R + d - 1) (m - k0) k0 (by omega)
      rw [show R + d - 1 + 1 = d + R by omega] at hs
      have hlt : ¬ 2 ^ d ≤ kraft l m k0 (R + d) := fun h => by
        have := (hstop d hd (by omega)).mp h; omega
      rw [show R + d = d + R by omega] at hlt
      have hgt : ¬ left - (rem l m k0 (d + R) : Int) ≤ 0 := by rw [hleft]; omega
      simp only [hM, hgt, ↓reduceIte]
      refine ih (d + 1) _ (by omega) (by omega) ?_
      rw [show R + (d + 1) - 1 = d + R by omega, hleft, Nat.pow_succ]
      push_cast
      omega
  exact hwalk (X - l k0) (l k0 - R) _ (by omega) (by omega) (by
    rw [show R + (l k0 - R) - 1 = l k0 - 1 by omega,
      kraft_zero l m (l k0 - 1) (m - k0) k0 (by omega) (fun j h1 h2 => by
        have := hm.le (j - k0) k0 (by omega)
        rw [show k0 + (j - k0) = j by omega] at this
        omega)]
    simp)

/-- An entry as `code_pack` lays it out: the operation in the low byte, then
the bits, then the value. -/
def pack (op bits val : Nat) : Nat := op + bits * 256 + val * 65536

/-- The loop's locals, with the table. -/
structure St where
  tab : Nat → Option Nat
  cnt : Nat → Nat
  huff : Nat
  sym : Nat
  len : Nat
  next : Nat
  curr : Nat
  drop : Nat
  low : Nat
  used : Nat
  done : Bool

/-- The indices a code's entry fills: those of the table at `next`, of `curr`
index bits, whose low `hb` bits are `h`. -/
def Fills (next curr hb h x : Nat) : Prop := next ≤ x ∧ x - next < 2 ^ curr ∧ (x - next) % 2 ^ hb = h

instance (next curr hb h x : Nat) : Decidable (Fills next curr hb h x) := by
  unfold Fills; infer_instance

/-- What the loop knows besides its locals: the lengths in canonical order, the
operation and value of each code's entry, the longest length, the root table's
bits and where the table starts. -/
structure Params where
  l : Nat → Nat
  ent : Nat → Nat × Nat
  M : Nat
  R : Nat
  ts : Nat

/-- The counts once a pass takes its code. -/
def St.cnt' (s : St) : Nat → Nat := fun k => if k = s.len then s.cnt k - 1 else s.cnt k

/-- The last code is taken. -/
def St.done' (p : Params) (s : St) : Bool := decide (s.cnt' s.len = 0 ∧ s.len = p.M)

/-- The length of the next code. -/
def St.len' (p : Params) (s : St) : Nat := if s.cnt' s.len = 0 ∧ s.len ≠ p.M then p.l (s.sym + 1) else s.len

/-- The next code reaches past the root, under a root index no sub-table holds yet. -/
def St.Opening (p : Params) (s : St) : Prop :=
  s.done' p = false ∧ p.R < s.len' p ∧ bincr s.huff s.len % 2 ^ p.R ≠ s.low

instance (p : Params) (s : St) : Decidable (s.Opening p) := by unfold St.Opening; infer_instance

/-- One pass of the main loop. -/
def step (p : Params) (s : St) : St :=
  let hb := s.len - s.drop
  let here := pack (p.ent s.sym).1 hb (p.ent s.sym).2
  let tab := fun x => if Fills s.next s.curr hb (s.huff / 2 ^ s.drop) x then some here else s.tab x
  let huff := bincr s.huff s.len
  let len := s.len' p
  let drop := if s.Opening p ∧ s.drop = 0 then p.R else s.drop
  let next := if s.Opening p then s.next + 2 ^ s.curr else s.next
  let curr := if s.Opening p then subBits s.cnt' drop p.M (len - drop) (2 ^ (len - drop)) else s.curr
  let low := if s.Opening p then huff % 2 ^ p.R else s.low
  { tab := fun x => if s.Opening p ∧ x = p.ts + low then some (pack curr p.R (next - p.ts)) else tab x,
    cnt := s.cnt', huff, sym := s.sym + 1, len, next, curr, drop, low,
    used := if s.Opening p then s.used + 2 ^ curr else s.used, done := s.done' p }

/-- The locals as the loop starts it. -/
def start (p : Params) (cnt : Nat → Nat) : St :=
  { tab := fun _ => none, cnt, huff := 0, sym := 0, len := p.l 0, next := p.ts, curr := p.R, drop := 0,
    low := 2 ^ 32 - 1, used := 2 ^ p.R, done := false }

/-- The locals after `i` passes. -/
def run (p : Params) (cnt : Nat → Nat) : Nat → St
  | 0 => start p cnt
  | i + 1 => step p (run p cnt i)

theorem rev_zero : ∀ k, rev k 0 = 0
  | 0 => rfl
  | k + 1 => by simp [rev, rev_zero k]

/-- What a code sequence `inflate_table` builds from satisfies: `m` codes, the
lengths from 1 up to the longest, `M`, and no code too long for its length. -/
structure Codes (p : Params) (m : Nat) : Prop where
  pos : 0 < m
  mono : Mono p.l m
  first : 1 ≤ p.l 0
  last : p.l (m - 1) = p.M
  fits : ∀ i, i < m → seqCode p.l i < 2 ^ p.l i

theorem Codes.le_M {p : Params} {m : Nat} (h : Codes p m) (i : Nat) (hi : i < m) : p.l i ≤ p.M := by
  have := h.mono.le (m - 1 - i) i (by omega)
  rw [show i + (m - 1 - i) = m - 1 by omega, h.last] at this
  exact this

/-- The step to the next code in canonical order. -/
theorem huff_next {p : Params} {m : Nat} (h : Codes p m) (i : Nat) (hi : i + 1 < m) :
    bincr (rev (p.l i) (seqCode p.l i)) (p.l i) = rev (p.l (i + 1)) (seqCode p.l (i + 1)) := by
  have hm := h.mono i hi
  have hf := h.fits (i + 1) hi
  obtain ⟨d, hd⟩ : ∃ d, p.l (i + 1) = p.l i + d := ⟨p.l (i + 1) - p.l i, by omega⟩
  have hc : seqCode p.l (i + 1) = (seqCode p.l i + 1) * 2 ^ d := by rw [seqCode, hd, Nat.add_sub_cancel_left]
  have hlt : seqCode p.l i + 1 < 2 ^ p.l i := by
    rw [hc, hd, Nat.pow_add] at hf
    exact Nat.lt_of_mul_lt_mul_right hf
  rw [bincr_rev _ _ (by omega), hc, hd, rev_shift]
  simp only [hlt, ↓reduceIte]

/-- The locals besides the table, offsets and sub-table bits: after `i`
passes, the loop is at the `i`-th code. -/
theorem run_at {p : Params} {m : Nat} (h : Codes p m) (cnt : Nat → Nat)
    (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l m 0 k) :
    ∀ i, i < m → (run p cnt i).sym = i ∧ (run p cnt i).len = p.l i ∧
      (run p cnt i).huff = rev (p.l i) (seqCode p.l i) ∧ (run p cnt i).done = false ∧
      ∀ k, 1 ≤ k → (run p cnt i).cnt k = rem p.l m i k
  | 0, _ => ⟨rfl, rfl, by simp [run, start, seqCode, rev_zero], rfl, hcnt⟩
  | i + 1, hi => by
    obtain ⟨hs, hl, hh, -, hc⟩ := run_at h cnt hcnt i (by omega)
    have h1 : 1 ≤ p.l i := Nat.le_trans h.first (by simpa using h.mono.le i 0 (by omega))
    have hrem := rem_succ p.l m i (p.l i) (by omega)
    simp only [↓reduceIte] at hrem
    have hcl : (run p cnt i).cnt (p.l i) - 1 = rem p.l m (i + 1) (p.l i) := by rw [hc _ h1]; omega
    have hsame : 0 < rem p.l m (i + 1) (p.l i) → p.l (i + 1) = p.l i := by
      intro hpos
      obtain ⟨j, hj1, hj2, hj3⟩ := rem_pos p.l m (p.l i) (m - (i + 1)) (i + 1) (by omega) hpos
      have := h.mono.le (j - (i + 1)) (i + 1) (by omega)
      rw [show i + 1 + (j - (i + 1)) = j by omega, hj3] at this
      have := h.mono i hi
      omega
    have hnotM : ¬ (rem p.l m (i + 1) (p.l i) = 0 ∧ p.l i = p.M) := by
      intro ⟨h0, hM⟩
      have := h.mono i hi
      have := h.le_M (i + 1) hi
      have hpos := rem_succ p.l m (i + 1) (p.l i) hi
      simp only [show p.l (i + 1) = p.l i by omega, ↓reduceIte] at hpos
      omega
    have hlen : (if rem p.l m (i + 1) (p.l i) = 0 ∧ p.l i ≠ p.M then p.l (i + 1) else p.l i) = p.l (i + 1) := by
      split
      · rfl
      · by_cases h0 : rem p.l m (i + 1) (p.l i) = 0
        · exact absurd ⟨h0, by omega⟩ hnotM
        · exact (hsame (by omega)).symm
    have hcnt' : ∀ k, 1 ≤ k → (if k = p.l i then (run p cnt i).cnt k - 1 else (run p cnt i).cnt k) =
        rem p.l m (i + 1) k := by
      intro k hk
      by_cases hki : k = p.l i
      · subst hki; simp only [↓reduceIte, hcl]
      · have := rem_succ p.l m i k (by omega)
        simp only [hki, ↓reduceIte, hc k hk, this, show ¬ p.l i = k from fun e => hki e.symm, Nat.zero_add]
    rw [show run p cnt (i + 1) = step p (run p cnt i) from rfl]
    simp only [step, St.len', St.done', St.cnt', hs, hl, hh, ↓reduceIte, hcl, hnotM, decide_false, hlen,
      huff_next h i hi]
    exact ⟨trivial, trivial, trivial, trivial, hcnt'⟩

/-- Every bit string starts with a code: the codes take all `2 ^ D` slots at
any depth no code passes. -/
theorem Codes.kraft_full {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (D : Nat) (hD : ∀ i, i < m → p.l i ≤ D) : kraft p.l m 0 D = 2 ^ D := by
  have hpos := h.pos
  have ht := kraft_tele h.mono D (m - 1) (by omega) (hD _ (by omega))
  rw [kraft_succ _ _ _ _ (by omega), kraft_end _ _ _ _ (by omega)] at ht
  have hMD : p.M ≤ D := h.last ▸ hD (m - 1) (by omega)
  simp only [h.last, hMD, ↓reduceIte, Nat.add_zero] at ht
  rw [← ht, show 2 ^ (D - p.M) + seqCode p.l (m - 1) * 2 ^ (D - p.M) = (seqCode p.l (m - 1) + 1) * 2 ^ (D - p.M)
    by rw [Nat.add_mul, Nat.one_mul, Nat.add_comm], hfull, ← Nat.pow_add]
  congr 1; omega

/-- A sub-table opened at the `k`-th code takes the bits its longest code
needs past the root. -/
theorem Codes.opens_subBits {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (k : Nat) (hk : k < m) (ho : Opens p.l p.R k) :
    subBits (rem p.l m k) p.R p.M (p.l k - p.R) (2 ^ (p.l k - p.R)) = p.l (runEnd p.l m p.R k) - p.R := by
  obtain ⟨a, b, c, e, f⟩ := runEnd_spec h.mono p.R (m - k - 1) k (by omega) ho.1
  refine subBits_run h.mono (h.kraft_full hfull) p.M p.R k (pre p.l p.R k) _ hk ho.1
    (opens_aligned h.mono p.R k hk ho) ?_ (h.le_M _ b) ⟨_, b, c, e, rfl⟩ ?_
  · have hf := h.fits k hk
    show seqCode p.l k / 2 ^ (p.l k - p.R) < 2 ^ p.R
    rw [Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _), ← Nat.pow_add, show p.R + (p.l k - p.R) = p.l k by
      have := ho.1; omega]
    exact hf
  · intro i hi hRi hpi
    have hpi' : pre p.l p.R i = pre p.l p.R k := hpi
    rcases Nat.lt_or_ge i k with hik | hik
    · exfalso
      obtain ⟨-, h0 | hle | hne⟩ := ho
      · omega
      · have := (run_between h.mono p.R i (k - 1) k (by omega) (by omega) hk hRi hpi').1; omega
      · exact hne ((run_between h.mono p.R i (k - 1) k (by omega) (by omega) hk hRi hpi').2.trans hpi')
    · have := f i hik hi hRi hpi'
      have hle := h.mono.le (runEnd p.l m p.R k - i) i (by omega)
      rw [show i + (runEnd p.l m p.R k - i) = runEnd p.l m p.R k by omega] at hle
      exact hle

/-! ## Where each pass writes -/

instance (l : Nat → Nat) (R k : Nat) : Decidable (Opens l R k) := by
  unfold Opens; infer_instance

/-- The entries of the sub-tables opened before the `i`-th code. -/
def subSum (l : Nat → Nat) (m R : Nat) : Nat → Nat
  | 0 => 0
  | i + 1 => subSum l m R i + if Opens l R i then 2 ^ (l (runEnd l m R i) - R) else 0

/-- `subBits` reads the counts only at the lengths past `drop`. -/
theorem subBits_congr (f g : Nat → Nat) (drop M : Nat) (hfg : ∀ k, drop < k → f k = g k) :
    ∀ n curr (left : Int), M = curr + drop + n → 0 < curr →
      subBits f drop M curr left = subBits g drop M curr left
  | 0, curr, left, h, _ => by
    rw [subBits.eq_1 f, subBits.eq_1 g]
    simp [show ¬ curr + drop < M by omega]
  | n + 1, curr, left, h, hc => by
    rw [subBits.eq_1 f, subBits.eq_1 g, hfg (curr + drop) (by omega),
      subBits_congr f g drop M hfg n (curr + 1) _ (by omega) (by omega)]

theorem rev_inj (R a b : Nat) (ha : a < 2 ^ R) (hb : b < 2 ^ R) (h : rev R a = rev R b) : a = b := by
  have := congrArg (rev R) h
  rwa [rev_rev, rev_rev, Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb] at this

theorem Codes.pre_lt {p : Params} {m : Nat} (h : Codes p m) (i : Nat) (hi : i < m) (hR : p.R ≤ p.l i) :
    pre p.l p.R i < 2 ^ p.R := by
  have hf := h.fits i hi
  show seqCode p.l i / 2 ^ (p.l i - p.R) < 2 ^ p.R
  rw [Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _), ← Nat.pow_add, show p.R + (p.l i - p.R) = p.l i by omega]
  exact hf

/-- The root index of a code longer than the root: its first bits, reversed. -/
theorem huff_low (l : Nat → Nat) (R i : Nat) (hR : R ≤ l i) :
    rev (l i) (seqCode l i) % 2 ^ R = rev R (pre l R i) := by
  have := rev_low (l i - R) R (seqCode l i)
  rwa [show R + (l i - R) = l i by omega] at this

theorem subSum_zero (l : Nat → Nat) (m R : Nat) : ∀ k, (∀ j, j < k → l j ≤ R) → subSum l m R k = 0
  | 0, _ => rfl
  | k + 1, h => by
    have := h k (by omega)
    simp only [subSum, subSum_zero l m R k (fun j hj => h j (by omega)), Opens, show ¬ R < l k by omega,
      false_and, ↓reduceIte]

theorem runEnd_same (l : Nat → Nat) (m R i : Nat) (hi : i + 1 < m) (hR : R < l (i + 1))
    (hp : pre l R (i + 1) = pre l R i) : runEnd l m R i = runEnd l m R (i + 1) := by
  rw [runEnd]; simp only [hi, hR, hp, and_self, ↓reduceIte]

/-- A pass opens a sub-table exactly where the next code opens a run. -/
theorem opening_iff {p : Params} {m : Nat} (h : Codes p m) (hR32 : p.R < 32) (s : St) (i : Nat) (hi : i + 1 < m)
    (hlen : s.len' p = p.l (i + 1)) (hdone : s.done' p = false)
    (hhuff : bincr s.huff s.len = rev (p.l (i + 1)) (seqCode p.l (i + 1)))
    (hroot : p.l i ≤ p.R → s.low = 2 ^ 32 - 1) (hsub : p.R < p.l i → s.low = rev p.R (pre p.l p.R i)) :
    s.Opening p ↔ Opens p.l p.R (i + 1) := by
  have hmono := h.mono i hi
  have hfar : ∀ v, v % 2 ^ p.R ≠ 2 ^ 32 - 1 := fun v => by
    have := Nat.mod_lt v (Nat.two_pow_pos p.R)
    have : 2 ^ p.R ≤ 2 ^ 31 := Nat.pow_le_pow_right (by omega) (by omega)
    omega
  constructor
  · rintro ⟨-, h2, h3⟩
    rw [hlen] at h2
    refine ⟨h2, Or.inr ?_⟩
    by_cases hRi : p.l i ≤ p.R
    · exact Or.inl (by simpa using hRi)
    · refine Or.inr fun e => h3 ?_
      simp only [Nat.add_sub_cancel] at e
      rw [hhuff, huff_low _ _ _ (by omega), hsub (by omega), e]
  · rintro ⟨h1, h0 | hle | hne⟩
    · simp at h0
    · simp only [Nat.add_sub_cancel] at hle
      exact ⟨hdone, by omega, by rw [hroot hle]; exact hfar _⟩
    · simp only [Nat.add_sub_cancel] at hne
      refine ⟨hdone, by omega, ?_⟩
      by_cases hRi : p.l i ≤ p.R
      · rw [hroot hRi]; exact hfar _
      · rw [hhuff, huff_low _ _ _ (by omega), hsub (by omega)]
        exact fun e => hne (rev_inj _ _ _ (h.pre_lt _ hi (by omega)) (h.pre_lt _ (by omega) (by omega)) e).symm

/-- The sub-table locals as the `i`-th code is written: at the root while the
codes fit it, then at the sub-table of the code's root index. -/
theorem run_layout {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (hR0 : p.l 0 ≤ p.R) (hR32 : p.R < 32) (cnt : Nat → Nat)
    (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l m 0 k) :
    ∀ i, i < m →
      (p.l i ≤ p.R → (run p cnt i).drop = 0 ∧ (run p cnt i).next = p.ts ∧ (run p cnt i).curr = p.R ∧
        (run p cnt i).low = 2 ^ 32 - 1 ∧ (run p cnt i).used = 2 ^ p.R) ∧
      (p.R < p.l i → (run p cnt i).drop = p.R ∧ (run p cnt i).low = rev p.R (pre p.l p.R i) ∧
        (run p cnt i).curr = p.l (runEnd p.l m p.R i) - p.R ∧
        (run p cnt i).used = 2 ^ p.R + subSum p.l m p.R (i + 1) ∧
        (run p cnt i).next + 2 ^ (run p cnt i).curr = p.ts + (run p cnt i).used ∧
        p.ts + 2 ^ p.R ≤ (run p cnt i).next)
  | 0, _ => ⟨fun _ => ⟨rfl, rfl, rfl, rfl, rfl⟩, fun h' => absurd hR0 (by omega)⟩
  | i + 1, hi => by
    obtain ⟨ha, hb⟩ := run_layout h hfull hR0 hR32 cnt hcnt i (by omega)
    obtain ⟨hs', hl', hh', hd', hc'⟩ := run_at h cnt hcnt (i + 1) hi
    have hrun : run p cnt (i + 1) = step p (run p cnt i) := rfl
    generalize run p cnt i = s at ha hb hrun
    rw [hrun] at hs' hl' hh' hd' hc' ⊢
    have hlen' : s.len' p = p.l (i + 1) := hl'
    have hdone' : s.done' p = false := hd'
    have hhuff' : bincr s.huff s.len % 2 ^ p.R = rev p.R (pre p.l p.R (i + 1)) ∨ p.l (i + 1) < p.R := by
      rcases Nat.lt_or_ge (p.l (i + 1)) p.R with hlt | hge
      · exact Or.inr hlt
      · exact Or.inl (by rw [show bincr s.huff s.len = _ from hh', huff_low _ _ _ hge])
    have hcurr : Opens p.l p.R (i + 1) →
        subBits s.cnt' p.R p.M (p.l (i + 1) - p.R) (2 ^ (p.l (i + 1) - p.R)) =
          p.l (runEnd p.l m p.R (i + 1)) - p.R := by
      intro ho
      have := h.le_M (i + 1) hi
      have := ho.1
      rw [subBits_congr s.cnt' (rem p.l m (i + 1)) p.R p.M (fun k hk => hc' k (by omega))
        (p.M - p.l (i + 1)) _ _ (by omega) (by omega)]
      exact h.opens_subBits hfull (i + 1) hi ho
    have hmono := h.mono i hi
    have hss : subSum p.l m p.R (i + 1 + 1) = subSum p.l m p.R (i + 1) +
        if Opens p.l p.R (i + 1) then 2 ^ (p.l (runEnd p.l m p.R (i + 1)) - p.R) else 0 := rfl
    have hopen := opening_iff h hR32 s i hi hlen' hdone' hh' (fun hr => (ha hr).2.2.2.1) (fun hr => (hb hr).2.1)
    by_cases hRi : p.l i ≤ p.R
    · obtain ⟨d0, n0, c0, lo0, u0⟩ := ha hRi
      by_cases hR1 : p.l (i + 1) ≤ p.R
      · have hno : ¬ s.Opening p := fun o => by have := (hopen.mp o).1; omega
        refine ⟨fun _ => ?_, fun h' => absurd hR1 (by omega)⟩
        simp only [step, hno, false_and, ↓reduceIte]
        exact ⟨d0, n0, c0, lo0, u0⟩
      · have ho : Opens p.l p.R (i + 1) := ⟨by omega, Or.inr (Or.inl (by simpa using hRi))⟩
        have hop := hopen.mpr ho
        have h0 := subSum_zero p.l m p.R (i + 1) fun j hj => by
          have := h.mono.le (i - j) j (by omega)
          rw [show j + (i - j) = i by omega] at this
          omega
        have hlo := hhuff'.resolve_right (by omega)
        refine ⟨fun h' => absurd h' hR1, fun _ => ?_⟩
        simp only [step, hop, true_and, d0, ↓reduceIte, hlen', hcurr ho, hlo, n0, u0, c0, hss, h0, ho]
        and_intros <;> omega
    · obtain ⟨d0, lo0, c0, u0, n0, n1⟩ := hb (by omega)
      have hR1 : p.R < p.l (i + 1) := by omega
      have hlo := hhuff'.resolve_right (by omega)
      refine ⟨fun h' => absurd h' (by omega), fun _ => ?_⟩
      by_cases hpe : pre p.l p.R (i + 1) = pre p.l p.R i
      · have hnot : ¬ Opens p.l p.R (i + 1) := by
          rintro ⟨-, h0 | hle | hne⟩
          · simp at h0
          · simp at hle; omega
          · exact hne (by simpa using hpe.symm)
        have hno : ¬ s.Opening p := fun o => hnot (hopen.mp o)
        simp only [step, hno, false_and, ↓reduceIte, hss, hnot, Nat.add_zero,
          ← runEnd_same p.l m p.R i hi hR1 hpe]
        exact ⟨d0, by rw [lo0, hpe], c0, u0, n0, n1⟩
      · have ho : Opens p.l p.R (i + 1) := ⟨hR1, Or.inr (Or.inr (by simpa using Ne.symm hpe))⟩
        have hop := hopen.mpr ho
        simp only [step, hop, true_and, d0, ite_self, hlen', hcurr ho, hlo, ↓reduceIte, hss, ho]
        and_intros <;> omega

/-! ## What the table holds -/

/-- The reversed code's high bits are its last bits, reversed. -/
theorem rev_high : ∀ d r c, rev (r + d) c / 2 ^ r = rev d (c % 2 ^ d)
  | 0, r, c => by simp [Nat.div_eq_of_lt (rev_lt r c), rev]
  | d + 1, r, c => by
    have h1 : c % 2 ^ (d + 1) / 2 = c / 2 % 2 ^ d := by rw [Nat.pow_succ', Nat.mod_mul_right_div_self]
    have h2 : c % 2 ^ (d + 1) % 2 = c % 2 := by rw [Nat.pow_succ', Nat.mod_mul_right_mod]
    rw [← Nat.add_assoc, rev, Nat.pow_add, Nat.mul_comm (2 ^ r), ← Nat.mul_assoc,
      Nat.add_mul_div_right _ _ (Nat.two_pow_pos r), rev_high d r (c / 2), rev, h1, h2]

theorem rev_split (R d c : Nat) : rev (R + d) c = rev R (c / 2 ^ d) + 2 ^ R * rev d (c % 2 ^ d) := by
  rw [← rev_low, ← rev_high]
  exact (Nat.mod_add_div _ _).symm

theorem mod_split (R d a b : Nat) (ha : a < 2 ^ R) :
    (a + 2 ^ R * b) % 2 ^ (R + d) = a + 2 ^ R * (b % 2 ^ d) := by
  have hb := Nat.mod_add_div b (2 ^ d)
  have hlt : 2 ^ R * (b % 2 ^ d + 1) ≤ 2 ^ R * 2 ^ d :=
    Nat.mul_le_mul_left _ (Nat.mod_lt _ (Nat.two_pow_pos d))
  rw [Nat.mul_succ] at hlt
  have he : a + 2 ^ R * b = a + 2 ^ R * (b % 2 ^ d) + 2 ^ (R + d) * (b / 2 ^ d) := by
    rw [Nat.pow_add, Nat.mul_assoc, Nat.add_assoc, ← Nat.mul_add, hb]
  rw [he, Nat.add_mul_mod_self_left, Nat.mod_eq_of_lt (by rw [Nat.pow_add]; omega)]

theorem Codes.disjoint_lt {p : Params} {m : Nat} (h : Codes p m) (i j z : Nat) (hi : i < m) (hj : j < m)
    (hlt : j < i) (zi : z % 2 ^ p.l i = rev (p.l i) (seqCode p.l i))
    (zj : z % 2 ^ p.l j = rev (p.l j) (seqCode p.l j)) : False := by
  have hl : p.l j ≤ p.l i := by
    have := h.mono.le (i - j) j (by omega); rwa [show j + (i - j) = i by omega] at this
  have hmod : z % 2 ^ p.l j = z % 2 ^ p.l i % 2 ^ p.l j :=
    (Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 hl)).symm
  have hlow := rev_low (p.l i - p.l j) (p.l j) (seqCode p.l i)
  rw [show p.l j + (p.l i - p.l j) = p.l i by omega] at hlow
  rw [hmod, zi, hlow] at zj
  have hfi := h.fits i hi
  have hq : seqCode p.l i / 2 ^ (p.l i - p.l j) < 2 ^ p.l j := by
    rw [Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _), ← Nat.pow_add, show p.l j + (p.l i - p.l j) = p.l i by omega]
    exact hfi
  have he := rev_inj _ _ _ hq (h.fits j hj) zj
  have := seqCode_div_lt h.mono j i (p.l j) hlt hi (Nat.le_refl _)
  simp only [Nat.sub_self, Nat.pow_zero, Nat.div_one] at this
  omega

/-- The first code of the `i`-th code's run. -/
def runStart (l : Nat → Nat) (R : Nat) : Nat → Nat
  | 0 => 0
  | i + 1 => if Opens l R (i + 1) then i + 1 else runStart l R i

theorem runStart_le (l : Nat → Nat) (R : Nat) : ∀ i, runStart l R i ≤ i
  | 0 => Nat.le_refl _
  | i + 1 => by
    have := runStart_le l R i
    simp only [runStart]; split <;> omega

theorem runStart_mono (l : Nat → Nat) (R : Nat) : ∀ d i, runStart l R i ≤ runStart l R (i + d)
  | 0, _ => Nat.le_refl _
  | d + 1, i => by
    have := runStart_mono l R d i
    have := runStart_le l R (i + d)
    rw [← Nat.add_assoc]; simp only [runStart]; split <;> omega

theorem subSum_mono (l : Nat → Nat) (m R : Nat) : ∀ d a, subSum l m R a ≤ subSum l m R (a + d)
  | 0, _ => Nat.le_refl _
  | d + 1, a => by
    have := subSum_mono l m R d a
    rw [← Nat.add_assoc, subSum]; omega

/-- A long code's run opens at its first code, and its sub-table follows those
of the runs before. -/
theorem Codes.runStart_spec {p : Params} {m : Nat} (h : Codes p m) :
    ∀ i, i < m → p.R < p.l i →
      Opens p.l p.R (runStart p.l p.R i) ∧ pre p.l p.R (runStart p.l p.R i) = pre p.l p.R i ∧
      runEnd p.l m p.R (runStart p.l p.R i) = runEnd p.l m p.R i ∧
      subSum p.l m p.R (i + 1) = subSum p.l m p.R (runStart p.l p.R i) + 2 ^ (p.l (runEnd p.l m p.R i) - p.R)
  | 0, _, hR => by
    have ho : Opens p.l p.R 0 := ⟨hR, Or.inl rfl⟩
    simp [runStart, subSum, ho]
  | i + 1, hi, hR => by
    have hss : subSum p.l m p.R (i + 1 + 1) = subSum p.l m p.R (i + 1) +
        if Opens p.l p.R (i + 1) then 2 ^ (p.l (runEnd p.l m p.R (i + 1)) - p.R) else 0 := rfl
    by_cases ho : Opens p.l p.R (i + 1)
    · simp only [runStart, ho, ↓reduceIte, hss, true_and]
    · have hRi : p.R < p.l i := by
        refine Nat.lt_of_not_le fun hle => ho ⟨hR, Or.inr (Or.inl (by simpa using hle))⟩
      have hpe : pre p.l p.R (i + 1) = pre p.l p.R i :=
        Classical.byContradiction fun hne => ho ⟨hR, Or.inr (Or.inr (by simpa using Ne.symm hne))⟩
      obtain ⟨a, b, c, e⟩ := h.runStart_spec i (by omega) hRi
      have hre := runEnd_same p.l m p.R i hi hR hpe
      simp only [runStart, ho, ↓reduceIte, hss, Nat.add_zero, e, ← hre]
      exact ⟨a, b.trans hpe.symm, c, trivial⟩

/-- No index starts with two codes. -/
theorem Codes.disjoint {p : Params} {m : Nat} (h : Codes p m) (i j z : Nat) (hi : i < m) (hj : j < m)
    (hij : i ≠ j) (zi : z % 2 ^ p.l i = rev (p.l i) (seqCode p.l i))
    (zj : z % 2 ^ p.l j = rev (p.l j) (seqCode p.l j)) : False := by
  rcases Nat.lt_or_gt_of_ne hij with hlt | hlt
  · exact h.disjoint_lt j i z hj hi hlt zj zi
  · exact h.disjoint_lt i j z hi hj hlt zi zj

theorem rev_join (R d c y : Nat) (hy : y % 2 ^ d = rev d (c % 2 ^ d)) :
    (rev R (c / 2 ^ d) + 2 ^ R * y) % 2 ^ (R + d) = rev (R + d) c := by
  rw [mod_split _ _ _ _ (rev_lt _ _), hy, rev_split]

/-- Where the `k`-th code's sub-table starts: past the root table and the
sub-tables of the runs before. -/
def base (p : Params) (m k : Nat) : Nat := p.ts + 2 ^ p.R + subSum p.l m p.R k

/-- Root index `y` starts with the `j`-th code, one that fits the root. -/
def RootHit (p : Params) (j y : Nat) : Prop :=
  p.l j ≤ p.R ∧ y < 2 ^ p.R ∧ y % 2 ^ p.l j = rev (p.l j) (seqCode p.l j)

/-- Index `y` of its run's sub-table goes on with the rest of the `j`-th code. -/
def SubHit (p : Params) (m j y : Nat) : Prop :=
  p.R < p.l j ∧ y < 2 ^ (p.l (runEnd p.l m p.R j) - p.R) ∧
    y % 2 ^ (p.l j - p.R) = rev (p.l j - p.R) (seqCode p.l j % 2 ^ (p.l j - p.R))

/-- The `j`-th code's entry, `bits` of it past the index it is reached by. -/
def entry (p : Params) (j bits : Nat) : Nat := pack (p.ent j).1 bits (p.ent j).2

/-- The root entry of the run the `k`-th code opens. -/
def ptrEntry (p : Params) (m k : Nat) : Nat :=
  pack (p.l (runEnd p.l m p.R k) - p.R) p.R (2 ^ p.R + subSum p.l m p.R k)

/-- The table once the codes before the `i`-th are written. -/
structure TabOk (p : Params) (m i : Nat) (tab : Nat → Option Nat) : Prop where
  root : ∀ j y, j < i → RootHit p j y → tab (p.ts + y) = some (entry p j (p.l j))
  ptr : ∀ k, k ≤ i → k < m → Opens p.l p.R k → tab (p.ts + rev p.R (pre p.l p.R k)) = some (ptrEntry p m k)
  sub : ∀ j y, j < i → SubHit p m j y → tab (base p m (runStart p.l p.R j) + y) = some (entry p j (p.l j - p.R))

theorem Codes.root_ptr {p : Params} {m : Nat} (h : Codes p m) (j y k : Nat) (hj : j < m) (hk : k < m)
    (hy : RootHit p j y) (hR : p.R < p.l k) : y ≠ rev p.R (pre p.l p.R k) := by
  intro e
  obtain ⟨hjR, -, hyj⟩ := hy
  refine h.disjoint k j (rev (p.l k) (seqCode p.l k)) hk hj (fun e => by subst e; omega)
    (Nat.mod_eq_of_lt (rev_lt _ _)) ?_
  rw [← Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 hjR), huff_low _ _ _ (by omega), ← e, hyj]

theorem Codes.opens_pre_ne {p : Params} {m : Nat} (h : Codes p m) (k k' : Nat) (hkk : k < k') (hk' : k' < m)
    (ho : Opens p.l p.R k) (ho' : Opens p.l p.R k') : pre p.l p.R k ≠ pre p.l p.R k' := by
  intro e
  have hb := run_between h.mono p.R k (k' - 1) k' (by omega) (by omega) hk' ho.1 e
  obtain ⟨-, h0 | hle | hne⟩ := ho'
  · omega
  · omega
  · exact hne (hb.2.trans e)

theorem Codes.sub_sub {p : Params} {m : Nat} (h : Codes p m) (i j y : Nat) (hi : i < m) (hj : j < m)
    (hij : i ≠ j) (hp : pre p.l p.R i = pre p.l p.R j) (si : SubHit p m i y) (sj : SubHit p m j y) : False := by
  have key : ∀ c, SubHit p m c y →
      (rev p.R (pre p.l p.R c) + 2 ^ p.R * y) % 2 ^ p.l c = rev (p.l c) (seqCode p.l c) := by
    intro c hs
    have hj := rev_join p.R (p.l c - p.R) (seqCode p.l c) y hs.2.2
    have := hs.1
    rwa [show p.R + (p.l c - p.R) = p.l c by omega] at hj
  refine h.disjoint i j _ hi hj hij (key i si) ?_
  rw [hp]; exact key j sj

/-- Every entry the passes write survives the later ones. -/
theorem run_tab {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (hR0 : p.l 0 ≤ p.R) (hR32 : p.R < 32) (cnt : Nat → Nat)
    (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l m 0 k) :
    ∀ i, i ≤ m → TabOk p m i (run p cnt i).tab
  | 0, _ => ⟨fun _ _ hj => absurd hj (Nat.not_lt_zero _),
      fun k hk _ ho => absurd ho.1 (by rw [show k = 0 by omega]; omega), fun _ _ hj => absurd hj (Nat.not_lt_zero _)⟩
  | i + 1, hi => by
    have ih := run_tab h hfull hR0 hR32 cnt hcnt i (by omega)
    obtain ⟨hs, hl, hh, -, hc⟩ := run_at h cnt hcnt i (by omega)
    obtain ⟨ha, hb⟩ := run_layout h hfull hR0 hR32 cnt hcnt i (by omega)
    have h1 : 1 ≤ p.l i := Nat.le_trans h.first (by simpa using h.mono.le i 0 (by omega))
    have htab : ∀ x, (run p cnt (i + 1)).tab x =
        if (run p cnt i).Opening p ∧ x = p.ts + (run p cnt (i + 1)).low then
          some (pack (run p cnt (i + 1)).curr p.R ((run p cnt (i + 1)).next - p.ts))
        else if Fills (run p cnt i).next (run p cnt i).curr ((run p cnt i).len - (run p cnt i).drop)
            ((run p cnt i).huff / 2 ^ (run p cnt i).drop) x then
          some (pack (p.ent (run p cnt i).sym).1 ((run p cnt i).len - (run p cnt i).drop) (p.ent (run p cnt i).sym).2)
        else (run p cnt i).tab x := fun _ => rfl
    -- The pointer this pass writes: the next code's, where that code opens a run.
    have hopen : (run p cnt i).Opening p ↔ i + 1 < m ∧ Opens p.l p.R (i + 1) := by
      by_cases hi1 : i + 1 < m
      · obtain ⟨-, hl', hh', hd', -⟩ := run_at h cnt hcnt (i + 1) hi1
        rw [opening_iff h hR32 _ i hi1 hl' hd' hh' (fun hr => (ha hr).2.2.2.1) (fun hr => (hb hr).2.1)]
        exact ⟨fun o => ⟨hi1, o⟩, fun o => o.2⟩
      · refine ⟨fun o => absurd o.1 ?_, fun o => absurd o.1 hi1⟩
        have hrem := rem_succ p.l m i (p.l i) (by omega)
        rw [show i + 1 = m by omega, rem_end] at hrem
        simp at hrem
        have hlM : p.l i = p.M := by rw [show i = m - 1 by omega]; exact h.last
        have hcM : (run p cnt i).cnt p.M = 1 := by rw [← hlM, hc _ h1, hrem]
        simp [St.done', St.cnt', hl, hlM, hcM]
    have hptr : i + 1 < m → Opens p.l p.R (i + 1) →
        (run p cnt (i + 1)).low = rev p.R (pre p.l p.R (i + 1)) ∧
        pack (run p cnt (i + 1)).curr p.R ((run p cnt (i + 1)).next - p.ts) = ptrEntry p m (i + 1) := by
      intro hi1 ho
      obtain ⟨-, lo, cu, us, ne, -⟩ := (run_layout h hfull hR0 hR32 cnt hcnt (i + 1) hi1).2 ho.1
      have hss : subSum p.l m p.R (i + 1 + 1) = subSum p.l m p.R (i + 1) +
          if Opens p.l p.R (i + 1) then 2 ^ (p.l (runEnd p.l m p.R (i + 1)) - p.R) else 0 := rfl
      simp only [ho, ↓reduceIte] at hss
      refine ⟨lo, ?_⟩
      rw [ptrEntry, ← cu, show (run p cnt (i + 1)).next - p.ts = 2 ^ p.R + subSum p.l m p.R (i + 1) by
        rw [cu] at ne; omega]
    -- What this pass's own code writes.
    have hW : ∀ x, Fills (run p cnt i).next (run p cnt i).curr ((run p cnt i).len - (run p cnt i).drop)
        ((run p cnt i).huff / 2 ^ (run p cnt i).drop) x ↔
        (p.l i ≤ p.R ∧ ∃ y, x = p.ts + y ∧ RootHit p i y) ∨
        (p.R < p.l i ∧ ∃ y, x = base p m (runStart p.l p.R i) + y ∧ SubHit p m i y) := by
      intro x
      by_cases hRi : p.l i ≤ p.R
      · obtain ⟨d0, n0, c0, -, -⟩ := ha hRi
        simp only [Fills, d0, n0, c0, hl, hh, Nat.sub_zero, Nat.pow_zero, Nat.div_one, RootHit, hRi,
          true_and, show ¬ p.R < p.l i by omega, false_and, or_false]
        constructor
        · rintro ⟨a, b, c⟩; exact ⟨x - p.ts, by omega, b, c⟩
        · rintro ⟨y, rfl, b, c⟩; simp only [Nat.add_sub_cancel_left]; exact ⟨by omega, b, c⟩
      · obtain ⟨d0, -, c0, u0, n0, -⟩ := hb (by omega)
        obtain ⟨-, -, e0, s0⟩ := h.runStart_spec i (by omega) (by omega)
        have hnext : (run p cnt i).next = base p m (runStart p.l p.R i) := by
          rw [base]; rw [c0] at n0; omega
        have hhigh : (run p cnt i).huff / 2 ^ p.R = rev (p.l i - p.R) (seqCode p.l i % 2 ^ (p.l i - p.R)) := by
          rw [hh, ← rev_high, show p.R + (p.l i - p.R) = p.l i by omega]
        simp only [Fills, d0, hnext, c0, hl, hhigh, SubHit, hRi, false_and, false_or,
          show p.R < p.l i by omega, true_and]
        constructor
        · rintro ⟨a, b, c⟩; exact ⟨x - base p m (runStart p.l p.R i), by omega, b, c⟩
        · rintro ⟨y, rfl, b, c⟩; simp only [Nat.add_sub_cancel_left]; exact ⟨by omega, b, c⟩
    have hbase : ∀ k, p.ts + 2 ^ p.R ≤ base p m k := fun k => by rw [base]; omega
    have hptrlt : ∀ k, p.ts + rev p.R (pre p.l p.R k) < p.ts + 2 ^ p.R := fun k => by
      have := rev_lt p.R (pre p.l p.R k); omega
    refine ⟨fun j y hj hy => ?_, fun k hk hkm ho => ?_, fun j y hj hy => ?_⟩
    · -- a root entry
      rw [htab]
      have hnp : ¬ ((run p cnt i).Opening p ∧ p.ts + y = p.ts + (run p cnt (i + 1)).low) := by
        rintro ⟨o, e⟩
        obtain ⟨hi1, ho⟩ := hopen.mp o
        rw [(hptr hi1 ho).1] at e
        exact h.root_ptr j y (i + 1) (by omega) hi1 hy ho.1 (by omega)
      simp only [hnp, ↓reduceIte]
      rcases Nat.lt_or_ge j i with hji | hji
      · have hnw : ¬ Fills (run p cnt i).next (run p cnt i).curr ((run p cnt i).len - (run p cnt i).drop)
            ((run p cnt i).huff / 2 ^ (run p cnt i).drop) (p.ts + y) := by
          rw [hW]
          rintro (⟨-, y', e, hy'⟩ | ⟨-, y', e, -⟩)
          · rw [show y' = y by omega] at hy'
            exact h.disjoint i j y (by omega) (by omega) (by omega) hy'.2.2 hy.2.2
          · have := hbase (runStart p.l p.R i); have := hy.2.1; omega
        simp only [hnw, ↓reduceIte]
        exact ih.root j y hji hy
      · rw [show j = i by omega] at hy ⊢
        have hw := (hW _).mpr (Or.inl ⟨hy.1, y, rfl, hy⟩)
        simp only [hw, ↓reduceIte]
        simp only [hs, hl, entry, (ha hy.1).1, Nat.sub_zero]
    · -- a pointer
      rw [htab]
      rcases Nat.lt_or_ge k (i + 1) with hki | hki
      · have hnp : ¬ ((run p cnt i).Opening p ∧
            p.ts + rev p.R (pre p.l p.R k) = p.ts + (run p cnt (i + 1)).low) := by
          rintro ⟨o, e⟩
          obtain ⟨hi1, ho'⟩ := hopen.mp o
          rw [(hptr hi1 ho').1] at e
          exact h.opens_pre_ne k (i + 1) hki hi1 ho ho'
            (rev_inj _ _ _ (h.pre_lt _ hkm (by have := ho.1; omega)) (h.pre_lt _ hi1 (by have := ho'.1; omega))
              (by omega))
        have hnw : ¬ Fills (run p cnt i).next (run p cnt i).curr ((run p cnt i).len - (run p cnt i).drop)
            ((run p cnt i).huff / 2 ^ (run p cnt i).drop) (p.ts + rev p.R (pre p.l p.R k)) := by
          rw [hW]
          rintro (⟨-, y', e, hy'⟩ | ⟨-, y', e, -⟩)
          · rw [show y' = rev p.R (pre p.l p.R k) by omega] at hy'
            exact h.root_ptr i _ k (by omega) hkm hy' ho.1 rfl
          · have := hbase (runStart p.l p.R i); have := hptrlt k; omega
        simp only [hnp, hnw, ↓reduceIte]
        exact ih.ptr k (by omega) hkm ho
      · rw [show k = i + 1 by omega] at ho hkm ⊢
        obtain ⟨lo, pe⟩ := hptr hkm ho
        have hw : (run p cnt i).Opening p ∧
            p.ts + rev p.R (pre p.l p.R (i + 1)) = p.ts + (run p cnt (i + 1)).low := ⟨hopen.mpr ⟨hkm, ho⟩, by rw [lo]⟩
        simp only [hw, and_self, ↓reduceIte, pe]
    · -- a sub-table entry
      rw [htab]
      have hnp : ¬ ((run p cnt i).Opening p ∧
          base p m (runStart p.l p.R j) + y = p.ts + (run p cnt (i + 1)).low) := by
        rintro ⟨o, e⟩
        obtain ⟨hi1, ho'⟩ := hopen.mp o
        rw [(hptr hi1 ho').1] at e
        have := hbase (runStart p.l p.R j); have := hptrlt (i + 1); omega
      simp only [hnp, ↓reduceIte]
      obtain ⟨oj, pj, ej, sj⟩ := h.runStart_spec j (by omega) hy.1
      rcases Nat.lt_or_ge j i with hji | hji
      · have hnw : ¬ Fills (run p cnt i).next (run p cnt i).curr ((run p cnt i).len - (run p cnt i).drop)
            ((run p cnt i).huff / 2 ^ (run p cnt i).drop) (base p m (runStart p.l p.R j) + y) := by
          rw [hW]
          rintro (⟨-, y', e, hy'⟩ | ⟨hRi, y', e, hy'⟩)
          · have := hbase (runStart p.l p.R j); have := hy'.2.1; omega
          · obtain ⟨oi, pi, ei, si⟩ := h.runStart_spec i (by omega) hRi
            by_cases hrs : runStart p.l p.R j = runStart p.l p.R i
            · rw [hrs, Nat.add_left_cancel_iff] at e
              subst e
              exact h.sub_sub i j y (by omega) (by omega) (by omega) (pi.symm.trans (hrs ▸ pj)) hy' hy
            · have hle := runStart_mono p.l p.R (i - j) j
              rw [show j + (i - j) = i by omega] at hle
              have hlt : runStart p.l p.R j + 1 ≤ runStart p.l p.R i := by omega
              have hm := subSum_mono p.l m p.R (runStart p.l p.R i - (runStart p.l p.R j + 1))
                (runStart p.l p.R j + 1)
              rw [show runStart p.l p.R j + 1 + (runStart p.l p.R i - (runStart p.l p.R j + 1)) =
                runStart p.l p.R i by omega, subSum] at hm
              simp only [oj, ↓reduceIte, ej] at hm
              have := hy.2.1
              rw [base, base] at e
              omega
        simp only [hnw, ↓reduceIte]
        exact ih.sub j y hji hy
      · rw [show j = i by omega] at hy ⊢
        have hw := (hW _).mpr (Or.inr ⟨hy.1, y, rfl, hy⟩)
        simp only [hw, ↓reduceIte]
        simp only [hs, hl, entry, (hb hy.1).1]

/-- Every bit string starts with a code. -/
theorem Codes.cover {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M) (b : Nat) :
    ∃ i, i < m ∧ b % 2 ^ p.l i = rev (p.l i) (seqCode p.l i) := by
  have hpos := h.pos
  have hv : rev p.M b < (seqCode p.l (m - 1) + 1) * 2 ^ (p.M - p.l (m - 1)) := by
    rw [hfull, h.last, Nat.sub_self, Nat.pow_zero, Nat.mul_one]; exact rev_lt _ _
  obtain ⟨i, hi, lo, hi'⟩ := seqCode_cover p.M (m - 1) (by rw [show m - 1 + 1 = m by omega]; exact h.mono)
    (fun i hi => h.le_M i (by omega)) _ hv
  have hiM := h.le_M i (by omega)
  have hq : rev p.M b / 2 ^ (p.M - p.l i) = seqCode p.l i := Nat.div_eq_of_lt_le lo hi'
  refine ⟨i, by omega, ?_⟩
  have := rev_low (p.M - p.l i) (p.l i) (rev p.M b)
  rw [show p.l i + (p.M - p.l i) = p.M by omega, hq] at this
  rw [← this, rev_rev, Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 hiM)]

/-- The finished table holds, at the root index of each bit string's first `R`
bits, the entry of the code the string starts with, or for a code longer than
the root a pointer to the sub-table entry that holds it.
`TranslatedInflateDecode.decode_yields` states how the decoder reads them. -/
theorem run_decode {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (hR0 : p.l 0 ≤ p.R) (hR32 : p.R < 32) (cnt : Nat → Nat)
    (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l m 0 k) (b : Nat) :
    ∃ i, i < m ∧ b % 2 ^ p.l i = rev (p.l i) (seqCode p.l i) ∧
      (p.l i ≤ p.R → (run p cnt m).tab (p.ts + b % 2 ^ p.R) = some (entry p i (p.l i))) ∧
      (p.R < p.l i →
        (run p cnt m).tab (p.ts + b % 2 ^ p.R) = some (ptrEntry p m (runStart p.l p.R i)) ∧
        (run p cnt m).tab (base p m (runStart p.l p.R i) + b / 2 ^ p.R % 2 ^ (p.l (runEnd p.l m p.R i) - p.R)) =
          some (entry p i (p.l i - p.R))) := by
  obtain ⟨i, hi, hb⟩ := h.cover hfull b
  have T := run_tab h hfull hR0 hR32 cnt hcnt m (Nat.le_refl _)
  refine ⟨i, hi, hb, fun hR => T.root i _ hi ⟨hR, Nat.mod_lt _ (Nat.two_pow_pos _), ?_⟩, fun hR => ?_⟩
  · rw [Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 hR), hb]
  obtain ⟨o, pe, e, -⟩ := h.runStart_spec i hi hR
  have hrs := runStart_le p.l p.R i
  have hlow : b % 2 ^ p.R = rev p.R (pre p.l p.R (runStart p.l p.R i)) := by
    rw [pe, ← huff_low _ _ _ (by omega), ← hb, Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 (by omega : p.R ≤ p.l i))]
  refine ⟨by rw [hlow]; exact T.ptr _ (by omega) (by omega) o, ?_⟩
  obtain ⟨a, b', -, -, -⟩ := runEnd_spec h.mono p.R (m - i - 1) i (by omega) hR
  have hle := h.mono.le (runEnd p.l m p.R i - i) i (by omega)
  rw [show i + (runEnd p.l m p.R i - i) = runEnd p.l m p.R i by omega] at hle
  refine T.sub i _ hi ⟨hR, Nat.mod_lt _ (Nat.two_pow_pos _), ?_⟩
  rw [Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 (by omega : p.l i - p.R ≤ p.l (runEnd p.l m p.R i) - p.R)),
    ← Nat.mod_mul_right_div_self, ← Nat.pow_add, show p.R + (p.l i - p.R) = p.l i by omega, hb]
  have := rev_high (p.l i - p.R) p.R (seqCode p.l i)
  rwa [show p.R + (p.l i - p.R) = p.l i by omega] at this

/-! ## How many entries the table takes

The root table takes `2 ^ R` entries and each run's sub-table `2 ^ (X - R)`,
`X` the run's longest length. Counted by length instead, the runs that reach
length `L` are those under the root indices the codes of length `L` or more
start in: at most the root indices past where the shorter codes end. -/

/-- How many of the first `k` indices satisfy `P`. -/
def countBelow (P : Nat → Prop) [DecidablePred P] : Nat → Nat
  | 0 => 0
  | k + 1 => countBelow P k + if P k then 1 else 0

theorem countBelow_mono (P Q : Nat → Prop) [DecidablePred P] [DecidablePred Q] :
    ∀ k, (∀ j, j < k → P j → Q j) → countBelow P k ≤ countBelow Q k
  | 0, _ => Nat.le_refl _
  | k + 1, h => by
    have := countBelow_mono P Q k (fun j hj => h j (by omega))
    simp only [countBelow]
    by_cases hp : P k
    · simp only [hp, h k (by omega) hp, ↓reduceIte]; omega
    · simp only [hp, ↓reduceIte]; split <;> omega

theorem countBelow_zero (P : Nat → Prop) [DecidablePred P] :
    ∀ k, (∀ j, j < k → ¬ P j) → countBelow P k = 0
  | 0, _ => rfl
  | k + 1, h => by
    simp only [countBelow, countBelow_zero P k (fun j hj => h j (by omega)), h k (by omega), ↓reduceIte]

/-- The runs from the `j0`-th code on start at distinct root indices, in
increasing order. -/
theorem Codes.openers_le {p : Params} {m : Nat} (h : Codes p m) (j0 : Nat) (ho : Opens p.l p.R j0) :
    ∀ d, j0 + 1 + d ≤ m →
      countBelow (fun j => j0 ≤ j ∧ Opens p.l p.R j) (j0 + 1 + d) + pre p.l p.R j0 ≤ pre p.l p.R (j0 + d) + 1
  | 0, _ => by
    have := countBelow_zero (fun j => j0 ≤ j ∧ Opens p.l p.R j) j0 (fun j hj hp => by omega)
    simp only [countBelow, Nat.add_zero, this, Nat.le_refl, ho, and_self, ↓reduceIte]
    omega
  | d + 1, hk => by
    have ih := h.openers_le j0 ho d (by omega)
    have hlong : p.R < p.l (j0 + d) := by
      have := h.mono.le d j0 (by omega); have := ho.1; omega
    have hpm := pre_mono h.mono p.R (j0 + d) (j0 + d + 1) (by omega) (by omega) (by omega)
    rw [show j0 + 1 + (d + 1) = j0 + 1 + d + 1 by omega, countBelow]
    by_cases hk' : Opens p.l p.R (j0 + 1 + d)
    · have hne : pre p.l p.R (j0 + d) ≠ pre p.l p.R (j0 + d + 1) := by
        obtain ⟨-, h0 | hle | hne⟩ := hk'
        · omega
        · simp only [show j0 + 1 + d - 1 = j0 + d by omega] at hle; omega
        · simpa [show j0 + 1 + d - 1 = j0 + d by omega, show j0 + 1 + d = j0 + d + 1 by omega] using hne
      simp only [show j0 ≤ j0 + 1 + d by omega, hk', and_self, ↓reduceIte]
      rw [show j0 + (d + 1) = j0 + d + 1 by omega]
      omega
    · simp only [hk', and_false, ↓reduceIte, Nat.add_zero]
      rw [show j0 + (d + 1) = j0 + d + 1 by omega]
      omega

/-- The runs that reach length `L` start at or after the run of the first code
that long. -/
theorem Codes.reach_le {p : Params} {m : Nat} (h : Codes p m) (L iL : Nat) (hRL : p.R < L) (hiL : iL < m)
    (hlen : L ≤ p.l iL) (hfirst : iL = 0 ∨ p.l (iL - 1) < L) :
    countBelow (fun j => Opens p.l p.R j ∧ L ≤ p.l (runEnd p.l m p.R j)) m + pre p.l p.R iL ≤ 2 ^ p.R := by
  obtain ⟨o, pe, -, -⟩ := h.runStart_spec iL hiL (by omega)
  have hrs := runStart_le p.l p.R iL
  generalize hj0 : runStart p.l p.R iL = j0 at o pe hrs
  have hsub : countBelow (fun j => Opens p.l p.R j ∧ L ≤ p.l (runEnd p.l m p.R j)) m ≤
      countBelow (fun j => j0 ≤ j ∧ Opens p.l p.R j) m := by
    refine countBelow_mono _ _ m fun j hj ⟨oj, hX⟩ => ⟨Nat.le_of_not_lt fun hlt => ?_, oj⟩
    obtain ⟨a, b, c, e, -⟩ := runEnd_spec h.mono p.R (m - j - 1) j (by omega) oj.1
    by_cases hre : j0 ≤ runEnd p.l m p.R j
    · -- the run of `j` would hold the code before `j0`, and `j0` opens none
      have h1 := run_between h.mono p.R j (j0 - 1) (runEnd p.l m p.R j) (by omega) (by omega) b oj.1 e.symm
      have h2 := run_between h.mono p.R j j0 (runEnd p.l m p.R j) (by omega) hre b oj.1 e.symm
      obtain ⟨-, h0 | hle | hne⟩ := o
      · omega
      · omega
      · exact hne (h1.2.trans h2.2.symm)
    · have hl := h.mono.le (iL - 1 - runEnd p.l m p.R j) (runEnd p.l m p.R j) (by omega)
      rw [show runEnd p.l m p.R j + (iL - 1 - runEnd p.l m p.R j) = iL - 1 by omega] at hl
      omega
  have := h.openers_le j0 o (m - 1 - j0) (by omega)
  rw [show j0 + 1 + (m - 1 - j0) = m by omega, show j0 + (m - 1 - j0) = m - 1 by omega] at this
  have hlast := h.pre_lt (m - 1) (by have := h.pos; omega) (by
    have := h.le_M iL hiL; have := h.last; omega)
  omega

/-- How many runs reach length `L`. -/
def reach (l : Nat → Nat) (m R L : Nat) : Nat :=
  countBelow (fun j => Opens l R j ∧ L ≤ l (runEnd l m R j)) m

/-- The runs reaching length `L` start in the root indices the codes shorter
than `L` leave. -/
theorem Codes.reach_kraft {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (L : Nat) (hRL : p.R < L) : reach p.l m p.R L + kraft p.l m 0 (L - 1) / 2 ^ (L - 1 - p.R) ≤ 2 ^ p.R := by
  have hpos := h.pos
  by_cases hL : L ≤ p.M
  · obtain ⟨iL, ⟨hiL, hlong⟩, hfirst⟩ :=
      first_longer p.l m (L - 1) ⟨m - 1, by omega, by have := h.last; omega⟩
    have hK := (kraft_front h.mono (L - 1) iL hiL hlong).2 hfirst
    have hpre : pre p.l p.R iL = kraft p.l m 0 (L - 1) / 2 ^ (L - 1 - p.R) := by
      rw [hK, Nat.div_div_eq_div_mul, ← Nat.pow_add, pre]
      congr 2; omega
    rw [← hpre]
    exact h.reach_le L iL hRL hiL (by omega) (by omega)
  · have h0 : reach p.l m p.R L = 0 := countBelow_zero _ m fun j hj ⟨oj, hX⟩ => by
      obtain ⟨-, b, -⟩ := runEnd_spec h.mono p.R (m - j - 1) j (by omega) oj.1
      have := h.le_M _ b; omega
    have hK := h.kraft_full hfull (L - 1) fun i hi => by have := h.le_M i hi; omega
    rw [h0, hK, Nat.pow_div (by omega) (by omega), show L - 1 - (L - 1 - p.R) = p.R by omega]
    omega

/-- What a run of longest length `R + n` adds at its `n`-th length past the root. -/
def weight (R L : Nat) : Nat := if L = R + 1 then 2 else 2 ^ (L - R - 1)

/-- `f a + … + f (a + n - 1)`. -/
def sumFrom (f : Nat → Nat) (a : Nat) : Nat → Nat
  | 0 => 0
  | n + 1 => sumFrom f a n + f (a + n)

theorem sumFrom_add (f g : Nat → Nat) (a : Nat) :
    ∀ n, sumFrom (fun x => f x + g x) a n = sumFrom f a n + sumFrom g a n
  | 0 => rfl
  | n + 1 => by simp only [sumFrom, sumFrom_add f g a n]; omega

theorem sumFrom_weight (R : Nat) : ∀ n, 1 ≤ n → sumFrom (weight R) (R + 1) n = 2 ^ n
  | 0, h => absurd h (by omega)
  | 1, _ => by simp [sumFrom, weight]
  | n + 2, _ => by
    rw [show sumFrom (weight R) (R + 1) (n + 2) = sumFrom (weight R) (R + 1) (n + 1) + weight R (R + 1 + (n + 1))
      from rfl, sumFrom_weight R (n + 1) (by omega)]
    simp only [weight, show ¬ R + 1 + (n + 1) = R + 1 by omega, ↓reduceIte,
      show R + 1 + (n + 1) - R - 1 = n + 1 by omega, Nat.pow_succ]
    omega

/-- The weights up to length `X` sum to the entries of a sub-table `X - R` bits wide. -/
theorem sumFrom_weight_upto (R X : Nat) (hX : R < X) :
    ∀ n, X - R ≤ n → sumFrom (fun L => weight R L * if L ≤ X then 1 else 0) (R + 1) n = 2 ^ (X - R) := by
  have below : ∀ n, n ≤ X - R →
      sumFrom (fun L => weight R L * if L ≤ X then 1 else 0) (R + 1) n = sumFrom (weight R) (R + 1) n := by
    intro n
    induction n with
    | zero => intro; rfl
    | succ n ih => intro hn; simp only [sumFrom, ih (by omega), show R + 1 + n ≤ X by omega, ↓reduceIte, Nat.mul_one]
  intro n hn
  induction n with
  | zero => omega
  | succ n ih =>
    by_cases he : n + 1 = X - R
    · rw [below _ (by omega), he, sumFrom_weight R _ (by omega)]
    · simp only [sumFrom, ih (by omega), show ¬ R + 1 + n ≤ X by omega, ↓reduceIte, Nat.mul_zero, Nat.add_zero]

theorem sumFrom_zero (a : Nat) : ∀ n, sumFrom (fun _ => 0) a n = 0
  | 0 => rfl
  | n + 1 => by simp only [sumFrom, sumFrom_zero a n]

theorem sumFrom_one (v a : Nat) :
    ∀ n, sumFrom (fun k => if v = k then 1 else 0) a n = if a ≤ v ∧ v < a + n then 1 else 0
  | 0 => by simp [sumFrom]
  | n + 1 => by
    simp only [sumFrom, sumFrom_one v a n]
    by_cases h1 : v = a + n
    · simp only [h1, ↓reduceIte, Nat.le_add_right, true_and, show ¬ a + n < a + n by omega,
        show a + n < a + (n + 1) by omega]
    · simp only [h1, ↓reduceIte, Nat.add_zero]
      by_cases h2 : a ≤ v ∧ v < a + n
      · simp only [h2, and_self, ↓reduceIte, show v < a + (n + 1) by omega]
      · simp only [h2, ↓reduceIte]
        split <;> omega

/-- The sub-tables' entries, counted by length: at each length past the root,
the runs that reach it. -/
theorem Codes.subSum_reach {p : Params} {m : Nat} (h : Codes p m) (n : Nat) (hn : p.M ≤ p.R + n) :
    ∀ k, k ≤ m → subSum p.l m p.R k = sumFrom (fun L => weight p.R L *
      countBelow (fun j => Opens p.l p.R j ∧ L ≤ p.l (runEnd p.l m p.R j)) k) (p.R + 1) n
  | 0, _ => (sumFrom_zero _ n).symm
  | k + 1, hk => by
    rw [subSum, h.subSum_reach n hn k (by omega)]
    have hsplit : (fun L => weight p.R L *
        countBelow (fun j => Opens p.l p.R j ∧ L ≤ p.l (runEnd p.l m p.R j)) (k + 1)) =
        fun L => weight p.R L * countBelow (fun j => Opens p.l p.R j ∧ L ≤ p.l (runEnd p.l m p.R j)) k +
          weight p.R L * if Opens p.l p.R k ∧ L ≤ p.l (runEnd p.l m p.R k) then 1 else 0 :=
      funext fun L => by simp only [countBelow, Nat.mul_add]
    rw [hsplit, sumFrom_add]
    congr 1
    by_cases ho : Opens p.l p.R k
    · obtain ⟨-, b, c, -⟩ := runEnd_spec h.mono p.R (m - k - 1) k (by omega) ho.1
      have := h.le_M _ b
      simp only [ho, true_and, ↓reduceIte]
      exact (sumFrom_weight_upto p.R _ c n (by omega)).symm
    · simp only [ho, false_and, ↓reduceIte, Nat.mul_zero]
      exact (sumFrom_zero _ n).symm

theorem Codes.subSum_even {p : Params} {m : Nat} (h : Codes p m) : ∀ k, k ≤ m → subSum p.l m p.R k % 2 = 0
  | 0, _ => rfl
  | k + 1, hk => by
    have ih := h.subSum_even k (by omega)
    rw [subSum]
    split
    · rename_i ho
      have := (runEnd_spec h.mono p.R (m - k - 1) k (by omega) ho.1).2.2.1
      rw [show p.l (runEnd p.l m p.R k) - p.R = (p.l (runEnd p.l m p.R k) - p.R - 1) + 1 by omega,
        Nat.pow_succ]
      omega
    · omega

/-- Every code has a length from 1 to 15, so the counts of the lengths sum to the codes. -/
theorem rem_sum (l : Nat → Nat) (m : Nat) (hl : ∀ i, i < m → 1 ≤ l i ∧ l i ≤ 15) :
    ∀ d i, m = i + d → sumFrom (rem l m i) 1 15 = d
  | 0, i, h => by
    rw [show i = m by omega, show rem l m m = fun _ => 0 from funext fun k => rem_end l m k]
    exact sumFrom_zero 1 15
  | d + 1, i, h => by
    have hi := hl i (by omega)
    rw [show rem l m i = fun k => (if l i = k then 1 else 0) + rem l m (i + 1) k from
      funext fun k => rem_succ l m i k (by omega), sumFrom_add, sumFrom_one, rem_sum l m hl d (i + 1) (by omega)]
    simp only [show 1 ≤ l i ∧ l i < 1 + 15 by omega, and_self, ↓reduceIte]
    omega

/-- The facts the bounds read, for codes at most 15 bits long: the slots each
depth's codes take, and how many runs reach each length past the root. -/
theorem Codes.slots {p : Params} {m : Nat} (h : Codes p m) (hM : p.M ≤ 15) :
    kraft p.l m 0 0 = 0 ∧ sumFrom (rem p.l m 0) 1 15 = m ∧
      ∀ D, kraft p.l m 0 (D + 1) = 2 * kraft p.l m 0 D + rem p.l m 0 (D + 1) := by
  have hl : ∀ i, i < m → 1 ≤ p.l i ∧ p.l i ≤ 15 := fun i hi =>
    ⟨Nat.le_trans h.first (by simpa using h.mono.le i 0 (by omega)), Nat.le_trans (h.le_M i hi) hM⟩
  exact ⟨kraft_zero p.l m 0 m 0 (by omega) (fun j _ hj => (hl j hj).1), rem_sum p.l m hl m 0 (by omega),
    fun D => kraft_step p.l m D m 0 (by omega)⟩

/-- Slots at depths 1 to 9, each depth at least doubling the last: where the
codes leave at least 738 of them taken, depth 9 holds two more than the depths
above it together. -/
theorem enough_chain (K1 K2 K3 K4 K5 K6 K7 K8 K9 : Nat)
    (d2 : 2 * K1 ≤ K2) (d3 : 2 * K2 ≤ K3) (d4 : 2 * K3 ≤ K4) (d5 : 2 * K4 ≤ K5)
    (d6 : 2 * K5 ≤ K6) (d7 : 2 * K6 ≤ K7) (d8 : 2 * K7 ≤ K8) (d9 : 2 * K8 ≤ K9) (h9 : K9 ≤ 512)
    (hb : 738 ≤ K1 + K2 + K3 + K4 + K5 + K6 + K7 + K8 + K9) :
    K1 + K2 + K3 + K4 + K5 + K6 + K7 + K8 + 2 ≤ K9 := by
  omega

/-- `B` times a count of root indices whose first `⌊K / B⌋` are taken. -/
theorem ceil_le (t K B P : Nat) (hB : 0 < B) (h : t + K / B ≤ P) : B * t + K + 1 ≤ P * B + B := by
  have hd := Nat.div_add_mod K B
  have hr := Nat.mod_lt K hB
  have := Nat.mul_le_mul_left B h
  rw [Nat.mul_add] at this
  rw [Nat.mul_comm P B]
  omega

/-- The slots of depths 0 to 15, from the codes of each length: they sum to
what depth 15 holds less the codes, and each depth at least doubles the last. -/
theorem enough_slots (m K0 K1 K2 K3 K4 K5 K6 K7 K8 K9 K10 K11 K12 K13 K14 K15
    c1 c2 c3 c4 c5 c6 c7 c8 c9 c10 c11 c12 c13 c14 c15 : Nat)
    (hc : 0 + c1 + c2 + c3 + c4 + c5 + c6 + c7 + c8 + c9 + c10 + c11 + c12 + c13 + c14 + c15 = m)
    (k0 : K0 = 0) (s1 : K1 = 2 * K0 + c1) (s2 : K2 = 2 * K1 + c2) (s3 : K3 = 2 * K2 + c3)
    (s4 : K4 = 2 * K3 + c4) (s5 : K5 = 2 * K4 + c5) (s6 : K6 = 2 * K5 + c6) (s7 : K7 = 2 * K6 + c7)
    (s8 : K8 = 2 * K7 + c8) (s9 : K9 = 2 * K8 + c9) (s10 : K10 = 2 * K9 + c10) (s11 : K11 = 2 * K10 + c11)
    (s12 : K12 = 2 * K11 + c12) (s13 : K13 = 2 * K12 + c13) (s14 : K14 = 2 * K13 + c14)
    (s15 : K15 = 2 * K14 + c15) (k15 : K15 = 32768) :
    m + K1 + K2 + K3 + K4 + K5 + K6 + K7 + K8 + K9 + K10 + K11 + K12 + K13 + K14 = 32768 ∧
    2 * K1 ≤ K2 ∧ 2 * K2 ≤ K3 ∧ 2 * K3 ≤ K4 ∧ 2 * K4 ≤ K5 ∧ 2 * K5 ≤ K6 ∧ 2 * K6 ≤ K7 ∧ 2 * K7 ≤ K8 ∧
    2 * K8 ≤ K9 ∧ K10 ≤ 1024 ∧ K11 ≤ 2048 ∧ K12 ≤ 4096 ∧ K13 ≤ 8192 ∧ K14 ≤ 16384 := by
  subst k0 s1 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 s12 s13 s14 hc
  omega

/-- The arithmetic of `enough_lens`: the sub-table entries are even, and the
runs reaching each length are bounded by the slots the shorter codes leave. -/
theorem enough_lens_arith (m S t10 t11 t12 t13 t14 t15 K1 K2 K3 K4 K5 K6 K7 K8 K9 K10 K11 K12 K13 K14 : Nat)
    (hm : m ≤ 286) (hE : S % 2 = 0) (hS : S = 2 * t10 + 2 * t11 + 4 * t12 + 8 * t13 + 16 * t14 + 32 * t15)
    (budget : m + K1 + K2 + K3 + K4 + K5 + K6 + K7 + K8 + K9 + K10 + K11 + K12 + K13 + K14 = 32768)
    (d2 : 2 * K1 ≤ K2) (d3 : 2 * K2 ≤ K3) (d4 : 2 * K3 ≤ K4) (d5 : 2 * K4 ≤ K5)
    (d6 : 2 * K5 ≤ K6) (d7 : 2 * K6 ≤ K7) (d8 : 2 * K7 ≤ K8) (d9 : 2 * K8 ≤ K9)
    (e10 : K10 ≤ 1024) (e11 : K11 ≤ 2048) (e12 : K12 ≤ 4096) (e13 : K13 ≤ 8192) (e14 : K14 ≤ 16384)
    (b10 : t10 + K9 ≤ 512) (b11 : 2 * t11 + K10 + 1 ≤ 512 * 2 + 2) (b12 : 4 * t12 + K11 + 1 ≤ 512 * 4 + 4)
    (b13 : 8 * t13 + K12 + 1 ≤ 512 * 8 + 8) (b14 : 16 * t14 + K13 + 1 ≤ 512 * 16 + 16)
    (b15 : 32 * t15 + K14 + 1 ≤ 512 * 32 + 32) : 512 + S ≤ 852 := by
  have chain := enough_chain K1 K2 K3 K4 K5 K6 K7 K8 K9 d2 d3 d4 d5 d6 d7 d8 d9 (by omega) (by omega)
  clear d2 d3 d4 d5 d6 d7 d8 d9 e10 e11 e12 e13 e14
  omega

/-- A literal/length code of at most 286 symbols takes at most 852 entries
under a 9-bit root: the 2 ^ 9 root entries and 340 in sub-tables. -/
theorem Codes.enough_lens {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (hR : p.R = 9) (hM : p.M ≤ 15) (hm : m ≤ 286) : 2 ^ p.R + subSum p.l m p.R m ≤ 852 := by
  have hS := h.subSum_reach 6 (by omega) m (Nat.le_refl _)
  have hE := h.subSum_even m (Nat.le_refl _)
  have r10 := h.reach_kraft hfull 10 (by omega)
  have r11 := h.reach_kraft hfull 11 (by omega)
  have r12 := h.reach_kraft hfull 12 (by omega)
  have r13 := h.reach_kraft hfull 13 (by omega)
  have r14 := h.reach_kraft hfull 14 (by omega)
  have r15 := h.reach_kraft hfull 15 (by omega)
  have k15 := h.kraft_full hfull 15 fun i hi => Nat.le_trans (h.le_M i hi) hM
  obtain ⟨k0, hc, hk⟩ := h.slots hM
  have s1 := hk 0; have s2 := hk 1; have s3 := hk 2; have s4 := hk 3; have s5 := hk 4; have s6 := hk 5
  have s7 := hk 6; have s8 := hk 7; have s9 := hk 8; have s10 := hk 9; have s11 := hk 10; have s12 := hk 11
  have s13 := hk 12; have s14 := hk 13; have s15 := hk 14
  clear hk
  simp only [hR, reach, sumFrom, weight, Nat.reduceAdd, Nat.reduceSub, Nat.reducePow, ↓reduceIte, Nat.div_one]
    at hS hE r10 r11 r12 r13 r14 r15 k15 hc s1 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 s12 s13 s14 s15 ⊢
  clear h hfull hR hM
  generalize subSum p.l m 9 m = S at *
  generalize countBelow (fun j => Opens p.l 9 j ∧ 10 ≤ p.l (runEnd p.l m 9 j)) m = t10 at *
  generalize countBelow (fun j => Opens p.l 9 j ∧ 11 ≤ p.l (runEnd p.l m 9 j)) m = t11 at *
  generalize countBelow (fun j => Opens p.l 9 j ∧ 12 ≤ p.l (runEnd p.l m 9 j)) m = t12 at *
  generalize countBelow (fun j => Opens p.l 9 j ∧ 13 ≤ p.l (runEnd p.l m 9 j)) m = t13 at *
  generalize countBelow (fun j => Opens p.l 9 j ∧ 14 ≤ p.l (runEnd p.l m 9 j)) m = t14 at *
  generalize countBelow (fun j => Opens p.l 9 j ∧ 15 ≤ p.l (runEnd p.l m 9 j)) m = t15 at *
  generalize kraft p.l m 0 0 = K0 at *; generalize kraft p.l m 0 1 = K1 at *
  generalize kraft p.l m 0 2 = K2 at *; generalize kraft p.l m 0 3 = K3 at *
  generalize kraft p.l m 0 4 = K4 at *; generalize kraft p.l m 0 5 = K5 at *
  generalize kraft p.l m 0 6 = K6 at *; generalize kraft p.l m 0 7 = K7 at *
  generalize kraft p.l m 0 8 = K8 at *; generalize kraft p.l m 0 9 = K9 at *
  generalize kraft p.l m 0 10 = K10 at *; generalize kraft p.l m 0 11 = K11 at *
  generalize kraft p.l m 0 12 = K12 at *; generalize kraft p.l m 0 13 = K13 at *
  generalize kraft p.l m 0 14 = K14 at *; generalize kraft p.l m 0 15 = K15 at *
  generalize rem p.l m 0 1 = c1 at *; generalize rem p.l m 0 2 = c2 at *
  generalize rem p.l m 0 3 = c3 at *; generalize rem p.l m 0 4 = c4 at *
  generalize rem p.l m 0 5 = c5 at *; generalize rem p.l m 0 6 = c6 at *
  generalize rem p.l m 0 7 = c7 at *; generalize rem p.l m 0 8 = c8 at *
  generalize rem p.l m 0 9 = c9 at *; generalize rem p.l m 0 10 = c10 at *
  generalize rem p.l m 0 11 = c11 at *; generalize rem p.l m 0 12 = c12 at *
  generalize rem p.l m 0 13 = c13 at *; generalize rem p.l m 0 14 = c14 at *
  generalize rem p.l m 0 15 = c15 at *
  obtain ⟨budget, d2, d3, d4, d5, d6, d7, d8, d9, e10, e11, e12, e13, e14⟩ :=
    enough_slots m K0 K1 K2 K3 K4 K5 K6 K7 K8 K9 K10 K11 K12 K13 K14 K15
      c1 c2 c3 c4 c5 c6 c7 c8 c9 c10 c11 c12 c13 c14 c15 hc k0 s1 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 s12 s13 s14 s15 k15
  exact enough_lens_arith m S t10 t11 t12 t13 t14 t15 K1 K2 K3 K4 K5 K6 K7 K8 K9 K10 K11 K12 K13 K14 hm hE
    (by rw [hS]; simp) budget d2 d3 d4 d5 d6 d7 d8 d9 e10 e11 e12 e13 e14 r10
    (ceil_le t11 K10 2 _ (by decide) r11) (ceil_le t12 K11 4 _ (by decide) r12)
    (ceil_le t13 K12 8 _ (by decide) r13) (ceil_le t14 K13 16 _ (by decide) r14)
    (ceil_le t15 K14 32 _ (by decide) r15)

/-- The arithmetic of `enough_dists`, as `enough_lens_arith` is that of `enough_lens`. -/
theorem enough_dists_arith (m S t7 t8 t9 t10 t11 t12 t13 t14 t15
    K1 K2 K3 K4 K5 K6 K7 K8 K9 K10 K11 K12 K13 K14 : Nat) (hm : m ≤ 32)
    (hS : S = 2 * t7 + 2 * t8 + 4 * t9 + 8 * t10 + 16 * t11 + 32 * t12 + 64 * t13 + 128 * t14 + 256 * t15)
    (budget : m + K1 + K2 + K3 + K4 + K5 + K6 + K7 + K8 + K9 + K10 + K11 + K12 + K13 + K14 = 32768)
    (d2 : 2 * K1 ≤ K2) (d3 : 2 * K2 ≤ K3) (d4 : 2 * K3 ≤ K4) (d5 : 2 * K4 ≤ K5) (d6 : 2 * K5 ≤ K6)
    (b7 : t7 + K6 ≤ 64) (b8 : 2 * t8 + K7 + 1 ≤ 64 * 2 + 2) (b9 : 4 * t9 + K8 + 1 ≤ 64 * 4 + 4)
    (b10 : 8 * t10 + K9 + 1 ≤ 64 * 8 + 8) (b11 : 16 * t11 + K10 + 1 ≤ 64 * 16 + 16)
    (b12 : 32 * t12 + K11 + 1 ≤ 64 * 32 + 32) (b13 : 64 * t13 + K12 + 1 ≤ 64 * 64 + 64)
    (b14 : 128 * t14 + K13 + 1 ≤ 64 * 128 + 128) (b15 : 256 * t15 + K14 + 1 ≤ 64 * 256 + 256) :
    64 + S ≤ 598 := by
  omega

/-- A distance code of at most 32 symbols takes at most 598 entries under a
6-bit root: the 2 ^ 6 root entries and 534 in sub-tables. -/
theorem Codes.enough_dists {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M)
    (hR : p.R = 6) (hM : p.M ≤ 15) (hm : m ≤ 32) : 2 ^ p.R + subSum p.l m p.R m ≤ 598 := by
  have hS := h.subSum_reach 9 (by omega) m (Nat.le_refl _)
  have r7 := h.reach_kraft hfull 7 (by omega)
  have r8 := h.reach_kraft hfull 8 (by omega)
  have r9 := h.reach_kraft hfull 9 (by omega)
  have r10 := h.reach_kraft hfull 10 (by omega)
  have r11 := h.reach_kraft hfull 11 (by omega)
  have r12 := h.reach_kraft hfull 12 (by omega)
  have r13 := h.reach_kraft hfull 13 (by omega)
  have r14 := h.reach_kraft hfull 14 (by omega)
  have r15 := h.reach_kraft hfull 15 (by omega)
  have k15 := h.kraft_full hfull 15 fun i hi => Nat.le_trans (h.le_M i hi) hM
  obtain ⟨k0, hc, hk⟩ := h.slots hM
  have s1 := hk 0; have s2 := hk 1; have s3 := hk 2; have s4 := hk 3; have s5 := hk 4; have s6 := hk 5
  have s7 := hk 6; have s8 := hk 7; have s9 := hk 8; have s10 := hk 9; have s11 := hk 10; have s12 := hk 11
  have s13 := hk 12; have s14 := hk 13; have s15 := hk 14
  clear hk
  simp only [hR, reach, sumFrom, weight, Nat.reduceAdd, Nat.reduceSub, Nat.reducePow, ↓reduceIte, Nat.div_one]
    at hS r7 r8 r9 r10 r11 r12 r13 r14 r15 k15 hc s1 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 s12 s13 s14 s15 ⊢
  clear h hfull hR hM
  generalize subSum p.l m 6 m = S at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 7 ≤ p.l (runEnd p.l m 6 j)) m = t7 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 8 ≤ p.l (runEnd p.l m 6 j)) m = t8 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 9 ≤ p.l (runEnd p.l m 6 j)) m = t9 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 10 ≤ p.l (runEnd p.l m 6 j)) m = t10 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 11 ≤ p.l (runEnd p.l m 6 j)) m = t11 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 12 ≤ p.l (runEnd p.l m 6 j)) m = t12 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 13 ≤ p.l (runEnd p.l m 6 j)) m = t13 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 14 ≤ p.l (runEnd p.l m 6 j)) m = t14 at *
  generalize countBelow (fun j => Opens p.l 6 j ∧ 15 ≤ p.l (runEnd p.l m 6 j)) m = t15 at *
  generalize kraft p.l m 0 0 = K0 at *; generalize kraft p.l m 0 1 = K1 at *
  generalize kraft p.l m 0 2 = K2 at *; generalize kraft p.l m 0 3 = K3 at *
  generalize kraft p.l m 0 4 = K4 at *; generalize kraft p.l m 0 5 = K5 at *
  generalize kraft p.l m 0 6 = K6 at *; generalize kraft p.l m 0 7 = K7 at *
  generalize kraft p.l m 0 8 = K8 at *; generalize kraft p.l m 0 9 = K9 at *
  generalize kraft p.l m 0 10 = K10 at *; generalize kraft p.l m 0 11 = K11 at *
  generalize kraft p.l m 0 12 = K12 at *; generalize kraft p.l m 0 13 = K13 at *
  generalize kraft p.l m 0 14 = K14 at *; generalize kraft p.l m 0 15 = K15 at *
  generalize rem p.l m 0 1 = c1 at *; generalize rem p.l m 0 2 = c2 at *
  generalize rem p.l m 0 3 = c3 at *; generalize rem p.l m 0 4 = c4 at *
  generalize rem p.l m 0 5 = c5 at *; generalize rem p.l m 0 6 = c6 at *
  generalize rem p.l m 0 7 = c7 at *; generalize rem p.l m 0 8 = c8 at *
  generalize rem p.l m 0 9 = c9 at *; generalize rem p.l m 0 10 = c10 at *
  generalize rem p.l m 0 11 = c11 at *; generalize rem p.l m 0 12 = c12 at *
  generalize rem p.l m 0 13 = c13 at *; generalize rem p.l m 0 14 = c14 at *
  generalize rem p.l m 0 15 = c15 at *
  obtain ⟨budget, d2, d3, d4, d5, d6, -⟩ :=
    enough_slots m K0 K1 K2 K3 K4 K5 K6 K7 K8 K9 K10 K11 K12 K13 K14 K15
      c1 c2 c3 c4 c5 c6 c7 c8 c9 c10 c11 c12 c13 c14 c15 hc k0 s1 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 s12 s13 s14 s15 k15
  exact enough_dists_arith m S t7 t8 t9 t10 t11 t12 t13 t14 t15 K1 K2 K3 K4 K5 K6 K7 K8 K9 K10 K11 K12 K13 K14
    hm (by rw [hS]; simp) budget d2 d3 d4 d5 d6 r7
    (ceil_le t8 K7 2 _ (by decide) r8) (ceil_le t9 K8 4 _ (by decide) r9) (ceil_le t10 K9 8 _ (by decide) r10)
    (ceil_le t11 K10 16 _ (by decide) r11) (ceil_le t12 K11 32 _ (by decide) r12)
    (ceil_le t13 K12 64 _ (by decide) r13) (ceil_le t14 K13 128 _ (by decide) r14)
    (ceil_le t15 K14 256 _ (by decide) r15)

/-- info: 'TranslatedInflateTable.run_decode' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms run_decode

/-- info: 'TranslatedInflateTable.Codes.enough_lens' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Codes.enough_lens

/-- info: 'TranslatedInflateTable.Codes.enough_dists' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms Codes.enough_dists

end TranslatedInflateTable
