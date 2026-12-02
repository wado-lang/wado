/-!
# What `wado lean` output stands on

`wado lean` translates Wado functions into Lean definitions that import this
module. It holds the meaning of every operation the translation does not spell
out in Lean: the monad a translated function runs in, the integer operators
whose Wasm meaning differs from Lean's, `as` between integers, and the
`core:builtin` functions a translated body calls. Each definition quotes the
sentence of `docs/spec-expressions.md` it follows.
-/

namespace Wado

/-- Why a translated function stopped without a result. -/
inductive Trap where
  /-- "An integer `/` or `%` whose divisor is zero traps." -/
  | divideByZero
  /-- "A signed `MIN / -1` traps, as `div_s` does." -/
  | overflow
  /-- An array index outside the array, as Wasm's `array.get` traps. -/
  | outOfBounds
  /-- An `assert`, or a `contract` clause, whose condition is false. -/
  | assertFailed
  /-- A loop ran more iterations than the fuel the caller gave. -/
  | outOfFuel
  deriving Repr, DecidableEq

/-- A translated function reads the fuel each of its loops may spend, and
either returns or traps. The fuel stands in for termination: a loop that has
not left after that many iterations traps with `outOfFuel`, so every
translation is a total Lean function a proof can unfold. -/
abbrev M := ReaderT Nat (Except Trap)

/-- How many iterations a loop may run. -/
def fuel : M Nat := read

/-- Run `f` with `n` as the fuel of every loop it enters. -/
def run (n : Nat) (f : M α) : Except Trap α := f n

/-! ## Loops -/

/-- How one pass of a loop body ends, with the locals it carries to the next
pass or past the loop. -/
inductive Step (σ : Type) where
  /-- The pass ran to its end, or to a `continue`. -/
  | next (s : σ)
  /-- The body left the loop: `exit` 0 for a `break` of this loop, and each
  other number for one jump further out, which the code after the loop takes. -/
  | done (exit : Nat) (s : σ)

/-- `body` run from `s` until it leaves, each pass spending one of `n`. A
structural recursion on the fuel, so a proof about a loop is an induction. -/
def loopN (body : σ → M (Step σ)) : Nat → σ → M (Nat × σ)
  | 0, _ => throw .outOfFuel
  | n + 1, s => do
    match ← body s with
    | .next s => loopN body n s
    | .done exit s => pure (exit, s)

/-- A Wado `loop` over the locals `s` its body writes: the exit it took and
their final values. -/
def loop (s : σ) (body : σ → M (Step σ)) : M (Nat × σ) := do
  loopN body (← fuel) s

/-! ## Integers -/

/-- A fixed-width integer, as the value it denotes. -/
class WInt (α : Type) where
  /-- The integer the bits mean: signed for `iN`, unsigned for `uN`. -/
  toInt : α → Int
  /-- The integer modulo the width, as two's complement. -/
  ofInt : Int → α

instance : WInt UInt8 := ⟨fun x => x.toNat, fun i => UInt8.ofInt i⟩
instance : WInt UInt16 := ⟨fun x => x.toNat, fun i => UInt16.ofInt i⟩
instance : WInt UInt32 := ⟨fun x => x.toNat, fun i => UInt32.ofInt i⟩
instance : WInt UInt64 := ⟨fun x => x.toNat, fun i => UInt64.ofInt i⟩
instance : WInt Int8 := ⟨Int8.toInt, Int8.ofInt⟩
instance : WInt Int16 := ⟨Int16.toInt, Int16.ofInt⟩
instance : WInt Int32 := ⟨Int32.toInt, Int32.ofInt⟩
instance : WInt Int64 := ⟨Int64.toInt, Int64.ofInt⟩

/-- `x as T` between integers: the value of `x` taken modulo `T`'s width, as
Rust's `as` truncates, zero-extends an unsigned source and sign-extends a
signed one. -/
def cast [WInt α] [WInt β] (x : α) : β := WInt.ofInt (WInt.toInt x)

/-- `b as T` for an integer `T`: 1 for `true`, 0 for `false`. -/
def ofBool [WInt β] (b : Bool) : β := WInt.ofInt (if b then 1 else 0)

/-- The integer operators Lean's do not give the Wasm meaning of. "An
arithmetic operator behaves as the Wasm instruction for it does." -/
class WDiv (α : Type) where
  div : α → α → M α
  rem : α → α → M α

/-- Unsigned `/` and `%`: "An integer `/` or `%` whose divisor is zero traps."
Otherwise Lean's quotient and remainder are `div_u`'s and `rem_u`'s. -/
@[reducible] def unsignedDiv [Div α] [Mod α] [BEq α] [OfNat α 0] : WDiv α where
  div a b := if b == 0 then throw .divideByZero else pure (a / b)
  rem a b := if b == 0 then throw .divideByZero else pure (a % b)

instance : WDiv UInt8 := unsignedDiv
instance : WDiv UInt16 := unsignedDiv
instance : WDiv UInt32 := unsignedDiv
instance : WDiv UInt64 := unsignedDiv

/-- Signed `/` and `%`. Lean's `/` and `%` on `IntN` truncate toward zero, as
`div_s` and `rem_s` do. "A signed `MIN / -1` traps, as `div_s` does, because
the quotient is one past `MAX`. A signed `MIN % -1` is 0, as `rem_s` gives." -/
@[reducible] def signedDiv [Div α] [Mod α] [BEq α] [OfNat α 0] [Neg α] [OfNat α 1] (min : α) : WDiv α where
  div a b :=
    if b == 0 then throw .divideByZero
    else if a == min && b == -1 then throw .overflow
    else pure (a / b)
  rem a b :=
    if b == 0 then throw .divideByZero
    else if b == -1 then pure 0
    else pure (a % b)

instance : WDiv Int8 := signedDiv Int8.minValue
instance : WDiv Int16 := signedDiv Int16.minValue
instance : WDiv Int32 := signedDiv Int32.minValue
instance : WDiv Int64 := signedDiv Int64.minValue

/-! `+`, `-`, `*`, unary `-`, the bitwise operators and the shifts are Lean's
own. "Integer `+`, `-` and `*` wrap in two's complement at every width", as
Lean's do on `UIntN` and `IntN`. "The amount is taken modulo the operand's bit
width at every width", as Lean's `<<<` and `>>>` take it, and "`>>` is
arithmetic on a signed integer and logical on an unsigned one", as Lean's
`>>>` is on `IntN` and `UIntN`. -/

/-! ## `core:builtin` -/

/-- `builtin::array_get_value(&a, i)`: element `i`, trapping outside the
array as Wasm's `array.get` does. -/
def arrayGet (a : Array α) (i : Int32) : M α :=
  match a[i.toInt.toNat]? with
  | some x => if i < 0 then throw .outOfBounds else pure x
  | none => throw .outOfBounds

/-- `builtin::array_len(&a)`. -/
def arrayLen (a : Array α) : Int32 := Int32.ofNat a.size

/-- `builtin::array_new::<T>(n)`: `n` elements of `T`'s default, as Wasm's
`array.new_default` makes them. Wasm reads the length unsigned, so a negative
one asks for more than any host gives. -/
def arrayNew [Inhabited α] (n : Int32) : M (Array α) :=
  if n < 0 then throw .outOfBounds else pure (Array.replicate n.toInt.toNat default)

/-- `builtin::array_set(&mut a, i, v)`: `a` with element `i` replaced, trapping
outside the array as Wasm's `array.set` does. -/
def arraySet (a : Array α) (i : Int32) (v : α) : M (Array α) :=
  if 0 ≤ i ∧ i.toInt.toNat < a.size then pure (a.set! i.toInt.toNat v) else throw .outOfBounds

/-- `builtin::array_fill(&mut a, offset, v, n)`: `a` with elements `offset` to
`offset + n` replaced, trapping where that range leaves the array as Wasm's
`array.fill` does. -/
def arrayFill (a : Array α) (offset : Int32) (v : α) (n : Int32) : M (Array α) :=
  let start := offset.toInt
  let stop := start + n.toInt
  if 0 ≤ start ∧ 0 ≤ n.toInt ∧ stop ≤ a.size then
    pure ((List.range n.toInt.toNat).foldl (fun acc k => acc.set! (start.toNat + k) v) a)
  else throw .outOfBounds

end Wado
