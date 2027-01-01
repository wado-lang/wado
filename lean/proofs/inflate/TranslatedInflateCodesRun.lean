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

/-- `inflate_codes`' result for the spec's result `R`, run from `s0`: the
state and output where the spec ends, within `max`; or an error `ErrOk` allows,
with `s0`'s output and more, and on short input within `max` at a point from which
`codesRest` on the input followed by any more ends as it does from `s0`, within
a symbol's 48 bits of the input's end. -/
def CodesPost (st : TranslatedInflateBits.State) (data : ByteArray) (a : Nat) (o : Output) (base s mx : Nat)
    (pre : ByteArray) (S E : List (Nat × Nat)) (Fr : Mem → Prop) (lt dt : Tab) (w : Nat) (R : Zlib.Result Unit)
    (s0 : Zlib.State) : Unit' × TranslatedInflateBits.State × Output → Mem → Prop
  | (.Ok, st', o'), mem => ∃ pos out, R = .ok () ⟨pos, out⟩ ∧ s + out.size ≤ mx ∧
      ∃ b bytes, FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧ st' = seekIn st data a pos b ∧
        o' = outWith o bytes (s + out.size) ∧ OutG base s pre S E Fr bytes out mem
  | (.Err e, st', o'), mem => ErrOk R s mx e ∧ ∃ bytes out, (∃ x, out = s0.out ++ x) ∧
      Kept st (outWith o bytes (s + out.size)) (st', o') ∧ OutG base s pre S E Fr bytes out mem ∧
      (e = .TruncatedDeflateData → s + out.size ≤ mx ∧ ∃ pos b, FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧
        st' = seekIn st data a pos b ∧ Rel lt dt data w R s0 pos out ∧ data.size * 8 < pos + 48)

/-- The loop's state: the buffer at `pos`, `out` written, the spec's run from
there ending in `R` and, on more input, as it does from `s0`. -/
def Inv (st : TranslatedInflateBits.State) (data : ByteArray) (a : Nat) (o : Output) (base s mx : Nat)
    (pre : ByteArray) (S E : List (Nat × Nat)) (Fr : Mem → Prop) (lt dt : Tab) (w : Nat) (R : Zlib.Result Unit)
    (s0 : Zlib.State) (n : Nat) (x : TranslatedInflateBits.State × Output × Unit') (mem : Mem) : Prop :=
  ∃ pos b out bytes, x = (seekIn st data a pos b, outWith o bytes (s + out.size), default) ∧ FitsIn data a pos b ∧
    8 * a ≤ pos + b ∧ b < 8 ∧ s + out.size ≤ mx ∧ OutG base s pre S E Fr bytes out mem ∧
    Rel lt dt data w R s0 pos out ∧ n = data.size * 8 - pos

/-- How the loop leaves. -/
def Exit (st : TranslatedInflateBits.State) (data : ByteArray) (a : Nat) (o : Output) (base s mx : Nat)
    (pre : ByteArray) (S E : List (Nat × Nat)) (Fr : Mem → Prop) (lt dt : Tab) (w : Nat) (R : Zlib.Result Unit)
    (s0 : Zlib.State) (r : Nat × (TranslatedInflateBits.State × Output × Unit')) (mem : Mem) : Prop :=
  r.1 = 1 ∧ CodesPost st data a o base s mx pre S E Fr lt dt w R s0 (r.2.2.2, r.2.1, r.2.2.1) mem

section
variable {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {a Pi Q : Nat} {lt dt : Tab}
  {Fr : Mem → Prop} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray} {S : List (Nat × Nat)}
  {s0 : Zlib.State}

/-- A slow pass from `pos` lowers the measure below `n`, or leaves. -/
theorem slow_step (cc : Codes st input data a Pi Q lt dt Fr) (oq : Outq o pre s mx w)
    (rm : Room base (min mx Lc) F S Fr) (R : Zlib.Result Unit) (hc : CapOk R s Lc) (n pos b : Nat) (bytes : Arr)
    (out : ByteArray) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b)
    (hb : b < 8) (hs : s + out.size ≤ mx) (hR : Rel lt dt data w R s0 pos out) (hn : data.size * 8 - pos ≤ n) :
    Reaches F (slowPass input (seekIn st data a pos b) (outWith o bytes (s + out.size)) default)
      (OutG base s pre S E Fr bytes out)
      (fun r mem => match r with
        | .next x => ∃ n', n' < n ∧ Inv st data a o base s mx pre S E Fr lt dt w R s0 n' x mem
        | .done e z => Exit st data a o base s mx pre S E Fr lt dt w R s0 (e, z) mem) := by
  simp only [slowPass, «core:deflate/core:deflate/InflateState::position», pure_bind]
  refine Reaches.bind (pass_grows (fun o' => «core:deflate/inflate_symbol» (seekIn st data a pos b) input o') o
    bytes out
    (fun bytes' P B cap => SymPost st data a (outWith o bytes' 0) s mx P cap (Around base S E Fr pre P B) out
      (symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩)) rm oq.hpre
    (Nat.le_min.mpr ⟨hs, hR.cap hc⟩)
    (fun o2 mem1 mem2 h1 h2 => symbol_moved input _ _ o2 mem1 mem2 F h1 h2)
    (fun bytes' P B cap hb' hc hroom hcB hB31 => symbol_reaches (cc.frame fun _ h => h.1)
      (oq.outp hb' hc (by omega) (Around.framed rm.hFr hcB)) pos b F out hf hlo hb hs hroom
      (by have := rm.hF; omega))) ?_
  rintro ⟨r, st', o'⟩ mem ⟨bytes', P, B, cap, hb', hc, hroom, hcB, hB31, hB4, hmvb, hq⟩
  cases hsym : symbol lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩ with
  | error err _ =>
    rw [hsym] at hq
    obtain ⟨e', hx, he, hk, hO'⟩ := hq
    simp only at hx
    subst hx
    -- The pass rewinds to the symbol's start, where `Rel` holds.
    have hk1 : st' = _ := hk.1
    exact ⟨_, mem, rfl, rfl, hR.err hsym s mx he.1, bytes', out, hR.2.2, ⟨by rw [hk1], hk.2⟩,
      ⟨P, B, cap, hb', hc, by omega, hcB, hB31, hB4, hmvb, hO'⟩,
      fun ht => ⟨hs, pos, b, hf, hlo, hb, by rw [hk1]; rfl, hR,
        (Zlib.Reads.symbol_reads lt.huff dt.huff ⟨data, w⟩ ⟨pos, out⟩).2 _ (he.2 ht ▸ hsym)⟩⟩
  | ok ended st' =>
    obtain ⟨pos', out'⟩ := st'
    have hmv := symbol_moves lt.lens dt.lens data w pos out ended _ hsym
    simp only at hmv
    rw [hsym] at hq
    cases ended with
    | false =>
      by_cases hmx : s + out'.size ≤ mx
      · obtain ⟨b', hf', hlo', hb'', hr, hO'⟩ := hq.1 hmx
        cases hr
        exact ⟨_, mem, rfl, data.size * 8 - pos', by omega, pos', b', out', bytes', rfl, hf', hlo', hb'',
          hmx, ⟨P, B, cap, hb', hc, by omega, hcB, hB31,
            hB4.mono (Nat.le_refl _) hmv.1, hmvb, hO'⟩,
          hR.next hsym, rfl⟩
      · obtain ⟨hx, hk, hO'⟩ := hq.2 (by omega)
        simp only at hx
        subst hx
        have hk1 : st' = _ := hk.1
        exact ⟨_, mem, rfl, rfl, (hR.next hsym).full (by simp only; omega), bytes', out, hR.2.2,
          ⟨by rw [hk1], hk.2⟩,
          ⟨P, B, cap, hb', hc, by omega, hcB, hB31, hB4, hmvb, hO'⟩, nofun⟩
    | true =>
      obtain ⟨rfl, b', hf', hlo', hb'', hr, hO'⟩ := hq
      cases hr
      exact ⟨_, mem, rfl, rfl, pos', out', hR.stop hsym, hs, b', bytes', hf', hlo', hb'', rfl, rfl,
        ⟨P, B, cap, hb', hc, by omega, hcB, hB31, by omega, hmvb, hO'⟩⟩

/-- A pass of `inflate_codes`' loop. -/
theorem codes_step (cc : Codes st input data a Pi Q lt dt Fr) (oq : Outq o pre s mx w)
    (rm : Room base (min mx Lc) F S Fr) (R : Zlib.Result Unit) (hc : CapOk R s Lc) (hF : data.size * 8 + 258 < F)
    (n : Nat) (x : TranslatedInflateBits.State × Output × TranslatedInflateBits.Unit') :
    Reaches F (codesPass input x) (Inv st data a o base s mx pre S E Fr lt dt w R s0 n x)
      (fun r mem => match r with
        | .next x => ∃ n', n' < n ∧ Inv st data a o base s mx pre S E Fr lt dt w R s0 n' x mem
        | .done e z => Exit st data a o base s mx pre S E Fr lt dt w R s0 (e, z) mem) := by
  intro mem hI
  obtain ⟨pos, b, out, bytes, rfl, hf, hlo, hb, hs, hO, hR, rfl⟩ := hI
  revert mem
  show Reaches F _ (OutG base s pre S E Fr bytes out) _
  have hf' := hf
  obtain ⟨hsz, h8, hpb, hb64⟩ := hf'
  simp (disch := omega) only [codesPass, seekIn_end, seekIn_next, cc.he, «core:deflate/FAST_INPUT_MIN»,
    i32_lit, i32_sub, ge_iff_le, i32_le, pure_bind]
  by_cases hin : 8 ≤ data.size - a - ((pos + b) / 8 - a)
  · simp only [hin, decide_true, ↓reduceIte]
    refine Reaches.bind (fast_runs cc oq rm R hc pos b bytes out hf hlo hb hs hF hR) ?_
    intro ⟨r1, st1, o1⟩ mem1 hq1
    cases r1 with
    | Err err =>
      obtain ⟨hok, hne, bytes', out', hpx, hk, hO1⟩ := hq1
      exact ⟨_, mem1, rfl, rfl, hok, bytes', out', hpx, hk, hO1, fun h => absurd h hne⟩
    | Ok ended =>
      obtain ⟨pos', b', out', bytes', hp, hf1, hlo1, hb1, rfl, rfl, hs1, hO1, hA, hB⟩ := hq1
      cases ended with
      | true =>
        exact ⟨_, mem1, rfl, rfl, pos', out', hB rfl, hs1, b', bytes', hf1, hlo1, hb1, rfl, rfl, hO1⟩
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte]
        exact slow_step cc oq rm R hc _ pos' b' bytes' out' hf1 hlo1 hb1 hs1 (hA rfl) (by omega) mem1 hO1
  · simp only [hin, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact slow_step cc oq rm R hc _ pos b bytes out hf hlo hb hs hR (Nat.le_refl _)

/-- `inflate_codes`, from a held bit buffer and an output in a block of the
heap, ends where the spec's `codes` does, or fails where `ErrOk` allows; on
the piece of the input from byte `a`. -/
theorem codes_runs (cc : Codes st input data a Pi Q lt dt Fr) (oq : Outq o pre s mx w)
    (rm : Room base (min mx Lc) F S Fr) (pos b fuel : Nat) (bytes : Arr) (out : ByteArray) (hf : FitsIn data a pos b)
    (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hs : s + out.size ≤ mx) (hfu : data.size * 8 - pos < fuel)
    (hc : CapOk (codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩) s Lc) (hF : data.size * 8 + 258 < F) :
    Reaches F («core:deflate/inflate_codes» (seekIn st data a pos b) input (outWith o bytes (s + out.size)))
      (OutG base s pre S E Fr bytes out)
      (fun r => CodesPost st data a o base s mx pre S E Fr lt dt w (codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩)
        ⟨pos, out⟩ r) := by
  rw [codes_eq]
  let R := codes lt.huff dt.huff fuel ⟨data, w⟩ ⟨pos, out⟩
  refine Reaches.bind ((loop_measure (codesPass input) (Inv st data a o base s mx pre S E Fr lt dt w R ⟨pos, out⟩)
    (Exit st data a o base s mx pre S E Fr lt dt w R ⟨pos, out⟩) F (fun n x => (codes_step cc oq rm R hc hF n x).mono
      (fun _ h => h) (fun r _ h => by cases r <;> exact h)) (data.size * 8 - pos) _ (by omega)).mono
    (fun mem h => ⟨pos, b, out, bytes, rfl, hf, hlo, hb, hs, h, Rel.start hfu, rfl⟩) (fun _ _ h => h)) ?_
  intro ⟨e, z⟩ mem ⟨he, hq⟩
  simp only at he
  subst he
  exact ⟨_, mem, rfl, hq⟩

end

end TranslatedInflateCodesRun
