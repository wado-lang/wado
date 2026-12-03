/-!
# What `wado lean` output stands on

`wado lean` translates Wado functions into Lean definitions that import this
module. It holds the meaning of every operation the translation does not spell
out in Lean: the monad a translated function runs in, the integer operators
whose Wasm meaning differs from Lean's, `as` between integers, linear memory, and the
`core:builtin` functions a translated body calls. Each definition follows
`docs/spec-expressions.md`, quoting the sentence, or the Wasm instruction it
names.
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
  /-- An allocation past the 2^32 bytes a 32-bit memory addresses. -/
  | outOfMemory
  /-- A block given back that is not live: given back already, or never
  handed out. -/
  | invalidFree
  /-- A write to linear memory outside every live block. Wasm writes it, over
  an allocator's records or a block handed out later, and may trap only once
  those are used; the model traps at the write. -/
  | invalidWrite
  /-- A read of a byte of linear memory not written since its block was handed
  out. Wasm reads whatever that memory last held; the model traps, so a proof
  that nothing traps covers every allocator. -/
  | uninitialized
  /-- A loop ran more iterations than the fuel the caller gave. -/
  | outOfFuel
  /-- A path the compiler proved unreachable was reached: the payload of a
  case the value does not hold. -/
  | unreachable
  deriving Repr, DecidableEq

/-- Wasm linear memory: the bytes from address 0. It grows as `realloc`
allocates, and never reuses a block given back, so no two allocations a
translation makes overlap. -/
structure Mem where
  bytes : ByteArray
  /-- 1 at each byte written since it was allocated, 0 elsewhere: an allocator
  hands out a block holding whatever its memory last held. -/
  written : ByteArray
  /-- The blocks handed out and not yet given back, by start address and
  size. -/
  live : List (Nat × Nat)

instance : Inhabited Mem := ⟨⟨ByteArray.empty, ByteArray.empty, []⟩⟩

/-- A translated function reads the fuel each of its loops may spend, reads
and writes linear memory, and either returns or traps. The fuel stands in for
termination: a loop that has not left after that many iterations traps with
`outOfFuel`, so every translation is a total Lean function a proof can
unfold. -/
abbrev M := StateT Mem (ReaderT Nat (Except Trap))

/-- How many iterations a loop may run. -/
def fuel : M Nat := read

/-- Run `f` from empty memory, with `n` as the fuel of every loop it enters. -/
def run (n : Nat) (f : M α) : Except Trap α := (f.run' default) n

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

def array_get_value_u8 (a : Array UInt8) (i : Int32) : M UInt8 := array_get_value a i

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

def array_set_u8 (a : Array UInt8) (i : Int32) (v : UInt8) : M (Array UInt8) :=
  array_set a i v

/-- Whether `[at, at + n)` lies in an array of `size`: Wasm's bounds test for
`array.fill` and `array.copy`. -/
private def inside (size : Nat) (at_ n : Int32) : Bool :=
  0 ≤ at_.toInt && 0 ≤ n.toInt && at_.toInt + n.toInt ≤ size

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

/-- `builtin::is_moved(v)`: whether `v`'s slot was moved out of, which only
guards a drop. Every slot reads as still holding its value. A value dropped
again after a move gives its block back twice, and the model traps with
`invalidFree` where Wasm does not; it traps no less than Wasm does, so a proof
that nothing traps covers both. -/
def is_moved {α : Type} (_ : α) : M Bool := pure false

/-! ### Linear memory -/

def size_of {α : Type} [Bits α] : M Int32 := pure (Int32.ofNat (Bits.width α))

/-- `[a, a + n)` marked written (1) or unwritten (0). -/
private def mark (flag : UInt8) (written : ByteArray) (a n : Nat) : ByteArray :=
  (List.range n).foldl (fun w k => w.set! (a + k) flag) written

/-- `builtin::realloc(old, old_size, align, new_size)`, as both of Wado's
allocators do it. A size of 0 gives `old` back, unless it is 0, and one that
is not live traps, as both trap on a double free. Its bytes become unwritten,
so a read after the free traps `uninitialized` where Wasm reads what the debug
allocator's poisoning or a later block left there. The size freed is the
block's own, not `old_size`. Any other size hands out a new block, appended,
aligned, after all memory so far, with no byte written: neither allocator
copies `old` into it or gives `old` back. `Mem` never reuses a block. Address 0 is never a block's, so it stays the null pointer. A block
that would end past 2^32 bytes traps, as a 32-bit memory cannot grow there. -/
def realloc (old _oldSize align newSize : Int32) : M Int32 := do
  let mem ← get
  if newSize == 0 then
    if old != 0 then
      let some size := mem.live.lookup (address old) | throw .invalidFree
      set { mem with
        written := mark 0 mem.written (address old) size
        live := mem.live.filter (·.1 != address old) }
    return 0
  let align := max (address align) 1
  let start := (max mem.bytes.size 1 + align - 1) / align * align
  if start + address newSize > 2 ^ 32 then throw .outOfMemory
  let zeros := ByteArray.mk (Array.replicate (start + address newSize - mem.bytes.size) 0)
  set ({ bytes := mem.bytes ++ zeros, written := mem.written ++ zeros, live := (start, address newSize) :: mem.live } : Mem)
  return Int32.ofNat start

/-- Trap unless `[a, a + n)` lies in memory, as a Wasm access past its end
does. -/
private def inMemory (a n : Nat) : M Unit := do
  if a + n > (← get).bytes.size then throw .outOfBounds

/-- Trap unless `[a, a + n)` lies in memory, and, unless it is empty, in one
live block: the model's allocator records sit between blocks. -/
private def writable (a n : Nat) : M Unit := do
  inMemory a n
  unless n == 0 || (← get).live.any (fun (start, size) => start ≤ a && a + n ≤ start + size) do
    throw .invalidWrite

/-- `builtin::load::<T>(addr)`: the `T` whose bytes start at `addr`,
little-endian. A byte not written since its block was handed out traps with
`uninitialized`, where Wasm reads whatever the memory last held. -/
def load {α : Type} [Bits α] (addr : Int32) : M α := do
  let a := address addr
  inMemory a (Bits.width α)
  let mem ← get
  unless (List.range (Bits.width α)).all (fun k => mem.written[a + k]! == 1) do
    throw .uninitialized
  return Bits.ofNat ((List.range (Bits.width α)).foldr
    (fun k acc => acc * 256 + mem.bytes[a + k]!.toNat) 0)

/-- `builtin::store::<T>(addr, v)`: `v`'s bytes from `addr`, little-endian. -/
def store {α : Type} [Bits α] (addr : Int32) (v : α) : M Unit := do
  let a := address addr
  writable a (Bits.width α)
  let n := Bits.toNat v
  modify fun mem => { mem with
    bytes := (List.range (Bits.width α)).foldl
      (fun bytes k => bytes.set! (a + k) (UInt8.ofNat (n / 256 ^ k))) mem.bytes
    written := mark 1 mem.written a (Bits.width α) }

def i32_load (addr : Int32) : M Int32 := load addr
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
  writable (address dst) (address n)
  inMemory (address src) (address n)
  let copy (from_ : ByteArray) := from_.copySlice (address src) from_ (address dst) (address n)
  modify fun mem => { mem with bytes := copy mem.bytes, written := copy mem.written }

/-- `builtin::memory_fill(dst, v, n)`, as Wasm's `memory.fill`. -/
def memory_fill (dst : Int32) (v : UInt8) (n : Int32) : M Unit := do
  let a := address dst
  writable a (address n)
  modify fun mem => { mem with
    bytes := (List.range (address n)).foldl (fun bytes k => bytes.set! (a + k) v) mem.bytes
    written := mark 1 mem.written a (address n) }

/-! ### Bits of integers -/

def i32_ctz (x : Int32) : M Int32 :=
  let n := x.toBitVec.toNat
  pure (Int32.ofNat (((List.range 32).find? fun k => n / 2 ^ k % 2 == 1).getD 32))

def i32_clz (x : Int32) : M Int32 :=
  let n := x.toBitVec.toNat
  pure (Int32.ofNat (((List.range 32).find? fun k => n / 2 ^ (31 - k) % 2 == 1).getD 32))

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

end Wado
