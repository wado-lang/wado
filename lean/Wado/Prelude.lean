/-!
# What `wado lean` output stands on

`wado lean` translates Wado functions into Lean definitions that import this
module. It holds the meaning of every operation the translation does not spell
out in Lean: the monad a translated function runs in, the integer operators
whose Wasm meaning differs from Lean's, `as` between integers, linear memory,
`Shared` cells, and the `core:builtin` functions a translated body calls. Each
definition follows `docs/spec-expressions.md`, quoting the sentence, or the
Wasm instruction it names.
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
  /-- A read of an array slot of a GC reference that nothing was written to.
  Wasm reads it as null and traps where the null is first used; the model traps
  at the read, so a proof that nothing traps covers both. -/
  | nullReference
  /-- An `assert`, or a `contract` clause, whose condition is false. -/
  | assertFailed
  /-- A call to `panic`. -/
  | panic
  /-- A read of a byte the program has not written, or wrote in a block it
  has given back since. Wasm reads whatever the memory last held; the model
  traps, so a proof that nothing traps covers what the allocator left there. -/
  | uninitialized
  /-- A loop ran more iterations than the fuel the caller gave. -/
  | outOfFuel
  /-- A path the compiler proved unreachable was reached: the payload of a
  case the value does not hold, or a call to `unreachable()`. -/
  | unreachable
  deriving Repr, DecidableEq

/-- The Wasm page size, the unit `memory.size` and `memory.grow` count in. -/
def pageSize : Nat := 65536

/-- The pages a 32-bit memory can hold. -/
def maxPages : Nat := 65536

/-- Wasm linear memory, the bytes from address 0, and the values of the
mutable globals. -/
structure Mem where
  bytes : ByteArray
  /-- 1 at each byte the program wrote and has not given back since; 0
  elsewhere, as at a byte only the allocator wrote. A block handed out or
  given back is the bytes asked for, so a byte the program wrote in the slack
  an allocator rounds a block up by stays 1. -/
  written : ByteArray
  /-- Each block `realloc` handed out and not given back: its address and the
  bytes asked for. -/
  blocks : List (Nat × Nat)
  /-- Each mutable global written, by its name. -/
  globals : List (String × Int)
  /-- What each `Shared<T>` cell holds, by the order `Shared::new` made them. -/
  cells : Array Int

/-- The memory a Wado module starts with: one page of zeros, holding the start
of the heap, and no cell. -/
instance : Inhabited Mem :=
  ⟨⟨ByteArray.mk (Array.replicate pageSize 0), ByteArray.mk (Array.replicate pageSize 0), [], [], #[]⟩⟩

/-- A translated function reads the fuel each of its loops may spend, reads
and writes linear memory, and either returns or traps. The fuel stands in for
termination: a loop that has not left after that many iterations traps with
`outOfFuel`, so every translation is a total Lean function a proof can
unfold. -/
abbrev M := StateT Mem (ReaderT Nat (Except Trap))

/-- How many iterations a loop may run. -/
def fuel : M Nat := read

/-- Run `f` from the memory a module starts with, with `n` as the fuel of every loop it enters. -/
def run (n : Nat) (f : M α) : Except Trap α := (f.run' default) n

/-- The fuel a test block runs on: more iterations than a test's loop runs
under `wado test`'s timeout. -/
def testFuel : Nat := 2 ^ 32

/-- Whether `f`, a test block that `wado lean --tests` translated, runs to its
end, as one must that `wado test` passes. -/
def passes (f : M Unit) : Bool :=
  match run testFuel f with
  | .ok () => true
  | .error _ => false

/-- Whether `f`, an `#[expect_trap]` test block, traps. Running out of fuel is
the model's, not a trap Wasm takes. The model may trap where Wasm does not, at
an `uninitialized` read say, so this holds where Wasm traps and does not show
that it does. -/
def traps (f : M Unit) : Bool :=
  match run testFuel f with
  | .ok () => false
  | .error t => t != .outOfFuel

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

/-! ## Bits

A type whose every bit pattern of its width is a value, as `AnyBits` is: what
linear memory holds, read and written little-endian. -/

/-- A Wasm `v128`, and every SIMD newtype over it (`i32x4`, `i16x8`, …). -/
structure V128 where
  bits : BitVec 128
  deriving Inhabited, BEq

class Bits (α : Type) where
  /-- Bytes in linear memory. -/
  width : Nat
  toNat : α → Nat
  /-- The value of the low `8 * width` bits of a number. -/
  ofNat : Nat → α

instance : Bits UInt8 := ⟨1, UInt8.toNat, UInt8.ofNat⟩
instance : Bits UInt16 := ⟨2, UInt16.toNat, UInt16.ofNat⟩
instance : Bits UInt32 := ⟨4, UInt32.toNat, UInt32.ofNat⟩
instance : Bits UInt64 := ⟨8, UInt64.toNat, UInt64.ofNat⟩
instance : Bits Int8 := ⟨1, fun x => x.toBitVec.toNat, fun n => Int8.ofBitVec (BitVec.ofNat 8 n)⟩
instance : Bits Int16 := ⟨2, fun x => x.toBitVec.toNat, fun n => Int16.ofBitVec (BitVec.ofNat 16 n)⟩
instance : Bits Int32 := ⟨4, fun x => x.toBitVec.toNat, fun n => Int32.ofBitVec (BitVec.ofNat 32 n)⟩
instance : Bits Int64 := ⟨8, fun x => x.toBitVec.toNat, fun n => Int64.ofBitVec (BitVec.ofNat 64 n)⟩
instance : Bits V128 := ⟨16, fun x => x.bits.toNat, fun n => ⟨BitVec.ofNat 128 n⟩⟩

/-- An `i32` read as an address: Wasm reads it unsigned. -/
def address (a : Int32) : Nat := a.toBitVec.toNat

/-! ## SIMD lanes

`v128` lane `i` of width `w` is bits `w * i` to `w * (i + 1)`, as the Wasm
SIMD proposal numbers lanes from the least significant. -/

namespace V128

def lane (w : Nat) (v : V128) (i : Nat) : Nat := (v.bits.toNat >>> (w * i)) % 2 ^ w

/-- Lane `i` of width `w`, as a signed number. -/
def slane (w : Nat) (v : V128) (i : Nat) : Int :=
  let x := v.lane w i
  if x < 2 ^ (w - 1) then x else (x : Int) - 2 ^ w

/-- The vector whose lane `i` of width `w` is `f i`, each taken modulo `2 ^ w`. -/
def ofLanes (w : Nat) (f : Nat → Int) : V128 :=
  ⟨BitVec.ofNat 128 ((List.range (128 / w)).foldl
    (fun acc i => acc + (f i % 2 ^ w).toNat * 2 ^ (w * i)) 0)⟩

end V128

/-! ## Array slots -/

/-- What an array of `β` holds in each slot, `σ`. A slot of a GC reference is
an `Option`: Wasm's `array.new_default` leaves it null. -/
class Slot (σ : Type) (β : outParam Type) where
  read : σ → M β
  write : β → σ

instance (priority := low) : Slot α α := ⟨pure, id⟩

instance : Slot (Option α) α where
  read
    | some x => pure x
    | none => throw .nullReference
  write := some

/-! ## `core:builtin`

`builtin::f::<T, U>(args…)` is `Wado.Builtin.f (α := T) (β := U) args…`, the
type parameters `core:builtin` declares implicit here and named `α`, `β` in
its order, so a call that spells none lets Lean infer them. One that takes its
first argument `&mut` answers what it leaves there. -/

namespace Builtin

open V128 in
section

/-- `builtin::array_get_value(&a, i)`: element `i`, trapping outside the
array as Wasm's `array.get` does. -/
def array_get_value {α β : Type} [Slot α β] (a : Array α) (i : Int32) : M β :=
  match a[i.toInt.toNat]? with
  | some x => if i < 0 then throw .outOfBounds else Slot.read x
  | none => throw .outOfBounds

/-- `builtin::array_get_ref(&a, i)`: a `&` to element `i`, which a translation
writes as the element's value. -/
abbrev array_get_ref {α β : Type} [Slot α β] (a : Array α) (i : Int32) : M β :=
  array_get_value a i

def array_len {α : Type} (a : Array α) : M Int32 := pure (Int32.ofNat a.size)

/-- `builtin::array_new::<T>(n)`: `n` elements of `T`'s default, as Wasm's
`array.new_default` makes them. Wasm reads the length unsigned, so a negative
one asks for more than any host gives. -/
def array_new {α : Type} [Inhabited α] (n : Int32) : M (Array α) :=
  if n < 0 then throw .outOfBounds else pure (Array.replicate n.toInt.toNat default)

/-- `builtin::array_set(&mut a, i, v)`: `a` with element `i` replaced, trapping
outside the array as Wasm's `array.set` does. -/
def array_set {α β : Type} [Slot α β] (a : Array α) (i : Int32) (v : β) : M (Array α) :=
  if 0 ≤ i ∧ i.toInt.toNat < a.size then pure (a.set! i.toInt.toNat (Slot.write v))
  else throw .outOfBounds

/-- Whether `[at, at + n)` lies in an array of `size`: Wasm's bounds test for
`array.fill` and `array.copy`. -/
private def inside (size : Nat) (at_ n : Int32) : Bool :=
  0 ≤ at_.toInt && 0 ≤ n.toInt && at_.toInt + n.toInt ≤ size

/-- A whole array lies in itself, for a proof about filling all of one. -/
theorem inside_whole (n : Nat) (h : n < 2 ^ 31) : inside n 0 (Int32.ofNat n) = true := by
  simp [inside, Int32.toInt_ofNat_of_lt h]

/-- A range inside an array, for a proof about filling or copying part of one. -/
theorem inside_ofNat (size at_ n : Nat) (h : at_ + n ≤ size) (h31 : at_ + n < 2 ^ 31) :
    inside size (Int32.ofNat at_) (Int32.ofNat n) = true := by
  simp [inside, Int32.toInt_ofNat_of_lt (show at_ < 2 ^ 31 by omega),
    Int32.toInt_ofNat_of_lt (show n < 2 ^ 31 by omega)]
  omega

/-- `builtin::array_fill(&mut a, offset, v, n)`: `a` with elements `offset` to
`offset + n` replaced, trapping where that range leaves the array as Wasm's
`array.fill` does. -/
def array_fill {α β : Type} [Slot α β] (a : Array α) (offset : Int32) (v : β) (n : Int32) :
    M (Array α) :=
  if inside a.size offset n then
    pure ((List.range n.toInt.toNat).foldl
      (fun acc k => acc.set! (offset.toInt.toNat + k) (Slot.write v)) a)
  else throw .outOfBounds

/-- `builtin::array_copy(&mut dst, d, &src, s, n)`: `dst` with elements `d` to
`d + n` replaced by `src`'s from `s`, read before any is written, trapping as
Wasm's `array.copy` does where either range leaves its array. -/
def array_copy {α : Type} (dst : Array α) (d : Int32) (src : Array α) (s n : Int32) :
    M (Array α) :=
  if inside dst.size d n && inside src.size s n then
    pure ((List.range n.toInt.toNat).foldl
      (fun acc k => (src[s.toInt.toNat + k]?).elim acc (acc.set! (d.toInt.toNat + k))) dst)
  else throw .outOfBounds

/-- `builtin::array_move`: `array_copy` for elements that move. A moved-from
slot is never read again, so leaving it holding its value is the same. -/
def array_move {α : Type} (dst : Array α) (d : Int32) (src : Array α) (s n : Int32) :
    M (Array α) :=
  array_copy dst d src s n

/-- `builtin::select(c, a, b)`: both operands are evaluated, as Wasm's
`select` takes them. -/
def select {α : Type} (c : Bool) (a b : α) : M α := pure (if c then a else b)

def cold_path : M Unit := pure ()

/-- `builtin::i32_as_char(v)`: a `char` is its scalar value, which the caller
has checked `v` is. -/
def i32_as_char (v : Int32) : M UInt32 := pure v.toUInt32

/-! ### Linear memory -/

def size_of {α : Type} [Bits α] : M Int32 := pure (Int32.ofNat (Bits.width α))

/-- `[a, a + n)` marked written (1) or unwritten (0). -/
private def mark (flag : UInt8) (written : ByteArray) (a n : Nat) : ByteArray :=
  (List.range n).foldl (fun w k => w.set! (a + k) flag) written

/-- `[a, a + n)` marked unwritten, as far as memory reaches. -/
private def unwrite (a n : Nat) : M Unit :=
  modify fun mem => { mem with
    written := mark 0 mem.written a (min n (mem.bytes.size - min a mem.bytes.size)) }

/-- `builtin::realloc(old, old_size, align, new_size)`, as `alloc`, the
translation of the allocator the build selects, does it. A block given back
holds no byte written, so a read of it traps `uninitialized`; so does a read of
a byte of the block handed out, except the bytes the two sizes share, which
are as written as they were in `old`. A block given back is as many bytes as
were asked for when it was handed out, whatever `old_size` says: the allocator
may read its size from its own records. The allocator's loops spend the fuel
as any other loop does. -/
def realloc (alloc : Int32 → Int32 → Int32 → Int32 → M Int32)
    (old oldSize align newSize : Int32) : M Int32 := do
  let before ← get
  let given := if old == 0 then none else before.blocks.lookup (address old)
  let kept := (given.map fun size => min size (min (address oldSize) (address newSize))).getD 0
  let flags := before.written.extract (address old) (address old + kept)
  let block ← alloc old oldSize align newSize
  if let some size := given then
    modify fun mem => { mem with blocks := mem.blocks.filter (·.1 != address old) }
    unwrite (address old) size
  if newSize != 0 then
    modify fun mem => { mem with blocks := (address block, address newSize) :: mem.blocks }
    unwrite (address block) (address newSize)
    modify fun mem => { mem with written := flags.copySlice 0 mem.written (address block) kept }
  return block

/-- `builtin::heap_base()`: where the allocator's heap starts in a build that
calls no embedded Wasm asset. One that calls libm reserves its pages in front
of the heap; a translation never calls an asset, which has no body to
translate. -/
def heap_base : M Int32 := pure 0

/-- `builtin::memory_size()`, as Wasm's `memory.size`: the pages memory holds. -/
def memory_size : M Int32 := do
  return Int32.ofNat ((← get).bytes.size / pageSize)

/-- `builtin::memory_grow(n)`, as Wasm's `memory.grow`, which reads `n`
unsigned: `n` pages of zeros appended, and the pages memory held before, or -1
where it would pass `maxPages`. -/
def memory_grow (n : Int32) : M Int32 := do
  let mem ← get
  let pages := mem.bytes.size / pageSize
  if pages + address n > maxPages then return -1
  let added := address n * pageSize
  set { mem with
    bytes := mem.bytes ++ ByteArray.mk (Array.replicate added 0)
    written := mem.written ++ ByteArray.mk (Array.replicate added 0) }
  return Int32.ofNat pages

/-- Trap unless `[a, a + n)` lies in memory, as a Wasm access past its end
does. -/
private def inMemory (a n : Nat) : M Unit := do
  if a + n > (← get).bytes.size then throw .outOfBounds

/-- The `T` whose bytes start at `addr`, little-endian, written or not. -/
private def peek {α : Type} [Bits α] (addr : Int32) : M α := do
  let a := address addr
  inMemory a (Bits.width α)
  let mem ← get
  return Bits.ofNat ((List.range (Bits.width α)).foldr
    (fun k acc => acc * 256 + mem.bytes[a + k]!.toNat) 0)

/-- `v`'s bytes from `addr`, little-endian, leaving what is written as it
was. -/
private def poke {α : Type} [Bits α] (addr : Int32) (v : α) : M Unit := do
  let a := address addr
  inMemory a (Bits.width α)
  let n := Bits.toNat v
  modify fun mem => { mem with
    bytes := (List.range (Bits.width α)).foldl
      (fun bytes k => bytes.set! (a + k) (UInt8.ofNat (n / 256 ^ k))) mem.bytes }

/-- `builtin::load::<T>(addr)`: the `T` whose bytes start at `addr`,
little-endian. A byte `Mem.written` does not mark traps with `uninitialized`,
where Wasm reads whatever the memory last held. -/
def load {α : Type} [Bits α] (addr : Int32) : M α := do
  let v ← peek addr
  let mem ← get
  unless (List.range (Bits.width α)).all (fun k => mem.written[address addr + k]! == 1) do
    throw .uninitialized
  return v

/-- What `load` returns from memory that holds the bytes, written. A theorem
rather than an unfolding, so a proof needs none of `load`'s private helpers. -/
theorem load_ok {α : Type} [Bits α] (addr : Int32) (mem : Mem) (F : Nat)
    (hin : address addr + Bits.width α ≤ mem.bytes.size)
    (hw : ∀ k, k < Bits.width α → mem.written[address addr + k]! = 1) :
    load (α := α) addr mem F = .ok (Bits.ofNat ((List.range (Bits.width α)).foldr
      (fun k acc => acc * 256 + mem.bytes[address addr + k]!.toNat) 0), mem) := by
  have hwr : ((List.range (Bits.width α)).all fun k => mem.written[address addr + k]! == 1) = true := by
    simp only [List.all_eq_true, List.mem_range, beq_iff_eq]
    exact hw
  have hin' : ¬ address addr + Bits.width α > mem.bytes.size := by omega
  simp only [load, peek, inMemory, hin', hwr, bind, StateT.bind, ReaderT.bind, Except.bind, get,
    getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, ↓reduceIte]

/-- `builtin::store::<T>(addr, v)`: `v`'s bytes from `addr`, little-endian. -/
def store {α : Type} [Bits α] (addr : Int32) (v : α) : M Unit := do
  poke addr v
  modify fun mem => { mem with written := mark 1 mem.written (address addr) (Bits.width α) }

theorem get!_set! (b : ByteArray) (i j : Nat) (v : UInt8) :
    (b.set! i v)[j]! = if i = j ∧ i < b.size then v else b[j]! := by
  by_cases hj : j < b.size
  · rw [getElem!_pos (b.set! i v) j (by simpa using hj), getElem!_pos b j hj]
    rcases b with ⟨d⟩
    show (d.set! i v)[j]'(by simpa [ByteArray.size] using hj) = _
    simp only [Array.set!, Array.setIfInBounds]
    have hd : j < d.size := hj
    show _ = if i = j ∧ i < d.size then v else d[j]
    by_cases hi : i < d.size
    · simp only [hi, ↓reduceDIte, Array.getElem_set, and_true]
    · simp only [hi, ↓reduceDIte, and_false, ↓reduceIte]
  · rw [getElem!_neg (b.set! i v) j (by simpa using hj), getElem!_neg b j hj]
    split
    · omega
    · rfl

theorem foldl_set! (a : Nat) (f : Nat → UInt8) : ∀ n (b : ByteArray),
    ((List.range n).foldl (fun b k => b.set! (a + k) (f k)) b).size = b.size ∧
    ∀ j, ((List.range n).foldl (fun b k => b.set! (a + k) (f k)) b)[j]! =
      if a ≤ j ∧ j < a + n ∧ j < b.size then f (j - a) else b[j]!
  | 0, b => ⟨rfl, fun j => by simp only [List.range_zero, List.foldl_nil]; split <;> first | omega | rfl⟩
  | n + 1, b => by
    obtain ⟨hs, hg⟩ := foldl_set! a f n b
    rw [List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil, ByteArray.size_set!]
    refine ⟨hs, fun j => ?_⟩
    rw [get!_set!, hg, hs]
    by_cases h1 : a + n = j ∧ a + n < b.size
    · simp only [h1, and_self, ↓reduceIte, show a ≤ j ∧ j < a + (n + 1) ∧ j < b.size by omega,
        show j - a = n by omega]
    · simp only [h1, ↓reduceIte]
      by_cases h2 : a ≤ j ∧ j < a + n ∧ j < b.size
      · simp only [h2, and_self, ↓reduceIte, show a ≤ j ∧ j < a + (n + 1) ∧ j < b.size by omega]
      · simp only [h2, ↓reduceIte, show ¬ (a ≤ j ∧ j < a + (n + 1) ∧ j < b.size) by omega]

/-- What `store` leaves in memory: `v`'s bytes, written, and every other byte
as it was. A theorem rather than an unfolding, so a proof needs none of
`store`'s private helpers. -/
theorem store_ok {α : Type} [Bits α] (addr : Int32) (v : α) (mem : Mem) (F : Nat)
    (hin : address addr + Bits.width α ≤ mem.bytes.size)
    (hw : address addr + Bits.width α ≤ mem.written.size) :
    ∃ mem', store addr v mem F = .ok ((), mem') ∧
      mem'.bytes.size = mem.bytes.size ∧ mem'.written.size = mem.written.size ∧
      mem'.blocks = mem.blocks ∧ mem'.globals = mem.globals ∧ mem'.cells = mem.cells ∧
      ∀ j, if address addr ≤ j ∧ j < address addr + Bits.width α then
          mem'.bytes[j]! = UInt8.ofNat (Bits.toNat v / 256 ^ (j - address addr)) ∧ mem'.written[j]! = 1
        else mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  have hin' : ¬ address addr + Bits.width α > mem.bytes.size := by omega
  obtain ⟨hbs, hbg⟩ := foldl_set! (address addr) (fun k => UInt8.ofNat (Bits.toNat v / 256 ^ k))
    (Bits.width α) mem.bytes
  obtain ⟨hws, hwg⟩ := foldl_set! (address addr) (fun _ => 1) (Bits.width α) mem.written
  refine ⟨{ mem with
      bytes := (List.range (Bits.width α)).foldl
        (fun bytes k => bytes.set! (address addr + k) (UInt8.ofNat (Bits.toNat v / 256 ^ k))) mem.bytes
      written := mark 1 mem.written (address addr) (Bits.width α) }, ?_, hbs, hws, rfl, rfl, rfl, fun j => ?_⟩
  · simp only [store, poke, inMemory, hin', ↓reduceIte, bind, StateT.bind, ReaderT.bind, Except.bind, get,
      getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, modify, modifyGet,
      MonadStateOf.modifyGet, StateT.modifyGet]
  · simp only [mark, hbg, hwg]
    by_cases h : address addr ≤ j ∧ j < address addr + Bits.width α
    · simp only [h, and_self, ↓reduceIte, show j < mem.bytes.size by omega, show j < mem.written.size by omega]
    · simp only [h, ↓reduceIte, show ¬ (address addr ≤ j ∧ j < address addr + Bits.width α ∧ j < mem.bytes.size)
        by omega, show ¬ (address addr ≤ j ∧ j < address addr + Bits.width α ∧ j < mem.written.size) by omega,
        and_self]

def i32_load (addr : Int32) : M Int32 := load addr
def i32_store (addr : Int32) (v : Int32) : M Unit := store addr v
def i64_load (addr : Int32) : M Int64 := load addr
def i32_load8_u (addr : Int32) : M UInt8 := load addr
def i64_store (addr : Int32) (v : Int64) : M Unit := store addr v
def i32_store8 (addr : Int32) (v : UInt8) : M Unit := store addr v
def v128_load (addr : Int32) : M V128 := load addr
def v128_store (addr : Int32) (v : V128) : M Unit := store addr v

/-- `builtin::memory_copy(dst, src, n)`: as Wasm's `memory.copy`, the ranges
may overlap, and the bytes are read before any is written. A byte copied
unwritten stays unwritten: copying it reads nothing a program sees. -/
def memory_copy (dst src n : Int32) : M Unit := do
  inMemory (address dst) (address n)
  inMemory (address src) (address n)
  let copy (from_ : ByteArray) := from_.copySlice (address src) from_ (address dst) (address n)
  modify fun mem => { mem with bytes := copy mem.bytes, written := copy mem.written }

/-- `n` bytes of `src` from `s` over `dest` from `d`, both within their arrays. -/
theorem copySlice_get! (src dest : ByteArray) (s d n : Nat) (hs : n = 0 ∨ s + n ≤ src.size)
    (hd : d + n ≤ dest.size) :
    (src.copySlice s dest d n).size = dest.size ∧ ∀ j, (src.copySlice s dest d n)[j]! =
      if d ≤ j ∧ j < d + n then src[s + (j - d)]! else dest[j]! := by
  rcases src with ⟨a⟩
  rcases dest with ⟨b⟩
  simp only [ByteArray.size] at hs hd
  have hsz : (ByteArray.copySlice ⟨a⟩ s ⟨b⟩ d n).size = b.size := by
    simp only [ByteArray.copySlice, ByteArray.size, Array.size_append, Array.size_extract]
    omega
  refine ⟨hsz, fun j => ?_⟩
  by_cases hj : j < b.size
  · rw [getElem!_pos _ j (by rw [hsz]; exact hj)]
    have m1 : min d b.size = d := Nat.min_eq_left (by omega)
    have m2 : min (s + n) a.size - s = n := by omega
    have m3 : min n (a.size - s) = n := by omega
    simp only [ByteArray.copySlice, ByteArray.getElem_eq_getElem_data, Array.getElem_append, Array.size_append,
      Array.size_extract, Array.getElem_extract, m1, m2, m3, Nat.sub_zero, Nat.zero_add]
    by_cases h1 : j < d
    · simp only [h1, ↓reduceDIte, show j < d + n by omega, and_true, show ¬ d ≤ j by omega, ↓reduceIte]
      rw [getElem!_pos (⟨b⟩ : ByteArray) j hj]; rfl
    · by_cases h2 : j < d + n
      · simp only [h1, h2, ↓reduceDIte, show d ≤ j ∧ j < d + n by omega, and_self, ↓reduceIte]
        rw [getElem!_pos (⟨a⟩ : ByteArray) (s + (j - d)) (by show _ < a.size; omega)]
        rfl
      · simp only [h2, ↓reduceDIte, and_false, ↓reduceIte]
        rw [getElem!_pos (⟨b⟩ : ByteArray) j hj]
        show _ = b[j]
        congr 1; omega
  · rw [getElem!_neg _ j (by rw [hsz]; exact hj), getElem!_neg (⟨b⟩ : ByteArray) j hj]
    split
    · omega
    · rfl

/-- What `memory_copy` leaves in memory, within it: each byte of the
destination is the byte the source held before, written as it was. A theorem
rather than an unfolding, so a proof needs none of `memory_copy`'s private
helpers. -/
theorem memory_copy_ok (dst src n : Int32) (mem : Mem) (F : Nat)
    (hd : address dst + address n ≤ mem.bytes.size) (hs : address src + address n ≤ mem.bytes.size)
    (hwd : address dst + address n ≤ mem.written.size)
    (hws : address n = 0 ∨ address src + address n ≤ mem.written.size) :
    ∃ mem', memory_copy dst src n mem F = .ok ((), mem') ∧
      mem'.bytes.size = mem.bytes.size ∧ mem'.written.size = mem.written.size ∧
      mem'.blocks = mem.blocks ∧ mem'.globals = mem.globals ∧ mem'.cells = mem.cells ∧
      ∀ j, if address dst ≤ j ∧ j < address dst + address n then
          mem'.bytes[j]! = mem.bytes[address src + (j - address dst)]! ∧
            mem'.written[j]! = mem.written[address src + (j - address dst)]!
        else mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  obtain ⟨hbs, hbg⟩ := copySlice_get! mem.bytes mem.bytes _ _ _ (.inr hs) hd
  obtain ⟨hws', hwg⟩ := copySlice_get! mem.written mem.written _ _ _ hws hwd
  refine ⟨{ mem with
      bytes := mem.bytes.copySlice (address src) mem.bytes (address dst) (address n)
      written := mem.written.copySlice (address src) mem.written (address dst) (address n) },
    ?_, hbs, hws', rfl, rfl, rfl, fun j => ?_⟩
  · simp only [memory_copy, inMemory, show ¬ address dst + address n > mem.bytes.size by omega,
      show ¬ address src + address n > mem.bytes.size by omega, ↓reduceIte, bind, StateT.bind, ReaderT.bind,
      Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure,
      modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet]
  · rw [hbg, hwg]
    split <;> exact ⟨rfl, rfl⟩

theorem copySlice_zero (src dest : ByteArray) (s d : Nat) (hd : d ≤ dest.size) :
    src.copySlice s dest d 0 = dest := by
  rcases dest with ⟨a⟩
  have : d ≤ a.size := hd
  simp only [ByteArray.copySlice, Nat.add_zero, Nat.zero_min]
  congr 1
  rw [show src.data.extract s s = #[] by simp; omega, Array.append_empty, Array.extract_append_extract]
  simp [Nat.max_eq_right this]

theorem mark_get! (flag : UInt8) (w : ByteArray) (a n j : Nat) :
    (mark flag w a n).size = w.size ∧ (mark flag w a n)[j]! = if a ≤ j ∧ j < a + n ∧ j < w.size then flag else w[j]! :=
  ⟨(foldl_set! a (fun _ => flag) n w).1, (foldl_set! a (fun _ => flag) n w).2 j⟩

/-- What `realloc` leaves where `alloc` hands out a block in place of none: the
memory `alloc` left, the block recorded, and its bytes unwritten. -/
theorem realloc_fresh (alloc : Int32 → Int32 → Int32 → Int32 → M Int32) (oldSize align newSize block : Int32)
    (mem m1 : Mem) (F : Nat) (h0 : newSize ≠ 0) (ha : alloc 0 oldSize align newSize mem F = .ok (block, m1))
    (hb : address block ≤ m1.written.size) :
    ∃ m2, realloc alloc 0 oldSize align newSize mem F = .ok (block, m2) ∧ m2.bytes = m1.bytes ∧
      m2.written.size = m1.written.size ∧ m2.blocks = (address block, address newSize) :: m1.blocks ∧
      m2.globals = m1.globals ∧ m2.cells = m1.cells ∧
      (∀ j, ¬ (address block ≤ j ∧ j < address block + address newSize) → m2.written[j]! = m1.written[j]!) ∧
      ∀ j, address block ≤ j → j < address block + address newSize → j < m1.bytes.size → j < m1.written.size →
        m2.written[j]! = 0 := by
  have hn : (newSize != 0) = true := by simpa using h0
  let w1 := mark 0 m1.written (address block) (min (address newSize) (m1.bytes.size - min (address block) m1.bytes.size))
  have hw1 := mark_get! 0 m1.written (address block)
    (min (address newSize) (m1.bytes.size - min (address block) m1.bytes.size))
  refine ⟨{ m1 with blocks := (address block, address newSize) :: m1.blocks, written := w1 }, ?_, rfl,
    (hw1 0).1, rfl, rfl, rfl, fun j hj => ?_, fun j h1 h2 h3 h4 => ?_⟩
  · simp only [realloc, unwrite, show ((0 : Int32) == 0) = true from rfl, ↓reduceIte, hn, bind, StateT.bind,
      ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure,
      Except.pure, modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, ha, Option.map_none,
      Option.getD_none]
    rw [copySlice_zero _ _ _ _ (by rw [(hw1 0).1]; exact hb)]
  · show w1[j]! = _
    rw [(hw1 j).2]
    split
    · omega
    · rfl
  · show w1[j]! = _
    rw [(hw1 j).2]
    split
    · rfl
    · next hc => exact absurd ⟨h1, by omega, h4⟩ hc

/-- What `realloc` leaves where it gives back a block of `size` bytes and
hands out none: the memory `alloc` left, the block's record dropped, and its
bytes unwritten. -/
theorem realloc_free (alloc : Int32 → Int32 → Int32 → Int32 → M Int32) (old oldSize align r : Int32)
    (mem m1 : Mem) (F size : Nat) (h0 : old ≠ 0) (hs : mem.blocks.lookup (address old) = some size)
    (ha : alloc old oldSize align 0 mem F = .ok (r, m1)) :
    ∃ m2, realloc alloc old oldSize align 0 mem F = .ok (r, m2) ∧ m2.bytes = m1.bytes ∧
      m2.written.size = m1.written.size ∧ m2.blocks = m1.blocks.filter (·.1 != address old) ∧
      m2.globals = m1.globals ∧ m2.cells = m1.cells ∧
      (∀ j, ¬ (address old ≤ j ∧ j < address old + size) → m2.written[j]! = m1.written[j]!) ∧
      ∀ j, address old ≤ j → j < address old + size → j < m1.bytes.size → j < m1.written.size →
        m2.written[j]! = 0 := by
  have hn : (old == 0) = false := by simpa using h0
  let w1 := mark 0 m1.written (address old) (min size (m1.bytes.size - min (address old) m1.bytes.size))
  have hw1 := mark_get! 0 m1.written (address old) (min size (m1.bytes.size - min (address old) m1.bytes.size))
  refine ⟨{ m1 with blocks := m1.blocks.filter (·.1 != address old), written := w1 }, ?_, rfl,
    (hw1 0).1, rfl, rfl, rfl, fun j hj => ?_, fun j h1 h2 h3 h4 => ?_⟩
  · simp only [realloc, unwrite, hn, hs, Bool.false_eq_true, ↓reduceIte, show ((0 : Int32) != 0) = false from rfl,
      bind, StateT.bind, ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure,
      ReaderT.pure, Except.pure, modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, ha]
    rfl
  · show w1[j]! = _
    rw [(hw1 j).2]
    split
    · omega
    · rfl
  · show w1[j]! = _
    rw [(hw1 j).2]
    split
    · rfl
    · next hc => exact absurd ⟨h1, by omega, h4⟩ hc

/-- `n` bytes of `v` from `dst`, leaving what is written as it was. -/
private def fill (dst : Int32) (v : UInt8) (n : Int32) : M Unit := do
  let a := address dst
  inMemory a (address n)
  modify fun mem => { mem with
    bytes := (List.range (address n)).foldl (fun bytes k => bytes.set! (a + k) v) mem.bytes }

/-- `builtin::memory_fill(dst, v, n)`, as Wasm's `memory.fill`. -/
def memory_fill (dst : Int32) (v : UInt8) (n : Int32) : M Unit := do
  fill dst v n
  modify fun mem => { mem with written := mark 1 mem.written (address dst) (address n) }

/-- Filling no bytes within memory changes nothing. -/
theorem memory_fill_none (dst : Int32) (v : UInt8) (mem : Mem) (F : Nat) (hin : address dst ≤ mem.bytes.size) :
    memory_fill dst v 0 mem F = .ok ((), mem) := by
  simp only [memory_fill, fill, inMemory, mark, show address 0 = 0 from rfl, List.range_zero, List.foldl_nil,
    Nat.add_zero, show ¬ address dst > mem.bytes.size by omega, bind, StateT.bind, ReaderT.bind, Except.bind, get,
    getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, modify, modifyGet,
    MonadStateOf.modifyGet, StateT.modifyGet, ↓reduceIte]

theorem memory_fill_ok (dst : Int32) (v : UInt8) (n : Int32) (mem : Mem) (F : Nat)
    (hin : address dst + address n ≤ mem.bytes.size) (hw : address dst + address n ≤ mem.written.size) :
    ∃ mem', memory_fill dst v n mem F = .ok ((), mem') ∧
      mem'.bytes.size = mem.bytes.size ∧ mem'.written.size = mem.written.size ∧
      mem'.blocks = mem.blocks ∧ mem'.globals = mem.globals ∧ mem'.cells = mem.cells ∧
      ∀ j, if address dst ≤ j ∧ j < address dst + address n then mem'.bytes[j]! = v ∧ mem'.written[j]! = 1
        else mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  have hin' : ¬ address dst + address n > mem.bytes.size := by omega
  obtain ⟨hbs, hbg⟩ := foldl_set! (address dst) (fun _ => v) (address n) mem.bytes
  obtain ⟨hws, hwg⟩ := foldl_set! (address dst) (fun _ => 1) (address n) mem.written
  refine ⟨{ mem with
      bytes := (List.range (address n)).foldl (fun bytes k => bytes.set! (address dst + k) v) mem.bytes
      written := mark 1 mem.written (address dst) (address n) }, ?_, hbs, hws, rfl, rfl, rfl, fun j => ?_⟩
  · simp only [memory_fill, fill, inMemory, hin', ↓reduceIte, bind, StateT.bind, ReaderT.bind, Except.bind, get,
      getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, modify, modifyGet,
      MonadStateOf.modifyGet, StateT.modifyGet]
  · simp only [mark, hbg, hwg]
    by_cases h : address dst ≤ j ∧ j < address dst + address n
    · simp only [h, and_self, ↓reduceIte, show j < mem.bytes.size by omega, show j < mem.written.size by omega]
    · simp only [h, ↓reduceIte, show ¬ (address dst ≤ j ∧ j < address dst + address n ∧ j < mem.bytes.size)
        by omega, show ¬ (address dst ≤ j ∧ j < address dst + address n ∧ j < mem.written.size) by omega,
        and_self]

/-! ### Bits of integers -/

def i32_ctz (x : Int32) : M Int32 :=
  let n := x.toBitVec.toNat
  pure (Int32.ofNat (((List.range 32).find? fun k => n / 2 ^ k % 2 == 1).getD 32))

def i32_clz (x : Int32) : M Int32 :=
  let n := x.toBitVec.toNat
  pure (Int32.ofNat (((List.range 32).find? fun k => n / 2 ^ (31 - k) % 2 == 1).getD 32))

def i64_clz (x : Int64) : M Int64 :=
  let n := x.toBitVec.toNat
  pure (Int64.ofNat (((List.range 64).find? fun k => n / 2 ^ (63 - k) % 2 == 1).getD 64))

/-! ### SIMD -/

def i8x16_splat (a : Int32) : M V128 := pure (ofLanes 8 fun _ => a.toInt)

def i32x4_splat (a : Int32) : M V128 := pure (ofLanes 32 fun _ => a.toInt)

def i16x8_splat (a : Int32) : M V128 := pure (ofLanes 16 fun _ => a.toInt)

def i8x16_replace_lane (lane : Int32) (v : V128) (x : Int32) : M V128 :=
  pure (ofLanes 8 fun i => if i == address lane then x.toInt else v.lane 8 i)

def i16x8_replace_lane (lane : Int32) (v : V128) (x : Int32) : M V128 :=
  pure (ofLanes 16 fun i => if i == address lane then x.toInt else v.lane 16 i)

def i32x4_extract_lane (lane : Int32) (v : V128) : M Int32 :=
  pure (Int32.ofInt (v.slane 32 (address lane)))

def i32x4_add (a b : V128) : M V128 := pure (ofLanes 32 fun i => a.lane 32 i + b.lane 32 i)

def i8x16_eq (a b : V128) : M V128 :=
  pure (ofLanes 8 fun i => if a.lane 8 i == b.lane 8 i then 0xFF else 0)

/-- The top bit of each `i8` lane, lane `i` as bit `i`. -/
def i8x16_bitmask (a : V128) : M Int32 :=
  pure (Int32.ofNat ((List.range 16).foldl (fun acc i => acc + a.lane 8 i / 128 * 2 ^ i) 0))

def i16x8_extend_low_i8x16_u (a : V128) : M V128 := pure (ofLanes 16 fun i => a.lane 8 i)

def i16x8_extend_high_i8x16_u (a : V128) : M V128 := pure (ofLanes 16 fun i => a.lane 8 (i + 8))

def i16x8_extadd_pairwise_i8x16_u (a : V128) : M V128 :=
  pure (ofLanes 16 fun i => a.lane 8 (2 * i) + a.lane 8 (2 * i + 1))

def i32x4_extadd_pairwise_i16x8_u (a : V128) : M V128 :=
  pure (ofLanes 32 fun i => a.lane 16 (2 * i) + a.lane 16 (2 * i + 1))

def i32x4_dot_i16x8_s (a b : V128) : M V128 :=
  pure (ofLanes 32 fun i =>
    a.slane 16 (2 * i) * b.slane 16 (2 * i) + a.slane 16 (2 * i + 1) * b.slane 16 (2 * i + 1))

end

end Builtin

/-! ## `core:allocator`

What the translated `core:allocator` calls in place of `Wado.Builtin`'s loads,
stores and fills: what it writes is its own, so a read of its records is not
a read of a block, and no byte it writes counts as one the program wrote. -/

namespace Allocator

def i32_load (addr : Int32) : M Int32 := Builtin.peek addr
def i32_store (addr : Int32) (v : Int32) : M Unit := Builtin.poke addr v
def memory_fill (dst : Int32) (v : UInt8) (n : Int32) : M Unit := Builtin.fill dst v n

/-- What the allocator's load reads from memory that reaches the word, written
or not. -/
theorem i32_load_ok (addr : Int32) (mem : Mem) (F : Nat) (hin : address addr + 4 ≤ mem.bytes.size) :
    i32_load addr mem F = .ok (Bits.ofNat ((List.range 4).foldr
      (fun k acc => acc * 256 + mem.bytes[address addr + k]!.toNat) 0), mem) := by
  have hin' : ¬ address addr + Bits.width Int32 > mem.bytes.size := by
    show ¬ address addr + 4 > mem.bytes.size; omega
  simp only [i32_load, Builtin.peek, Builtin.inMemory, hin', ↓reduceIte, bind, StateT.bind, ReaderT.bind,
    Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure]
  rfl

/-- What the allocator's store leaves: `v`'s bytes from `addr`, and nothing else
changed, what is written included. -/
theorem i32_store_ok (addr v : Int32) (mem : Mem) (F : Nat) (hin : address addr + 4 ≤ mem.bytes.size) :
    ∃ mem', i32_store addr v mem F = .ok ((), mem') ∧
      mem'.bytes.size = mem.bytes.size ∧ mem'.written = mem.written ∧
      mem'.blocks = mem.blocks ∧ mem'.globals = mem.globals ∧ mem'.cells = mem.cells ∧
      ∀ j, mem'.bytes[j]! = if address addr ≤ j ∧ j < address addr + 4 then
          UInt8.ofNat (v.toBitVec.toNat / 256 ^ (j - address addr)) else mem.bytes[j]! := by
  have hin' : ¬ address addr + Bits.width Int32 > mem.bytes.size := by
    show ¬ address addr + 4 > mem.bytes.size; omega
  obtain ⟨hbs, hbg⟩ := Builtin.foldl_set! (address addr) (fun k => UInt8.ofNat (Bits.toNat v / 256 ^ k)) 4 mem.bytes
  let b' := (List.range 4).foldl (fun bytes k => bytes.set! (address addr + k) (UInt8.ofNat (Bits.toNat v / 256 ^ k)))
    mem.bytes
  refine ⟨{ mem with bytes := b' }, ?_, hbs, rfl, rfl, rfl, rfl, fun j => ?_⟩
  · simp only [i32_store, Builtin.poke, Builtin.inMemory, hin', ↓reduceIte, bind, StateT.bind, ReaderT.bind,
      Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure,
      modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet]
    rfl
  · rw [hbg]
    by_cases h : address addr ≤ j ∧ j < address addr + 4
    · simp only [h, and_self, ↓reduceIte, show j < mem.bytes.size by omega]; rfl
    · simp only [h, ↓reduceIte, show ¬ (address addr ≤ j ∧ j < address addr + 4 ∧ j < mem.bytes.size) by omega]

end Allocator

/-! ## Mutable globals

A Wado global is initialized at most once, before its first read, and its
initializer performs no effect, so running it at each read before the first
write gives the same value. -/

/-- The mutable global `name`, `init` until it is first written. -/
def global_get {α : Type} [WInt α] (name : String) (init : M α) : M α := do
  match (← get).globals.lookup name with
  | some v => return WInt.ofInt v
  | none => init

/-- `v` written to the mutable global `name`. -/
def global_set {α : Type} [WInt α] (name : String) (v : α) : M Unit :=
  modify fun mem => { mem with
    globals := (name, WInt.toInt v) :: mem.globals.filter (·.1 != name) }

/-! ## Shared cells

"A `Shared<T>` is a reference that is one object under every copy, written
through a `&` and without `mut`." A cell of an integer, a `char` or a `bool`
is the index of what it holds in `Mem.cells`, so every copy reads and writes
the same entry. -/

/-- What a cell holds, as the integer `Mem.cells` keeps. -/
class CellValue (α : Type) where
  toInt : α → Int
  ofInt : Int → α

instance [WInt α] : CellValue α := ⟨WInt.toInt, WInt.ofInt⟩
instance : CellValue Bool := ⟨fun b => if b then 1 else 0, fun i => i != 0⟩

/-- A `Shared<T>`: the index of its cell in `Mem.cells`. -/
structure Shared (α : Type) where
  id : Nat
  deriving Inhabited, BEq

/-- `Shared::new(v)`: a new cell holding `v`. -/
def shared_new {α : Type} [CellValue α] (v : α) : M (Shared α) := do
  let mem ← get
  set { mem with cells := mem.cells.push (CellValue.toInt v) }
  return ⟨mem.cells.size⟩

/-- `*c`: what the cell holds. Only `shared_new` makes a cell, so every cell a
program holds is in `Mem.cells`. -/
def shared_get {α : Type} [CellValue α] (c : Shared α) : M α := do
  match (← get).cells[c.id]? with
  | some v => return CellValue.ofInt v
  | none => throw .unreachable

/-- `*c = v`. -/
def shared_set {α : Type} [CellValue α] (c : Shared α) (v : α) : M Unit := do
  let mem ← get
  unless c.id < mem.cells.size do throw .unreachable
  set { mem with cells := mem.cells.set! c.id (CellValue.toInt v) }

end Wado
