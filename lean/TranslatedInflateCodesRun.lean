import TranslatedInflateFast

/-!
# `inflate_codes` runs the spec's `codes`

Each pass of `inflate_codes`' loop reads symbols with `inflate_fast` while the
input has eight bytes, then one with `slowPass`, so each pass moves the input
forward, and the loop ends where the spec's `codes` does.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateOutput TranslatedInflateSymbol
open TranslatedInflateCodes TranslatedInflateFast

namespace TranslatedInflateCodesRun

/-- `inflate_codes`' result for the spec's result `R`: the state and output
where the spec ends, within `max`; or an error `ErrOk` allows. -/
def CodesPost (st : TranslatedInflateBits.State) (data : ByteArray) (o : Output) (s mx P cap : Nat)
    (Fr : Mem → Prop) (R : Except Error (Unit × Zlib.State)) :
    Unit' × TranslatedInflateBits.State × Output → Mem → Prop
  | (.Ok, st', o'), mem => R = .error .outOfFuel ∨ ∃ pos out, R = .ok ((), ⟨pos, out⟩) ∧ s + out.size ≤ mx ∧
      ∃ b, Fits data pos b ∧ b < 40 ∧ st' = seek st data pos b ∧ o' = outAt o (s + out.size) ∧
        Outs P cap s out Fr mem
  | (.Err e, _, _), _ => ErrOk R s mx e

/-- The loop's state: the buffer at `pos`, `out` written, the spec's run ahead
of it ending in `R`. -/
def Inv (st : TranslatedInflateBits.State) (data : ByteArray) (o : Output) (s mx P cap : Nat) (Fr : Mem → Prop)
    (lt dt : Tab) (w : Nat) (R : Except Error (Unit × Zlib.State)) (n : Nat)
    (x : TranslatedInflateBits.State × Output × Unit') (mem : Mem) : Prop :=
  ∃ pos b out, x = (seek st data pos b, outAt o (s + out.size), default) ∧ Fits data pos b ∧ b < 40 ∧
    s + out.size ≤ mx ∧ Outs P cap s out Fr mem ∧ Rel lt dt data w R pos out ∧ n = data.size * 8 - pos

/-- How the loop leaves. -/
def Exit (st : TranslatedInflateBits.State) (data : ByteArray) (o : Output) (s mx P cap : Nat) (Fr : Mem → Prop)
    (R : Except Error (Unit × Zlib.State)) (r : Nat × (TranslatedInflateBits.State × Output × Unit')) (mem : Mem) :
    Prop :=
  r.1 = 1 ∧ CodesPost st data o s mx P cap Fr R (r.2.2.2, r.2.1, r.2.2.1) mem

section
variable {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi Q : Nat} {lt dt : Tab}
  {Fr : Mem → Prop} {o : Output} {P cap s mx w : Nat}

/-- A slow pass from `pos` lowers the measure below `n`, or leaves. -/
theorem slow_step (cc : Codes st input data Pi Q lt dt Fr) (oc : Outp o P cap s mx w Fr)
    (R : Except Error (Unit × Zlib.State)) (n pos b F : Nat) (out : ByteArray) (hf : Fits data pos b) (hb : b < 40)
    (hs : s + out.size ≤ mx) (hF : 258 < F) (hR : Rel lt dt data w R pos out) (hn : data.size * 8 - pos ≤ n) :
    Reaches F (slowPass input (seek st data pos b) (outAt o (s + out.size)) default) (Outs P cap s out Fr)
      (fun r mem => match r with
        | .next x => ∃ n', n' < n ∧ Inv st data o s mx P cap Fr lt dt w R n' x mem
        | .done e z => Exit st data o s mx P cap Fr R (e, z) mem) := by
  intro mem hm
  obtain ⟨a, mem', e, hq⟩ := slow_pass cc oc pos b F out hf hb hs hF default mem hm
  refine ⟨a, mem', e, ?_⟩
  cases hsym : symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩ with
  | error err =>
    rw [hsym] at hq
    obtain ⟨x, e', rfl, hx⟩ := hq
    obtain ⟨st', o', r⟩ := x
    simp only at hx
    subst hx
    exact ⟨rfl, hR.err hsym s mx e'⟩
  | ok r =>
    obtain ⟨ended, ⟨pos', out'⟩⟩ := r
    have hmv := symbol_moves lt.lens dt.lens data w pos out ended _ hsym
    simp only at hmv
    rw [hsym] at hq
    cases ended with
    | false =>
      by_cases hmx : s + out'.size ≤ mx
      · obtain ⟨b', hf', hb', rfl, hO'⟩ := hq.1 hmx
        exact ⟨data.size * 8 - pos', by omega, pos', b', out', rfl, hf', hb', hmx, hO', hR.next hsym, rfl⟩
      · obtain ⟨x, rfl, hx⟩ := hq.2 (by omega)
        obtain ⟨st', o', r⟩ := x
        simp only at hx
        subst hx
        exact ⟨rfl, (hR.next hsym).full (by simp only; omega)⟩
    | true =>
      obtain ⟨rfl, b', hf', hb', rfl, hO'⟩ := hq
      rcases hR.stop hsym with h | h
      · exact ⟨rfl, .inl h⟩
      · exact ⟨rfl, .inr ⟨pos', out', h, hs, b', hf', hb', rfl, rfl, hO'⟩⟩

/-- A pass of `inflate_codes`' loop. -/
theorem codes_step (cc : Codes st input data Pi Q lt dt Fr) (oc : Outp o P cap s mx w Fr)
    (R : Except Error (Unit × Zlib.State)) (F : Nat) (hF : data.size * 8 + 258 < F) (n : Nat)
    (x : TranslatedInflateBits.State × Output × TranslatedInflateBits.Unit') :
    Reaches F (codesPass input x) (Inv st data o s mx P cap Fr lt dt w R n x)
      (fun r mem => match r with
        | .next x => ∃ n', n' < n ∧ Inv st data o s mx P cap Fr lt dt w R n' x mem
        | .done e z => Exit st data o s mx P cap Fr R (e, z) mem) := by
  intro mem hI
  obtain ⟨pos, b, out, rfl, hf, hb, hs, hO, hR, rfl⟩ := hI
  revert mem
  show Reaches F _ (Outs P cap s out Fr) _
  have hf' := hf
  obtain ⟨hsz, h8, hpb, hb64⟩ := hf'
  simp (disch := omega) only [codesPass, seek_end, seek_next, cc.he, «core:zlib/FAST_INPUT_MIN», i32_lit, i32_sub,
    ge_iff_le, i32_le, pure_bind]
  by_cases hin : 8 ≤ data.size - (pos + b) / 8
  · simp only [hin, decide_true, ↓reduceIte]
    refine Reaches.bind (fast_runs cc oc R pos b F out hf hb hs hF hR) ?_
    intro ⟨r1, st1, o1⟩ mem1 hq1
    cases r1 with
    | Err err =>
      exact ⟨_, mem1, rfl, rfl, hq1⟩
    | Ok ended =>
      obtain ⟨pos', b', out', hp, hf1, hb1, rfl, rfl, hs1, hO1, hA, hB⟩ := hq1
      cases ended with
      | true =>
        refine ⟨_, mem1, rfl, rfl, ?_⟩
        rcases hB rfl with h | h
        · exact .inl h
        · exact .inr ⟨pos', out', h, hs1, b', hf1, by omega, rfl, rfl, hO1⟩
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte]
        exact slow_step cc oc R _ pos' b' F out' hf1 (by omega) hs1 (by omega) (hA rfl) (by omega) mem1 hO1
  · simp only [hin, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact slow_step cc oc R _ pos b F out hf hb hs (by omega) hR (Nat.le_refl _)

/-- `inflate_codes`, from a held bit buffer and an output with room, ends where
the spec's `codes` does, or fails where `ErrOk` allows. -/
theorem codes_runs (cc : Codes st input data Pi Q lt dt Fr) (oc : Outp o P cap s mx w Fr) (pos b F fuel : Nat)
    (out : ByteArray) (hf : Fits data pos b) (hb : b < 40) (hs : s + out.size ≤ mx) (hF : data.size * 8 + 258 < F) :
    Reaches F («core:zlib/inflate_codes» (seek st data pos b) input (outAt o (s + out.size))) (Outs P cap s out Fr)
      (fun r => CodesPost st data o s mx P cap Fr (codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩) r) := by
  rw [codes_eq]
  let R := codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩
  refine Reaches.bind ((loop_measure (codesPass input) (Inv st data o s mx P cap Fr lt dt w R)
    (Exit st data o s mx P cap Fr R) F (fun n x => (codes_step cc oc R F hF n x).mono (fun _ h => h)
      (fun r _ h => by cases r <;> exact h)) (data.size * 8 - pos) _ (by omega)).mono
    (fun mem h => ⟨pos, b, out, rfl, hf, hb, hs, h, .inr ⟨fuel, rfl⟩, rfl⟩) (fun _ _ h => h)) ?_
  intro ⟨e, z⟩ mem ⟨he, hq⟩
  simp only at he
  subst he
  exact ⟨_, mem, rfl, hq⟩

/-- info: 'TranslatedInflateCodesRun.codes_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms codes_runs

end

end TranslatedInflateCodesRun
