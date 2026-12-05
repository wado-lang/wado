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

/-- The index bits of a sub-table: the fewest, from `curr`, whose codes left to
take fill it. -/
def subBits (cnt : Nat → Nat) (drop M curr : Nat) (left : Int) : Nat :=
  if curr + drop < M then
    if left - cnt (curr + drop) ≤ 0 then curr
    else subBits cnt drop M (curr + 1) ((left - cnt (curr + drop)) * 2)
  else curr
termination_by M - (curr + drop)

/-- What the loop knows besides its locals: the lengths in canonical order, the
operation and value of each code's entry, the longest length, the root table's
bits and where the table starts. -/
structure Params where
  l : Nat → Nat
  ent : Nat → Nat × Nat
  M : Nat
  R : Nat
  ts : Nat

/-- One pass of the main loop. -/
def step (p : Params) (s : St) : St :=
  let hb := s.len - s.drop
  let here := pack (p.ent s.sym).1 hb (p.ent s.sym).2
  let tab := fun x => if Fills s.next s.curr hb (s.huff / 2 ^ s.drop) x then some here else s.tab x
  let huff := bincr s.huff s.len
  let sym := s.sym + 1
  let cnt := fun k => if k = s.len then s.cnt k - 1 else s.cnt k
  let done := decide (cnt s.len = 0 ∧ s.len = p.M)
  let len := if cnt s.len = 0 ∧ s.len ≠ p.M then p.l sym else s.len
  if !done ∧ p.R < len ∧ huff % 2 ^ p.R ≠ s.low then
    let drop := if s.drop = 0 then p.R else s.drop
    let next := s.next + 2 ^ s.curr
    let curr := subBits cnt drop p.M (len - drop) (2 ^ (len - drop))
    let low := huff % 2 ^ p.R
    { tab := fun x => if x = p.ts + low then some (pack curr p.R (next - p.ts)) else tab x,
      cnt, huff, sym, len, next, curr, drop, low, used := s.used + 2 ^ curr, done }
  else { s with tab := tab, cnt := cnt, huff := huff, sym := sym, len := len, done := done }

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
    unfold step
    simp only [hs, hl, hh, ↓reduceIte, hcl, hnotM, decide_false, hlen, huff_next h i hi]
    split
    · exact ⟨rfl, rfl, rfl, rfl, hcnt'⟩
    · exact ⟨rfl, rfl, rfl, rfl, hcnt'⟩

end TranslatedInflateTable
