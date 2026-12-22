import TranslatedInflateOutput

/-!
# One symbol of the spec's `codes`

`codes` reads symbols until the end of the block. `symbol` reads one: a
literal, the end of the block, or a match; `codes_symbol` unfolds `codes` by
it. The translation reads a symbol two ways, `inflate_fast` and one pass of
`inflate_codes`, and both are proved against `symbol`.
-/

open Wado Translated Zlib TranslatedInflateBits

namespace TranslatedInflateSymbol

/-- One symbol of `codes`: true where it ends the block. -/
def symbol (lit dist : Huffman) : Dec Bool := do
  let value ← lit.decode
  if value < 256 then
    emit value.toUInt8
    return false
  else if value == 256 then
    return true
  else if h : value - 257 < lengthRows.length then
    let length ← lengthRows[value - 257].value
    let d ← dist.decode
    if h : d < distanceRows.length then
      copyBack (← distanceRows[d].value) length
      return false
    else throw .invalidDistanceSymbol
  else throw .invalidLengthSymbol

theorem codes_symbol (lit dist : Huffman) (fuel : Nat) (env : Env) (s : Zlib.State) :
    codes lit dist (fuel + 1) env s =
      match symbol lit dist env s with
      | .ok true s' => .ok () s'
      | .ok false s' => codes lit dist fuel env s'
      | .error e s' => .error e s' := by
  simp only [codes, symbol, Dec.bind_run]
  generalize lengthRows = lrows
  generalize distanceRows = drows
  rcases lit.decode env s with ⟨v, s1⟩ | ⟨e, s1⟩
  · dsimp only
    by_cases h1 : v < 256
    · simp only [h1, ↓reduceIte, Dec.bind_run]
      rcases emit v.toUInt8 env s1 with ⟨_, s2⟩ | ⟨e, s2⟩ <;> rfl
    by_cases h2 : v = 256
    · subst h2; rfl
    simp only [h1, h2, ↓reduceIte, beq_iff_eq]
    by_cases h3 : v - 257 < lrows.length
    · simp only [h3, ↓reduceDIte, Dec.bind_run]
      rcases lrows[v - 257].value env s1 with ⟨len, s2⟩ | ⟨e, s2⟩
      · dsimp only
        rcases dist.decode env s2 with ⟨d, s3⟩ | ⟨e, s3⟩
        · dsimp only
          by_cases h4 : d < drows.length
          · simp only [h4, ↓reduceDIte, Dec.bind_run]
            rcases drows[d].value env s3 with ⟨dv, s4⟩ | ⟨e, s4⟩
            · dsimp only
              rcases copyBack dv len env s4 with ⟨_, s5⟩ | ⟨e, s5⟩ <;> rfl
            · rfl
          · simp only [h4, ↓reduceDIte]; rfl
        · rfl
      · rfl
    · simp only [h3, ↓reduceDIte]; rfl
  · rfl

/-! ## The rows the translation's tables hold -/

instance : Inhabited Row := ⟨⟨0, 0, 0⟩⟩

open TranslatedInflateTableMain in
/-- Each length row, as `lextArr` and `lbaseArr` hold it: the extra bits plus
16, and the base. Past the row, only code 284's value 258 (`match_length`'s
test) reaches. -/
theorem len_rows : ∀ i, i < 29 →
    lextArr[i]!.toNat = (lengthRows[i]!).extra + 16 ∧ lbaseArr[i]!.toNat = (lengthRows[i]!).low ∧
    (lengthRows[i]!).extra ≤ 5 ∧ (lengthRows[i]!).high ≤ 258 ∧
    ∀ x, x < 32 → x < 2 ^ (lengthRows[i]!).extra →
      (decide ((lengthRows[i]!).high < (lengthRows[i]!).low + x) =
        decide ((lengthRows[i]!).low + x = 258 ∧ (lengthRows[i]!).extra = 5)) := by
  decide +kernel

open TranslatedInflateTableMain in
/-- Each distance row, as `dextArr` and `dbaseArr` hold it; its extra bits
reach exactly its distances. -/
theorem dist_rows : ∀ d, d < 30 →
    dextArr[d]!.toNat = (distanceRows[d]!).extra + 16 ∧ dbaseArr[d]!.toNat = (distanceRows[d]!).low ∧
    (distanceRows[d]!).extra ≤ 13 ∧ (distanceRows[d]!).low + 2 ^ (distanceRows[d]!).extra = (distanceRows[d]!).high + 1 ∧
    1 ≤ (distanceRows[d]!).low ∧ (distanceRows[d]!).high ≤ 32768 := by
  decide +kernel

theorem lengthRows_length : lengthRows.length = 29 := rfl
theorem distanceRows_length : distanceRows.length = 30 := rfl

/-- A row's value from `pos`: its base and the extra bits there, or the input
ends first. -/
theorem value_run (r : Row) (data : ByteArray) (w pos : Nat) (out : ByteArray) (hpos : pos ≤ data.size * 8) :
    r.value ⟨data, w⟩ ⟨pos, out⟩ =
      if data.size * 8 < pos + r.extra then .error .truncated ⟨data.size * 8 + 1, out⟩
      else if r.high < r.low + lsb data pos r.extra then .error .invalidLength ⟨pos + r.extra, out⟩
      else .ok (r.low + lsb data pos r.extra) ⟨pos + r.extra, out⟩ := by
  simp only [Row.value, Dec.bind_run]
  by_cases h : data.size * 8 < pos + r.extra
  · rw [bits_trunc data w r.extra _ hpos h]; simp only [h, ↓reduceIte]
  · rw [bits_run data w r.extra _ (by dsimp only; omega)]
    simp only [h, ↓reduceIte]
    by_cases h2 : r.high < r.low + lsb data pos r.extra <;> simp [h2]

/-! ## `symbol`, by the literal/length symbol it reads -/

section
variable (lit dist : Huffman) (env : Env) (st st1 : Zlib.State)

theorem symbol_dec_err (e : Error) (h : lit.decode env st = .error e st1) :
    symbol lit dist env st = .error e st1 := by
  simp only [symbol, Dec.bind_run, h]

theorem symbol_lit (v : Nat) (h : lit.decode env st = .ok v st1) (hv : v < 256) :
    symbol lit dist env st = .ok false { st1 with out := st1.out.push v.toUInt8 } := by
  simp only [symbol, Dec.bind_run, h, hv, ↓reduceIte]
  rfl

theorem symbol_end (h : lit.decode env st = .ok 256 st1) : symbol lit dist env st = .ok true st1 := by
  simp only [symbol, Dec.bind_run, h]
  rfl

theorem symbol_bad (v : Nat) (h : lit.decode env st = .ok v st1) (hv : 286 ≤ v) :
    symbol lit dist env st = .error .invalidLengthSymbol st1 := by
  simp only [symbol, Dec.bind_run, h, show ¬ v < 256 by omega, ↓reduceIte,
    show (v == 256) = false by simp; omega, Bool.false_eq_true]
  simp only [lengthRows_length, show ¬ v - 257 < 29 by omega, ↓reduceDIte]
  rfl

theorem symbol_len (v : Nat) (h : lit.decode env st = .ok v st1) (h1 : 257 ≤ v) (h2 : v < 286) :
    symbol lit dist env st = (do
      let length ← (lengthRows[v - 257]!).value
      let d ← dist.decode
      if d < 30 then
        copyBack (← (distanceRows[d]!).value) length
        return false
      else throw Error.invalidDistanceSymbol : Dec Bool) env st1 := by
  simp only [symbol, Dec.bind_run, h, show ¬ v < 256 by omega, ↓reduceIte,
    show (v == 256) = false by simp; omega, Bool.false_eq_true]
  simp only [lengthRows_length, show v - 257 < 29 by omega, ↓reduceDIte, getElem!_pos lengthRows (v - 257)
    (by rw [lengthRows_length]; omega)]
  rw [Dec.bind_run]
  split
  · rename_i len s2 hr
    simp only [hr]
    rw [Dec.bind_run]
    cases dist.decode env s2 with
    | error e s3 => rfl
    | ok d s3 =>
      simp only [distanceRows_length]
      by_cases h4 : d < 30
      · simp only [h4, ↓reduceDIte, ↓reduceIte, getElem!_pos distanceRows d (by rw [distanceRows_length]; omega)]
        rfl
      · simp only [h4, ↓reduceDIte, ↓reduceIte]
  · rename_i e s2 hr
    simp only [hr]

end

/-! ## The output only grows -/

open TranslatedInflateOutput

theorem value_out (r : Row) (data : ByteArray) (w pos : Nat) (out : ByteArray) (hpos : pos ≤ data.size * 8)
    (x : Nat) (st : Zlib.State) (h : r.value ⟨data, w⟩ ⟨pos, out⟩ = .ok x st) :
    st = ⟨pos + r.extra, out⟩ ∧ pos + r.extra ≤ data.size * 8 ∧ x ≤ r.high := by
  rw [value_run r data w pos out hpos] at h
  split at h
  · cases h
  split at h
  · cases h
  cases h; exact ⟨rfl, by omega, by omega⟩

theorem lengthRows_high : ∀ i, i < 29 → (lengthRows[i]!).high ≤ 258 := by decide

/-- A symbol moves forward through the input and appends at most 258 bytes to
the output. -/
theorem symbol_moves (l1 l2 : Array Nat) (data : ByteArray) (w pos : Nat) (out : ByteArray) (b : Bool)
    (st : Zlib.State) (h : symbol (Huffman.ofLengths l1) (Huffman.ofLengths l2) ⟨data, w⟩ ⟨pos, out⟩ = .ok b st) :
    out.size ≤ st.out.size ∧ pos < st.pos ∧ st.pos ≤ data.size * 8 ∧ st.out.size ≤ out.size + 258 := by
  cases hd : (Huffman.ofLengths l1).decode ⟨data, w⟩ ⟨pos, out⟩ with
  | error e st1 => rw [symbol_dec_err _ _ _ _ _ e hd] at h; cases h
  | ok v st1 =>
    obtain ⟨-, hL1, -, rfl, -, hin⟩ := Zlib.Canonical.decode_sound _ data pos out v st1 hd
    by_cases hlit : v < 256
    · rw [symbol_lit _ _ _ _ _ v hd hlit] at h; cases h; simp; omega
    by_cases hend : v = 256
    · subst hend; rw [symbol_end _ _ _ _ _ hd] at h; cases h; simp only [Nat.le_refl, true_and]; omega
    by_cases hbad : 286 ≤ v
    · rw [symbol_bad _ _ _ _ _ v hd hbad] at h; cases h
    rw [symbol_len _ _ _ _ _ v hd (by omega) (by omega), Dec.bind_run] at h
    cases hr1 : (lengthRows[v - 257]!).value ⟨data, w⟩ ⟨pos + l1[v]!, out⟩ with
    | error e _ => rw [hr1] at h; cases h
    | ok len st2 =>
    rw [hr1] at h
    obtain ⟨rfl, hp2, hlen⟩ := value_out _ data w _ out (by omega) _ _ hr1
    have := lengthRows_high (v - 257) (by omega)
    dsimp only at h
    rw [Dec.bind_run] at h
    cases hr2 : (Huffman.ofLengths l2).decode ⟨data, w⟩ ⟨pos + l1[v]! + (lengthRows[v - 257]!).extra, out⟩ with
    | error e _ => rw [hr2] at h; cases h
    | ok d st3 =>
    rw [hr2] at h
    obtain ⟨-, -, -, rfl, -, hin3⟩ := Zlib.Canonical.decode_sound _ data _ out d st3 hr2
    dsimp only at h
    by_cases hd30 : d < 30
    · simp only [hd30, ↓reduceIte] at h
      rw [Dec.bind_run] at h
      cases hr4 : (distanceRows[d]!).value ⟨data, w⟩ ⟨pos + l1[v]! + (lengthRows[v - 257]!).extra + l2[d]!, out⟩ with
      | error e _ => rw [hr4] at h; cases h
      | ok dv st4 =>
      rw [hr4] at h
      obtain ⟨rfl, hp4, -⟩ := value_out _ data w _ out (by omega) _ _ hr4
      dsimp only at h
      rw [Dec.bind_run] at h
      by_cases hc : dv ≤ out.size ∧ dv ≤ w
      · rw [copyBack_ok _ _ _ _ _ _ hc.1 hc.2] at h
        cases h; simp only [copied_size]; omega
      · rw [copyBack_far _ _ _ _ _ _ (by omega)] at h; cases h
    · simp only [hd30, ↓reduceIte] at h; cases h

theorem codes_grows (l1 l2 : Array Nat) (data : ByteArray) (w : Nat) :
    ∀ f pos (out : ByteArray) (st : Zlib.State),
      codes (Huffman.ofLengths l1) (Huffman.ofLengths l2) f ⟨data, w⟩ ⟨pos, out⟩ = .ok () st →
      out.size ≤ st.out.size
  | 0, _, _, _, h => by cases h
  | f + 1, pos, out, st, h => by
    rw [codes_symbol] at h
    split at h
    · rename_i st' hs; cases h; exact (symbol_moves l1 l2 data w pos out _ _ hs).1
    · rename_i st' hs
      have := (symbol_moves l1 l2 data w pos out _ _ hs).1
      have := codes_grows l1 l2 data w f st'.pos st'.out st h
      omega
    · cases h

end TranslatedInflateSymbol
