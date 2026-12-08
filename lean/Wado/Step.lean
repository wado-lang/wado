import Wado.Lemmas
import Wado.StepAttr

/-!
# `wado_step`: running a translation by rewriting

A translated function is a chain of binds over integer operations and `if`s.
Where every value is a literal or an `Int32.ofNat` in range, each operation
rewrites to its result, each decided `if` to its branch, and each `pure` into
the bind after it. `wado_step` does that in one `simp`, handing every range
side condition to `omega`. A function the translation calls is unfolded by
naming it, or skipped by a lemma of the form `f x = pure (g x)` tagged
`wado_step` where it is proved.
-/

namespace Wado

/-- `a && b`, as the translation short-circuits it. -/
theorem ite_and {m : Type → Type} [Monad m] (a b : Bool) :
    (if a = true then pure b else pure false : m Bool) = pure (a && b) := by
  cases a <;> rfl

/-- `a || b`, as the translation short-circuits it. -/
theorem ite_or {m : Type → Type} [Monad m] (a b : Bool) :
    (if a = true then pure true else pure b : m Bool) = pure (a || b) := by
  cases a <;> rfl

attribute [wado_step] ite_and ite_or

-- A literal's `OfNat.ofNat` is the head of every literal, so the rewrites that
-- turn literals into `ofNat` are tried at every step: that is their purpose.
set_option warning.simp.varHead false in
attribute [wado_step] i32_lit u32_lit u64_lit i32_add i32_sub i32_mul i32_lt i32_le i32_beq u32_add u32_mul u32_sub
  u32_le u64_add u64_mul cast_u64_i32 cast_i32_u64 cast_i32_u32 cast_i32_u8 cast_i32_u16 cast_u32_u64 cast_u32_i32
  cast_u64_u32 pure_bind bind_assoc decide_true decide_false decide_eq_true decide_eq_false Bool.not_true Bool.not_false Bool.false_eq_true
  Bool.true_and Bool.and_true Bool.false_and Bool.and_false Bool.true_or Bool.or_true Bool.false_or Bool.or_false
  ge_iff_le gt_iff_lt Nat.not_lt Nat.not_le

end Wado

/-- Run a translation by rewriting with the `wado_step` set and the lemmas
given, deciding each `if` whose condition it reduces; `omega` proves the
range of each value an operation needs. -/
syntax (name := wadoStep) "wado_step" (" [" Lean.Parser.Tactic.simpLemma,* "]")? (Lean.Parser.Tactic.location)? :
  tactic

macro_rules
  | `(tactic| wado_step $[$loc]?) => `(tactic| simp (disch := omega) only [wado_step, ↓reduceIte] $[$loc]?)
  | `(tactic| wado_step [$ls,*] $[$loc]?) =>
    `(tactic| simp (disch := omega) only [wado_step, ↓reduceIte, $ls,*] $[$loc]?)
