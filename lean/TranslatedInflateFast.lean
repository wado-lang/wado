import TranslatedInflateGrow

/-!
# `inflate_fast` reads the spec's symbols

`inflate_fast` holds the bit buffer in locals and refills it eight bytes at
once, while the input has them. A refill ORs a whole word over the bits already
held, which agree with it, so the buffer holds the next 64 bits of the input.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateOutput TranslatedInflateSymbol
open TranslatedInflateCodes TranslatedInflateReserve TranslatedInflateGrow

namespace TranslatedInflateFast

/-! ## The refill -/

theorem or_prefix (x k : Nat) : x % 2 ^ k ||| x = x := by
  apply Nat.eq_of_testBit_eq; intro i
  simp only [Nat.testBit_or, Nat.testBit_mod_two_pow]
  cases x.testBit i <;> simp

/-- Bits held past `c` are the input's own, so ORing the input over them from
`c` changes none. -/
theorem lsb_or_overlap (data : ByteArray) (pos c m n : Nat) (hcm : c ≤ m) (hmn : m ≤ c + n) :
    lsb data pos m ||| lsb data (pos + c) n * 2 ^ c = lsb data pos (c + n) := by
  obtain ⟨k, rfl⟩ := Nat.exists_eq_add_of_le hcm
  rw [lsb_add, lsb_add, ← lsb_mod data (pos + c) k n (by omega)]
  have ha := lsb_lt data pos c
  generalize lsb data pos c = a at ha
  generalize lsb data (pos + c) n = x
  rw [Nat.mul_comm (x % 2 ^ k), Nat.mul_comm x, Nat.add_comm a, Nat.add_comm a,
    Nat.two_pow_add_eq_or_of_lt ha, Nat.two_pow_add_eq_or_of_lt ha, Nat.or_assoc, Nat.or_comm a,
    ← Nat.or_assoc]
  congr 1
  simp only [Nat.mul_comm (2 ^ c), ← Nat.shiftLeft_eq, ← Nat.shiftLeft_or_distrib, or_prefix]

/-- A refill: the word at the byte where the held bits end, shifted past them. -/
theorem refill_hold (data : ByteArray) (pos c m : Nat) (hc : c < 64) (hcm : c ≤ m) (hm : m ≤ 64) :
    UInt64.ofNat (lsb data pos m) ||| UInt64.ofNat (lsb data (pos + c) 64) <<< UInt64.ofNat c =
      UInt64.ofNat (lsb data pos 64) := by
  rw [u64_shl _ _ hc]
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_or, UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat',
    Nat.mod_eq_of_lt (lsb_lt_pow data pos m 64 hm), Nat.mod_eq_of_lt (lsb_lt data pos 64),
    show lsb data (pos + c) 64 * 2 ^ c % 2 ^ 64 = lsb data (pos + c) (64 - c) * 2 ^ c from ?_,
    lsb_or_overlap data pos c m (64 - c) hcm (by omega), show c + (64 - c) = 64 by omega]
  rw [← lsb_mod data (pos + c) (64 - c) 64 (by omega)]
  have hsplit : 2 ^ 64 = 2 ^ (64 - c) * 2 ^ c := by rw [← Nat.pow_add]; congr 1; omega
  rw [hsplit, Nat.mul_mod_mul_right]

theorem digits_lsb (data : ByteArray) (q : Nat) :
    ∀ n, digits 8 (fun k => data[q + k]!.toNat) n = lsb data (8 * q) (8 * n)
  | 0 => by simp [digits, lsb]
  | n + 1 => by
    rw [digits_succ, digits_lsb data q n, show 8 * (n + 1) = 8 * n + 8 by omega, lsb_add,
      show 8 * q + 8 * n = 8 * (q + n) by omega, lsb_byte]

/-- The word at byte `q` is the 64 bits from there. -/
theorem load_word_yields (data : ByteArray) (input : Input) (Pi q F : Nat) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Holds Pi data 0 data.size mem) (hp : input.block.ptr = Int32.ofNat Pi)
    (hq : q + 8 ≤ data.size) :
    Yields F («core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u64>» input (Int32.ofNat q))
      (UInt64.ofNat (lsb data (8 * q) 64)) H := by
  simp only [«core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u64>», hp]
  have h := (load_yields (α := UInt64) Pi q data 0 data.size F (Nat.zero_le _) hq (by decide)).mono hH
  rw [show Bits.width UInt64 = 8 from rfl, digits_lsb] at h
  exact h

/-! ## A symbol from the buffer -/

open TranslatedInflateDecode TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTablePre in
/-- A lookup in a buffer that holds `n` bits of the input, at least a code's
worth, is the spec's decode. -/
theorem fast_decode {ct : Nat} {t : Tab} (h : Complete ct t.R0 t.la t.lo t.n t.wa) (codes : «core:linear/LinearArray<i32>»)
    (data : ByteArray) (Q p n F w : Nat) (out : ByteArray) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Words Q (t.words ct) mem) (hq : codes.block.ptr = Int32.ofNat Q)
    (hn : 15 ≤ n) (hn64 : n ≤ 64) (hin : p + n ≤ data.size * 8) :
    ∃ s, s < t.n ∧ 1 ≤ t.lens[s]! ∧ t.lens[s]! ≤ 15 ∧
      t.huff.decode ⟨data, w⟩ ⟨p, out⟩ = .ok (s, ⟨p + t.lens[s]!, out⟩) ∧
      Yields F («core:zlib/decode_entry» codes (Int32.ofNat t.ts) (Int32.ofNat t.root) (UInt64.ofNat (lsb data p n)))
        (Int32.ofNat (decEnt ct t.root t.lens[s]! s), Int32.ofNat t.lens[s]!) H := by
  obtain ⟨s, hs, hL1, hL15, -, hdec, hy⟩ := lookup_yields h codes Q t.ts (lsb data p n) F H hH hq
  refine ⟨s, hs, hL1, hL15, hdec data out p w (lsb_mod data p _ n (by omega)).symm (by omega), hy ?_⟩
  exact lsb_lt_pow data p n 64 hn64

/-! ## The spec's run -/

/-- The spec's `codes`, run from `pos` and `out` with some fuel, ends in `R`,
or `R` ran out of fuel; and `out` holds at most a symbol's 258 bytes per bit
read. -/
def Rel (lt dt : Tab) (data : ByteArray) (w : Nat) (R : Except Error (Unit × Zlib.State)) (pos : Nat)
    (out : ByteArray) : Prop :=
  out.size ≤ 258 * pos ∧ (R = .error .outOfFuel ∨ ∃ f, codes lt.huff dt.huff f ⟨data, w⟩ ⟨pos, out⟩ = R)

/-- A bound `Lc` on the output the spec's run `R` passes through: its end where
it succeeds, or else 258 bytes per bit of input. -/
def CapOk (R : Except Error (Unit × Zlib.State)) (s Lc : Nat) (data : ByteArray) : Prop :=
  (∃ st, R = .ok ((), st) ∧ s + st.out.size ≤ Lc) ∨ s + 258 * (data.size * 8) ≤ Lc

/-- An output on the way to `R`'s end, within 258 bytes per bit read, is
within `CapOk`'s bound. -/
theorem cap_of {R : Except Error (Unit × Zlib.State)} {s Lc pos : Nat} {data out : ByteArray}
    (hmono : ∀ st, R = .ok ((), st) → out.size ≤ st.out.size) (ht : out.size ≤ 258 * pos)
    (hp : pos ≤ data.size * 8) (hc : CapOk R s Lc data) : s + out.size ≤ Lc := by
  rcases hc with ⟨st, hst, hle⟩ | h
  · have := hmono st hst; omega
  · have := Nat.mul_le_mul_left 258 hp; omega

/-- An error the translation may report for the spec's result `R`: any where
the spec errs, and `OutputExceedsMax` where the spec's output passes `max`. -/
def ErrOk (R : Except Error (Unit × Zlib.State)) (s mx : Nat) (e : «core:zlib/ZlibError») : Prop :=
  match R with
  | .ok ((), st) => mx < s + st.out.size ∧ e = .OutputExceedsMax
  | .error _ => True

/-- An output past `max` on the way to `R`'s end is past it at the end. -/
theorem errOk_full {R : Except Error (Unit × Zlib.State)} {s mx : Nat} {out : ByteArray}
    (hg : ∀ st, R = .ok ((), st) → out.size ≤ st.out.size) (hmx : mx < s + out.size) :
    ErrOk R s mx .OutputExceedsMax :=
  match R, hg with
  | .error _, _ => trivial
  | .ok ((), st), hg => ⟨by have := hg st rfl; omega, rfl⟩

section
variable {lt dt : Tab} {data : ByteArray} {w : Nat} {R : Except Error (Unit × Zlib.State)} {pos : Nat}
  {out : ByteArray}

theorem Rel.next (h : Rel lt dt data w R pos out) {st : Zlib.State}
    (hs : symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩ = .ok (false, st)) : Rel lt dt data w R st.pos st.out := by
  obtain ⟨ht, h⟩ := h
  have := symbol_moves lt.lens dt.lens data w pos out false st hs
  refine ⟨by omega, ?_⟩
  rcases h with h | ⟨f, hf⟩
  · exact .inl h
  cases f with
  | zero => exact .inl (by rw [← hf]; rfl)
  | succ f => rw [codes_symbol, hs] at hf; exact .inr ⟨f, hf⟩

theorem Rel.stop (h : Rel lt dt data w R pos out) {st : Zlib.State}
    (hs : symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩ = .ok (true, st)) :
    st.out.size ≤ 258 * st.pos ∧ (R = .error .outOfFuel ∨ R = .ok ((), st)) := by
  obtain ⟨ht, h⟩ := h
  have := symbol_moves lt.lens dt.lens data w pos out true st hs
  refine ⟨by omega, ?_⟩
  rcases h with h | ⟨f, hf⟩
  · exact .inl h
  cases f with
  | zero => exact .inl (by rw [← hf]; rfl)
  | succ f => rw [codes_symbol, hs] at hf; exact .inr hf.symm

theorem Rel.err (h : Rel lt dt data w R pos out) {e : Error}
    (hs : symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩ = .error e) (s mx : Nat) (e' : «core:zlib/ZlibError») :
    ErrOk R s mx e' := by
  rcases h with ⟨-, h | ⟨f, hf⟩⟩
  · subst h; trivial
  cases f with
  | zero => rw [← hf]; trivial
  | succ f => rw [codes_symbol, hs] at hf; rw [← hf]; trivial

theorem Rel.grows (h : Rel lt dt data w R pos out) : ∀ st, R = .ok ((), st) → out.size ≤ st.out.size := by
  intro st hst
  rcases h with ⟨-, h | ⟨f, hf⟩⟩
  · rw [h] at hst; cases hst
  · rw [hst] at hf; exact codes_grows lt.lens dt.lens data w f pos out st hf

theorem Rel.full (h : Rel lt dt data w R pos out) {s mx : Nat} (hmx : mx < s + out.size) :
    ErrOk R s mx .OutputExceedsMax :=
  errOk_full h.grows hmx

/-- The output on the way to `R`'s end is within `CapOk`'s bound. -/
theorem Rel.cap (h : Rel lt dt data w R pos out) {s Lc : Nat} (hp : pos ≤ data.size * 8)
    (hc : CapOk R s Lc data) : s + out.size ≤ Lc :=
  cap_of h.grows h.1 hp hc

end

/-! ## The loop -/

abbrev Bool' := «core:prelude/option.wado/Result<bool,core:zlib/ZlibError>»
/-- The fast loop's locals: the output, the bit buffer, the input position,
whether the block ended, and the result. -/
abbrev FT := Output × UInt64 × Int32 × Int32 × Bool × Bool'

set_option linter.unusedVariables false in
/-- A pass of `inflate_fast`'s loop: one symbol, from a refilled buffer. -/
def fastBody (input : Input) (codes : «core:linear/LinearArray<i32>») (lencode_off distcode_off lenbits distbits
    «end» : Int32) : FT → Wado.M (Step FT)
  | (output, hold, bits, inp, block_ended, «$returned») => do
    let mut output := output
    let mut hold := hold
    let mut bits := bits
    let mut inp := inp
    let mut block_ended := block_ended
    let mut «$returned» := «$returned»
    if (!(decide ((«end» - inp) ≥ (← «core:zlib/FAST_INPUT_MIN»)))) then
      return .done 0 (output, hold, bits, inp, block_ended, «$returned»)
    let («$result_1», «$lent_2») ← «core:zlib/core:zlib/Output::reserve» output (← «core:zlib/SYMBOL_ROOM»)
    output := «$lent_2»
    hold := (hold ||| ((← «core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u64>» input inp) <<< (Wado.cast bits : UInt64)))
    let whole : Int32 := (((63 : Int32) - bits) >>> (3 : Int32))
    inp := (inp + whole)
    bits := (bits + (whole <<< (3 : Int32)))
    let «$tuple_3» := (← «core:zlib/decode_entry» codes lencode_off lenbits hold)
    let here : Int32 := «$tuple_3».fst
    let here_bits : Int32 := «$tuple_3».snd
    hold := (hold >>> (Wado.cast here_bits : UInt64))
    bits := (bits - here_bits)
    let op : Int32 := (← «core:zlib/code_op» here)
    if (op == (0 : Int32)) then
      let («$result_4», «$lent_5») ← «core:zlib/core:zlib/Output::literal» output (← «core:zlib/code_val» here)
      output := «$lent_5»
      match «$result_4» with
      | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok =>
        let «$qm_v$18» : Unit := ()
        let _ := «$qm_v$18»
      | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err («$qm_e$19») =>
        «$returned» := («core:prelude/option.wado/Result<bool,core:zlib/ZlibError>».Err «$qm_e$19»)
        return .done 1 (output, hold, bits, inp, block_ended, «$returned»)
      return .next (output, hold, bits, inp, block_ended, «$returned»)
    if ((op &&& (16 : Int32)) == (0 : Int32)) then
      if ((op &&& (32 : Int32)) == (0 : Int32)) then
        «$returned» := («core:prelude/option.wado/Result<bool,core:zlib/ZlibError>».Err «core:zlib/ZlibError».InvalidDeflateData)
        return .done 1 (output, hold, bits, inp, block_ended, «$returned»)
      block_ended := true
      return .done 0 (output, hold, bits, inp, block_ended, «$returned»)
    let length_extra : Int32 := (op &&& (15 : Int32))
    let mut «$value_6» : Int32 := default
    match (← «core:zlib/match_length» (← «core:zlib/code_val» here) length_extra (← «core:zlib/low_bits» hold length_extra)) with
    | «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Ok («$qm_v$21») =>
      «$value_6» := «$qm_v$21»
    | «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err («$qm_e$22») =>
      «$returned» := («core:prelude/option.wado/Result<bool,core:zlib/ZlibError>».Err «$qm_e$22»)
      return .done 1 (output, hold, bits, inp, block_ended, «$returned»)
    let length : Int32 := «$value_6»
    hold := (hold >>> (Wado.cast length_extra : UInt64))
    bits := (bits - length_extra)
    let «$tuple_7» := (← «core:zlib/decode_entry» codes distcode_off distbits hold)
    let dist_here : Int32 := «$tuple_7».fst
    let dist_bits : Int32 := «$tuple_7».snd
    hold := (hold >>> (Wado.cast dist_bits : UInt64))
    bits := (bits - dist_bits)
    let dist_op : Int32 := (← «core:zlib/code_op» dist_here)
    if ((dist_op &&& (64 : Int32)) != (0 : Int32)) then
      «$returned» := («core:prelude/option.wado/Result<bool,core:zlib/ZlibError>».Err «core:zlib/ZlibError».InvalidDeflateData)
      return .done 1 (output, hold, bits, inp, block_ended, «$returned»)
    let dist_extra : Int32 := (dist_op &&& (15 : Int32))
    let dist : Int32 := ((← «core:zlib/code_val» dist_here) + (← «core:zlib/low_bits» hold dist_extra))
    hold := (hold >>> (Wado.cast dist_extra : UInt64))
    bits := (bits - dist_extra)
    let («$result_8», «$lent_9») ← «core:zlib/core:zlib/Output::copy_match» output length dist
    output := «$lent_9»
    match «$result_8» with
    | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok =>
      let «$qm_v$29» : Unit := ()
      let _ := «$qm_v$29»
    | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err («$qm_e$30») =>
      «$returned» := («core:prelude/option.wado/Result<bool,core:zlib/ZlibError>».Err «$qm_e$30»)
      return .done 1 (output, hold, bits, inp, block_ended, «$returned»)
    return .next (output, hold, bits, inp, block_ended, «$returned»)

theorem fast_eq (state : TranslatedInflateBits.State) (input : Input) (output : Output) :
    «core:zlib/inflate_fast» state input output = (do
      if !decide (state.bits < (64 : Int32)) then throw .assertFailed
      let («$exit_10», «$state_11») ← Wado.loop (output, state.hold, state.bits, state.next, false, default)
        (fastBody input state.codes state.lencode_off state.distcode_off state.lenbits state.distbits state.«end»)
      let (output, hold, bits, inp, block_ended, «$returned») := «$state_11»
      if «$exit_10» == 1 then
        return («$returned», state, output)
      let unread : Int32 := (bits >>> (3 : Int32))
      let state := { state with next := (inp - unread) }
      let state := { state with bits := (bits - (unread <<< (3 : Int32))) }
      let state := { state with hold := (hold &&& (((1 : UInt64) <<< (Wado.cast state.bits : UInt64)) - (1 : UInt64))) }
      return ((.Ok block_ended : Bool'), state, output)) := by
  rfl

/-- The fast loop's locals with `out` written past `s`, `m` bits of the input
from `pos` in the buffer, `c` of them counted. -/
def fastAt (o : Output) (s : Nat) (out data : ByteArray) (pos c m : Nat) (ended : Bool) (ret : Bool') : FT :=
  (outAt o (s + out.size), UInt64.ofNat (lsb data pos m), Int32.ofNat c, Int32.ofNat ((pos + c) / 8), ended, ret)

/-- The buffer's bits: `c` counted, ending on a byte; `m` held, the input's
own past `c` too. -/
def Buf (data : ByteArray) (pos c m : Nat) : Prop :=
  data.size < 2 ^ 31 ∧ (pos + c) % 8 = 0 ∧ c ≤ m ∧ m ≤ 64 ∧ c < 64 ∧ pos + c ≤ data.size * 8

/-- What a fast pass reading one symbol leaves, by what the spec's `symbol`
does. -/
def FastPost (data : ByteArray) (o : Output) (s mx P cap : Nat) (Fr : Mem → Prop) (ret : Bool') (out : ByteArray) :
    Except Error (Bool × Zlib.State) → Step FT → Mem → Prop
  | .ok (false, ⟨pos', out'⟩), r, mem =>
    (s + out'.size ≤ mx → ∃ c' m', Buf data pos' c' m' ∧
      r = .next (fastAt o s out' data pos' c' m' false ret) ∧ Outs P cap s out' Fr mem) ∧
    (mx < s + out'.size → ∃ x, r = .done 1 x ∧ x.2.2.2.2.2 = .Err .OutputExceedsMax ∧
      x.1 = outAt o (s + out.size) ∧ Outs P cap s out Fr mem)
  | .ok (true, ⟨pos', out'⟩), r, mem => out' = out ∧ ∃ c' m', Buf data pos' c' m' ∧
      r = .done 0 (fastAt o s out data pos' c' m' true ret) ∧ Outs P cap s out Fr mem
  | .error _, r, mem => ∃ x e, r = .done 1 x ∧ x.2.2.2.2.2 = .Err e ∧ x.1 = outAt o (s + out.size) ∧
      Outs P cap s out Fr mem

theorem whole_ops : ∀ c, c < 64 →
    (Int32.ofNat (63 - c) >>> Int32.ofNat 3) = Int32.ofNat ((63 - c) / 8) ∧
    Int32.ofNat ((63 - c) / 8) <<< Int32.ofNat 3 = Int32.ofNat ((63 - c) / 8 * 8) := by
  decide +kernel

/-- A length entry's operation has bit 16 set. -/
theorem len_op16 : ∀ e, e ≤ 5 → (Int32.ofNat (e + 16) &&& Int32.ofNat 16 == Int32.ofNat 0) = false := by
  decide

open TranslatedInflateDecode TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTablePre in
theorem fast_pass {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi Q : Nat} {lt dt : Tab}
    {Fr : Mem → Prop} (cc : Codes st input data Pi Q lt dt Fr) {o : Output} {P cap s mx w : Nat}
    (oc : Outp o P cap s mx w Fr) (pos c m F : Nat) (out : ByteArray) (hbuf : Buf data pos c m)
    (hin : (pos + c) / 8 + 8 ≤ data.size) (hs : s + out.size ≤ mx) (hsr : s + out.size + 273 ≤ cap) (hF : 258 < F)
    (ret : Bool') :
    Reaches F (fastBody input st.codes st.lencode_off st.distcode_off st.lenbits st.distbits st.«end»
        (fastAt o s out data pos c m false ret)) (Outs P cap s out Fr)
      (FastPost data o s mx P cap Fr ret out (symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩)) := by
  obtain ⟨hsz, h8, hcm, hm64, hc64, hpc⟩ := hbuf
  have hmx31 : mx < 2 ^ 31 := by have := oc.hmx; omega
  have hH : ∀ mem, Outs P cap s out Fr mem →
      Holds Pi data 0 data.size mem ∧ Words Q (lt.words 1) mem ∧ Words Q dt.dwords mem :=
    fun mem h => cc.hW mem h.1.2.2.2
  simp (disch := omega) only [fastBody, fastAt, «core:zlib/FAST_INPUT_MIN», symbol_room, pure_bind, cc.he, i32_lit,
    i32_sub, ge_iff_le, i32_le, show 8 ≤ data.size - (pos + c) / 8 by omega, decide_true, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte]
  refine Reaches.bind_yields (reserve_yields _ cap (s + out.size) 273 F _ oc.hcap rfl (by omega)
    oc.hcap31) (fun _ _ => trivial) ?_
  refine Reaches.bind_yields (load_word_yields data input Pi ((pos + c) / 8) F _ (fun mem h => (hH mem h).1) cc.hpi
    hin) (fun _ h => h) ?_
  rw [show 8 * ((pos + c) / 8) = pos + c by omega, cast_i32_u64 c (by omega), refill_hold data pos c m hc64 hcm hm64]
  simp (disch := omega) only [(whole_ops c hc64).1, (whole_ops c hc64).2, i32_add]
  have hc2 : 56 ≤ c + (63 - c) / 8 * 8 ∧ c + (63 - c) / 8 * 8 ≤ 63 := by omega
  have hq2 : pos + (c + (63 - c) / 8 * 8) = 8 * ((pos + c) / 8 + (63 - c) / 8) := by omega
  generalize c + (63 - c) / 8 * 8 = c2 at hc2 hq2 ⊢
  generalize (pos + c) / 8 + (63 - c) / 8 = q2 at hq2 ⊢
  have h64 : pos + 64 ≤ data.size * 8 := by omega
  clear hin h8 hcm hm64 hpc
  obtain ⟨v, hv, hL1, hL15, hd, hy⟩ := fast_decode cc.hlc st.codes data Q pos 64 F w out (Outs P cap s out Fr)
    (fun mem h => (hH mem h).2.1) cc.hq (by decide) (Nat.le_refl _) h64
  rw [cc.hlo, cc.hlb]
  refine Reaches.bind_yields hy (fun _ h => h) ?_
  have hv288 : v < 288 := by have := cc.hlc.hsym; simp at this; omega
  obtain ⟨ho, ho2, hval⟩ := symEnt_ok 1 v (by simpa using hv288)
  have hbt : (if lt.lens[v]! ≤ lt.root then lt.lens[v]! else lt.lens[v]! - lt.root) < 256 := by split <;> omega
  simp only [«core:zlib/code_op», «core:zlib/code_val», pure_bind, i32_lit, decEnt, op_of_pack _ _ _ ho2,
    val_of_pack _ _ _ ho2 hbt hval, cast_i32_u64 _ (show lt.lens[v]! < 2 ^ 31 by omega),
    u64_shr _ _ (lsb_lt data pos 64) (show lt.lens[v]! < 64 by omega), lsb_div data pos lt.lens[v]! 64 (by omega),
    i32_sub _ _ (show lt.lens[v]! ≤ c2 by omega)]
  clear hy hbt
  generalize lt.lens[v]! = L at hd hL1 hL15 ⊢
  have hq : (pos + L + (c2 - L)) / 8 = q2 := by omega
  have hbuf1 : Buf data (pos + L) (c2 - L) (64 - L) := ⟨hsz, by omega, by omega, by omega, by omega, by omega⟩
  by_cases hlit : v < 256
  · have hse : symEnt 1 v = (0, v) := by simp [symEnt, hlit]
    simp only [hse, beq_self_eq_true, ↓reduceIte]
    rw [symbol_lit lt.huff dt.huff ⟨data, w⟩ _ _ v hd hlit]
    by_cases hroom : s + out.size < mx
    · obtain ⟨-, hr⟩ := literal_runs (outAt o (s + out.size)) P cap s mx v F out Fr ⟨data, w⟩ pos oc.hFr oc.hpo
        rfl oc.hm hroom hmx31 (by omega) hlit
      refine Reaches.bind_runs hr ?_
      refine Reaches.of_runs (Runs.pure _ _ _) fun mem hm =>
        ⟨fun _ => ⟨c2 - L, 64 - L, hbuf1, ?_, hm⟩, fun h => ?_⟩
      · simp only [fastAt, hq, ByteArray.size_push, ← Nat.add_assoc]; rfl
      · simp only [ByteArray.size_push] at h; omega
    · refine Reaches.bind_yields (literal_full (outAt o (s + out.size)) v F mx (Outs P cap s out Fr)
        (by rw [outAt_len, show s + out.size = mx by omega]) oc.hm) (fun _ h => h) ?_
      refine Reaches.of_yields (Yields.pure _ _ _) (fun _ h => h) fun mem hm =>
        ⟨fun h => ?_, fun _ => ⟨_, rfl, rfl, rfl, hm⟩⟩
      simp only [ByteArray.size_push] at h; omega
  by_cases hend : v = 256
  · subst hend
    simp only [show (symEnt 1 256).1 = 96 by decide +kernel, show (Int32.ofNat 96 == Int32.ofNat 0) = false by decide,
      show (Int32.ofNat 96 &&& Int32.ofNat 16 == Int32.ofNat 0) = true by decide,
      show (Int32.ofNat 96 &&& Int32.ofNat 32 == Int32.ofNat 0) = false by decide, Bool.false_eq_true, ↓reduceIte]
    rw [symbol_end lt.huff dt.huff ⟨data, w⟩ _ _ hd]
    refine Reaches.of_runs (Runs.pure _ _ _) fun mem hm =>
      ⟨rfl, c2 - L, 64 - L, hbuf1, ?_, hm⟩
    simp only [fastAt, hq]
  by_cases hbad : 286 ≤ v
  · rw [symbol_bad lt.huff dt.huff ⟨data, w⟩ _ _ v hd hbad]
    have hop : (symEnt 1 v).1 = 64 ∨ (symEnt 1 v).1 = 204 := by
      rcases show v = 286 ∨ v = 287 by omega with rfl | rfl
      · exact .inl (by decide +kernel)
      · exact .inr (by decide +kernel)
    rcases hop with hop | hop <;>
    simp only [hop, show (Int32.ofNat 64 == Int32.ofNat 0) = false by decide,
      show (Int32.ofNat 64 &&& Int32.ofNat 16 == Int32.ofNat 0) = true by decide,
      show (Int32.ofNat 64 &&& Int32.ofNat 32 == Int32.ofNat 0) = true by decide,
      show (Int32.ofNat 204 == Int32.ofNat 0) = false by decide,
      show (Int32.ofNat 204 &&& Int32.ofNat 16 == Int32.ofNat 0) = true by decide,
      show (Int32.ofNat 204 &&& Int32.ofNat 32 == Int32.ofNat 0) = true by decide, Bool.false_eq_true, ↓reduceIte] <;>
    exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, _, rfl, rfl, rfl, hm⟩
  -- A length: its extra bits, then a distance, all from the buffer.
  rw [symbol_len lt.huff dt.huff ⟨data, w⟩ _ _ v hd (by omega) (by omega)]
  obtain ⟨hlx, hlb, he5, hlen258, hhigh⟩ := len_rows (v - 257) (by omega)
  have hse : symEnt 1 v = ((lengthRows[v - 257]!).extra + 16, (lengthRows[v - 257]!).low) := by
    simp only [symEnt, hlit, hend, ↓reduceIte, ← hlx, ← hlb, Nat.one_ne_zero]
  rw [hse] at hval ⊢
  generalize lengthRows[v - 257]! = row at he5 hlen258 hhigh hval ⊢
  obtain ⟨o1, -, -, o4⟩ := extra_ops row.extra (by omega)
  simp only [o1, (len_op16 row.extra he5), o4, Bool.false_eq_true, ↓reduceIte]
  have hvr := value_run row data w (pos + L) out (by omega)
  simp only [show ¬ data.size * 8 < pos + L + row.extra by omega, ↓reduceIte] at hvr
  have hx := lsb_lt data (pos + L) row.extra
  have hx32 : lsb data (pos + L) row.extra < 32 := Nat.lt_of_lt_of_le hx (Nat.pow_le_pow_right (by decide) he5)
  have hhx := hhigh _ hx32 hx
  simp (disch := omega) only [«core:zlib/low_bits», u64_lit, cast_i32_u64,
    u64_low _ _ (lsb_lt_pow data (pos + L) (64 - L) 64 (by omega)) (show row.extra < 64 by omega),
    lsb_mod data (pos + L) row.extra (64 - L) (by omega), cast_u64_i32 _ (show lsb data (pos + L) row.extra < 2 ^ 31 by omega),
    «core:zlib/match_length», i32_add, i32_beq, i32_lit, pure_bind]
  generalize lsb data (pos + L) row.extra = x at hx hx32 hhx hvr ⊢
  by_cases hbadl : row.low + x = 258 ∧ row.extra = 5
  · simp only [hbadl, decide_true, ↓reduceIte, pure_bind]
    have hh : row.high < row.low + x := by simpa [hbadl] using hhx
    simp only [hh, ↓reduceIte] at hvr
    refine Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ?_
    simp only [hvr, bind, ReaderT.bind, StateT.bind, Except.bind]
    exact ⟨_, _, rfl, rfl, rfl, hm⟩
  have hok : (if decide (row.low + x = 258) = true then decide (row.extra = 5) else false) = false := by
    by_cases h258 : row.low + x = 258
    · simp only [h258, decide_true, ↓reduceIte, decide_eq_false_iff_not]; omega
    · simp only [h258, decide_false, Bool.false_eq_true, ↓reduceIte]
  have hh : ¬ row.high < row.low + x := by simpa [hbadl] using hhx
  simp only [hh, ↓reduceIte] at hvr
  simp (disch := omega) only [hok, Bool.false_eq_true, ↓reduceIte, pure_bind,
    u64_shr _ _ (lsb_lt_pow data (pos + L) (64 - L) 64 (by omega)) (show row.extra < 64 by omega),
    lsb_div data (pos + L) row.extra (64 - L) (by omega), i32_sub _ _ (show row.extra ≤ c2 - L by omega)]
  rw [dec_bind, hvr]
  dsimp only
  rw [cc.hdo, cc.hdb]
  rcases dfast_decode cc.hdc st.codes data Q dt.ts (pos + L + row.extra) (64 - L - row.extra) F w out
    (Outs P cap s out Fr) (fun mem h => (hH mem h).2.2) cc.hq (by omega) (by omega) (by omega) with
    ⟨d, hdv, hD1, hD15, hdd, hdy⟩ | ⟨hno, hdy⟩
  rotate_left
  · refine Reaches.bind_yields hdy (fun _ h => h) ?_
    cases hdd : dt.huff.decode ⟨data, w⟩ ⟨pos + L + row.extra, out⟩ with
    | ok r => exact absurd hdd (hno r.1 r.2)
    | error e =>
      rw [dec_bind, hdd]
      simp only [TranslatedInflateTableEdge.invalid, op_of_pack 64 1 0 (by decide),
        show (Int32.ofNat 64 &&& Int32.ofNat 64 != Int32.ofNat 0) = true by decide, ↓reduceIte]
      exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, _, rfl, rfl, rfl, hm⟩
  change dt.huff.decode _ _ = _ at hdd
  change d < dt.n at hdv
  change 1 ≤ dt.lens[d]! at hD1
  change dt.lens[d]! ≤ 15 at hD15
  change Yields F _ (Int32.ofNat (decEnt 2 dt.droot dt.lens[d]! d), Int32.ofNat dt.lens[d]!) _ at hdy
  change dt.huff.decode _ _ = .ok (d, ⟨_ + dt.lens[d]!, out⟩) at hdd
  refine Reaches.bind_yields hdy (fun _ h => h) ?_
  rw [dec_bind, hdd]
  dsimp only
  have hd32 : d < 32 := by have := cc.hdc.hsym; omega
  obtain ⟨-, hdo2, hdval⟩ := symEnt_ok 2 d (by simpa using hd32)
  have hdbt : (if dt.lens[d]! ≤ dt.droot then dt.lens[d]! else dt.lens[d]! - dt.droot) < 256 := by split <;> omega
  simp (disch := omega) only [decEnt, op_of_pack _ _ _ hdo2, val_of_pack _ _ _ hdo2 hdbt hdval, cast_i32_u64,
    u64_shr _ _ (lsb_lt_pow data (pos + L + row.extra) (64 - L - row.extra) 64 (by omega))
      (show dt.lens[d]! < 64 by omega),
    lsb_div data (pos + L + row.extra) dt.lens[d]! (64 - L - row.extra) (by omega),
    i32_sub _ _ (show dt.lens[d]! ≤ c2 - L - row.extra by omega)]
  clear hdy hdbt
  generalize dt.lens[d]! = L2 at hdd hD1 hD15 ⊢
  by_cases hd30 : d < 30
  · simp only [hd30, ↓reduceIte]
    obtain ⟨hdx, hdb, he13, hcover, hdlow, hdhigh⟩ := dist_rows d hd30
    have hdse : symEnt 2 d = ((distanceRows[d]!).extra + 16, (distanceRows[d]!).low) := by
      simp only [symEnt, ← hdx, ← hdb, show (2 : Nat) ≠ 0 by decide, show (2 : Nat) ≠ 1 by decide, ↓reduceIte]
    rw [hdse]
    generalize distanceRows[d]! = drow at he13 hcover hdlow hdhigh ⊢
    obtain ⟨-, -, p3, p4⟩ := extra_ops drow.extra he13
    have hp1 : pos + L + row.extra + L2 ≤ data.size * 8 := by omega
    have hvr2 := value_run drow data w (pos + L + row.extra + L2) out hp1
    simp only [show ¬ data.size * 8 < pos + L + row.extra + L2 + drow.extra by omega, ↓reduceIte] at hvr2
    have hx2 := lsb_lt data (pos + L + row.extra + L2) drow.extra
    simp (disch := omega) only [p3, p4, Bool.false_eq_true, ↓reduceIte, cast_i32_u64,
      u64_low _ _ (lsb_lt_pow data (pos + L + row.extra + L2) (64 - L - row.extra - L2) 64 (by omega))
        (show drow.extra < 64 by omega),
      lsb_mod data (pos + L + row.extra + L2) drow.extra (64 - L - row.extra - L2) (by omega),
      cast_u64_i32 _ (show lsb data (pos + L + row.extra + L2) drow.extra < 2 ^ 31 by
        have := Nat.pow_le_pow_right (show 0 < 2 by decide) he13; omega),
      u64_shr _ _ (lsb_lt_pow data (pos + L + row.extra + L2) (64 - L - row.extra - L2) 64 (by omega))
        (show drow.extra < 64 by omega),
      lsb_div data (pos + L + row.extra + L2) drow.extra (64 - L - row.extra - L2) (by omega),
      i32_sub _ _ (show drow.extra ≤ c2 - L - row.extra - L2 by omega), i32_add]
    generalize lsb data (pos + L + row.extra + L2) drow.extra = x2 at hx2 hvr2 ⊢
    simp only [show ¬ drow.high < drow.low + x2 by omega, ↓reduceIte] at hvr2
    rw [dec_bind, hvr2]
    dsimp only
    rw [dec_bind]
    have hlen : row.low + x ≤ 258 := by omega
    have hq' : (pos + L + row.extra + L2 + drow.extra + (c2 - L - row.extra - L2 - drow.extra)) / 8 = q2 := by omega
    have hbuf2 : Buf data (pos + L + row.extra + L2 + drow.extra) (c2 - L - row.extra - L2 - drow.extra)
        (64 - L - row.extra - L2 - drow.extra) := ⟨hsz, by omega, by omega, by omega, by omega, by omega⟩
    by_cases hfar : out.size < drow.low + x2 ∨ w < drow.low + x2
    · obtain ⟨hcb, hy⟩ := copy_match_far (outAt o (s + out.size)) s (row.low + x) (drow.low + x2) F out data w
        (pos + L + row.extra + L2 + drow.extra) (Outs P cap s out Fr) oc.hs rfl oc.hwin (by omega) oc.hw31
        (by omega) hfar
      rw [hcb]
      refine Reaches.bind_yields hy (fun _ h => h) ?_
      exact Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨_, _, rfl, rfl, rfl, hm⟩
    have hcb := copyBack_ok (drow.low + x2) (row.low + x) data w (pos + L + row.extra + L2 + drow.extra) out
      (by omega) (by omega)
    rw [hcb]
    by_cases hfull : mx - (s + out.size) < row.low + x
    · refine Reaches.bind_yields (copy_match_full (outAt o (s + out.size)) s mx (row.low + x) (drow.low + x2) F
        out w _ oc.hs rfl oc.hm oc.hwin (by omega) (by omega) oc.hw31 hs hmx31 hfull (by omega))
        (fun _ h => h) ?_
      refine Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ⟨fun h => ?_, fun _ => ⟨_, rfl, rfl, rfl, hm⟩⟩
      simp only [copied_size] at h; omega
    obtain ⟨-, hr⟩ := copy_match_runs (outAt o (s + out.size)) P cap s mx (row.low + x) (drow.low + x2) F out Fr
      data w (pos + L + row.extra + L2 + drow.extra) oc.hFr oc.hpo oc.hs rfl oc.hm oc.hwin (by omega)
      (by omega) (by omega) oc.hw31 (by omega) hmx31 (by omega) oc.hcap31 (by omega)
    refine Reaches.bind_runs hr ?_
    refine Reaches.of_runs (Runs.pure _ _ _) fun mem hm => ⟨fun _ => ⟨_, _, hbuf2, ?_, hm⟩, fun h => ?_⟩
    · simp only [fastAt, hq', copied_size, ← Nat.add_assoc]; rfl
    · simp only [copied_size] at h; omega
  · have hop : (symEnt 2 d).1 = 64 := by
      rcases show d = 30 ∨ d = 31 by omega with rfl | rfl <;> decide +kernel
    simp only [hop, show (Int32.ofNat 64 &&& Int32.ofNat 64 != Int32.ofNat 0) = true by decide, ↓reduceIte]
    refine Reaches.of_runs (Runs.pure _ _ _) fun _ hm => ?_
    simp only [hd30, ↓reduceIte]
    exact ⟨_, _, rfl, rfl, rfl, hm⟩

/-- Short of eight bytes of input, the fast loop stops. -/
theorem fast_stop (input : Input) (codes : «core:linear/LinearArray<i32>») (lo dofs lb db : Int32) (o : Output)
    (s : Nat) (out data : ByteArray) (pos c m F : Nat) (ret : Bool') (H : Mem → Prop)
    (_hsz : data.size < 2 ^ 31) (hpc : pos + c ≤ data.size * 8) (hin : data.size < (pos + c) / 8 + 8) :
    Runs F (fastBody input codes lo dofs lb db (Int32.ofNat data.size) (fastAt o s out data pos c m false ret))
      (.done 0 (fastAt o s out data pos c m false ret)) H H := by
  simp (disch := omega) only [fastBody, fastAt, «core:zlib/FAST_INPUT_MIN», i32_lit, i32_sub, ge_iff_le, i32_le,
    show ¬ 8 ≤ data.size - (pos + c) / 8 by omega, decide_false, Bool.not_false, ↓reduceIte, pure_bind]
  exact Runs.pure _ _ _

/-- How the fast loop leaves: at the end of the block or short of input, with
the buffer and output where the spec is; or with an error `ErrOk` allows. -/
def FastQ (data : ByteArray) (o : Output) (base s mx : Nat) (pre : ByteArray) (S : List (Nat × Nat)) (Fr : Mem → Prop) (lt dt : Tab)
    (w : Nat) (R : Except Error (Unit × Zlib.State)) (pos0 : Nat) : Nat × FT → Mem → Prop
  | (0, t), mem => ∃ pos c m out ended bytes, t = fastAt (outWith o bytes 0) s out data pos c m ended default ∧
      Buf data pos c m ∧ pos0 ≤ pos ∧ s + out.size ≤ mx ∧ OutG base s pre S Fr bytes out mem ∧
      (ended = false → Rel lt dt data w R pos out) ∧
      (ended = true → out.size ≤ 258 * pos ∧ (R = .error .outOfFuel ∨ R = .ok ((), ⟨pos, out⟩)))
  | (1, t), mem => ∃ e bytes out, t.2.2.2.2.2 = .Err e ∧ ErrOk R s mx e ∧ t.1 = outWith o bytes (s + out.size) ∧
      OutG base s pre S Fr bytes out mem
  | _, _ => False

/-- `inflate_fast`'s result: the state and output where the spec is, at the end
of the block or short of input; or an error `ErrOk` allows. -/
def FastRes (st : TranslatedInflateBits.State) (data : ByteArray) (o : Output) (base s mx : Nat) (pre : ByteArray)
    (S : List (Nat × Nat)) (Fr : Mem → Prop) (lt dt : Tab) (w : Nat) (R : Except Error (Unit × Zlib.State))
    (pos0 : Nat) : Bool' × TranslatedInflateBits.State × Output → Mem → Prop
  | (.Ok ended, st', o'), mem => ∃ pos b out bytes, pos0 ≤ pos ∧ Fits data pos b ∧ b < 8 ∧ st' = seek st data pos b ∧
      o' = outWith o bytes (s + out.size) ∧ s + out.size ≤ mx ∧ OutG base s pre S Fr bytes out mem ∧
      (ended = false → Rel lt dt data w R pos out) ∧
      (ended = true → out.size ≤ 258 * pos ∧ (R = .error .outOfFuel ∨ R = .ok ((), ⟨pos, out⟩)))
  | (.Err e, st', o'), mem => ErrOk R s mx e ∧ ∃ bytes out, Kept st (outWith o bytes (s + out.size)) (st', o') ∧
      OutG base s pre S Fr bytes out mem

theorem shl3 : ∀ a, a < 8 → Int32.ofNat a <<< Int32.ofNat 3 = Int32.ofNat (a * 8) := by decide

/-- A fast pass with input to read, from where its `reserve` moved the output
to. -/
theorem fastBody_moved (input : Input) (codes : «core:linear/LinearArray<i32>») (lo dofs lb db : Int32)
    (data : ByteArray) (o1 o2 : Output) (hold : UInt64) (bits : Int32) (inp : Nat) (ended : Bool) (ret : Bool')
    (mem1 mem2 : Mem) (F : Nat) (hsz : data.size < 2 ^ 31) (hin : inp + 8 ≤ data.size)
    (h1 : «core:zlib/core:zlib/Output::reserve» o1 (Int32.ofNat 273) mem1 F = .ok (((), o2), mem2))
    (h2 : «core:zlib/core:zlib/Output::reserve» o2 (Int32.ofNat 273) mem2 F = .ok (((), o2), mem2)) :
    fastBody input codes lo dofs lb db (Int32.ofNat data.size) (o1, hold, bits, Int32.ofNat inp, ended, ret) mem1 F =
      fastBody input codes lo dofs lb db (Int32.ofNat data.size) (o2, hold, bits, Int32.ofNat inp, ended, ret)
        mem2 F := by
  have hc : decide (Int32.ofNat data.size - Int32.ofNat inp ≥ Int32.ofNat 8) = true := by
    simp (disch := omega) only [i32_sub, ge_iff_le, i32_le, show 8 ≤ data.size - inp by omega, decide_true]
  simp only [fastBody, «core:zlib/FAST_INPUT_MIN», symbol_room, i32_lit, pure_bind, hc, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte]
  exact bind_moved h1 h2

theorem fast_loop {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi Q : Nat} {lt dt : Tab}
    {Fr : Mem → Prop} (cc : Codes st input data Pi Q lt dt Fr) {o : Output} {base s mx Lc w F : Nat}
    {pre : ByteArray} {S : List (Nat × Nat)} (oq : Outq o pre s mx w) (rm : Room base (min mx Lc) F S Fr)
    (R : Except Error (Unit × Zlib.State)) (hc : CapOk R s Lc data) (pos0 : Nat) (hF : data.size * 8 + 258 < F) :
    ∀ n t, n < F → Reaches F (Wado.loop t (fastBody input st.codes st.lencode_off st.distcode_off st.lenbits
        st.distbits st.«end»))
      (fun mem => ∃ pos c m out bytes, t = fastAt (outWith o bytes 0) s out data pos c m false default ∧
        Buf data pos c m ∧ pos0 ≤ pos ∧ s + out.size ≤ mx ∧ OutG base s pre S Fr bytes out mem ∧
        Rel lt dt data w R pos out ∧ n = data.size * 8 - pos)
      (FastQ data o base s mx pre S Fr lt dt w R pos0) := by
  intro n t hn
  refine loop_measure _ (fun n t mem => ∃ pos c m out bytes, t = fastAt (outWith o bytes 0) s out data pos c m false
    default ∧ Buf data pos c m ∧ pos0 ≤ pos ∧ s + out.size ≤ mx ∧ OutG base s pre S Fr bytes out mem ∧
    Rel lt dt data w R pos out ∧ n = data.size * 8 - pos) _ F ?_ n t hn
  intro n t mem hI
  obtain ⟨pos, c, m, out, bytes, rfl, hbuf, hp0, hs, hO, hR, rfl⟩ := hI
  have hbuf' := hbuf
  obtain ⟨hsz, h8, hcm, hm64, hc64, hpc⟩ := hbuf'
  by_cases hin : (pos + c) / 8 + 8 ≤ data.size
  · obtain ⟨a, mem', e, bytes', P, B, cap, hb, hc, hroom, hcB, hB31, hB4, hq⟩ :=
      pass_grows (fun o' => fastBody input st.codes st.lencode_off st.distcode_off st.lenbits st.distbits st.«end»
        (o', UInt64.ofNat (lsb data pos m), Int32.ofNat c, Int32.ofNat ((pos + c) / 8), false, default)) o bytes out
        (fun bytes' P B cap => FastPost data (outWith o bytes' 0) s mx P cap (Around base S Fr pre P B) default out
          (symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩)) rm oq.hpre (Nat.le_min.mpr ⟨hs, hR.cap (by omega) hc⟩)
        (fun o2 mem1 mem2 h1 h2 => by
          rw [cc.he]; exact fastBody_moved _ _ _ _ _ _ data _ o2 _ _ _ _ _ mem1 mem2 F hsz hin h1 h2)
        (fun bytes' P B cap hb hc hroom hcB hB31 => fast_pass (cc.frame fun _ h => h.1)
          (oq.outp hb hc (by omega) (Around.framed rm.hFr hcB)) pos c m F out hbuf hin hs hroom (by omega) default)
        mem hO
    refine ⟨a, mem', e, ?_⟩
    cases hsym : symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩ with
    | error err =>
      rw [hsym] at hq
      obtain ⟨x, e', rfl, hx, hx1, hO'⟩ := hq
      exact ⟨e', bytes', out, hx, hR.err hsym s mx e', hx1, P, B, cap, hb, hc, by omega, hcB, hB31, hB4, hO'⟩
    | ok r =>
      obtain ⟨ended, ⟨pos', out'⟩⟩ := r
      have hmv := symbol_moves lt.lens dt.lens data w pos out ended _ hsym
      simp only at hmv
      cases ended with
      | false =>
        rw [hsym] at hq
        by_cases hmx : s + out'.size ≤ mx
        · obtain ⟨c', m', hb', rfl, hO'⟩ := hq.1 hmx
          exact ⟨_, by omega, pos', c', m', out', bytes', rfl, hb', by omega, hmx,
            ⟨P, B, cap, hb, hc, by omega, hcB, hB31,
              Nat.le_trans hB4 (Nat.mul_le_mul_left 4 (Nat.add_le_add_right (Nat.add_le_add_left hmv.1 s) 273)), hO'⟩, hR.next hsym, rfl⟩
        · obtain ⟨x, rfl, hx, hx1, hO'⟩ := hq.2 (by omega)
          exact ⟨_, bytes', out, hx, (hR.next hsym).full (by simp only; omega), hx1, P, B, cap, hb, hc, by omega, hcB,
            hB31, hB4, hO'⟩
      | true =>
        rw [hsym] at hq
        obtain ⟨rfl, c', m', hb', rfl, hO'⟩ := hq
        exact ⟨pos', c', m', out', true, bytes', rfl, hb', by omega, hs,
          ⟨P, B, cap, hb, hc, by omega, hcB, hB31, by omega, hO'⟩,
          (fun h => nomatch h), fun _ => hR.stop hsym⟩
  · rw [cc.he]
    obtain ⟨mem', e, rfl⟩ := fast_stop input st.codes st.lencode_off st.distcode_off st.lenbits st.distbits
      (outWith o bytes 0) s out data pos c m F default (fun m => m = mem) hsz hpc (by omega) mem rfl
    exact ⟨_, _, e, pos, c, m, out, false, bytes, rfl, hbuf, hp0, hs, hO, fun _ => hR, fun h => nomatch h⟩

theorem fast_runs {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi Q : Nat} {lt dt : Tab}
    {Fr : Mem → Prop} (cc : Codes st input data Pi Q lt dt Fr) {o : Output} {base s mx Lc w F : Nat}
    {pre : ByteArray} {S : List (Nat × Nat)} (oq : Outq o pre s mx w) (rm : Room base (min mx Lc) F S Fr)
    (R : Except Error (Unit × Zlib.State)) (hc : CapOk R s Lc data) (pos b : Nat) (bytes : Arr) (out : ByteArray) (hf : Fits data pos b) (hb : b < 40) (hs : s + out.size ≤ mx)
    (hF : data.size * 8 + 258 < F) (hR : Rel lt dt data w R pos out) :
    Reaches F («core:zlib/inflate_fast» (seek st data pos b) input (outWith o bytes (s + out.size)))
      (OutG base s pre S Fr bytes out) (FastRes st data o base s mx pre S Fr lt dt w R pos) := by
  obtain ⟨hsz, h8, hpb, hb64⟩ := hf
  rw [fast_eq]
  simp (disch := omega) only [seek_bits, i32_lit, i32_lt, show b < 64 by omega, decide_true, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte]
  refine Reaches.bind ((fast_loop cc oq rm R hc pos hF (data.size * 8 - pos)
    (fastAt (outWith o bytes 0) s out data pos b b false default) (by omega)).mono
    (fun mem h => ⟨pos, b, b, out, bytes, rfl, ⟨hsz, h8, Nat.le_refl _, by omega, by omega, hpb⟩,
      Nat.le_refl _, hs, h, hR, rfl⟩) (fun _ _ h => h)) ?_
  intro ⟨e, t⟩ mem hq
  rcases e with _ | _ | e
  · obtain ⟨pos', c, m, out', ended, bytes', rfl, hbuf, hp, hs', hO, hA, hB⟩ := hq
    obtain ⟨hsz', h8', hcm, hm64, hc64, hpc⟩ := hbuf
    simp (disch := omega) only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte, fastAt,
      i32_shr c 3 (by omega) (by decide), show 2 ^ 3 = 8 from rfl, shl3 (c / 8) (by omega), i32_sub,
      cast_i32_u64, u64_lit]
    rw [u64_low _ _ (lsb_lt_pow data pos' m 64 hm64) (by omega), lsb_mod data pos' _ m (by omega)]
    refine ⟨_, mem, rfl, pos', c - c / 8 * 8, out', bytes', hp, ⟨hsz', by omega, by omega, by omega⟩, by omega, ?_,
      rfl, hs', hO, hA, hB⟩
    simp only [seek, show (pos' + c) / 8 - c / 8 = (pos' + (c - c / 8 * 8)) / 8 by omega]
  · obtain ⟨err, bytes', out', hr, hok, ho, hO⟩ := hq
    simp only [show ((0 + 1 : Nat) == 1) = true from rfl, ↓reduceIte]
    refine ⟨_, mem, rfl, ?_⟩
    simp only [FastRes, hr]
    exact ⟨hok, bytes', out', ⟨rfl, rfl, ho⟩, hO⟩
  · exact hq.elim

/-- info: 'TranslatedInflateFast.fast_pass' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms fast_pass
/-- info: 'TranslatedInflateFast.fast_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms fast_runs

end TranslatedInflateFast
