import TranslatedInflateCodesRun

/-!
# `read_dynamic_tables` reads the spec's `dynamicTables`
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun
  TranslatedInflateTableMain TranslatedInflateTableHuffman
open Zlib.Canonical (lft lft_neg)

namespace TranslatedInflateDynamic

/-! ## Where a table lies -/

/-- The loop writes only between where its table starts and where the entries
it has used end. -/
theorem run_dom (p : Params) (cnt : Nat → Nat) : ∀ i,
    p.ts ≤ (run p cnt i).next ∧ (run p cnt i).next + 2 ^ (run p cnt i).curr ≤ p.ts + (run p cnt i).used ∧
      2 ^ p.R ≤ (run p cnt i).used ∧
      ∀ x v, (run p cnt i).tab x = some v → p.ts ≤ x ∧ x < p.ts + (run p cnt i).used
  | 0 => ⟨Nat.le_refl _, by simp [TranslatedInflateTable.run, start], by simp [TranslatedInflateTable.run, start],
      fun x v h => by simp [TranslatedInflateTable.run, start] at h⟩
  | i + 1 => by
    obtain ⟨h1, h2, h3, h4⟩ := run_dom p cnt i
    rw [show TranslatedInflateTable.run p cnt (i + 1) = step p (TranslatedInflateTable.run p cnt i) from rfl]
    generalize TranslatedInflateTable.run p cnt i = s at h1 h2 h3 h4 ⊢
    have hlow : bincr s.huff s.len % 2 ^ p.R < 2 ^ p.R := Nat.mod_lt _ (Nat.two_pow_pos _)
    have hc := Nat.two_pow_pos s.curr
    by_cases ho : s.Opening p
    · simp only [step, ho, true_and, ↓reduceIte]
      generalize 2 ^ subBits _ _ _ _ _ = c'
      refine ⟨by omega, by omega, by omega, fun x v h => ?_⟩
      split at h
      · omega
      · split at h
        · rename_i hx
          obtain ⟨a, b, -⟩ := hx
          omega
        · have := h4 x v h; omega
    · simp only [step, ho, false_and, ↓reduceIte]
      refine ⟨h1, h2, h3, fun x v h => ?_⟩
      split at h
      · rename_i hx
        obtain ⟨a, b, -⟩ := hx
        omega
      · exact h4 x v h

/-! ## What `inflate_table` builds, by the counts -/

open TranslatedInflateTablePre TranslatedInflateTableSort TranslatedInflateTableEdge TranslatedInflateDecode

theorem Tbl.forget {P N : Nat} {f : Nat → Option Nat} {Fr : Mem → Prop} {mem : Mem} (h : Tbl P N f Fr mem) :
    Tbl P N (fun _ => none) Fr mem := by
  obtain ⟨h1, h2, h3, -, h5⟩ := h
  exact ⟨h1, h2, h3, fun _ _ e => absurd e (by simp), h5⟩

/-- The spec's check accepts the counts, for a distance code where `dist`. -/
def CheckOk (dist : Bool) (c : Nat → Nat) : Prop :=
  (∀ D, D ≤ 15 → 0 ≤ lft c D) ∧ (lft c 15 = 0 ∨ (dist = true ∧ offOf c 16 = 1 ∧ c 1 = 1))

/-- What `inflate_table` leaves: for a complete code the table `tabOf` holds;
with no length, the invalid entries of `inflate_table_empty`; for the distance
code of one length-1 code, `inflate_table_one`'s; otherwise -1, writing
nothing, where the spec's check fails. -/
def TabOut (ct R0 ts : Nat) (la : Array UInt16) (lo n : Nat) (t : Table) (wa0 : Array UInt16) (nw P N : Nat)
    (Fr : Mem → Prop) : (Int32 × Int32 × Int32) × Table × L16 → Mem → Prop
  | (r, t', wa'), mem => t' = t ∧
    ((Complete ct R0 la lo n wa0 ∧
        r = (0, Int32.ofNat (rootOf R0 (cntOf la lo n)),
          Int32.ofNat ts + Int32.ofNat (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
            (cntOf la lo n) (offOf (cntOf la lo n) 16)).used) ∧
        wa' = { repr := workArr la lo (cntOf la lo n) wa0 n, used := Int32.ofNat nw } ∧
        Tbl P N (tabOf ct R0 ts la lo n wa0) Fr mem) ∨
      (offOf (cntOf la lo n) 16 = 0 ∧ r = (0, 1, Int32.ofNat ts + 2) ∧
        wa' = { repr := wa0, used := Int32.ofNat nw } ∧
        Tbl P N (fun j => if j = ts + 1 then some invalid else if j = ts then some invalid else none) Fr mem) ∨
      (ct = 2 ∧ offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1 ∧ r = (0, Int32.ofNat 1, Int32.ofNat ts + 2) ∧
        wa' = { repr := workArr la lo (cntOf la lo n) wa0 n, used := Int32.ofNat nw } ∧
        Tbl P N (fun j => if j = ts + 1 then some invalid else tabOf ct R0 ts la lo n wa0 j) Fr mem) ∨
      (¬ CheckOk (ct = 2) (cntOf la lo n) ∧ 0 < offOf (cntOf la lo n) 16 ∧ r.1 = -1 ∧
        Tbl P N (fun _ => none) Fr mem))

theorem inflate_table_cases (ct : Nat) (hct : ct ≤ 2) (la : Array UInt16) (nl lo n : Nat) (t : Table) (ts R0 : Nat)
    (wa0 : Array UInt16) (nw F P N : Nat) (Fr : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hin : lo + n ≤ nl) (hn : n < 2 ^ 15)
    (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16)
    (hsym : n ≤ if ct = 0 then 19 else if ct = 1 then 288 else 32)
    (hwa : wa0.size = nw) (hnw : nw < 2 ^ 31) (hnn : n ≤ nw) (hR0 : R0 ≤ 15)
    (hcall : Caller ct R0 n (down (cntOf la lo n) 15))
    (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N) (hEN : ts + enoughOf ct ≤ N)
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hFr : Framed P ts N Fr) :
    Reaches F («core:deflate/inflate_table» (Int32.ofNat ct) { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo)
        (Int32.ofNat n) t (Int32.ofNat ts) (Int32.ofNat R0) { repr := wa0, used := Int32.ofNat nw })
      (Tbl P N (fun _ => none) Fr) (TabOut ct R0 ts la lo n t wa0 nw P N Fr) := by
  have hE598 : 598 ≤ enoughOf ct := by simp only [enoughOf]; split <;> (try split) <;> decide
  by_cases h0 : offOf (cntOf la lo n) 16 = 0
  · have hM0 := (down_zero_iff _).2 h0
    refine (inflate_table_empty ct la nl lo n t ts R0 wa0 nw F P N Fr (fun _ => none) hla hnl hin hn hl16 hR0 hM0
      htp htl (by omega) hN hF hFr).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    exact ⟨rfl, .inr (.inl ⟨h0, rfl, rfl, hm⟩)⟩
  have hpos : 0 < offOf (cntOf la lo n) 16 := by omega
  by_cases hbad : ∃ D, D ≤ 15 ∧ lft (cntOf la lo n) D < 0
  · obtain ⟨D, hD, hDn⟩ := hbad
    obtain ⟨j0, hj1, hj0, hok, hj⟩ := lft_first _ D hDn
    refine (inflate_table_oversubscribed ct la nl lo n t ts R0 _ F _ hla hnl hin hn hl16 hR0 hpos j0 hj1
      (by omega) hok hj hF).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    exact ⟨rfl, .inr (.inr (.inr ⟨fun ⟨h, _⟩ => by have := h j0 (by omega); omega, hpos, rfl, hm⟩))⟩
  have hok : ∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D := fun D hD =>
    Int.not_lt.mp fun h => hbad ⟨D, hD, h⟩
  by_cases hzero : lft (cntOf la lo n) 15 = 0
  · refine (inflate_table_runs ct hct la nl lo n t ts R0 wa0 nw F P N Fr hla hnl hin hn hl16 hsym hwa hnw hnn hR0
      hpos hok hzero hcall htp htl hEN hN hF hFr).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    exact ⟨rfl, .inl ⟨⟨by omega, hl16, hsym, by omega, hpos, hok, hzero, hcall⟩, rfl, rfl, hm⟩⟩
  have hleft : 0 < lft (cntOf la lo n) 15 := by have := hok 15 (Nat.le_refl _); omega
  by_cases hone : ct = 2 ∧ down (cntOf la lo n) 15 = 1
  · obtain ⟨rfl, hd⟩ := hone
    obtain ⟨hone, hc1⟩ := (one_code_iff _ hleft).1 hd
    refine (inflate_table_one la nl lo n t ts R0 wa0 nw F P N Fr hla hnl hin hn hl16 (by simpa using hsym) hwa hnw
      hnn hR0 hone hc1 htp htl hEN hN hF hFr).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    refine ⟨rfl, .inr (.inr (.inl ⟨rfl, hone, hc1, rfl, rfl, ?_⟩))⟩
    unfold tabOf
    rw [hone]
    exact hm
  · refine (inflate_table_incomplete ct la nl lo n t ts R0 _ F _ hla hnl hin hn hl16 hR0 hpos hok hleft hone
      (by omega) hF).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    refine ⟨rfl, .inr (.inr (.inr ⟨fun ⟨_, h⟩ => ?_, hpos, rfl, hm⟩))⟩
    rcases h with h | ⟨h2, ho, hc1⟩
    · omega
    · exact hone ⟨by simpa using h2, (one_code_iff _ hleft).2 ⟨ho, hc1⟩⟩

/-! ## The spec, through the header -/

open TranslatedInflateSymbol

/-- The code length code's lengths: the first `k` in section 3.2.7's order, read
three bits each from `pos`, and zero for the rest. -/
def clArr (data : ByteArray) (pos k : Nat) : Array Nat :=
  (List.range k).foldl (fun a i => a.set! codeLengthOrder[i]! (lsb data (pos + 3 * i) 3)) (Array.replicate 19 0)

theorem cl_loop (data : ByteArray) (w pos : Nat) (out : ByteArray) :
    ∀ k j (a : Array Nat), pos + 3 * (j + k) ≤ data.size * 8 →
      forIn (m := Dec) (List.range' j k) a (fun i (s : Array Nat) => do
          let b ← bits 3
          pure (ForInStep.yield (s.set! codeLengthOrder[i]! b))) ⟨data, w⟩ ⟨pos + 3 * j, out⟩ =
        .ok ((List.range' j k).foldl (fun a i => a.set! codeLengthOrder[i]! (lsb data (pos + 3 * i) 3)) a)
          ⟨pos + 3 * (j + k), out⟩
  | 0, j, a, _ => by simp
  | k + 1, j, a, h => by
    rw [List.range'_succ, List.forIn_cons]
    simp only [Dec.bind_run]
    rw [bits_run data w 3 _ (by dsimp only; omega)]
    dsimp only
    rw [Dec.pure_run]
    dsimp only
    rw [show pos + 3 * j + 3 = pos + 3 * (j + 1) by omega, cl_loop data w pos out k (j + 1) _ (by omega),
      show j + 1 + k = j + (k + 1) by omega, List.foldl_cons]

theorem cl_trunc (data : ByteArray) (w pos : Nat) (out : ByteArray) :
    ∀ k j (a : Array Nat), pos + 3 * j ≤ data.size * 8 → data.size * 8 < pos + 3 * (j + k) →
      forIn (m := Dec) (List.range' j k) a (fun i (s : Array Nat) => do
          let b ← bits 3
          pure (ForInStep.yield (s.set! codeLengthOrder[i]! b))) ⟨data, w⟩ ⟨pos + 3 * j, out⟩ =
        .error .truncated ⟨data.size * 8 + 1, out⟩
  | 0, j, a, _, h => by omega
  | k + 1, j, a, h0, h => by
    rw [List.range'_succ, List.forIn_cons]
    simp only [Dec.bind_run]
    by_cases h3 : pos + 3 * j + 3 ≤ data.size * 8
    · rw [bits_run data w 3 _ (by dsimp only; omega)]
      dsimp only
      rw [Dec.pure_run]
      dsimp only
      rw [show pos + 3 * j + 3 = pos + 3 * (j + 1) by omega, cl_trunc data w pos out k (j + 1) _ (by omega) (by omega)]
    · rw [bits_trunc data w 3 _ (by dsimp only; omega) (by dsimp only; omega)]

/-- `dynamicTables` past its header and the code length code's lengths. -/
def dynTail (hlit hdist : Nat) (cl : Array Nat) : Dec (Huffman × Huffman) := do
  (Huffman.ofLengths cl).check false
  let lengths ← readLengths (Huffman.ofLengths cl) (hlit + hdist) ((← bitsLeft) + 1) #[]
  let litLengths := lengths.extract 0 hlit
  if litLengths[256]! == 0 then throw .missingEndOfBlock
  let lit := Huffman.ofLengths litLengths
  let dist := Huffman.ofLengths (lengths.extract hlit (hlit + hdist))
  lit.check false
  if dist.used != 0 then dist.check true
  return (lit, dist)

/-- The header: HLIT, HDIST and HCLEN, then HCLEN + 4 code length code lengths
of three bits each. A failure in it keeps the output. -/
theorem dyn_spec (data : ByteArray) (w pos : Nat) (out : ByteArray) (hpos : pos ≤ data.size * 8) :
    dynamicTables ⟨data, w⟩ ⟨pos, out⟩ =
      if data.size * 8 < pos + 5 then .error .truncated ⟨data.size * 8 + 1, out⟩
      else if lsb data pos 5 + 257 > 286 then .error .tooManyLengthCodes ⟨pos + 5, out⟩
      else if data.size * 8 < pos + 14 + 3 * (lsb data (pos + 10) 4 + 4) then
        .error .truncated ⟨data.size * 8 + 1, out⟩
      else dynTail (lsb data pos 5 + 257) (lsb data (pos + 5) 5 + 1) (clArr data (pos + 14) (lsb data (pos + 10) 4 + 4))
        ⟨data, w⟩ ⟨pos + 14 + 3 * (lsb data (pos + 10) 4 + 4), out⟩ := by
  unfold dynamicTables
  simp only [Dec.bind_run]
  by_cases h5 : data.size * 8 < pos + 5
  · rw [bits_trunc data w 5 _ (by dsimp only; omega) (by dsimp only; omega)]
    simp only [h5, ↓reduceIte]
  rw [bits_run data w 5 _ (by dsimp only; omega)]
  simp only [h5, ↓reduceIte]
  by_cases hl : lsb data pos 5 + 257 > 286
  · simp only [hl, ↓reduceIte]
    rfl
  simp only [hl, ↓reduceIte, Dec.bind_run]
  by_cases h14 : data.size * 8 < pos + 14
  · simp only [show data.size * 8 < pos + 14 + 3 * (lsb data (pos + 10) 4 + 4) by omega, ↓reduceIte]
    by_cases h10 : data.size * 8 < pos + 10
    · rw [bits_trunc data w 5 _ (by dsimp only; omega) (by dsimp only; omega)]
    · rw [bits_run data w 5 _ (by dsimp only; omega)]
      dsimp only
      rw [bits_trunc data w 4 _ (by dsimp only; omega) (by dsimp only; omega)]
  rw [bits_run data w 5 _ (by dsimp only; omega)]
  dsimp only
  rw [bits_run data w 4 _ (by dsimp only; omega)]
  dsimp only
  rw [Std.Legacy.Range.forIn_eq_forIn_range']
  simp only [Std.Legacy.Range.size, Nat.sub_zero, Nat.add_sub_cancel, Nat.div_one]
  rw [show pos + 5 + 5 = pos + 10 by omega, show pos + 5 + 5 + 4 = pos + 14 + 3 * 0 by omega]
  by_cases hcl : data.size * 8 < pos + 14 + 3 * (lsb data (pos + 10) 4 + 4)
  · rw [cl_trunc data w (pos + 14) out _ 0 _ (by omega) (by omega)]
    simp only [hcl, ↓reduceIte]
  rw [cl_loop data w (pos + 14) out _ 0 _ (by omega)]
  simp only [hcl, ↓reduceIte, dynTail, Dec.bind_run, Nat.zero_add, clArr, List.range_eq_range']

/-! ## The translation, in pieces -/

abbrev State := TranslatedInflateBits.State

set_option linter.unusedVariables false in
/-- A pass of the loop that reads the code length code's lengths. -/
def clPass (ncode : Int32) : State × Int32 → Wado.M (Step (State × Int32))
  | (state, «i$9») => do
    let mut state := state
    let mut «i$9» := «i$9»
    if (!(decide («i$9» < (19 : Int32)))) then
      return .done 0 (state, «i$9»)
<<<<<<< HEAD
    let «$arg_14» := (← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index» (← «core:zlib/CODE_LENGTH_ORDER») «i$9»)
||||||| 2a7dc14b243
    let «$arg_14» := (← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value» (← «core:zlib/CODE_LENGTH_ORDER») «i$9»)
=======
    let «$arg_14» := (← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value» (← «core:deflate/CODE_LENGTH_ORDER») «i$9»)
>>>>>>> origin/main
    let mut «$value_13» : UInt16 := default
    if (decide («i$9» < ncode)) then
      let («$result_11», «$lent_12») ← «core:deflate/core:deflate/InflateState::take_bits» state (3 : Int32)
      state := «$lent_12»
      «$value_13» := (Wado.cast «$result_11» : UInt16)
    else
      «$value_13» := (0 : UInt16)
    let («$result_15», «$lent_16») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» state.lens «$arg_14» «$value_13»
    state := { state with lens := «$lent_16» }
    «i$9» := («i$9» + (1 : Int32))
    return .next (state, «i$9»)

set_option linter.unusedVariables false in
/-- A pass of the loop that copies a repeated length. -/
def repPass (value : UInt16) («repeat» : Int32) : State × Int32 × Int32 → Wado.M (Step (State × Int32 × Int32))
  | (state, «have», «i$22») => do
    let mut state := state
    let mut «have» := «have»
    let mut «i$22» := «i$22»
    if (!(decide («i$22» < «repeat»))) then
      return .done 0 (state, «have», «i$22»)
    let («$result_31», «$lent_32») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» state.lens «have» value
    state := { state with lens := «$lent_32» }
    «have» := («have» + (1 : Int32))
    «i$22» := («i$22» + (1 : Int32))
    return .next (state, «have», «i$22»)

set_option linter.unusedVariables false in
/-- A pass of the loop that reads the literal/length and distance code lengths. -/
def lensPass (input : Input) (total clbits : Int32) : State × Int32 × Unit' → Wado.M (Step (State × Int32 × Unit'))
  | (state, «have», «$returned») => do
    let mut state := state
    let mut «have» := «have»
    let mut «$returned» := «$returned»
    if (!(decide («have» < total))) then
      return .done 0 (state, «have», «$returned»)
    let («$result_21», «$lent_22») ← «core:deflate/core:deflate/InflateState::decode» state input (0 : Int32) clbits
    state := «$lent_22»
    let mut «$value_23» : Int32 := default
    match «$result_21» with
    | «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Ok («$qm_v$13») =>
      «$value_23» := «$qm_v$13»
    | «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Err («$qm_e$14») =>
      «$returned» := («core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «$qm_e$14»)
      return .done 1 (state, «have», «$returned»)
    let symbol : Int32 := (← «core:deflate/code_val» «$value_23»)
    if (decide (symbol < (16 : Int32))) then
      let («$result_24», «$lent_25») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» state.lens «have» (Wado.cast symbol : UInt16)
      state := { state with lens := «$lent_25» }
      «have» := («have» + (1 : Int32))
      return .next (state, «have», «$returned»)
    let extra : Int32 := (if (symbol == (16 : Int32)) then (2 : Int32) else (if (symbol == (17 : Int32)) then (3 : Int32) else (7 : Int32)))
    let («$result_26», «$lent_27») ← «core:deflate/core:deflate/InflateState::need_bits» state input extra
    state := «$lent_27»
    match «$result_26» with
    | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Ok =>
      let «$qm_v$17» : Unit := ()
      let _ := «$qm_v$17»
    | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err («$qm_e$18») =>
      «$returned» := («core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «$qm_e$18»)
      return .done 1 (state, «have», «$returned»)
    let min_repeat : Int32 := (if (symbol == (18 : Int32)) then (11 : Int32) else (3 : Int32))
    let «$arg_30» := min_repeat
    let («$result_28», «$lent_29») ← «core:deflate/core:deflate/InflateState::take_bits» state extra
    state := «$lent_29»
    let «repeat» : Int32 := («$arg_30» + «$result_28»)
    if (if (if (symbol == (16 : Int32)) then («have» == (0 : Int32)) else false) then true else (decide ((«have» + «repeat») > total))) then
      «$returned» := («core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «core:deflate/DeflateError».InvalidDeflateData)
      return .done 1 (state, «have», «$returned»)
    let value : UInt16 := (← if (symbol == (16 : Int32)) then (do pure (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/Index<i32>::index» state.lens («have» - (1 : Int32)))) else (do pure (0 : UInt16)))
    let mut «i$22» : Int32 := (0 : Int32)
    let (_, «$state_33») ← Wado.loop (state, «have», «i$22») (repPass value «repeat»)
    (state, «have», «i$22») := «$state_33»
    return .next (state, «have», «$returned»)

/-- The tables, built from the lengths read. -/
def rdtTables (state : State) (nlen ndist : Int32) : Wado.M (Unit' × State) := do
  let mut state := state
<<<<<<< HEAD
  if ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/Index<i32>::index» state.lens (256 : Int32)) == (0 : UInt16)) then
    return ((«core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err «core:zlib/ZlibError».InvalidDeflateData), state)
  let («$result_36», «$lent_37», «$lent_38») ← «core:zlib/inflate_table» (← «core:zlib/LENS_TYPE») state.lens (0 : Int32) nlen state.codes (0 : Int32) (9 : Int32) state.work
||||||| 2a7dc14b243
  if ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» state.lens (256 : Int32)) == (0 : UInt16)) then
    return ((«core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err «core:zlib/ZlibError».InvalidDeflateData), state)
  let («$result_36», «$lent_37», «$lent_38») ← «core:zlib/inflate_table» (← «core:zlib/LENS_TYPE») state.lens (0 : Int32) nlen state.codes (0 : Int32) (9 : Int32) state.work
=======
  if ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» state.lens (256 : Int32)) == (0 : UInt16)) then
    return ((«core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «core:deflate/DeflateError».InvalidDeflateData), state)
  let («$result_36», «$lent_37», «$lent_38») ← «core:deflate/inflate_table» (← «core:deflate/LENS_TYPE») state.lens (0 : Int32) nlen state.codes (0 : Int32) (9 : Int32) state.work
>>>>>>> origin/main
  state := { state with codes := «$lent_37» }
  state := { state with work := «$lent_38» }
  let lens_table : (Int32 × Int32 × Int32) := «$result_36»
  if (lens_table.fst != (0 : Int32)) then
    return ((«core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «core:deflate/DeflateError».InvalidDeflateData), state)
  let dist_start : Int32 := lens_table.snd.snd
  let («$result_39», «$lent_40», «$lent_41») ← «core:deflate/inflate_table» (← «core:deflate/DISTS_TYPE») state.lens nlen ndist state.codes dist_start (6 : Int32) state.work
  state := { state with codes := «$lent_40» }
  state := { state with work := «$lent_41» }
  let dists_table : (Int32 × Int32 × Int32) := «$result_39»
  if (dists_table.fst != (0 : Int32)) then
    return ((«core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «core:deflate/DeflateError».InvalidDeflateData), state)
  state := { state with lencode_off := (0 : Int32) }
  state := { state with lenbits := lens_table.snd.fst }
  state := { state with distcode_off := dist_start }
  state := { state with distbits := dists_table.snd.fst }
  return («core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Ok, state)

set_option linter.unusedVariables false in
theorem rdt_eq (state : State) (input : Input) :
    «core:deflate/read_dynamic_tables» state input = (do
      let mut state := state
      let mut «$returned» : Unit' := default
      let («$result_1», «$lent_2») ← «core:deflate/core:deflate/InflateState::need_bits» state input (14 : Int32)
      state := «$lent_2»
      match «$result_1» with
      | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Ok =>
        let «$qm_v$2» : Unit := ()
        let _ := «$qm_v$2»
      | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err («$qm_e$3») =>
        return ((«core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «$qm_e$3»), state)
      let («$result_3», «$lent_4») ← «core:deflate/core:deflate/InflateState::take_bits» state (5 : Int32)
      state := «$lent_4»
      let nlen : Int32 := («$result_3» + (257 : Int32))
      let («$result_5», «$lent_6») ← «core:deflate/core:deflate/InflateState::take_bits» state (5 : Int32)
      state := «$lent_6»
      let ndist : Int32 := («$result_5» + (1 : Int32))
      let («$result_7», «$lent_8») ← «core:deflate/core:deflate/InflateState::take_bits» state (4 : Int32)
      state := «$lent_8»
      let ncode : Int32 := («$result_7» + (4 : Int32))
      if (decide (nlen > (286 : Int32))) then
        return ((«core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «core:deflate/DeflateError».InvalidDeflateData), state)
      let («$result_9», «$lent_10») ← «core:deflate/core:deflate/InflateState::need_bits» state input (ncode * (3 : Int32))
      state := «$lent_10»
      match «$result_9» with
      | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Ok =>
        let «$qm_v$7» : Unit := ()
        let _ := «$qm_v$7»
      | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err («$qm_e$8») =>
        return ((«core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «$qm_e$8»), state)
      let mut «i$9» : Int32 := (0 : Int32)
      let (_, «$state_17») ← Wado.loop (state, «i$9») (clPass ncode)
      (state, «i$9») := «$state_17»
      let («$result_18», «$lent_19», «$lent_20») ← «core:deflate/inflate_table» (← «core:deflate/CODES_TYPE») state.lens (0 : Int32) (19 : Int32) state.codes (0 : Int32) (7 : Int32) state.work
      state := { state with codes := «$lent_19» }
      state := { state with work := «$lent_20» }
      let code_lengths : (Int32 × Int32 × Int32) := «$result_18»
      if (code_lengths.fst != (0 : Int32)) then
        return ((«core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «core:deflate/DeflateError».InvalidDeflateData), state)
      let total : Int32 := (nlen + ndist)
      let mut «have» : Int32 := (0 : Int32)
      let («$exit_34», «$state_35») ← Wado.loop (state, «have», «$returned») (lensPass input total code_lengths.snd.fst)
      (state, «have», «$returned») := «$state_35»
      if «$exit_34» == 1 then
        return («$returned», state)
      rdtTables state nlen ndist) := by
  rfl

end TranslatedInflateDynamic
