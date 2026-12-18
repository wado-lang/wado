import TranslatedInflateFast

/-!
# `inflate_codes` runs the spec's `codes`

Each pass of `inflate_codes`' loop reads symbols with `inflate_fast` while the
input has eight bytes, then one with `slowPass`, so each pass moves the input
forward, and the loop ends where the spec's `codes` does. Each symbol's
`reserve` may move the output to a bigger block.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateOutput TranslatedInflateSymbol
open TranslatedInflateCodes TranslatedInflateFast TranslatedInflateReserve TranslatedInflateGrow

namespace TranslatedInflateCodesRun

/-- `inflate_codes`' result for the spec's result `R`: the state and output
where the spec ends, within `max`; or an error `ErrOk` allows. -/
def CodesPost (st : TranslatedInflateBits.State) (data : ByteArray) (o : Output) (base s mx : Nat) (pre : ByteArray)
    (S : List (Nat × Nat)) (Fr : Mem → Prop) (R : Except Error (Unit × Zlib.State)) :
    Unit' × TranslatedInflateBits.State × Output → Mem → Prop
  | (.Ok, st', o'), mem => R = .error .outOfFuel ∨ ∃ pos out, R = .ok ((), ⟨pos, out⟩) ∧ s + out.size ≤ mx ∧
      out.size ≤ 258 * pos ∧ ∃ b bytes, Fits data pos b ∧ b < 8 ∧ st' = seek st data pos b ∧ o' = outWith o bytes (s + out.size) ∧
        OutG base s pre S Fr bytes out mem
  | (.Err e, st', o'), mem => ErrOk R s mx e ∧ ∃ bytes out, Kept st (outWith o bytes (s + out.size)) (st', o') ∧
      OutG base s pre S Fr bytes out mem

/-- The loop's state: the buffer at `pos`, `out` written, the spec's run ahead
of it ending in `R`. -/
def Inv (st : TranslatedInflateBits.State) (data : ByteArray) (o : Output) (base s mx : Nat) (pre : ByteArray) (S : List (Nat × Nat))
    (Fr : Mem → Prop) (lt dt : Tab) (w : Nat) (R : Except Error (Unit × Zlib.State)) (n : Nat)
    (x : TranslatedInflateBits.State × Output × Unit') (mem : Mem) : Prop :=
  ∃ pos b out bytes, x = (seek st data pos b, outWith o bytes (s + out.size), default) ∧ Fits data pos b ∧ b < 8 ∧
    s + out.size ≤ mx ∧ OutG base s pre S Fr bytes out mem ∧ Rel lt dt data w R pos out ∧ n = data.size * 8 - pos

/-- How the loop leaves. -/
def Exit (st : TranslatedInflateBits.State) (data : ByteArray) (o : Output) (base s mx : Nat) (pre : ByteArray) (S : List (Nat × Nat))
    (Fr : Mem → Prop) (R : Except Error (Unit × Zlib.State)) (r : Nat × (TranslatedInflateBits.State × Output × Unit'))
    (mem : Mem) : Prop :=
  r.1 = 1 ∧ CodesPost st data o base s mx pre S Fr R (r.2.2.2, r.2.1, r.2.2.1) mem

section
variable {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi Q : Nat} {lt dt : Tab}
  {Fr : Mem → Prop} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray} {S : List (Nat × Nat)}

/-- A slow pass from `pos` lowers the measure below `n`, or leaves. -/
theorem slow_step (cc : Codes st input data Pi Q lt dt Fr) (oq : Outq o pre s mx w)
    (rm : Room base (min mx Lc) F S Fr) (R : Except Error (Unit × Zlib.State)) (hc : CapOk R s Lc data) (n pos b : Nat) (bytes : Arr) (out : ByteArray) (hf : Fits data pos b)
    (hb : b < 8) (hs : s + out.size ≤ mx) (hR : Rel lt dt data w R pos out) (hn : data.size * 8 - pos ≤ n) :
    Reaches F (slowPass input (seek st data pos b) (outWith o bytes (s + out.size)) default)
      (OutG base s pre S Fr bytes out)
      (fun r mem => match r with
        | .next x => ∃ n', n' < n ∧ Inv st data o base s mx pre S Fr lt dt w R n' x mem
        | .done e z => Exit st data o base s mx pre S Fr R (e, z) mem) := by
  intro mem hm
  obtain ⟨a, mem', e, bytes', P, B, cap, hb', hc, hroom, hcB, hB31, hB4, hq⟩ :=
    pass_grows (fun o' => slowPass input (seek st data pos b) o' default) o bytes out
      (fun bytes' P B cap => SymPost st data (outWith o bytes' 0) s mx P cap (Around base S Fr pre P B) default out
        (symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩)) rm oq.hpre
      (Nat.le_min.mpr ⟨hs, hR.cap (by have := hf.2.2.1; omega) hc⟩)
      (fun o2 mem1 mem2 h1 h2 => slowPass_moved input _ _ o2 default mem1 mem2 F h1 h2)
      (fun bytes' P B cap hb' hc hroom hcB hB31 => slow_pass (cc.frame fun _ h => h.1)
        (oq.outp hb' hc (by omega) (Around.framed rm.hFr hcB)) pos b F out hf hb hs hroom
        (by have := rm.hF; omega) default)
      mem hm
  refine ⟨a, mem', e, ?_⟩
  cases hsym : symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩ with
  | error err =>
    rw [hsym] at hq
    obtain ⟨x, e', rfl, hx, hk, hO'⟩ := hq
    obtain ⟨st', o', r⟩ := x
    simp only at hx
    subst hx
    exact ⟨rfl, hR.err hsym s mx e', bytes', out, hk, P, B, cap, hb', hc, by omega, hcB, hB31, hB4, hO'⟩
  | ok r =>
    obtain ⟨ended, ⟨pos', out'⟩⟩ := r
    have hmv := symbol_moves lt.lens dt.lens data w pos out ended _ hsym
    simp only at hmv
    rw [hsym] at hq
    cases ended with
    | false =>
      by_cases hmx : s + out'.size ≤ mx
      · obtain ⟨b', hf', hb'', rfl, hO'⟩ := hq.1 hmx
        exact ⟨data.size * 8 - pos', by omega, pos', b', out', bytes', rfl, hf', hb'', hmx,
          ⟨P, B, cap, hb', hc, by omega, hcB, hB31,
            Nat.le_trans hB4 (Nat.mul_le_mul_left 4 (Nat.add_le_add_right (Nat.add_le_add_left hmv.1 s) 273)), hO'⟩,
          hR.next hsym, rfl⟩
      · obtain ⟨x, rfl, hx, hk, hO'⟩ := hq.2 (by omega)
        obtain ⟨st', o', r⟩ := x
        simp only at hx
        subst hx
        exact ⟨rfl, (hR.next hsym).full (by simp only; omega), bytes', out, hk, P, B, cap, hb', hc, by omega, hcB, hB31,
          hB4, hO'⟩
    | true =>
      obtain ⟨rfl, b', hf', hb'', rfl, hO'⟩ := hq
      obtain ⟨ht, h | h⟩ := hR.stop hsym
      · exact ⟨rfl, .inl h⟩
      · exact ⟨rfl, .inr ⟨pos', out', h, hs, ht, b', bytes', hf', hb'', rfl, rfl,
          ⟨P, B, cap, hb', hc, by omega, hcB, hB31, by omega, hO'⟩⟩⟩

/-- A pass of `inflate_codes`' loop. -/
theorem codes_step (cc : Codes st input data Pi Q lt dt Fr) (oq : Outq o pre s mx w)
    (rm : Room base (min mx Lc) F S Fr) (R : Except Error (Unit × Zlib.State)) (hc : CapOk R s Lc data) (hF : data.size * 8 + 258 < F) (n : Nat)
    (x : TranslatedInflateBits.State × Output × TranslatedInflateBits.Unit') :
    Reaches F (codesPass input x) (Inv st data o base s mx pre S Fr lt dt w R n x)
      (fun r mem => match r with
        | .next x => ∃ n', n' < n ∧ Inv st data o base s mx pre S Fr lt dt w R n' x mem
        | .done e z => Exit st data o base s mx pre S Fr R (e, z) mem) := by
  intro mem hI
  obtain ⟨pos, b, out, bytes, rfl, hf, hb, hs, hO, hR, rfl⟩ := hI
  revert mem
  show Reaches F _ (OutG base s pre S Fr bytes out) _
  have hf' := hf
  obtain ⟨hsz, h8, hpb, hb64⟩ := hf'
  simp (disch := omega) only [codesPass, seek_end, seek_next, cc.he, «core:zlib/FAST_INPUT_MIN», i32_lit, i32_sub,
    ge_iff_le, i32_le, pure_bind]
  by_cases hin : 8 ≤ data.size - (pos + b) / 8
  · simp only [hin, decide_true, ↓reduceIte]
    refine Reaches.bind (fast_runs cc oq rm R hc pos b bytes out hf (by omega) hs hF hR) ?_
    intro ⟨r1, st1, o1⟩ mem1 hq1
    cases r1 with
    | Err err =>
      exact ⟨_, mem1, rfl, rfl, hq1⟩
    | Ok ended =>
      obtain ⟨pos', b', out', bytes', hp, hf1, hb1, rfl, rfl, hs1, hO1, hA, hB⟩ := hq1
      cases ended with
      | true =>
        refine ⟨_, mem1, rfl, rfl, ?_⟩
        obtain ⟨ht, h | h⟩ := hB rfl
        · exact .inl h
        · exact .inr ⟨pos', out', h, hs1, ht, b', bytes', hf1, by omega, rfl, rfl, hO1⟩
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte]
        exact slow_step cc oq rm R hc _ pos' b' bytes' out' hf1 (by omega) hs1 (hA rfl) (by omega) mem1 hO1
  · simp only [hin, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact slow_step cc oq rm R hc _ pos b bytes out hf hb hs hR (Nat.le_refl _)

/-- `inflate_codes`, from a held bit buffer and an output in a block of the
heap, ends where the spec's `codes` does, or fails where `ErrOk` allows. -/
theorem codes_runs (cc : Codes st input data Pi Q lt dt Fr) (oq : Outq o pre s mx w)
    (rm : Room base (min mx Lc) F S Fr) (pos b fuel : Nat) (bytes : Arr) (out : ByteArray) (hf : Fits data pos b)
    (hb : b < 8) (hs : s + out.size ≤ mx) (ht : out.size ≤ 258 * pos)
    (hc : CapOk (codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩) s Lc data) (hF : data.size * 8 + 258 < F) :
    Reaches F («core:zlib/inflate_codes» (seek st data pos b) input (outWith o bytes (s + out.size)))
      (OutG base s pre S Fr bytes out)
      (fun r => CodesPost st data o base s mx pre S Fr (codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩) r) := by
  rw [codes_eq]
  let R := codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩
  refine Reaches.bind ((loop_measure (codesPass input) (Inv st data o base s mx pre S Fr lt dt w R)
    (Exit st data o base s mx pre S Fr R) F (fun n x => (codes_step cc oq rm R hc hF n x).mono (fun _ h => h)
      (fun r _ h => by cases r <;> exact h)) (data.size * 8 - pos) _ (by omega)).mono
    (fun mem h => ⟨pos, b, out, bytes, rfl, hf, hb, hs, h, ⟨ht, .inr ⟨fuel, rfl⟩⟩, rfl⟩) (fun _ _ h => h)) ?_
  intro ⟨e, z⟩ mem ⟨he, hq⟩
  simp only at he
  subst he
  exact ⟨_, mem, rfl, hq⟩

/-- info: 'TranslatedInflateCodesRun.codes_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms codes_runs

end

end TranslatedInflateCodesRun
