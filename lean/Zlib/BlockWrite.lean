import Zlib.Encode
import Zlib.Fuel
import Zlib.Lz77

/-!
# Writing blocks the decoder reads back (RFC 1951, section 3.2)

`Runs m ws` says the reader `m`, started where the bits `ws` begin, ends where
they end. Readers compose as the bits they read are concatenated, so each part
of a block is proved alone and the block follows.
-/

namespace Zlib.BlockWrite

open Canonical Encode Fuel

/-- Started at the bits `ws`, among any others, `m` returns `a` with its
output turned from `out` into `out'`, and stops where `ws` end. -/
def Runs (m : Dec α) (ws : List Bool) (w : Nat) (out out' : ByteArray) (a : α) : Prop :=
  ∀ pre post, m ⟨packBits (pre ++ ws ++ post), w⟩ ⟨pre.length, out⟩ = .ok (a, ⟨pre.length + ws.length, out'⟩)

/-- A reader that leaves the output alone. -/
def Reads (m : Dec α) (ws : List Bool) (a : α) : Prop := ∀ w out, Runs m ws w out out a

theorem Runs.bind {m : Dec α} {f : α → Dec β} {ws ws' : List Bool} {w : Nat} {out out' out'' : ByteArray}
    {a : α} {b : β} (hm : Runs m ws w out out' a) (hf : Runs (f a) ws' w out' out'' b) :
    Runs (m >>= f) (ws ++ ws') w out out'' b := by
  intro pre post
  rw [bind_run, show pre ++ (ws ++ ws') ++ post = pre ++ ws ++ (ws' ++ post) by simp, hm]
  dsimp only
  rw [show pre ++ ws ++ (ws' ++ post) = (pre ++ ws) ++ ws' ++ post by simp]
  have := hf (pre ++ ws) post
  simp only [List.length_append] at this ⊢
  rw [this, Nat.add_assoc]

theorem Runs.pure (a : α) (w : Nat) (out : ByteArray) : Runs (pure a : Dec α) [] w out out a := by
  intro pre post
  simp only [List.append_nil, List.length_nil, Nat.add_zero]
  rfl

theorem Reads.bind {m : Dec α} {f : α → Dec β} {ws ws' : List Bool} {a : α} {b : β}
    (hm : Reads m ws a) (hf : Reads (f a) ws' b) : Reads (m >>= f) (ws ++ ws') b :=
  fun w out => (hm w out).bind (hf w out)

/-! ## Data elements -/

/-- The low `n` bits of `v`, least significant first: "Data elements are
packed ... starting with the least-significant bit of the data element." -/
def lsbBits (v : Nat) : Nat → List Bool
  | 0 => []
  | n + 1 => (v % 2 == 1) :: lsbBits (v / 2) n

theorem lsbBits_length (v n : Nat) : (lsbBits v n).length = n := by
  induction n generalizing v with
  | zero => rfl
  | succ n ih => simp [lsbBits, ih]

theorem bool_toNat_mod (v : Nat) : (v % 2 == 1).toNat = v % 2 := by
  rcases Nat.mod_two_eq_zero_or_one v with h | h <;> simp [h]

theorem bit_reads (b : Bool) : Reads bit [b] b.toNat := by
  intro w out pre post
  rw [bit_run]
  · simp [bitAt_packBits]
  · rw [packBits_size]; simp; omega

theorem bits_reads (n : Nat) : ∀ v, Reads (bits n) (lsbBits v n) (v % 2 ^ n) := by
  induction n with
  | zero =>
    intro v w out
    simp only [bits, lsbBits, Nat.pow_zero, Nat.mod_one]
    exact Runs.pure 0 w out
  | succ n ih =>
    intro v w out
    have h := (bit_reads (v % 2 == 1)).bind (f := fun b => do let rest ← bits n; return b + rest * 2)
      ((ih (v / 2)).bind (f := fun rest => (pure ((v % 2 == 1).toNat + rest * 2) : Dec Nat))
        (fun w out => Runs.pure _ w out)) w out
    have e : (v % 2 == 1).toNat + v / 2 % 2 ^ n * 2 = v % 2 ^ (n + 1) := by
      rw [bool_toNat_mod, Nat.pow_succ, Nat.mul_comm (2 ^ n), Nat.mod_mul]; omega
    simpa [bits, lsbBits, e] using h

/-- A symbol with a code of 1 to `maxBits` bits. -/
def HasCode (lengths : Array Nat) (s : Nat) : Prop :=
  s < lengths.size ∧ 1 ≤ lengths[s]! ∧ lengths[s]! ≤ maxBits

theorem decode_reads (lengths : Array Nat) (hleft : 0 ≤ (Huffman.ofLengths lengths).left) (s : Nat)
    (hs : HasCode lengths s) : Reads (Huffman.ofLengths lengths).decode (codeBits lengths s) s := by
  intro w out pre post
  rw [decode_written lengths hleft s hs.1 hs.2.1 hs.2.2, codeBits, msbBits_length]

/-! ## Lengths and distances -/

/-- The row of `rows` a length or distance `v` falls in. -/
def rowOf (rows : List Row) (v : Nat) : Nat := rows.findIdx (fun r => v ≤ r.high)

/-- Rows that each start one past the one before hold every value from the
first row's start to the last row's end, each in the row `rowOf` finds. -/
theorem rowOf_spec (v : Nat) : ∀ (rows : List Row) (r0 : Row), Row.contiguous rows = true →
    rows.head? = some r0 → r0.low ≤ v → (∃ r ∈ rows, v ≤ r.high) →
    ∃ h : rowOf rows v < rows.length, rows[rowOf rows v].low ≤ v ∧ v ≤ rows[rowOf rows v].high
  | [], _, _, h, _, _ => by simp at h
  | r :: rest, r0, hc, h0, hlo, ⟨r', hr', hv⟩ => by
    simp only [List.head?_cons, Option.some.injEq] at h0
    subst h0
    by_cases hr : v ≤ r.high
    · have e : rowOf (r :: rest) v = 0 := by simp [rowOf, List.findIdx_cons, hr]
      refine ⟨by rw [e]; simp, ?_⟩
      simp only [e, List.getElem_cons_zero]
      exact ⟨hlo, hr⟩
    · obtain ⟨s, rest', rfl⟩ : ∃ s rest', rest = s :: rest' := by
        cases rest with
        | nil => simp at hr'; subst hr'; omega
        | cons s rest' => exact ⟨s, rest', rfl⟩
      simp only [Row.contiguous, Bool.and_eq_true, beq_iff_eq] at hc
      have hin : ∃ r ∈ s :: rest', v ≤ r.high := by
        rcases List.mem_cons.mp hr' with rfl | h
        · omega
        · exact ⟨r', h, hv⟩
      obtain ⟨hlt, hl, hh⟩ := rowOf_spec v (s :: rest') s hc.2 rfl (by omega) hin
      have e : rowOf (r :: s :: rest') v = rowOf (s :: rest') v + 1 := by
        simp [rowOf, List.findIdx_cons, hr]
      refine ⟨by rw [e]; simp at hlt ⊢; omega, ?_⟩
      simp only [e, List.getElem_cons_succ]
      exact ⟨hl, hh⟩

/-- Each row's extra bits reach at least its values. -/
def Row.fits (r : Row) : Bool := r.high + 1 ≤ r.low + 2 ^ r.extra

theorem rows_fit : lengthRows.all Row.fits ∧ distanceRows.all Row.fits := by decide

/-- The row a length or distance falls in, and the bits after its code. -/
theorem row_of (rows : List Row) (hc : Row.contiguous rows = true) (hfit : rows.all Row.fits)
    (r0 rl : Row) (h0 : rows.head? = some r0) (hl : rows.getLast? = some rl) (v : Nat)
    (hlo : r0.low ≤ v) (hhi : v ≤ rl.high) :
    ∃ h : rowOf rows v < rows.length, rows[rowOf rows v].low ≤ v ∧ v ≤ rows[rowOf rows v].high ∧
      v - rows[rowOf rows v].low < 2 ^ rows[rowOf rows v].extra := by
  obtain ⟨h, a, b⟩ := rowOf_spec v rows r0 hc h0 hlo ⟨rl, List.mem_of_getLast? hl, hhi⟩
  have := List.all_eq_true.mp hfit _ (List.getElem_mem h)
  simp only [Row.fits, decide_eq_true_eq] at this
  exact ⟨h, a, b, by omega⟩

theorem value_reads (r : Row) (v : Nat) (hlo : r.low ≤ v) (hhi : v ≤ r.high) (hfit : v - r.low < 2 ^ r.extra) :
    Reads r.value (lsbBits (v - r.low) r.extra) v := by
  intro w out pre post
  unfold Row.value
  rw [bind_run, bits_reads r.extra (v - r.low) w out pre post, Nat.mod_eq_of_lt hfit]
  simp only [lsbBits_length, show ¬ r.low + (v - r.low) > r.high by omega, ↓reduceIte,
    show r.low + (v - r.low) = v by omega]
  simp only [show ¬ v > r.high by omega, ↓reduceIte]
  rfl

end Zlib.BlockWrite
