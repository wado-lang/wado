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
  simp only [lsbBits_length, show r.low + (v - r.low) = v by omega, show ¬ v > r.high by omega, ↓reduceIte]
  rfl

/-! ## The output -/

/-- The output as the bytes it holds. -/
def bytesOf (l : List UInt8) : ByteArray := ⟨l.toArray⟩

theorem bytesOf_size (o : List UInt8) : (bytesOf o).size = o.length := by simp [bytesOf, ByteArray.size]

theorem bytesOf_push (o : List UInt8) (x : UInt8) : (bytesOf o).push x = bytesOf (o ++ [x]) := by
  simp [bytesOf, ByteArray.push]

theorem bytesOf_append (o o' : List UInt8) : bytesOf o ++ bytesOf o' = bytesOf (o ++ o') := by
  apply ByteArray.ext; simp [bytesOf]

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

theorem tokens_length (litL distL : Array Nat) (w : Nat) :
    ∀ ts : List Lz77.Token, (∀ t ∈ ts, TokenOk litL distL w t) → ts.length ≤ (ts.flatMap (tokenBits litL distL)).length
  | [], _ => by simp
  | t :: ts, hok => by
    have := tokens_length litL distL w ts (fun t h => hok t (List.mem_cons_of_mem _ h))
    have ht : 1 ≤ (tokenBits litL distL t).length := by
      have h := hok t List.mem_cons_self
      cases t with
      | lit b => simpa [tokenBits, codeBits, msbBits_length] using h.2.1
      | copy len d => simp [tokenBits, codeBits, msbBits_length]; have := h.2.2.2.2.2.1.2.1; omega
    simp only [List.flatMap_cons, List.length_append, List.length_cons]
    omega

theorem bitsLeft_run (e : Env) (s : State) : bitsLeft e s = .ok (e.input.size * 8 - s.pos, s) := by
  simp [bitsLeft, read, readThe, MonadReaderOf.read, ReaderT.read, get, getThe, MonadStateOf.get, StateT.get,
    bind, ReaderT.bind, StateT.bind, Except.bind, pure, ReaderT.pure, StateT.pure, Except.pure, monadLift,
    MonadLift.monadLift, liftM]

/-- A block's data with the fuel `blocks` gives `codes`: one more than the bits
left. -/
theorem data_runs (litL distL : Array Nat) (hlit : 0 ≤ (Huffman.ofLengths litL).left)
    (hdist : 0 ≤ (Huffman.ofLengths distL).left) (h256 : HasCode litL 256) (w : Nat)
    (ts : List Lz77.Token) (o res : List UInt8) (hok : ∀ t ∈ ts, TokenOk litL distL w t)
    (hex : Lz77.expandFrom o ts = some res) :
    Runs (do codes (Huffman.ofLengths litL) (Huffman.ofLengths distL) ((← bitsLeft) + 1)) (blockData litL distL ts)
      w (bytesOf o) (bytesOf res) () := by
  intro pre post
  rw [bind_run, bitsLeft_run]
  dsimp only
  have hlen := tokens_length litL distL w ts hok
  have hsize := packBits_size (pre ++ blockData litL distL ts ++ post)
  simp only [blockData, List.length_append] at hsize
  apply codes_runs litL distL hlit hdist h256 w ts o res _ hok hex
  simp only [blockData] at hlen ⊢
  omega

/-! ## Fixed blocks (section 3.2.6) -/

def fixedLitArr : Array Nat := fixedLitLengths.toArray
def fixedDistArr : Array Nat := fixedDistLengths.toArray

theorem fixed_left : 0 ≤ (Huffman.ofLengths fixedLitArr).left ∧ 0 ≤ (Huffman.ofLengths fixedDistArr).left := by
  decide +kernel

theorem fixed_lengths : (List.range 288).all (fun s => 1 ≤ fixedLitArr[s]! && fixedLitArr[s]! ≤ 15) ∧
    fixedLitArr.size = 288 ∧ (List.range 32).all (fun s => 1 ≤ fixedDistArr[s]! && fixedDistArr[s]! ≤ 15) ∧
    fixedDistArr.size = 32 := by
  decide +kernel

theorem fixed_lit_code (s : Nat) (h : s < 288) : HasCode fixedLitArr s := by
  have := List.all_eq_true.mp fixed_lengths.1 s (List.mem_range.mpr h)
  simp only [Bool.and_eq_true, decide_eq_true_eq] at this
  exact ⟨by rw [fixed_lengths.2.1]; exact h, this.1, this.2⟩

theorem fixed_dist_code (s : Nat) (h : s < 32) : HasCode fixedDistArr s := by
  have := List.all_eq_true.mp fixed_lengths.2.2.1 s (List.mem_range.mpr h)
  simp only [Bool.and_eq_true, decide_eq_true_eq] at this
  exact ⟨by rw [fixed_lengths.2.2.2]; exact h, this.1, this.2⟩

/-- A token the fixed codes can write: a length from 3 to 258, and a distance
from 1 to 32768 within the window. -/
def FixedOk (w : Nat) : Lz77.Token → Prop
  | .lit _ => True
  | .copy len dist => 3 ≤ len ∧ len ≤ 258 ∧ 1 ≤ dist ∧ dist ≤ 32768 ∧ dist ≤ w

theorem FixedOk.token {w : Nat} {t : Lz77.Token} (h : FixedOk w t) : TokenOk fixedLitArr fixedDistArr w t := by
  cases t with
  | lit b => exact fixed_lit_code b.toNat (by have := b.toNat_lt; omega)
  | copy len d =>
    obtain ⟨h1, h2, h3, h4, h5⟩ := h
    obtain ⟨hi, -⟩ := length_row len h1 h2
    obtain ⟨hj, -⟩ := distance_row d h3 h4
    exact ⟨h1, h2, h3, h4, h5, fixed_lit_code _ (by have := lengthRows_cover.1; omega),
      fixed_dist_code _ (by have := distanceRows_cover.1; omega)⟩

/-- A fixed block: BFINAL, BTYPE 01, then its data. -/
def fixedBlock (final : Bool) (ts : List Lz77.Token) : List Bool :=
  final :: (lsbBits 1 2 ++ blockData fixedLitArr fixedDistArr ts)

theorem expandFrom_append (o : List UInt8) (ts ts' : List Lz77.Token) :
    Lz77.expandFrom o (ts ++ ts') = (Lz77.expandFrom o ts).bind (Lz77.expandFrom · ts') := by
  induction ts generalizing o with
  | nil => rfl
  | cons t ts ih =>
    cases t with
    | lit b => simp [Lz77.expandFrom, ih]
    | copy len d =>
      simp only [List.cons_append, Lz77.expandFrom]
      split
      · exact ih _
      · rfl

/-! ## Readers that depend on the position -/

/-- `Runs` for bits that start at bit `p` of the stream: what a stored block
writes depends on where it starts. -/
def RunsAt (m : Dec α) (p : Nat) (ws : List Bool) (w : Nat) (out out' : ByteArray) (a : α) : Prop :=
  ∀ pre post, pre.length = p → m ⟨packBits (pre ++ ws ++ post), w⟩ ⟨p, out⟩ = .ok (a, ⟨p + ws.length, out'⟩)

theorem Runs.at {m : Dec α} {ws : List Bool} {w : Nat} {out out' : ByteArray} {a : α}
    (h : Runs m ws w out out' a) (p : Nat) : RunsAt m p ws w out out' a := by
  intro pre post hp; subst hp; exact h pre post

theorem RunsAt.bind {m : Dec α} {f : α → Dec β} {p : Nat} {ws ws' : List Bool} {w : Nat}
    {out out' out'' : ByteArray} {a : α} {b : β} (hm : RunsAt m p ws w out out' a)
    (hf : RunsAt (f a) (p + ws.length) ws' w out' out'' b) : RunsAt (m >>= f) p (ws ++ ws') w out out'' b := by
  intro pre post hp
  rw [bind_run, show pre ++ (ws ++ ws') ++ post = pre ++ ws ++ (ws' ++ post) by simp, hm pre _ hp]
  dsimp only
  rw [show pre ++ ws ++ (ws' ++ post) = (pre ++ ws) ++ ws' ++ post by simp,
    hf (pre ++ ws) post (by simp [hp]), List.length_append, Nat.add_assoc]

/-! ## Stored blocks (section 3.2.4) -/

/-- "Any bits of input up to the next byte boundary are ignored": the bits a
writer at bit `p` skips to reach one. -/
def padBits (p : Nat) : List Bool := List.replicate ((p + 7) / 8 * 8 - p) false

theorem align_runs (p w : Nat) (o : ByteArray) :
    RunsAt (modify fun s : State => { s with pos := (s.pos + 7) / 8 * 8 } : Dec Unit) p (padBits p) w o o () := by
  intro pre post hp
  simp only [padBits, List.length_replicate, show p + ((p + 7) / 8 * 8 - p) = (p + 7) / 8 * 8 by omega]
  simp [modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, monadLift, MonadLift.monadLift, pure,
    Except.pure]

/-- Bytes as data elements of 8 bits each. -/
def bytesBits (data : List UInt8) : List Bool := data.flatMap fun b => lsbBits b.toNat 8

theorem bytesBits_length (data : List UInt8) : (bytesBits data).length = 8 * data.length := by
  induction data with
  | nil => rfl
  | cons b data ih => simp [bytesBits, lsbBits_length] at ih ⊢; omega

theorem bitsVal_lsbBits (v n : Nat) : bitsVal (lsbBits v n) = v % 2 ^ n := by
  induction n generalizing v with
  | zero => simp [lsbBits, bitsVal, Nat.mod_one]
  | succ n ih =>
    rw [lsbBits, bitsVal, ih, bool_toNat_mod, Nat.pow_succ, Nat.mul_comm (2 ^ n), Nat.mod_mul]

theorem packBits_get (bs : List Bool) (k : Nat) (hk : k < (packBits bs).size) :
    (packBits bs)[k]! = (bitsVal ((bs.drop (8 * k)).take 8)).toUInt8 := by
  rw [getElem!_pos (packBits bs) k hk]
  simp [packBits, ByteArray.getElem_eq_getElem_data]

theorem drop_bytesBits (data : List UInt8) (i : Nat) : (bytesBits data).drop (8 * i) = bytesBits (data.drop i) := by
  induction data generalizing i with
  | nil => simp [bytesBits]
  | cons b data ih =>
    cases i with
    | zero => rfl
    | succ i =>
      simp only [bytesBits, List.flatMap_cons, List.drop_succ_cons] at ih ⊢
      rw [List.drop_append, lsbBits_length, show 8 * (i + 1) - 8 = 8 * i by omega,
        List.drop_eq_nil_of_le (by rw [lsbBits_length]; omega), List.nil_append, ih]

/-- Bytes written at a byte boundary are the bytes there. -/
theorem extract_bytesBits (pre post : List Bool) (data : List UInt8) (hp : pre.length % 8 = 0) :
    (packBits (pre ++ bytesBits data ++ post)).extract (pre.length / 8) (pre.length / 8 + data.length) =
      bytesOf data := by
  have hsize := packBits_size (pre ++ bytesBits data ++ post)
  simp only [List.length_append, bytesBits_length] at hsize
  apply ByteArray.ext
  apply Array.ext
  · simp [bytesOf] at hsize ⊢; omega
  · intro i h1 h2
    have hi : i < data.length := by simpa [bytesOf] using h2
    have e := ByteArray.getElem_extract (b := packBits (pre ++ bytesBits data ++ post)) (start := pre.length / 8)
      (stop := pre.length / 8 + data.length) (i := i) (by rw [ByteArray.size_extract]; omega)
    simp only [ByteArray.getElem_eq_getElem_data] at e
    rw [e]
    have g := packBits_get (pre ++ bytesBits data ++ post) (pre.length / 8 + i) (by omega)
    rw [getElem!_pos _ _ (by omega)] at g
    simp only [ByteArray.getElem_eq_getElem_data] at g
    rw [g]
    rw [List.append_assoc, List.drop_append, show 8 * (pre.length / 8 + i) - pre.length = 8 * i by omega,
      List.drop_eq_nil_of_le (by omega), List.nil_append, List.drop_append, drop_bytesBits,
      List.drop_eq_getElem_cons (by simpa using hi)]
    simp only [bytesBits, List.flatMap_cons, List.append_assoc]
    rw [List.take_append_of_le_length (by rw [lsbBits_length]; omega),
      List.take_of_length_le (by rw [lsbBits_length]; omega),
      bitsVal_lsbBits]
    simp [bytesOf]

/-- A stored block of `data`, written from bit `p`: BFINAL, BTYPE 00, the bits
up to the next byte boundary, LEN and NLEN, and the bytes. -/
def storedBlock (p : Nat) (final : Bool) (data : List UInt8) : List Bool :=
  final :: (lsbBits 0 2 ++ (padBits (p + 3) ++ (lsbBits data.length 16 ++
    (lsbBits (data.length ^^^ 0xFFFF) 16 ++ bytesBits data))))

/-- A stored block's body, read from just past its header, appends its bytes
to the output. -/
theorem stored_runs (p w : Nat) (o data : List UInt8) (hlen : data.length < 65536) :
    RunsAt stored p (padBits p ++ (lsbBits data.length 16 ++ (lsbBits (data.length ^^^ 0xFFFF) 16 ++
      bytesBits data))) w (bytesOf o) (bytesOf (o ++ data)) () := by
  have h16 : data.length < 2 ^ 16 := by omega
  unfold stored
  refine (align_runs p w (bytesOf o)).bind ?_
  refine ((bits_reads 16 data.length w (bytesOf o)).at _).bind ?_
  rw [Nat.mod_eq_of_lt h16]
  refine ((bits_reads 16 (data.length ^^^ 0xFFFF) w (bytesOf o)).at _).bind ?_
  rw [Nat.mod_eq_of_lt (Nat.xor_lt_two_pow h16 (by decide))]
  intro pre post hp
  have hq : pre.length % 8 = 0 := by
    simp only [padBits, lsbBits_length, List.length_replicate] at hp; omega
  have hsize := packBits_size (pre ++ bytesBits data ++ post)
  simp only [List.length_append, bytesBits_length] at hsize
  have hx := extract_bytesBits pre post data hq
  rw [List.append_assoc] at hsize hx
  rw [← hp]
  simp [read, readThe, MonadReaderOf.read, ReaderT.read, get, getThe, MonadStateOf.get, StateT.get, set,
    MonadStateOf.set, bind, ReaderT.bind, StateT.bind, Except.bind, pure, StateT.pure,
    Except.pure, monadLift, MonadLift.monadLift, liftM, show ¬ (packBits (pre ++
    (bytesBits data ++ post))).size < pre.length / 8 + data.length by omega, hx, bytesBits_length, Nat.mul_comm, StateT.set,
    bytesOf_append]

theorem RunsAt.congr {m : Dec α} {p q : Nat} {ws : List Bool} {w : Nat} {out out' : ByteArray} {a : α}
    (h : RunsAt m p ws w out out' a) (hpq : p = q) : RunsAt m q ws w out out' a := hpq ▸ h

theorem expandFrom_lits (o data : List UInt8) : Lz77.expandFrom o (data.map .lit) = some (o ++ data) := by
  induction data generalizing o with
  | nil => simp [Lz77.expandFrom]
  | cons b data ih => simp [Lz77.expandFrom, ih]

/-! ## Streams of blocks -/

/-- A block an encoder writes: the bytes of a stored block, or the tokens of a
fixed one. -/
inductive Block
  | stored (data : List UInt8)
  | fixed (ts : List Lz77.Token)

/-- What a block holds, as tokens: a stored block's bytes are literals. -/
def Block.tokens : Block → List Lz77.Token
  | .stored data => data.map .lit
  | .fixed ts => ts

/-- What a block must hold to be written: "LEN is the number of data bytes in
the block", in 16 bits, and tokens the fixed codes can write. -/
def Block.Ok (w : Nat) : Block → Prop
  | .stored data => data.length < 65536
  | .fixed ts => ∀ t ∈ ts, FixedOk w t

/-- A block written from bit `p`. -/
def Block.bits (p : Nat) (final : Bool) : Block → List Bool
  | .stored data => storedBlock p final data
  | .fixed ts => fixedBlock final ts

/-- One pass of `blocks` reads a block back, appending what its tokens expand
to, and goes on as `BFINAL` says. -/
theorem block_runs (w p fuel : Nat) (b : Block) (final : Bool) (o mid : List UInt8) (hb : b.Ok w)
    (hex : Lz77.expandFrom o b.tokens = some mid) (ws : List Bool) (out : ByteArray)
    (hk : RunsAt (if final.toNat == 0 then blocks fuel else pure ()) (p + (b.bits p final).length) ws w
      (bytesOf mid) out ()) :
    RunsAt (blocks (fuel + 1)) p (b.bits p final ++ ws) w (bytesOf o) out () := by
  rw [blocks]
  cases b with
  | stored data =>
    simp only [Block.tokens, expandFrom_lits, Option.some.injEq] at hex
    subst hex
    simp only [Block.bits, storedBlock] at hk ⊢
    rw [List.cons_append, ← List.singleton_append, List.append_assoc (lsbBits 0 2)]
    refine ((bit_reads final w (bytesOf o)).at p).bind ?_
    refine ((bits_reads 2 0 w (bytesOf o)).at _).bind ?_
    simp only [Nat.reducePow, Nat.reduceMod]
    rw [show p + 3 = p + [final].length + (lsbBits 0 2).length by simp [lsbBits_length]]
    refine (stored_runs _ w o data hb).bind ?_
    exact hk.congr (by simp [lsbBits_length, show p + 1 + 2 = p + 3 by omega]; omega)
  | fixed ts =>
    have hts : ∀ t ∈ ts, TokenOk fixedLitArr fixedDistArr w t := fun t h => (hb t h).token
    have hdata := data_runs fixedLitArr fixedDistArr fixed_left.1 fixed_left.2 (fixed_lit_code 256 (by decide)) w
      ts o mid hts hex
    simp only [Block.bits, fixedBlock] at hk ⊢
    rw [List.cons_append, ← List.singleton_append, List.append_assoc (lsbBits 1 2)]
    refine ((bit_reads final w (bytesOf o)).at p).bind ?_
    refine ((bits_reads 2 1 w (bytesOf o)).at _).bind ?_
    simp only [Nat.reducePow, Nat.reduceMod, fixedLit, fixedDist]
    rw [← bind_assoc]
    refine (hdata.at _).bind ?_
    exact hk.congr (by simp [lsbBits_length]; omega)

/-- Blocks written from bit `p`, `BFINAL` set on the last. -/
def stream (p : Nat) : List Block → List Bool
  | [] => []
  | [b] => b.bits p true
  | b :: rest => b.bits p false ++ stream (p + (b.bits p false).length) rest

/-- `blocks` reads a stream back, and its output becomes what all the blocks'
tokens expand to. -/
theorem stream_runs (w : Nat) :
    ∀ (bs : List Block) (p : Nat) (o res : List UInt8) (fuel : Nat), bs ≠ [] → (∀ b ∈ bs, b.Ok w) →
      Lz77.expandFrom o (bs.flatMap Block.tokens) = some res → bs.length ≤ fuel →
      RunsAt (blocks fuel) p (stream p bs) w (bytesOf o) (bytesOf res) ()
  | [], _, _, _, _, h, _, _, _ => absurd rfl h
  | b :: rest, p, o, res, fuel, _, hok, hex, hf => by
    obtain ⟨fuel, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by simp at hf; omega⟩
    rw [List.flatMap_cons, expandFrom_append] at hex
    obtain ⟨mid, hmid, hrest⟩ : ∃ mid, Lz77.expandFrom o b.tokens = some mid ∧
        Lz77.expandFrom mid (rest.flatMap Block.tokens) = some res := by
      cases h : Lz77.expandFrom o b.tokens with
      | none => simp [h] at hex
      | some mid => exact ⟨mid, rfl, by simpa [h] using hex⟩
    have hb := hok b List.mem_cons_self
    cases rest with
    | nil =>
      simp only [List.flatMap_nil, Lz77.expandFrom, Option.some.injEq] at hrest
      subst hrest
      rw [stream, ← List.append_nil (b.bits p true)]
      refine block_runs w p fuel b true o mid hb hmid [] _ ?_
      simp only [Bool.toNat_true, show (1 == 0) = false by decide, Bool.false_eq_true, ↓reduceIte]
      exact (Runs.pure () w _).at _
    | cons b' rest' =>
      rw [stream]
      · refine block_runs w p fuel b false o mid hb hmid _ _ ?_
        simp only [Bool.toNat_false, show (0 == 0) = true by decide, ↓reduceIte]
        exact stream_runs w (b' :: rest') _ mid res fuel (List.cons_ne_nil _ _)
          (fun b h => hok b (List.mem_cons_of_mem _ h)) hrest (by simp at hf ⊢; omega)
      · exact List.cons_ne_nil _ _

theorem stream_length : ∀ (bs : List Block) (p : Nat), bs.length ≤ (stream p bs).length
  | [], _ => by simp [stream]
  | [b], p => by cases b <;> simp [stream, Block.bits, storedBlock, fixedBlock]
  | b :: b' :: rest, p => by
    have := stream_length (b' :: rest) (p + (b.bits p false).length)
    rw [stream]
    · have : 1 ≤ (b.bits p false).length := by cases b <;> simp [Block.bits, storedBlock, fixedBlock]
      simp only [List.length_append, List.length_cons] at *
      omega
    · exact List.cons_ne_nil _ _

/-- Blocks that write tokens, packed into bytes, inflate to what the tokens
expand to, and the stream ends where the blocks do. -/
theorem inflate_stream (bs : List Block) (hne : bs ≠ []) (hok : ∀ b ∈ bs, b.Ok 32768) (res : List UInt8)
    (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) :
    inflateAt (packBits (stream 0 bs)) 0 = .ok (bytesOf res, (stream 0 bs).length) := by
  have hlen := stream_length bs 0
  have hsize := packBits_size (stream 0 bs)
  have h := stream_runs 32768 bs 0 [] res ((packBits (stream 0 bs)).size * 8 + 1) hne hok hex (by omega) [] []
    rfl
  simp only [List.nil_append, List.append_nil, Nat.zero_add] at h
  simp only [inflateAt, Nat.zero_mul]
  rw [show (ByteArray.empty) = bytesOf [] from rfl]
  simp [ReaderT.run, StateT.run, h, bind, Except.bind, pure, Except.pure]

/-- An encoder that explains its input with tokens (genuine back-references,
`Lz77.Explains`) and writes them in blocks gives a stream that inflates to the
input. -/
theorem inflate_explains (x : List UInt8) (bs : List Block) (hne : bs ≠ []) (hok : ∀ b ∈ bs, b.Ok 32768)
    (hx : Lz77.Explains x 0 (bs.flatMap Block.tokens)) :
    inflateAt (packBits (stream 0 bs)) 0 = .ok (bytesOf x, (stream 0 bs).length) :=
  inflate_stream bs hne hok x (Lz77.expand_of_explains x _ hx)

/-- info: 'Zlib.BlockWrite.codes_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms codes_runs

/-- info: 'Zlib.BlockWrite.stored_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms stored_runs

/-- info: 'Zlib.BlockWrite.inflate_stream' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms inflate_stream

/-- info: 'Zlib.BlockWrite.inflate_explains' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms inflate_explains

end Zlib.BlockWrite
