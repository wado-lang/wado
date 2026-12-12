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

/-! ## The output -/

/-- The output as the bytes it holds. -/
def bytesOf (l : List UInt8) : ByteArray := ⟨l.toArray⟩

theorem bytesOf_size (o : List UInt8) : (bytesOf o).size = o.length := by simp [bytesOf, ByteArray.size]

theorem bytesOf_push (o : List UInt8) (x : UInt8) : (bytesOf o).push x = bytesOf (o ++ [x]) := by
  simp [bytesOf, ByteArray.push]

theorem bytesOf_get (o : List UInt8) (i : Nat) : (bytesOf o)[i]! = o[i]! := by
  by_cases h : i < o.length
  · rw [getElem!_pos (bytesOf o) i (by rw [bytesOf_size]; exact h), getElem!_pos o i h]; rfl
  · rw [getElem!_neg (bytesOf o) i (by rw [bytesOf_size]; exact h), getElem!_neg o i h]

theorem emit_runs (b : UInt8) (o : List UInt8) (w : Nat) : Runs (emit b) [] w (bytesOf o) (bytesOf (o ++ [b])) () := by
  intro pre post
  simp only [List.append_nil, List.length_nil, Nat.add_zero]
  simp [emit, modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, monadLift, MonadLift.monadLift,
    bytesOf, ByteArray.push]
  rfl

theorem foldl_copy (dist : Nat) : ∀ (l : List Nat) (o : List UInt8),
    l.foldl (fun s _ => s.push s[s.size - dist]!) (bytesOf o) = bytesOf (Lz77.copyN o dist l.length)
  | [], o => rfl
  | _ :: l, o => by
    rw [List.foldl_cons, List.length_cons, Lz77.copyN, ← foldl_copy dist l, bytesOf_size, bytesOf_get,
      bytesOf_push]

/-- "A distance cannot refer past the beginning of the output stream" and the
window: within both, `copyBack` copies as `Lz77.copyN` does. -/
theorem copyBack_runs (dist len w : Nat) (o : List UInt8) (h1 : dist ≤ o.length) (h2 : dist ≤ w) :
    Runs (copyBack dist len) [] w (bytesOf o) (bytesOf (Lz77.copyN o dist len)) () := by
  intro pre post
  unfold copyBack
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind]
  have hs : (bytesOf o).size = o.length := by simp [bytesOf, ByteArray.size]
  simp [show ¬ dist > (bytesOf o).size by omega, show ¬ dist > w by omega, get, getThe, MonadStateOf.get,
    StateT.get, read, readThe, MonadReaderOf.read, ReaderT.read, set, MonadStateOf.set, StateT.set, modify,
    modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, bind, ReaderT.bind, StateT.bind, Except.bind, pure,
    StateT.pure, Except.pure, monadLift, MonadLift.monadLift, liftM]
  rw [foldl_copy]
  simp

/-! ## Tokens -/

/-- What a token needs to be written with the codes of `litL` and `distL` and
read back within a window of `w` bytes: a length from 3 to 258, a distance
from 1 to 32768 and within the window, and a code for each symbol. -/
def TokenOk (litL distL : Array Nat) (w : Nat) : Lz77.Token → Prop
  | .lit b => HasCode litL b.toNat
  | .copy len dist => 3 ≤ len ∧ len ≤ 258 ∧ 1 ≤ dist ∧ dist ≤ 32768 ∧ dist ≤ w ∧
      HasCode litL (257 + rowOf lengthRows len) ∧ HasCode distL (rowOf distanceRows dist)

/-- Row `i` of `rows`. -/
def rowAt (rows : List Row) (i : Nat) : Row := rows[i]?.getD ⟨0, 0, 0⟩

theorem rowAt_eq (rows : List Row) (i : Nat) (h : i < rows.length) : rowAt rows i = rows[i] := by
  simp [rowAt, h]

/-- A token's bits (section 3.2.5): a literal's code, or a length's code and
extra bits followed by a distance's code and extra bits. -/
def tokenBits (litL distL : Array Nat) : Lz77.Token → List Bool
  | .lit b => codeBits litL b.toNat
  | .copy len dist =>
    let r := rowAt lengthRows (rowOf lengthRows len)
    let q := rowAt distanceRows (rowOf distanceRows dist)
    codeBits litL (257 + rowOf lengthRows len) ++ (lsbBits (len - r.low) r.extra ++
      (codeBits distL (rowOf distanceRows dist) ++ lsbBits (dist - q.low) q.extra))

/-- A block's data: its tokens, then the end-of-block code 256. -/
def blockData (litL distL : Array Nat) (ts : List Lz77.Token) : List Bool :=
  ts.flatMap (tokenBits litL distL) ++ codeBits litL 256

theorem blockData_cons (litL distL : Array Nat) (t : Lz77.Token) (ts : List Lz77.Token) :
    blockData litL distL (t :: ts) = tokenBits litL distL t ++ blockData litL distL ts := by
  simp [blockData]

theorem length_row (len : Nat) (h1 : 3 ≤ len) (h2 : len ≤ 258) :
    ∃ h : rowOf lengthRows len < lengthRows.length, lengthRows[rowOf lengthRows len].low ≤ len ∧
      len ≤ lengthRows[rowOf lengthRows len].high ∧
      len - lengthRows[rowOf lengthRows len].low < 2 ^ lengthRows[rowOf lengthRows len].extra :=
  row_of lengthRows lengthRows_cover.2.2.2 rows_fit.1 ⟨0, 3, 3⟩ ⟨0, 258, 258⟩ rfl rfl len h1 h2

theorem distance_row (d : Nat) (h1 : 1 ≤ d) (h2 : d ≤ 32768) :
    ∃ h : rowOf distanceRows d < distanceRows.length, distanceRows[rowOf distanceRows d].low ≤ d ∧
      d ≤ distanceRows[rowOf distanceRows d].high ∧
      d - distanceRows[rowOf distanceRows d].low < 2 ^ distanceRows[rowOf distanceRows d].extra :=
  row_of distanceRows distanceRows_cover.2.2.2 rows_fit.2 ⟨0, 1, 1⟩ ⟨13, 24577, 32768⟩ rfl rfl d h1 h2

/-- `codes` reads written tokens and the end-of-block code back, and its
output becomes what the tokens expand to. -/
theorem codes_runs (litL distL : Array Nat) (hlit : 0 ≤ (Huffman.ofLengths litL).left)
    (hdist : 0 ≤ (Huffman.ofLengths distL).left) (h256 : HasCode litL 256) (w : Nat) :
    ∀ (ts : List Lz77.Token) (o res : List UInt8) (fuel : Nat), (∀ t ∈ ts, TokenOk litL distL w t) →
      Lz77.expandFrom o ts = some res → ts.length < fuel →
      Runs (codes (Huffman.ofLengths litL) (Huffman.ofLengths distL) fuel) (blockData litL distL ts) w
        (bytesOf o) (bytesOf res) () := by
  intro ts
  induction ts with
  | nil =>
    intro o res fuel _ hex hf
    obtain ⟨fuel, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by simp at hf; omega⟩
    simp only [Lz77.expandFrom, Option.some.injEq] at hex
    subst hex
    rw [codes, blockData, List.flatMap_nil, List.nil_append, ← List.append_nil (codeBits litL 256)]
    refine (decode_reads litL hlit 256 h256 w (bytesOf o)).bind ?_
    simp only [show ¬ (256 : Nat) < 256 by decide, ↓reduceIte, beq_self_eq_true]
    exact Runs.pure () w _
  | cons t ts ih =>
    intro o res fuel hok hex hf
    obtain ⟨fuel, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by simp at hf; omega⟩
    have hts : ∀ t ∈ ts, TokenOk litL distL w t := fun t h => hok t (List.mem_cons_of_mem _ h)
    have hf' : ts.length < fuel := by simp at hf; omega
    have ht := hok t List.mem_cons_self
    rw [codes, blockData_cons]
    cases t with
    | lit b =>
      simp only [Lz77.expandFrom] at hex
      refine (decode_reads litL hlit b.toNat ht w (bytesOf o)).bind ?_
      have hb : b.toNat < 256 := b.toNat_lt
      have hbb : b.toNat.toUInt8 = b := by simp
      simp only [hb, ↓reduceIte, hbb]
      rw [← List.nil_append (blockData litL distL ts)]
      exact (emit_runs b o w).bind (ih (o ++ [b]) res fuel hts hex hf')
    | copy len d =>
      obtain ⟨hl1, hl2, hd1, hd2, hdw, hlc, hdc⟩ := ht
      simp only [Lz77.expandFrom] at hex
      split at hex
      · next hreach =>
        obtain ⟨hi, hilo, hihi, hifit⟩ := length_row len hl1 hl2
        obtain ⟨hj, hjlo, hjhi, hjfit⟩ := distance_row d hd1 hd2
        simp only [tokenBits, rowAt_eq lengthRows _ hi, rowAt_eq distanceRows _ hj, List.append_assoc]
        refine (decode_reads litL hlit _ hlc w (bytesOf o)).bind ?_
        simp only [show ¬ 257 + rowOf lengthRows len < 256 by omega, ↓reduceIte,
          show (257 + rowOf lengthRows len == 256) = false from beq_eq_false_iff_ne.mpr (by omega),
          Bool.false_eq_true, Nat.add_sub_cancel_left,
          hi, ↓reduceDIte]
        refine (value_reads _ len hilo hihi hifit w (bytesOf o)).bind ?_
        refine (decode_reads distL hdist _ hdc w (bytesOf o)).bind ?_
        simp only [hj, ↓reduceDIte]
        refine (value_reads _ d hjlo hjhi hjfit w (bytesOf o)).bind ?_
        rw [← List.nil_append (blockData litL distL ts)]
        exact (copyBack_runs d len w o hreach.2 hdw).bind (ih _ res fuel hts hex hf')
      · cases hex

end Zlib.BlockWrite
