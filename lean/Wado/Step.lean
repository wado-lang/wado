import Wado.Lemmas
import Wado.StepAttr

/-!
# `wado_step`: running a translation by rewriting

A translated function is a chain of binds over integer operations and `if`s.
Where every value is a literal or an `Int32.ofNat` in range, each operation
rewrites to its result, each decided `if` to its branch, and each `pure` into
the bind after it. `wado_step` does that in one `simp`, handing every
comparison of naturals to `omega`. A function the translation calls is unfolded
by naming it, or skipped by a lemma of the form `f x = pure (g x)` tagged
`wado_step` where it is proved.

`omega` sees the hypotheses of the goal, never the condition of an `if` it is
inside: that stays `decide p = true`, which `omega` does not read. `simp`
caches what it proves of a term and reuses it wherever the term recurs, in
another branch too, so a proof that used one branch's condition would escape
it. Where an operation's range depends on a branch, split the goal first
(`obtain h | h : p ∨ ¬p`), so the condition is a hypothesis of each case.
-/

namespace Wado

/-- `a && b`, as the translation short-circuits it. -/
theorem ite_and (a b : Bool) : (if a = true then b else false) = (a && b) := by
  cases a <;> rfl

/-- `a || b`, as the translation short-circuits it. -/
theorem ite_or (a b : Bool) : (if a = true then true else b) = (a || b) := by
  cases a <;> rfl

/-- A decision between two values, once each branch is one. -/
theorem ite_pure {m : Type → Type} [Monad m] {α : Type} (c : Prop) [Decidable c] (a b : α) :
    (if c then pure a else pure b : m α) = pure (if c then a else b) := by
  split <;> rfl

/-! A byte compares as the natural it holds, which `omega` reads. -/

theorem u8_lt (x y : UInt8) : (x < y) = (x.toNat < y.toNat) := propext UInt8.lt_iff_toNat_lt
theorem u8_le (x y : UInt8) : (x ≤ y) = (x.toNat ≤ y.toNat) := propext UInt8.le_iff_toNat_le
theorem u8_beq (x y : UInt8) : (x == y) = decide (x.toNat = y.toNat) := by
  simp only [UInt8.toNat_inj]; rfl

theorem u32_lt_ofNat (c : UInt32) (n : Nat) (hn : n < 2 ^ 32) : (c < UInt32.ofNat n) = (c.toNat < n) := by
  rw [propext UInt32.lt_iff_toNat_lt, UInt32.toNat_ofNat', Nat.mod_eq_of_lt hn]

theorem cast_u32_self (c : UInt32) : (Wado.cast c : UInt32) = c := by
  apply UInt32.toNat_inj.mp
  have := c.toNat_lt
  simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.ofInt]
  omega

/-! `-1`, which a translation returns as "none", against a value in range. -/

theorem m1_toInt : (-Int32.ofNat 1).toInt = -1 := by decide

theorem i32_m1_le (k : Nat) (hk : k < 2 ^ 31) : (-Int32.ofNat 1 ≤ Int32.ofNat k) = True :=
  eq_true (by rw [Int32.le_iff_toInt_le, m1_toInt, Int32.toInt_ofNat_of_lt hk]; omega)

theorem i32_le_m1 (k : Nat) (hk : k < 2 ^ 31) : (Int32.ofNat k ≤ -Int32.ofNat 1) = False :=
  eq_false (by rw [Int32.le_iff_toInt_le, m1_toInt, Int32.toInt_ofNat_of_lt hk]; omega)

theorem i32_m1_beq (k : Nat) (hk : k < 2 ^ 31) : (-Int32.ofNat 1 == Int32.ofNat k) = false := by
  rw [beq_eq_false_iff_ne]
  intro h
  have := congrArg Int32.toInt h
  rw [m1_toInt, Int32.toInt_ofNat_of_lt hk] at this
  omega

attribute [wado_step] ite_and ite_or ite_pure u8_lt u8_le u8_beq bne UInt8.reduceToNat i32_m1_le i32_le_m1 i32_m1_beq
  u32_lt_ofNat cast_u32_self Bool.not_not Nat.sub_zero Nat.zero_add Nat.add_zero Array.size_replicate Array.size_set! Nat.max_eq_left Nat.max_eq_right Nat.min_eq_left
  Nat.min_eq_right

-- A literal's `OfNat.ofNat` is the head of every literal, so the rewrites that
-- turn literals into `ofNat` are tried at every step: that is their purpose.
set_option warning.simp.varHead false in
attribute [wado_step] i32_lit u32_lit u64_lit i32_add i32_sub i32_mul i32_lt i32_le i32_beq u32_add u32_mul u32_sub
  u32_le u64_add u64_mul cast_u64_i32 cast_i32_u64 cast_i32_u32 cast_i32_u8 cast_i32_u16 cast_u32_u64 cast_u32_i32
  cast_u64_u32 pure_bind bind_assoc decide_true decide_false decide_eq_true decide_eq_false Bool.not_true Bool.not_false Bool.false_eq_true
  Bool.true_and Bool.and_true Bool.false_and Bool.and_false Bool.true_or Bool.or_true Bool.false_or Bool.or_false
  ge_iff_le gt_iff_lt Nat.not_lt Nat.not_le

end Wado

namespace Wado.Step

open Lean Meta Simp

/-- A proof of `p` by `omega` from the hypotheses in scope, or none. -/
def omegaProof? (p : Expr) : MetaM (Option Expr) := do
  let s ← saveState
  try
    let g ← mkFreshExprMVar p
    let some g' ← g.mvarId!.falseOrByContra | return none
    g'.withContext do
      let type ← g'.getType
      let pf ← mkFreshExprSyntheticOpaqueMVar type
      Elab.Tactic.Omega.omega ((← getPropHyps).map mkFVar).toList pf.mvarId!
      -- As the `omega` tactic does: its proofs are large, so a theorem of
      -- their own keeps them out of the term `simp` builds.
      g'.assign (← mkAuxTheorem type (← instantiateMVars pf) (zetaDelta := true))
    return some (← instantiateMVars g)
  catch _ =>
    s.restore
    return none

/-- A comparison of naturals `omega` decides, as `True` or `False`. `simp`'s own
discharger reaches it through the side conditions it simplifies, so no
discharger is named: one named turns off `simp`'s cache, and `simp` then walks
each branch of an `if` once per path to it, exponentially many where a join
point is inlined into both branches. -/
def decideNat : Simproc := fun e => do
  if let some h ← omegaProof? e then
    return .done { expr := mkConst ``True, proof? := some (← mkAppM ``eq_true #[h]) }
  if let some h ← omegaProof? (mkNot e) then
    return .done { expr := mkConst ``False, proof? := some (← mkAppM ``eq_false #[h]) }
  return .continue

simproc [wado_step] decideNatLt ((_ : Nat) < _) := decideNat
simproc [wado_step] decideNatLe ((_ : Nat) ≤ _) := decideNat
simproc [wado_step] decideNatEq ((_ : Nat) = _) := decideNat

end Wado.Step

/-- Run a translation by rewriting with the `wado_step` set and the lemmas
given, deciding each `if` whose condition it reduces; `omega` proves the
range of each value an operation needs. -/
syntax (name := wadoStep) "wado_step"
  (" [" (Lean.Parser.Tactic.simpStar <|> Lean.Parser.Tactic.simpErase <|> Lean.Parser.Tactic.simpLemma),* "]")?
  (Lean.Parser.Tactic.location)? : tactic

namespace Wado.Step

open Lean Meta Elab Tactic

private def isIte (e : Expr) : Bool := e.isAppOfArity ``ite 5 || e.isAppOfArity ``dite 5

/-- The condition of an `if` in `e` that holds no `if` and no bound variable,
as the proposition a case split names: `p` for `decide p = true`. -/
def atomCond? (e : Expr) : Option Expr := do
  let s ← e.find? fun s => isIte s && !(s.getArg! 1).hasLooseBVars && ((s.getArg! 1).find? isIte).isNone
  let c := s.getArg! 1
  if c.isAppOfArity ``Eq 3 && (c.getArg! 1).isAppOfArity ``decide 2 && (c.getArg! 2).isConstOf ``Bool.true then
    return (c.getArg! 1).getArg! 0
  return c

/-- Split the goal on the condition `atomCond?` finds in it. -/
elab "wado_split" : tactic => do
  let some c := atomCond? (← instantiateMVars (← getMainTarget)) | throwError "wado_split: no condition"
  evalTactic (← `(tactic| by_cases $(mkIdent `hc) : $(← Term.exprToSyntax c)))

end Wado.Step

/-- `wado_step`, then a case split on each condition it leaves undecided, each
case run again with the condition as a hypothesis. -/
syntax (name := wadoCases) "wado_cases"
  (" [" (Lean.Parser.Tactic.simpStar <|> Lean.Parser.Tactic.simpErase <|> Lean.Parser.Tactic.simpLemma),* "]")? :
  tactic

macro_rules
  | `(tactic| wado_cases) => `(tactic| (try wado_step) <;> repeat' (wado_split <;> wado_step [*]))
  | `(tactic| wado_cases [$ls,*]) =>
    `(tactic| (try wado_step [$ls,*]) <;> repeat' (wado_split <;> wado_step [*, $ls,*]))

macro_rules
  | `(tactic| wado_step $[$loc]?) => `(tactic| simp only [wado_step, ↓reduceIte] $[$loc]?)
  | `(tactic| wado_step [$ls,*] $[$loc]?) => `(tactic| simp only [wado_step, ↓reduceIte, $ls,*] $[$loc]?)
