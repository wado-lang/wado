import TranslatedInflateSymbol

/-!
# A pass of `inflate_codes` past `inflate_fast` reads one of the spec's symbols

Also the state both passes start from: the tables (`Codes`) and the output
(`Outp`).
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateOutput TranslatedInflateSymbol

namespace TranslatedInflateCodes

abbrev Output := «core:deflate/Output»

set_option linter.unusedVariables false in
/-- A pass of `inflate_codes`' loop past `inflate_fast`: one symbol, a byte
at a time, the input going back to the symbol's start where it fails. -/
def slowPass (input : Input) (state : TranslatedInflateBits.State) (output : Output) («$returned» : Unit') :
    Wado.M (Step (TranslatedInflateBits.State × Output × Unit')) := do
  let mut state := state
  let mut output := output
  let mut «$returned» := «$returned»
  let symbol : «core:deflate/BitPosition» := (← «core:deflate/core:deflate/InflateState::position» state)
  let («$result_6», «$lent_7», «$lent_8») ← «core:deflate/inflate_symbol» state input output
  state := «$lent_7»
  output := «$lent_8»
  let ended : «core:prelude/option.wado/Result<bool,core:deflate/DeflateError>» := «$result_6»
  if (match ended with | «core:prelude/option.wado/Result<bool,core:deflate/DeflateError>».Err (_) => true | _ => false) then
    let («$result_9», «$lent_10») ← «core:deflate/core:deflate/InflateState::rewind» state symbol
    state := «$lent_10»
    pure ()
  let mut «$value_11» : Bool := default
  match ended with
  | «core:prelude/option.wado/Result<bool,core:deflate/DeflateError>».Ok («$qm_v$7») =>
    «$value_11» := «$qm_v$7»
  | «core:prelude/option.wado/Result<bool,core:deflate/DeflateError>».Err («$qm_e$8») =>
    «$returned» := («core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «$qm_e$8»)
    return .done 1 (state, output, «$returned»)
  if «$value_11» then
    «$returned» := «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Ok
    return .done 1 (state, output, «$returned»)
  return .next (state, output, «$returned»)

/-- A pass of `inflate_codes`' loop: `inflate_fast` while the input allows,
then `slowPass`. -/
def codesPass (input : Input) : TranslatedInflateBits.State × Output × Unit' →
    Wado.M (Step (TranslatedInflateBits.State × Output × Unit'))
  | (state, output, «$returned») => do
    let mut state := state
    let mut output := output
    let mut «$returned» := «$returned»
    let mut «$value_5» := false
    if (decide ((state.«end» - state.next) ≥ (← «core:deflate/FAST_INPUT_MIN»))) then
      let («$result_1», «$lent_2», «$lent_3») ← «core:deflate/inflate_fast» state input output
      state := «$lent_2»
      output := «$lent_3»
      let mut «$value_4» : Bool := default
      match «$result_1» with
      | «core:prelude/option.wado/Result<bool,core:deflate/DeflateError>».Ok («$qm_v$3») =>
        «$value_4» := «$qm_v$3»
      | «core:prelude/option.wado/Result<bool,core:deflate/DeflateError>».Err («$qm_e$4») =>
        «$returned» := («core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err «$qm_e$4»)
        return .done 1 (state, output, «$returned»)
      «$value_5» := «$value_4»
    if «$value_5» then
      «$returned» := «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Ok
      return .done 1 (state, output, «$returned»)
    slowPass input state output «$returned»

theorem codes_eq (state : TranslatedInflateBits.State) (input : Input) (output : Output) :
    «core:deflate/inflate_codes» state input output = (do
      let («$exit_30», «$state_31») ← Wado.loop (state, output, default) (codesPass input)
      if «$exit_30» == 1 then
        return («$state_31».2.2, «$state_31».1, «$state_31».2.1)
      throw .unreachable) := by
  rfl

/-! ## Pieces of a pass -/

/-- `reserve` grows nothing where the block already has the room. -/
theorem reserve_returns (o : Output) (cap l n F : Nat) (H : Mem → Prop) (hcap : o.bytes.len = Int32.ofNat cap)
    (hl : o.len = Int32.ofNat l) (hroom : l + n ≤ cap) (hcap31 : cap < 2 ^ 31) :
    Returns F («core:deflate/core:deflate/Output::reserve» o (Int32.ofNat n)) ((), o) H := by
  simp (disch := omega) only [«core:deflate/core:deflate/Output::reserve», «core:linear/core:linear/LinearArray<u8>::len»,
    hcap, hl, pure_bind, i32_sub, i32_lt, show ¬ cap - l < n by omega, decide_false, Bool.false_eq_true,
    ↓reduceIte]
  exact Returns.pure _ _ _

theorem symbol_room : «core:deflate/SYMBOL_ROOM» = pure (Int32.ofNat 273) := rfl

/-! ## The state a pass runs from -/

open TranslatedInflateDecode TranslatedInflateTableHuffman TranslatedInflateTableMain in
/-- A table `inflate_table` built: its lengths `la[lo ..][.. n]`, built at
`ts` with a root of at most `R0` bits. -/
structure Tab where
  R0 : Nat
  la : Array UInt16
  lo : Nat
  n : Nat
  wa : Array UInt16
  ts : Nat

open TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTablePre TranslatedInflateDecode

def Tab.lens (t : Tab) : Array Nat := lensOf t.la t.lo t.n
def Tab.huff (t : Tab) : Huffman := Huffman.ofLengths t.lens
def Tab.root (t : Tab) : Nat := rootOf t.R0 (cntOf t.la t.lo t.n)
def Tab.words (ct : Nat) (t : Tab) : Nat → Option Nat := tabOf ct t.R0 t.ts t.la t.lo t.n t.wa
def Tab.droot (t : Tab) : Nat := distRoot t.R0 (cntOf t.la t.lo t.n)
def Tab.dwords (t : Tab) : Nat → Option Nat := distWords t.R0 t.ts t.la t.lo t.n t.wa

/-- The translated state's tables and input, under the frame `Fr`: the
literal/length table `lt`, a complete code, and the distance table `dt`. The
input buffer at `Pi` holds the piece of `data` from byte `a`. -/
structure Codes (st : TranslatedInflateBits.State) (input : Input) (data : ByteArray) (a Pi Q : Nat) (lt dt : Tab)
    (Fr : Mem → Prop) : Prop where
  hlc : TranslatedInflateDecode.Complete 1 lt.R0 lt.la lt.lo lt.n lt.wa
  hdc : DistOk dt.R0 dt.la dt.lo dt.n dt.wa
  hq : st.codes.block.ptr = Int32.ofNat Q
  hlo : st.lencode_off = Int32.ofNat lt.ts
  hlb : st.lenbits = Int32.ofNat lt.root
  hdo : st.distcode_off = Int32.ofNat dt.ts
  hdb : st.distbits = Int32.ofNat dt.droot
  hW : ∀ mem, Fr mem → Holds Pi (data.extract a data.size) 0 (data.extract a data.size).size mem ∧
    Words Q (lt.words 1) mem ∧ Words Q dt.dwords mem
  hpi : input.block.ptr = Int32.ofNat Pi
  he : st.«end» = Int32.ofNat (data.size - a)

/-- `Codes` under a frame that implies `Fr`. -/
theorem Codes.frame {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {a Pi Q : Nat} {lt dt : Tab}
    {Fr Fr' : Mem → Prop} (cc : Codes st input data a Pi Q lt dt Fr) (h : ∀ mem, Fr' mem → Fr mem) :
    Codes st input data a Pi Q lt dt Fr' :=
  { cc with hW := fun mem hm => cc.hW mem (h mem hm) }

/-- `Codes` over all the input at once, as its piece from byte 0. -/
theorem Codes.whole {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi Q : Nat} {lt dt : Tab}
    {Fr : Mem → Prop} (hlc : TranslatedInflateDecode.Complete 1 lt.R0 lt.la lt.lo lt.n lt.wa)
    (hdc : DistOk dt.R0 dt.la dt.lo dt.n dt.wa) (hq : st.codes.block.ptr = Int32.ofNat Q)
    (hlo : st.lencode_off = Int32.ofNat lt.ts) (hlb : st.lenbits = Int32.ofNat lt.root)
    (hdo : st.distcode_off = Int32.ofNat dt.ts) (hdb : st.distbits = Int32.ofNat dt.droot)
    (hW : ∀ mem, Fr mem → Holds Pi data 0 data.size mem ∧ Words Q (lt.words 1) mem ∧ Words Q dt.dwords mem)
    (hpi : input.block.ptr = Int32.ofNat Pi) (he : st.«end» = Int32.ofNat data.size) :
    Codes st input data 0 Pi Q lt dt Fr :=
  ⟨hlc, hdc, hq, hlo, hlb, hdo, hdb, by simpa only [ByteArray.extract_zero_size] using hW, hpi, he⟩

/-- What `Codes` over all the input holds in memory. -/
theorem Codes.hW0 {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi Q : Nat} {lt dt : Tab}
    {Fr : Mem → Prop} (cc : Codes st input data 0 Pi Q lt dt Fr) :
    ∀ mem, Fr mem → Holds Pi data 0 data.size mem ∧ Words Q (lt.words 1) mem ∧ Words Q dt.dwords mem := by
  simpa only [ByteArray.extract_zero_size] using cc.hW

/-- The output `o` and its array of `cap` bytes at `P`, with `max` far enough
below `i32::MAX` for a symbol's room past it. -/
structure Outp (o : Output) (P cap s mx w : Nat) (Fr : Mem → Prop) : Prop where
  hpo : o.bytes.block.ptr = Int32.ofNat P
  hcap : o.bytes.len = Int32.ofNat cap
  hs : o.start = Int32.ofNat s
  hm : o.max = Int32.ofNat mx
  hwin : o.window = Int32.ofNat w
  hw31 : w < 2 ^ 31
  hmx : mx + 273 < 2 ^ 31
  hcap31 : cap < 2 ^ 31
  hFr : BlkFramed P s cap Fr

/-- `o` holding `n` bytes. -/
def outAt (o : Output) (n : Nat) : Output := { o with len := Int32.ofNat n }

@[simp] theorem outAt_len (o : Output) (n : Nat) : (outAt o n).len = Int32.ofNat n := rfl

/-- What an error leaves for the drops after it: the state's table and the
output `o` as they were. -/
def Kept (st : TranslatedInflateBits.State) (o : Output) (x : TranslatedInflateBits.State × Output) : Prop :=
  x.1.codes = st.codes ∧ x.1.«$moved» = st.«$moved» ∧ x.2 = o

/-- What `inflate_symbol` leaves, by what the spec's `symbol` does, on the
piece from byte `a`. -/
def SymPost (st : TranslatedInflateBits.State) (data : ByteArray) (a : Nat) (o : Output) (s mx P cap : Nat)
    (Fr : Mem → Prop) (out : ByteArray) : Zlib.Result Bool →
    «core:prelude/option.wado/Result<bool,core:deflate/DeflateError>» × TranslatedInflateBits.State × Output →
    Mem → Prop
  | .ok false ⟨pos', out'⟩, r, mem =>
    (s + out'.size ≤ mx → ∃ b', FitsIn data a pos' b' ∧ b' < 8 ∧
      r = (.Ok false, seekIn st data a pos' b', outAt o (s + out'.size)) ∧ Outs P cap s out' Fr mem) ∧
    (mx < s + out'.size → r.1 = .Err .OutputExceedsMax ∧ Kept st (outAt o (s + out.size)) r.2 ∧
      Outs P cap s out Fr mem)
  | .ok true ⟨pos', out'⟩, r, mem => out' = out ∧ ∃ b', FitsIn data a pos' b' ∧ b' < 8 ∧
      r = (.Ok true, seekIn st data a pos' b', outAt o (s + out.size)) ∧ Outs P cap s out Fr mem
  | .error _ _, r, mem => ∃ e, r.1 = .Err e ∧ Kept st (outAt o (s + out.size)) r.2 ∧ Outs P cap s out Fr mem

@[simp] theorem seek_lencode_off (st : TranslatedInflateBits.State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).lencode_off = st.lencode_off := rfl
@[simp] theorem seek_lenbits (st : TranslatedInflateBits.State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).lenbits = st.lenbits := rfl
@[simp] theorem seek_distcode_off (st : TranslatedInflateBits.State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).distcode_off = st.distcode_off := rfl
@[simp] theorem seek_distbits (st : TranslatedInflateBits.State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).distbits = st.distbits := rfl
@[simp] theorem seekIn_lencode_off (st : TranslatedInflateBits.State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).lencode_off = st.lencode_off := rfl
@[simp] theorem seekIn_lenbits (st : TranslatedInflateBits.State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).lenbits = st.lenbits := rfl
@[simp] theorem seekIn_distcode_off (st : TranslatedInflateBits.State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).distcode_off = st.distcode_off := rfl
@[simp] theorem seekIn_distbits (st : TranslatedInflateBits.State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).distbits = st.distbits := rfl

/-- What a decode of a code of `L` bits leaves held, from `b` held: under a
byte, since the decode loads a byte only while it holds too few bits. -/
theorem fits_after {data : ByteArray} {a pos b L : Nat} (hf : FitsIn data a pos b) (hb : b < 8) (hL : 1 ≤ L)
    (hin : pos + L ≤ data.size * 8) :
    FitsIn data a (pos + L) (b + 8 * ((L - b + 7) / 8) - L) ∧ b + 8 * ((L - b + 7) / 8) - L < 8 := by
  obtain ⟨h1, h2, h3, h4⟩ := hf
  simp only [FitsIn]
  omega

/-- What `need_bits` of a few bits leaves held, where the input has them. -/
theorem fits_need {data : ByteArray} {a pos b n : Nat} (hf : FitsIn data a pos b) (hb : b < 8) (hn : n ≤ 13)
    (hin : pos + n ≤ data.size * 8) :
    FitsIn data a pos (b + 8 * ((n - b + 7) / 8)) ∧ b + 8 * ((n - b + 7) / 8) - n < 8 ∧
      n ≤ b + 8 * ((n - b + 7) / 8) := by
  obtain ⟨h1, h2, h3, h4⟩ := hf
  simp only [FitsIn]
  omega

/-- The operations a length or distance entry holds: its extra bits plus 16. -/
theorem extra_ops : ∀ e, e ≤ 13 →
    (Int32.ofNat (e + 16) == Int32.ofNat 0) = false ∧
    (Int32.ofNat (e + 16) &&& Int32.ofNat 32 != Int32.ofNat 0) = false ∧
    (Int32.ofNat (e + 16) &&& Int32.ofNat 64 != Int32.ofNat 0) = false ∧
    Int32.ofNat (e + 16) &&& Int32.ofNat 15 = Int32.ofNat e := by
  decide +kernel

/-- `inflate_symbol` reads one of the spec's symbols, on the piece of the
input from byte `a`. -/
theorem symbol_reaches {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {a Pi Q : Nat}
    {lt dt : Tab} {Fr : Mem → Prop} (cc : Codes st input data a Pi Q lt dt Fr) {o : Output} {P cap s mx w : Nat}
    (oc : Outp o P cap s mx w Fr) (pos b F : Nat) (out : ByteArray) (hf : FitsIn data a pos b)
    (hlo : 8 * a ≤ pos + b) (hb : b < 8)
    (hs : s + out.size ≤ mx) (hsr : s + out.size + 273 ≤ cap) (hF : 258 < F) :
    Reaches F («core:deflate/inflate_symbol» (seekIn st data a pos b) input (outAt o (s + out.size)))
      (Outs P cap s out Fr)
      (SymPost st data a o s mx P cap Fr out (symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩)) := by
  have hmx31 : mx < 2 ^ 31 := by have := oc.hmx; omega
  have hH := fun mem (h : Outs P cap s out Fr mem) => cc.hW mem h.1.2.2.2
  simp only [«core:deflate/inflate_symbol», symbol_room, pure_bind]
  refine Reaches.bind_returns (reserve_returns _ cap (s + out.size) 273 F _ oc.hcap rfl (by omega)
    oc.hcap31) (fun _ _ => trivial) ?_
  simp only [seekIn_lencode_off, seekIn_lenbits, cc.hlo, cc.hlb, Tab.root]
  have hdy := decode_in_returns cc.hlc st data input Pi Q a lt.ts pos b F w out (Outs P cap s out Fr)
    (fun mem h => ⟨(hH mem h).1, (hH mem h).2.1⟩) cc.hpi cc.hq cc.he hlo hf (by omega)
  rw [show Huffman.ofLengths (lensOf lt.la lt.lo lt.n) = lt.huff from rfl] at hdy
  cases hd : lt.huff.decode ⟨data, w⟩ ⟨pos, out⟩ with
  | error e st1 =>
    rw [hd] at hdy
    refine Reaches.bind_returns hdy (fun _ h => h) ?_
    refine Reaches.of_returns (Returns.pure _ _ _) (fun _ h => h) ?_
    intro mem hm
    rw [symbol_dec_err _ _ _ _ _ e hd]
    exact ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
  | ok v st1 =>
    obtain ⟨hv, hL1, hL15, rfl, -, hin⟩ := Zlib.Canonical.decode_sound _ data pos out v st1 hd
    rw [hd] at hdy
    refine Reaches.bind_returns hdy (fun _ h => h) ?_
    have hv288 : v < 288 := by
      have := cc.hlc.hsym; simp only [Tab.lens, lensOf_size] at hv; simp at this; omega
    obtain ⟨ho, ho2, hval⟩ := symEnt_ok 1 v (by simpa using hv288)
    have hbt : (if lt.lens[v]! ≤ rootOf lt.R0 (cntOf lt.la lt.lo lt.n) then lt.lens[v]!
        else lt.lens[v]! - rootOf lt.R0 (cntOf lt.la lt.lo lt.n)) < 256 := by
      simp only [maxBits] at hL15; split <;> omega
    simp only [«core:deflate/code_op», «core:deflate/code_val», pure_bind, i32_lit, decEnt,
      show lensOf lt.la lt.lo lt.n = lt.lens from rfl, op_of_pack _ _ _ ho2, val_of_pack _ _ _ ho2 hbt hval]
    clear hdy hbt
    have hpL : pos + lt.lens[v]! ≤ data.size * 8 := by omega
    generalize lt.lens[v]! = L at hd hL1 hL15 hin hpL ⊢
    obtain ⟨hf1, hb1⟩ := fits_after hf hb hL1 hpL
    have hlo1 : 8 * a ≤ pos + L + (b + 8 * ((L - b + 7) / 8) - L) := by omega
    generalize b + 8 * ((L - b + 7) / 8) - L = b1 at hf1 hb1 hlo1 ⊢
    by_cases hlit : v < 256
    · have hse : symEnt 1 v = (0, v) := by simp [symEnt, hlit]
      simp only [hse, beq_self_eq_true, ↓reduceIte]
      have hspec := symbol_lit lt.huff dt.huff ⟨data, w⟩ _ _ v hd hlit
      rw [hspec]
      by_cases hroom : s + out.size < mx
      · obtain ⟨-, hr⟩ := literal_runs (outAt o (s + out.size)) P cap s mx v F out Fr ⟨data, w⟩ pos oc.hFr oc.hpo
          rfl oc.hm hroom hmx31 (by omega) hlit
        refine Reaches.bind_runs hr ?_
        simp only
        refine Reaches.of_runs (Runs.pure _ _ _) fun mem hm => ⟨fun _ => ⟨b1, hf1, hb1, ?_, ?_⟩, fun h => ?_⟩
        · simp only [ByteArray.size_push, ← Nat.add_assoc]; rfl
        · exact hm
        · simp only [ByteArray.size_push] at h; omega
      · refine Reaches.bind_returns (literal_full (outAt o (s + out.size)) v F mx (Outs P cap s out Fr)
          (by rw [outAt_len, show s + out.size = mx by omega]) oc.hm) (fun _ h => h) ?_
        refine Reaches.of_returns (Returns.pure _ _ _) (fun _ h => h) fun mem hm =>
          ⟨fun h => ?_, fun _ => ⟨rfl, ⟨rfl, rfl, rfl⟩, hm⟩⟩
        simp only [ByteArray.size_push] at h; omega
    by_cases hend : v = 256
    · subst hend
      simp only [show (symEnt 1 256).1 = 96 by decide +kernel, show (Int32.ofNat 96 == Int32.ofNat 0) = false by decide,
        show (Int32.ofNat 96 &&& Int32.ofNat 32 != Int32.ofNat 0) = true by decide, Bool.false_eq_true, ↓reduceIte]
      rw [symbol_end lt.huff dt.huff ⟨data, w⟩ _ _ hd]
      exact Reaches.of_runs (Runs.pure _ _ _) fun mem hm => ⟨rfl, b1, hf1, hb1, rfl, hm⟩
    by_cases hbad : 286 ≤ v
    · rw [symbol_bad lt.huff dt.huff ⟨data, w⟩ _ _ v hd hbad]
      have hop : (symEnt 1 v).1 = 64 ∨ (symEnt 1 v).1 = 204 := by
        rcases show v = 286 ∨ v = 287 by omega with rfl | rfl
        · exact .inl (by decide +kernel)
        · exact .inr (by decide +kernel)
      rcases hop with hop | hop <;>
      simp only [hop, show (Int32.ofNat 64 == Int32.ofNat 0) = false by decide,
        show (Int32.ofNat 64 &&& Int32.ofNat 32 != Int32.ofNat 0) = false by decide,
        show (Int32.ofNat 64 &&& Int32.ofNat 64 != Int32.ofNat 0) = true by decide,
        show (Int32.ofNat 204 == Int32.ofNat 0) = false by decide,
        show (Int32.ofNat 204 &&& Int32.ofNat 32 != Int32.ofNat 0) = false by decide,
        show (Int32.ofNat 204 &&& Int32.ofNat 64 != Int32.ofNat 0) = true by decide, Bool.false_eq_true, ↓reduceIte] <;>
      exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
    -- A length: its extra bits, then a distance.
    rw [symbol_len lt.huff dt.huff ⟨data, w⟩ _ _ v hd (by omega) (by omega)]
    obtain ⟨hlx, hlb, he5, hlen258, hhigh⟩ := len_rows (v - 257) (by omega)
    have hse : symEnt 1 v = ((lengthRows[v - 257]!).extra + 16, (lengthRows[v - 257]!).low) := by
      simp only [symEnt, hlit, hend, ↓reduceIte, ← hlx, ← hlb, Nat.one_ne_zero]
    rw [hse] at hval ⊢
    generalize lengthRows[v - 257]! = row at he5 hlen258 hhigh hval ⊢
    obtain ⟨o1, o2, o3, o4⟩ := extra_ops row.extra (by omega)
    simp only [o1, o2, o3, o4, Bool.false_eq_true, ↓reduceIte]
    have hHi := fun mem (h : Outs P cap s out Fr mem) => (hH mem h).1
    refine Reaches.bind_returns ((need_bits_checked_in_returns st data input Pi a (pos + L) b1 row.extra F cc.hpi
      hf1 hlo1 cc.he (by omega) (by omega)).mono hHi) (fun _ h => h) ?_
    have hvr := value_run row data w (pos + L) out hpL
    by_cases ht : pos + L + row.extra ≤ data.size * 8
    · simp only [ht, ↓reduceIte, show ¬ data.size * 8 < pos + L + row.extra by omega] at hvr ⊢
      obtain ⟨hf2, hb2, hn2⟩ := fits_need hf1 hb1 (by omega) ht
      have hlo2 : 8 * a ≤ pos + L + (b1 + 8 * ((row.extra - b1 + 7) / 8)) := by omega
      generalize b1 + 8 * ((row.extra - b1 + 7) / 8) = b2 at hf2 hb2 hn2 hlo2 ⊢
      refine Reaches.bind_returns (take_bits_in_returns st data a (pos + L) b2 row.extra F _ hf2 hn2 (by omega))
        (fun _ h => h) ?_
      have hx := lsb_lt data (pos + L) row.extra
      have hx32 : lsb data (pos + L) row.extra < 32 :=
        Nat.lt_of_lt_of_le hx (Nat.pow_le_pow_right (by decide) he5)
      have hhx := hhigh _ hx32 hx
      simp (disch := omega) only [«core:deflate/match_length», i32_add, i32_beq, i32_lit]
      generalize lsb data (pos + L) row.extra = x at hx hx32 hhx hvr ⊢
      by_cases hbadl : row.low + x = 258 ∧ row.extra = 5
      · simp only [hbadl, decide_true, ↓reduceIte, pure_bind]
        have hh : row.high < row.low + x := by simpa [hbadl] using hhx
        simp only [hh, ↓reduceIte] at hvr
        refine Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ?_
        simp only [hvr, Dec.bind_run]
        exact ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
      have hok : (if decide (row.low + x = 258) = true then decide (row.extra = 5) else false) = false := by
        by_cases h258 : row.low + x = 258
        · simp only [h258, decide_true, ↓reduceIte, decide_eq_false_iff_not]; omega
        · simp only [h258, decide_false, Bool.false_eq_true, ↓reduceIte]
      simp only [hok, Bool.false_eq_true, ↓reduceIte, pure_bind]
      have hh : ¬ row.high < row.low + x := by simpa [hbadl] using hhx
      simp only [hh, ↓reduceIte] at hvr
      rw [Dec.bind_run, hvr]
      simp only [seekIn_distcode_off, seekIn_distbits, cc.hdo, cc.hdb, Tab.droot]
      have hf3 : FitsIn data a (pos + L + row.extra) (b2 - row.extra) := by
        obtain ⟨h1, h2, h3, h4⟩ := hf2; exact ⟨h1, by omega, by omega, by omega⟩
      obtain ⟨rd, hdy, hrok, hrno, pd, cd, hrs⟩ := ddecode_in_returns cc.hdc st data input Pi Q a dt.ts
        (pos + L + row.extra) (b2 - row.extra) F w out (Outs P cap s out Fr)
        (fun mem h => ⟨(hH mem h).1, (hH mem h).2.2⟩) cc.hpi cc.hq cc.he (by omega) hf3 (by omega)
      rw [show Huffman.ofLengths (lensOf dt.la dt.lo dt.n) = dt.huff from rfl] at hrok hrno
      rw [Dec.bind_run]
      refine Reaches.bind_returns hdy (fun _ h => h) ?_
      cases hdd : dt.huff.decode ⟨data, w⟩ ⟨pos + L + row.extra, out⟩ with
      | error e _ =>
        rcases hrno (fun s' st' h => by rw [hdd] at h; cases h) with h1 | h1 <;> obtain ⟨r1, r2⟩ := rd <;>
          dsimp only at h1 hrs <;> subst h1 hrs
        · exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
        · simp only [TranslatedInflateTableEdge.invalid, op_of_pack 64 1 0 (by decide),
            show (Int32.ofNat 64 &&& Int32.ofNat 64 != Int32.ofNat 0) = true by decide, ↓reduceIte]
          exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
      | ok d st2 =>
        obtain ⟨hdv, hD1, hD15, rfl, -, hdin⟩ := Zlib.Canonical.decode_sound _ data _ out d st2 hdd
        rw [hrok d _ hdd]
        dsimp only
        have hd32 : d < 32 := by
          have := cc.hdc.hsym; simp only [Tab.lens, lensOf_size] at hdv; omega
        obtain ⟨-, hdo2, hdval⟩ := symEnt_ok 2 d (by simpa using hd32)
        have hdbt : (if dt.lens[d]! ≤ distRoot dt.R0 (cntOf dt.la dt.lo dt.n) then dt.lens[d]!
            else dt.lens[d]! - distRoot dt.R0 (cntOf dt.la dt.lo dt.n)) < 256 := by
          simp only [maxBits] at hD15; split <;> omega
        simp only [decEnt, show lensOf dt.la dt.lo dt.n = dt.lens from rfl, op_of_pack _ _ _ hdo2,
          val_of_pack _ _ _ hdo2 hdbt hdval]
        clear hdy hdbt
        have hpD : pos + L + row.extra + dt.lens[d]! ≤ data.size * 8 := by omega
        generalize dt.lens[d]! = L2 at hdd hD1 hD15 hdin hpD ⊢
        obtain ⟨hf4, hb4⟩ := fits_after hf3 (by omega) hD1 hpD
        have hlo4 : 8 * a ≤ pos + L + row.extra + L2 +
            (b2 - row.extra + 8 * ((L2 - (b2 - row.extra) + 7) / 8) - L2) := by omega
        generalize b2 - row.extra + 8 * ((L2 - (b2 - row.extra) + 7) / 8) - L2 = b4 at hf4 hb4 hlo4 ⊢
        by_cases hd30 : d < 30
        · simp only [hd30, ↓reduceIte]
          obtain ⟨hdx, hdb, he13, hcover, hdlow, hdhigh⟩ := dist_rows d hd30
          have hdse : symEnt 2 d = ((distanceRows[d]!).extra + 16, (distanceRows[d]!).low) := by
            simp only [symEnt, ← hdx, ← hdb, show (2 : Nat) ≠ 0 by decide, show (2 : Nat) ≠ 1 by decide, ↓reduceIte]
          rw [hdse]
          generalize distanceRows[d]! = drow at he13 hcover hdlow hdhigh ⊢
          obtain ⟨p1, p2, p3, p4⟩ := extra_ops drow.extra he13
          simp only [p3, p4, Bool.false_eq_true, ↓reduceIte]
          refine Reaches.bind_returns ((need_bits_checked_in_returns st data input Pi a (pos + L + row.extra + L2) b4
            drow.extra F cc.hpi hf4 hlo4 cc.he (by omega) (by omega)).mono hHi) (fun _ h => h) ?_
          have hvr2 := value_run drow data w (pos + L + row.extra + L2) out hpD
          rw [Dec.bind_run, hvr2]
          by_cases ht2 : pos + L + row.extra + L2 + drow.extra ≤ data.size * 8
          · simp only [ht2, ↓reduceIte, show ¬ data.size * 8 < pos + L + row.extra + L2 + drow.extra by omega]
            obtain ⟨hf5, hb5, hn5⟩ := fits_need hf4 hb4 he13 ht2
            have hlo5 : 8 * a ≤ pos + L + row.extra + L2 + (b4 + 8 * ((drow.extra - b4 + 7) / 8)) := by omega
            generalize b4 + 8 * ((drow.extra - b4 + 7) / 8) = b5 at hf5 hb5 hn5 hlo5 ⊢
            refine Reaches.bind_returns (take_bits_in_returns st data a _ b5 drow.extra F _ hf5 hn5 (by omega))
              (fun _ h => h) ?_
            have hx2 := lsb_lt data (pos + L + row.extra + L2) drow.extra
            generalize lsb data (pos + L + row.extra + L2) drow.extra = x2 at hx2 ⊢
            simp only [i32_add, show ¬ drow.high < drow.low + x2 by omega, ↓reduceIte]
            rw [Dec.bind_run]
            have hlen : row.low + x ≤ 258 := by omega
            by_cases hfar : out.size < drow.low + x2 ∨ w < drow.low + x2
            · obtain ⟨hcb, hy⟩ := copy_match_far (outAt o (s + out.size)) s (row.low + x) (drow.low + x2) F out data w
                (pos + L + row.extra + L2 + drow.extra) (Outs P cap s out Fr) oc.hs rfl oc.hwin (by omega) oc.hw31
                (by omega) hfar
              rw [hcb]
              refine Reaches.bind_returns hy (fun _ h => h) ?_
              exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
            have hcb := copyBack_ok (drow.low + x2) (row.low + x) data w (pos + L + row.extra + L2 + drow.extra) out
              (by omega) (by omega)
            rw [hcb]
            by_cases hfull : mx - (s + out.size) < row.low + x
            · refine Reaches.bind_returns (copy_match_full (outAt o (s + out.size)) s mx (row.low + x) (drow.low + x2) F
                out w _ oc.hs rfl oc.hm oc.hwin (by omega) (by omega) oc.hw31 hs hmx31 hfull (by omega))
                (fun _ h => h) ?_
              refine Reaches.of_runs (Runs.pure _ _ _) fun _ hm =>
                ⟨fun h => ?_, fun _ => ⟨rfl, ⟨rfl, rfl, rfl⟩, hm⟩⟩
              simp only [copied_size] at h; omega
            obtain ⟨-, hr⟩ := copy_match_runs (outAt o (s + out.size)) P cap s mx (row.low + x) (drow.low + x2) F out Fr
              data w (pos + L + row.extra + L2 + drow.extra) oc.hFr oc.hpo oc.hs rfl oc.hm oc.hwin (by omega)
              (by omega) (by omega) oc.hw31 (by omega) hmx31 (by omega) oc.hcap31 (by omega)
            refine Reaches.bind_runs hr ?_
            refine Reaches.of_runs (Runs.pure _ _ _) fun mem hm =>
              ⟨fun _ => ⟨b5 - drow.extra, ?_, by omega, ?_, hm⟩, fun h => ?_⟩
            · obtain ⟨h1, h2, h3, h4⟩ := hf5; exact ⟨h1, by omega, by omega, by omega⟩
            · simp only [copied_size, ← Nat.add_assoc]; rfl
            · simp only [copied_size] at h; omega
          · simp only [ht2, ↓reduceIte, show data.size * 8 < pos + L + row.extra + L2 + drow.extra by omega]
            exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
        · have hop : (symEnt 2 d).1 = 64 := by
            rcases show d = 30 ∨ d = 31 by omega with rfl | rfl <;> decide +kernel
          simp only [hop, show (Int32.ofNat 64 &&& Int32.ofNat 64 != Int32.ofNat 0) = true by decide, ↓reduceIte]
          refine Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ?_
          simp only [hd30, ↓reduceIte]
          exact ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩
    · simp only [ht, ↓reduceIte, show data.size * 8 < pos + L + row.extra by omega] at hvr ⊢
      refine Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ?_
      simp only [hvr, Dec.bind_run]
      exact ⟨_, rfl, ⟨rfl, rfl, rfl⟩, hm⟩

end TranslatedInflateCodes
