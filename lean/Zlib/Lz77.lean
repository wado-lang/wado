/-!
# The LZ77 layer of DEFLATE (RFC 1951, section 3.2.3)

A compressor turns its input into literals and back-references. Which
back-references it picks (hash chains, lazy matching, the level) decides how
small the output is, never whether it is right. What decides that is one local
fact per reference: it is genuine, copying from bytes already written that
equal the bytes it stands for.

`expand_of_explains` proves it: tokens that explain an input expand to exactly
that input.
-/

namespace Zlib.Lz77

inductive Token where
  | lit (b : UInt8)
  | copy (len dist : Nat)
  deriving Repr, DecidableEq

/-- Appends `n` bytes, each the one `dist` back from the end of what is
there, so a copy may read what it wrote (section 3.2.3). -/
def copyN (out : List UInt8) (dist : Nat) : Nat → List UInt8
  | 0 => out
  | n + 1 => copyN (out ++ [out[out.length - dist]!]) dist n

/-- The output tokens denote, or `none` where a reference reaches before the
start of the output. -/
def expandFrom (out : List UInt8) : List Token → Option (List UInt8)
  | [] => some out
  | .lit b :: ts => expandFrom (out ++ [b]) ts
  | .copy len dist :: ts =>
    if 0 < dist ∧ dist ≤ out.length then expandFrom (copyN out dist len) ts else none

def expand (ts : List Token) : Option (List UInt8) := expandFrom [] ts

/-- `ts` stands for the bytes of `x` from position `p` to its end: each
literal is the byte at its position, and each reference reaches back no
further than the start and copies bytes equal to those it replaces. -/
inductive Explains (x : List UInt8) : Nat → List Token → Prop where
  | done : Explains x x.length []
  | lit (h : p < x.length) (rest : Explains x (p + 1) ts) :
      Explains x p (.lit x[p] :: ts)
  | copy (hdist : 0 < dist) (hreach : dist ≤ p) (hlen : p + len ≤ x.length)
      (hmatch : ∀ i (hi : i < len), x[p + i]'(by omega) = x[p + i - dist]'(by omega))
      (rest : Explains x (p + len) ts) :
      Explains x p (.copy len dist :: ts)

theorem copyN_take (x : List UInt8) (dist : Nat) :
    ∀ len p, (hdist : 0 < dist) → (hreach : dist ≤ p) → (hlen : p + len ≤ x.length) →
      (∀ i (hi : i < len), x[p + i]'(by omega) = x[p + i - dist]'(by omega)) →
      copyN (x.take p) dist len = x.take (p + len) := by
  intro len
  induction len with
  | zero => intro p _ _ _ _; rfl
  | succ n ih =>
    intro p hdist hreach hlen hmatch
    have hp : p < x.length := by omega
    have hnext : (x.take p)[(x.take p).length - dist]! = x[p] := by
      have h0 := hmatch 0 (by omega)
      simp only [Nat.add_zero] at h0
      rw [h0]
      have hl : (x.take p).length = p := by simp; omega
      rw [hl, getElem!_pos (x.take p) (p - dist) (by simp; omega)]
      simp
    simp only [copyN, hnext]
    rw [← List.take_succ_eq_append_getElem hp]
    rw [ih (p + 1) hdist (by omega) (by omega)]
    · congr 1; omega
    · intro i hi
      have := hmatch (i + 1) (by omega)
      have e1 : p + 1 + i = p + (i + 1) := by omega
      simp only [e1]
      exact this

theorem expandFrom_take (x : List UInt8) :
    ∀ p ts, Explains x p ts → expandFrom (x.take p) ts = some x := by
  intro p ts h
  induction h with
  | done => simp [expandFrom]
  | @lit p ts hp _ ih =>
    simp only [expandFrom]
    rw [← List.take_succ_eq_append_getElem hp]
    exact ih
  | @copy dist p len ts hdist hreach hlen hmatch _ ih =>
    have hl : (x.take p).length = p := by simp; omega
    simp only [expandFrom, hl, hdist, hreach, and_self, ite_true]
    rw [copyN_take x dist len p hdist hreach hlen hmatch]
    exact ih

theorem expand_of_explains (x : List UInt8) (ts : List Token) (h : Explains x 0 ts) :
    expand ts = some x := by
  have := expandFrom_take x 0 ts h
  simpa [expand] using this

end Zlib.Lz77
