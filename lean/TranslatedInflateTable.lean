import TranslatedInflateBits

/-!
# `inflate_table`, as `wado lean` translates it, decodes the canonical code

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

end TranslatedInflateTable
