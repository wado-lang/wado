import Zlib.Resume

/-!
# What the spec's steps keep, its runs keep

The spec's decoder reads and writes its state in six steps: `bitsLeft`, `bit`,
`emit`, `copyBack`, a move of the position alone, and a stored block's `copy`.
Every other step composes them with `pure` and `throw` by `bind` and branches.
So a property that `bind` keeps, and that `pure`, `throw` and each of the six
have, holds of every run of the blocks: `Closed P` collects the cases, and
`Closed.blocks` proves the rest.
-/

namespace Zlib.Steps

open Zlib.Extend (storedHead copy stored_eq)

/-- `P` holds of `pure`, `throw` and the steps that read or write the state,
and `bind` keeps it. -/
structure Closed (P : {α : Type} → Dec α → Prop) : Prop where
  bind {α β : Type} {m : Dec α} {f : α → Dec β} : P m → (∀ a, P (f a)) → P (m >>= f)
  pure {α : Type} (a : α) : P (pure a : Dec α)
  throw {α : Type} (err : Error) : P (throw err : Dec α)
  pos (g : Nat → Nat) : P (modify fun s : State => { s with pos := g s.pos })
  bitsLeft : P bitsLeft
  bit : P bit
  emit (b : UInt8) : P (emit b)
  copyBack (dist len : Nat) : P (copyBack dist len)
  copy (len : Nat) : P (copy len)

namespace Closed

variable {P : {α : Type} → Dec α → Prop} (h : Closed P)

theorem ite {α : Type} {c : Prop} [Decidable c] {m n : Dec α} (h1 : P m) (h2 : P n) :
    P (if c then m else n) := by
  by_cases hc : c
  · simp only [hc, ↓reduceIte]; exact h1
  · simp only [hc, ↓reduceIte]; exact h2

theorem dite {α : Type} {c : Prop} [Decidable c] {m : c → Dec α} {n : ¬c → Dec α} (h1 : ∀ hc, P (m hc))
    (h2 : ∀ hc, P (n hc)) : P (dite c m n) := by
  by_cases hc : c
  · simp only [hc, ↓reduceDIte]; exact h1 hc
  · simp only [hc, ↓reduceDIte]; exact h2 hc

include h

theorem bits : ∀ n, P (bits n)
  | 0 => h.pure 0
  | n + 1 => h.bind h.bit fun _ => h.bind (bits n) fun _ => h.pure _

/-- Proves `P` of a step by walking binds and branches down to the steps
`h` proves it of. -/
scoped macro "steps " h:term : tactic => `(tactic| repeat' first
  | with_reducible exact ($h).pure _
  | with_reducible exact ($h).throw _
  | with_reducible exact ($h).pos _
  | with_reducible exact ($h).bitsLeft
  | with_reducible exact ($h).bit
  | with_reducible exact ($h).emit _
  | with_reducible exact ($h).copyBack _ _
  | with_reducible exact ($h).bits _
  | with_reducible exact ($h).decode _
  | with_reducible exact ($h).value _
  | with_reducible exact ($h).check _ _
  | with_reducible exact ($h).stored
  | with_reducible exact ($h).dynamicTables
  | with_reducible refine ($h).bind ?_ fun _ => ?_
  | with_reducible refine Closed.ite ?_ ?_
  | with_reducible refine Closed.dite (fun _ => ?_) fun _ => ?_
  | split
  | dsimp only)

theorem go (hf : Huffman) (len code first index : Nat) : P (Huffman.decode.go hf len code first index) := by
  induction hk : maxBits + 1 - len generalizing len code first index with
  | zero =>
    rw [Huffman.decode.go]
    simp only [show ¬ len ≤ maxBits by omega, ↓reduceIte]
    exact h.throw _
  | succ k ih =>
    rw [Huffman.decode.go]
    simp only [show len ≤ maxBits by omega, ↓reduceIte]
    refine h.bind h.bit fun _ => ?_
    steps h
    exact ih _ _ _ _ (by omega)

theorem decode (hf : Huffman) : P hf.decode := h.go hf 1 0 0 0

theorem value (r : Row) : P r.value := by unfold Row.value; steps h

theorem check (hf : Huffman) (b : Bool) : P (hf.check b) := by unfold Huffman.check; steps h

theorem forIn {α : Type} (l : List Nat) (init : α) (f : Nat → α → Dec (ForInStep α)) (hf : ∀ a b, P (f a b)) :
    P (forIn l init f) := by
  induction l generalizing init with
  | nil => exact h.pure init
  | cons a as ih =>
    rw [List.forIn_cons]
    refine h.bind (hf a init) fun r => ?_
    split
    · exact h.pure _
    · exact ih _

theorem range {α : Type} (r : Std.Legacy.Range) (init : α) (f : Nat → α → Dec (ForInStep α))
    (hf : ∀ a b, P (f a b)) : P (ForIn.forIn r init f) := by
  rw [Std.Legacy.Range.forIn_eq_forIn_range']
  exact h.forIn _ init f hf

theorem stored : P Zlib.stored := by
  rw [stored_eq]
  refine h.bind ?_ h.copy
  unfold storedHead
  refine h.bind (h.pos fun p => (p + 7) / 8 * 8) fun _ => ?_
  steps h

theorem codes (lit dist : Huffman) : ∀ n, P (codes lit dist n)
  | 0 => by unfold Zlib.codes; exact h.throw _
  | n + 1 => by
    unfold Zlib.codes
    steps h
    all_goals exact codes lit dist n

theorem readLengths (cl : Huffman) (total : Nat) : ∀ n acc, P (readLengths cl total n acc)
  | 0, _ => by unfold Zlib.readLengths; exact h.throw _
  | n + 1, acc => by
    unfold Zlib.readLengths
    steps h
    all_goals exact readLengths cl total n _

theorem dynamicTables : P dynamicTables := by
  unfold Zlib.dynamicTables
  steps h
  all_goals first
    | exact h.range _ _ _ fun _ _ => by steps h
    | exact h.readLengths _ _ _ _

theorem blocks : ∀ n, P (blocks n)
  | 0 => by unfold Zlib.blocks; exact h.throw _
  | n + 1 => by
    unfold Zlib.blocks
    steps h
    all_goals first
      | exact h.codes _ _ _
      | exact blocks n

theorem rest : P Zlib.Resume.rest := h.bind h.bitsLeft fun _ => h.blocks _

theorem symbol (lit dist : Huffman) : P (Zlib.Resume.symbol lit dist) := by
  unfold Zlib.Resume.symbol; steps h

theorem codesRest (lit dist : Huffman) : P (Zlib.Resume.codesRest lit dist) :=
  h.bind h.bitsLeft fun _ => h.codes _ _ _

theorem body : ∀ bt, P (Zlib.Resume.body bt)
  | 0 => h.stored
  | 1 => h.codesRest _ _
  | 2 => h.bind h.dynamicTables fun _ => h.codesRest _ _
  | _ + 3 => h.throw _

end Closed

end Zlib.Steps
