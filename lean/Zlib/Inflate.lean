/-!
# DEFLATE decoding (RFC 1951)

The decoder is the text of RFC 1951 (`wado-compiler/ref/rfc1951.txt`) written
as a program: what output a bit string denotes, or that it denotes none. Each
definition names the section it follows, and the tables are the RFC's tables
row for row, with theorems below them checking the transcription. It favours
being plainly the RFC over being fast. The loops that consume input take at
least one more unit of fuel than the bits left, so each one is a structural
recursion a proof can unfold. `Fuel.lean` proves the fuel never runs out.

Section 1.4 asks a decoder to accept every data set that conforms. A bit
string that conforms to no reading of the RFC has no output, and the decoder
refuses it. Where the RFC leaves a choice to the decoder, the decoder refuses
too; `lean/README.md` lists those choices.
-/

namespace Zlib

theorem get!_eq (data : ByteArray) (i : Nat) : data.get! i = data[i]! := by
  by_cases h : i < data.size
  · rw [getElem!_pos data i h]; simp [ByteArray.get!, h]; rfl
  · rw [getElem!_neg data i h]; simp [ByteArray.get!]; rw [getElem!_neg _ _ (by simpa using h)]

inductive Error where
  | truncated
  | reservedBlockType
  | storedLengthMismatch
  | oversubscribedCode
  | incompleteCode
  | missingEndOfBlock
  | tooManyLengthCodes
  | repeatWithoutPrevious
  | codeLengthsOverrun
  | invalidCode
  | invalidLengthSymbol
  | invalidLength
  | invalidDistanceSymbol
  | distanceTooFar
  | outOfFuel
  | header (what : String)
  | checksumMismatch
  | sizeMismatch
  | trailingData
  deriving Repr, BEq, DecidableEq, Inhabited

structure State where
  pos : Nat
  out : ByteArray

/-- The input, and how far back a distance may reach: section 3.2.5 caps it at
32768, and a zlib header may declare a smaller window (RFC 1950, CINFO). -/
structure Env where
  input : ByteArray
  window : Nat

/-- A failure keeps the state it stopped in, so what the decoder wrote before it
failed is known. -/
abbrev Dec := ReaderT Env (EStateM Error State)

/-- What a decoder ends with: a value or an error, and the state either way. -/
abbrev Result (α : Type) := EStateM.Result Error State α

/-- The state a decoder ends in, whether it failed or not. -/
@[simp] def Result.state : Result α → State
  | .ok _ s => s
  | .error _ s => s

/-! ### Running a decoder

What each operation of `Dec` does, run on an environment and a state. A proof
steps through a decoder with these rather than with the monad's instances. -/

namespace Dec

@[simp] theorem bind_run (m : Dec α) (f : α → Dec β) (e : Env) (s : State) :
    (m >>= f) e s = match m e s with
      | .ok a s' => f a e s'
      | .error err s' => .error err s' := by
  simp only [bind, ReaderT.bind, EStateM.bind]
  rcases m e s with _ | _ <;> rfl

@[simp] theorem pure_run (a : α) (e : Env) (s : State) : (pure a : Dec α) e s = .ok a s := rfl

@[simp] theorem throw_run (err : Error) (e : Env) (s : State) : (throw err : Dec α) e s = .error err s := rfl

@[simp] theorem read_run (e : Env) (s : State) : (read : Dec Env) e s = .ok e s := rfl

@[simp] theorem get_run (e : Env) (s : State) : (get : Dec State) e s = .ok s s := rfl

@[simp] theorem set_run (t : State) (e : Env) (s : State) : (set t : Dec PUnit) e s = .ok ⟨⟩ t := rfl

@[simp] theorem modify_run (g : State → State) (e : Env) (s : State) :
    (modify g : Dec Unit) e s = .ok () (g s) := rfl

@[simp] theorem modifyGet_run (g : State → α × State) (e : Env) (s : State) :
    (modifyGet g : Dec α) e s = .ok (g s).1 (g s).2 := rfl

end Dec

/-! ## Packing into bytes (section 3.1.1) -/

/-- Bits of input left from the current position: the fuel each loop takes. -/
def bitsLeft : Dec Nat := do
  return (← read).input.size * 8 - (← get).pos

/-- One bit. "Data elements are packed into bytes in order of increasing bit
number within the byte, i.e., starting with the least-significant bit of the
byte." -/
def bit : Dec Nat := do
  let input := (← read).input
  let pos ← modifyGet fun s => (s.pos, { s with pos := s.pos + 1 })
  let i := pos / 8
  if h : i < input.size then
    return ((input[i]'h >>> (pos % 8).toUInt8) &&& 1).toNat
  else throw .truncated

/-- A data element of `n` bits other than a Huffman code: "packed starting with
the least-significant bit of the data element".

Section 3.2.5 says the extra bits of a length or distance "should be
interpreted as a machine integer stored with the most-significant bit first,
e.g., bits 1110 represent the value 14". That sentence is about writing the
value, most significant digit on the left, as section 3.1 writes every number;
the extra bits are data elements other than Huffman codes, so section 3.1.1
packs them from the least significant bit, as here. -/
def bits : Nat → Dec Nat
  | 0 => pure 0
  | n + 1 => do
    let b ← bit
    let rest ← bits n
    return b + rest * 2

def emit (byte : UInt8) : Dec Unit :=
  modify fun s => { s with out := s.out.push byte }

/-! ## Huffman codes (sections 3.2.1 and 3.2.2) -/

/-- Code lengths in the literal/length and distance alphabets run from 0 to 15
(section 3.2.7), the `MAX_BITS` of section 3.2.2. -/
def maxBits : Nat := 15

/-- Of codes with `count[l]` codes of each length `l`, how many strings of
`len` bits start a code of `len` bits or more: the codes of length `len`, then
those that start a longer code. By the rules of section 3.2.2, each length's
codes follow those of the length before, so these strings are consecutive from
the first code of length `len`. For counts that ask for more codes than there
are, it is a count of no strings, and can pass `2 ^ len`; `Huffman.check`
refuses such counts. -/
def reachOf (count : Array Nat) (len : Nat) : Nat :=
  if len ≤ maxBits then count[len]! + (reachOf count (len + 1) + 1) / 2 else 0
termination_by maxBits + 1 - len

/-- A code, kept as what decoding needs: how many codes each length has, the
symbols sorted by length and then by value, which is the order section 3.2.2
hands out codes in, and `reachOf` of each length. `Canonical.decode_canonical`
and `Canonical.decode_sound` prove that `decode` reads exactly the codes
section 3.2.2 assigns. -/
structure Huffman where
  count : Array Nat
  symbol : Array Nat
  reach : Array Nat
  deriving Repr, Inhabited

/-- The symbols whose code is `l` bits long, in increasing order. -/
def withLength (lengths : Array Nat) (l : Nat) : List Nat :=
  (List.range lengths.size).filter (lengths[·]! == l)

/-- A length of 0 means the symbol "should not participate in the Huffman code
construction algorithm" (section 3.2.7). -/
def Huffman.ofLengths (lengths : Array Nat) : Huffman :=
  let count := (List.range (maxBits + 1)).map (fun l => if l = 0 then 0 else (withLength lengths l).length) |>.toArray
  { count,
    symbol := (List.range maxBits).flatMap (fun l => withLength lengths (l + 1)) |>.toArray,
    reach := (List.range (maxBits + 1)).map (reachOf count) |>.toArray }

/-- How many bit strings of length `maxBits` no code is a prefix of, as a
negative number when the lengths ask for more codes than exist. -/
def Huffman.left (h : Huffman) : Int :=
  (List.range maxBits).foldl (init := (1 : Int)) fun left l =>
    left * 2 - h.count[l + 1]!

def Huffman.used (h : Huffman) : Nat := h.symbol.size

/-- Section 3.2.1 defines a prefix code as a binary tree whose leaves are the
symbols, and section 3.2.2 says the codes deflate uses are Huffman codes, which
fill that tree. Lengths that ask for more codes than the tree has leaves
describe no prefix code; lengths that leave a leaf unused describe no Huffman
code. Section 3.2.7 names the one exception: "If only one distance code is
used, it is encoded using one bit, not zero bits; in this case there is a
single code length of one, with one unused code." `isDistance` admits it. -/
def Huffman.check (h : Huffman) (isDistance : Bool) : Dec Unit := do
  let left := h.left
  if left < 0 then throw .oversubscribedCode
  unless left == 0 || isDistance && h.used == 1 && h.count[1]! == 1 do
    throw .incompleteCode

/-- Reads one code and returns its symbol. Section 3.1.1: "Huffman codes are
packed starting with the most-significant bit of the code." By the rules of
section 3.2.2, codes of one length are consecutive from the first code of that
length, which is `(first + count) * 2` of the length before (step 2), so the
code read so far is one of them, starts a longer one, or starts none. The last
is an unused code of an incomplete code (section 3.2.7), invalid whatever bits
follow, so decoding fails on its last bit. -/
def Huffman.decode (h : Huffman) : Dec Nat :=
  go 1 0 0 0
where
  go (len code first index : Nat) : Dec Nat :=
    if len ≤ maxBits then do
      let code := code + (← bit)
      let count := h.count[len]!
      if first ≤ code && code < first + count then
        return h.symbol[index + (code - first)]!
      else if first + h.reach[len]! ≤ code then
        throw .invalidCode
      else go (len + 1) (code * 2) ((first + count) * 2) (index + count)
    else throw .invalidCode
  termination_by maxBits + 1 - len

/-! ## Lengths and distances (section 3.2.5) -/

/-- A row of the tables of section 3.2.5: how many extra bits follow the code,
and the lengths or distances the code stands for, from `low` to `high`. -/
structure Row where
  extra : Nat
  low : Nat
  high : Nat
  deriving Repr, DecidableEq

/-- Length codes 257 to 285, as section 3.2.5 lists them. -/
def lengthRows : List Row :=
  [⟨0, 3, 3⟩, ⟨0, 4, 4⟩, ⟨0, 5, 5⟩, ⟨0, 6, 6⟩, ⟨0, 7, 7⟩, ⟨0, 8, 8⟩, ⟨0, 9, 9⟩, ⟨0, 10, 10⟩,
   ⟨1, 11, 12⟩, ⟨1, 13, 14⟩, ⟨1, 15, 16⟩, ⟨1, 17, 18⟩,
   ⟨2, 19, 22⟩, ⟨2, 23, 26⟩, ⟨2, 27, 30⟩, ⟨2, 31, 34⟩,
   ⟨3, 35, 42⟩, ⟨3, 43, 50⟩, ⟨3, 51, 58⟩, ⟨3, 59, 66⟩,
   ⟨4, 67, 82⟩, ⟨4, 83, 98⟩, ⟨4, 99, 114⟩, ⟨4, 115, 130⟩,
   ⟨5, 131, 162⟩, ⟨5, 163, 194⟩, ⟨5, 195, 226⟩, ⟨5, 227, 257⟩,
   ⟨0, 258, 258⟩]

/-- Distance codes 0 to 29, as section 3.2.5 lists them. -/
def distanceRows : List Row :=
  [⟨0, 1, 1⟩, ⟨0, 2, 2⟩, ⟨0, 3, 3⟩, ⟨0, 4, 4⟩, ⟨1, 5, 6⟩, ⟨1, 7, 8⟩, ⟨2, 9, 12⟩, ⟨2, 13, 16⟩,
   ⟨3, 17, 24⟩, ⟨3, 25, 32⟩, ⟨4, 33, 48⟩, ⟨4, 49, 64⟩, ⟨5, 65, 96⟩, ⟨5, 97, 128⟩,
   ⟨6, 129, 192⟩, ⟨6, 193, 256⟩, ⟨7, 257, 384⟩, ⟨7, 385, 512⟩, ⟨8, 513, 768⟩, ⟨8, 769, 1024⟩,
   ⟨9, 1025, 1536⟩, ⟨9, 1537, 2048⟩, ⟨10, 2049, 3072⟩, ⟨10, 3073, 4096⟩,
   ⟨11, 4097, 6144⟩, ⟨11, 6145, 8192⟩, ⟨12, 8193, 12288⟩, ⟨12, 12289, 16384⟩,
   ⟨13, 16385, 24576⟩, ⟨13, 24577, 32768⟩]

/-- Each row starts one past the row before it. -/
def Row.contiguous : List Row → Bool
  | r :: s :: rest => s.low == r.high + 1 && Row.contiguous (s :: rest)
  | _ => true

/-- The extra bits reach exactly the row's values: `2 ^ extra` of them. -/
def Row.tight (r : Row) : Bool := r.low + 2 ^ r.extra == r.high + 1

/-- The length codes cover 3 to 258, "the length is drawn from (3..258)", each
length once. -/
theorem lengthRows_cover : lengthRows.length = 29 ∧ (lengthRows.head?.map (·.low)) = some 3 ∧
    (lengthRows.getLast?.map (·.high)) = some 258 ∧ Row.contiguous lengthRows := by decide

/-- The distance codes cover 1 to 32768, "the distance is drawn from
(1..32,768)", each distance once. -/
theorem distanceRows_cover : distanceRows.length = 30 ∧ (distanceRows.head?.map (·.low)) = some 1 ∧
    (distanceRows.getLast?.map (·.high)) = some 32768 ∧ Row.contiguous distanceRows := by decide

/-- Every distance code's extra bits reach exactly its distances. -/
theorem distanceRows_tight : distanceRows.all Row.tight := by decide

/-- The Extra Bits columns, stated by their pattern rather than row by row:
codes 257 to 264 take none, each later group of four takes one more, and 285
takes none; distance codes 0 to 3 take none, and each later pair one more. With
the cover and tightness theorems, this fixes every row. -/
theorem rows_extra :
    lengthRows.zipIdx.all (fun (r, i) => r.extra == if i < 8 || i == 28 then 0 else (i - 4) / 4) ∧
    distanceRows.zipIdx.all (fun (r, d) => r.extra == if d < 4 then 0 else d / 2 - 1) := by decide

/-- Every length code's extra bits reach exactly its lengths except code 284's:
its five extra bits reach 32 values for the 31 lengths 227 to 257, and the 32nd,
258, belongs to code 285. -/
theorem lengthRows_tight : lengthRows.zipIdx.all (fun (r, i) => (i == 27) != r.tight) := by decide

/-- The value a row's code and extra bits stand for; none where the extra bits
reach past the row, which only code 284's value 31 does. -/
def Row.value (r : Row) : Dec Nat := do
  let v := r.low + (← bits r.extra)
  if v > r.high then throw .invalidLength
  return v

/-- Copies `len` bytes starting `dist` back from the end of the output. Section
3.2.3: "a distance cannot refer past the beginning of the output stream", and
"the referenced string may overlap the current position". -/
def copyBack (dist len : Nat) : Dec Unit := do
  let s ← get
  if dist > s.out.size || dist > (← read).window then throw .distanceTooFar
  let mut out := s.out
  -- Drops the state's reference, so the pushes below write in place.
  set { s with out := ByteArray.empty }
  for _ in [0:len] do
    out := out.push out[out.size - dist]!
  modify fun s => { s with out }

/-- The data of a compressed block, up to its end-of-block code, by the loop of
section 3.2.3. "Literal/length values 286-287 will never actually occur in the
compressed data", nor will "distance codes 30-31" (section 3.2.6). -/
def codes (lit dist : Huffman) : Nat → Dec Unit
  | 0 => throw .outOfFuel
  | fuel + 1 => do
    let value ← lit.decode
    if value < 256 then
      emit value.toUInt8
      codes lit dist fuel
    else if value == 256 then
      return
    else if h : value - 257 < lengthRows.length then
      let length ← lengthRows[value - 257].value
      let d ← dist.decode
      if h : d < distanceRows.length then
        copyBack (← distanceRows[d].value) length
        codes lit dist fuel
      else throw .invalidDistanceSymbol
    else throw .invalidLengthSymbol

/-! ## Block types (sections 3.2.3 to 3.2.7) -/

/-- Section 3.2.4. "Any bits of input up to the next byte boundary are
ignored", then LEN and NLEN, two bytes each, least significant byte first
(section 3.1), and LEN bytes. "NLEN is the one's complement of LEN." -/
def stored : Dec Unit := do
  modify fun s => { s with pos := (s.pos + 7) / 8 * 8 }
  let len ← bits 16
  let nlen ← bits 16
  if nlen != len ^^^ 0xFFFF then throw .storedLengthMismatch
  let input := (← read).input
  let s ← get
  let start := s.pos / 8
  -- A decoder may write what the input holds of the block before it fails.
  if start + len > input.size then
    set { s with pos := input.size * 8, out := s.out ++ input.extract start input.size }
    throw .truncated
  set { s with pos := s.pos + len * 8, out := s.out ++ input.extract start (start + len) }

/-- The code lengths of section 3.2.6's table, value by value. -/
def fixedLitLengths : List Nat :=
  (List.range 288).map fun v => if v < 144 then 8 else if v < 256 then 9 else if v < 280 then 7 else 8

/-- Section 3.2.6. Values 286 and 287 "participate in the code construction"
but never occur. -/
def fixedLit : Huffman := Huffman.ofLengths fixedLitLengths.toArray

/-- "Distance codes 0-31 are represented by (fixed-length) 5-bit codes." -/
def fixedDistLengths : List Nat := List.replicate 32 5

def fixedDist : Huffman := Huffman.ofLengths fixedDistLengths.toArray

/-- The order code length code lengths arrive in (section 3.2.7). -/
def codeLengthOrder : Array Nat :=
  #[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]

theorem codeLengthOrder_lt : ∀ j, j < 19 → codeLengthOrder[j]! < 19 := by decide

theorem codeLengthOrder_onto : ∀ s, s < 19 → ∃ j, j < 19 ∧ codeLengthOrder[j]! = s := by decide

/-- Reads `total` code lengths with the code length code (section 3.2.7). "The
code length repeat codes can cross from HLIT + 257 to the HDIST + 1 code
lengths", so the lengths are one sequence; a repeat that runs past its end
describes no block. -/
def readLengths (cl : Huffman) (total : Nat) : Nat → Array Nat → Dec (Array Nat)
  | 0, _ => throw .outOfFuel
  | fuel + 1, acc => do
    if acc.size ≥ total then return acc
    let sym ← cl.decode
    let acc ← if sym < 16 then pure (acc.push sym)
      else if sym == 16 then do
        -- "Copy the previous code length 3 - 6 times": the first length has
        -- no previous one.
        if acc.isEmpty then throw .repeatWithoutPrevious
        let n := 3 + (← bits 2)
        pure (acc ++ Array.replicate n acc.back!)
      else if sym == 17 then do
        let n := 3 + (← bits 3)
        pure (acc ++ Array.replicate n 0)
      else do
        let n := 11 + (← bits 7)
        pure (acc ++ Array.replicate n 0)
    if acc.size > total then throw .codeLengthsOverrun
    readLengths cl total fuel acc

/-- Section 3.2.7. -/
def dynamicTables : Dec (Huffman × Huffman) := do
  -- "HLIT, # of Literal/Length codes - 257 (257 - 286)": the five bits reach
  -- 288, past the range.
  let hlit := (← bits 5) + 257
  if hlit > 286 then throw .tooManyLengthCodes
  -- "HDIST, # of Distance codes - 1 (1 - 32)" and "HCLEN, # of Code Length
  -- codes - 4 (4 - 19)": the bits reach exactly the range.
  let hdist := (← bits 5) + 1
  let hclen := (← bits 4) + 4
  let mut clLengths := Array.replicate 19 0
  for i in [0:hclen] do
    clLengths := clLengths.set! codeLengthOrder[i]! (← bits 3)
  let cl := Huffman.ofLengths clLengths
  cl.check false
  let lengths ← readLengths cl (hlit + hdist) ((← bitsLeft) + 1) #[]
  let litLengths := lengths.extract 0 hlit
  -- Every block ends with "the literal/length symbol 256 (end of data)", which
  -- a length of 0 leaves without a code.
  if litLengths[256]! == 0 then throw .missingEndOfBlock
  let lit := Huffman.ofLengths litLengths
  let dist := Huffman.ofLengths (lengths.extract hlit (hlit + hdist))
  lit.check false
  -- "One distance code of zero bits means that there are no distance codes
  -- used at all (the data is all literals)": with no lengths, there is no
  -- code to check, and any distance the data asks for is an invalid code.
  if dist.used != 0 then dist.check true
  return (lit, dist)

/-- Blocks up to and including the one with `BFINAL` set, which "is set if and
only if this is the last block of the data set" (section 3.2.3). -/
def blocks : Nat → Dec Unit
  | 0 => throw .outOfFuel
  | fuel + 1 => do
    let final ← bit
    let btype ← bits 2
    match btype with
    | 0 => stored
    | 1 => codes fixedLit fixedDist ((← bitsLeft) + 1)
    | 2 => do
      let (lit, dist) ← dynamicTables
      codes lit dist ((← bitsLeft) + 1)
    | _ => throw .reservedBlockType
    if final == 0 then blocks fuel

/-- Decodes a raw DEFLATE stream starting at byte `start`, whose distances
reach at most `window` bytes back: whether it succeeds, and the state it ends
in, failing or not. -/
def inflateRun (input : ByteArray) (start : Nat) (window : Nat := 32768) : Result Unit :=
  blocks (input.size * 8 + 1) { input, window } { pos := start * 8, out := .empty }

/-- The output of a raw DEFLATE stream starting at byte `start`, and the bit
position just past the final block. -/
def inflateAt (input : ByteArray) (start : Nat) (window : Nat := 32768) :
    Except Error (ByteArray × Nat) :=
  match inflateRun input start window with
  | .ok () s => .ok (s.out, s.pos)
  | .error e _ => .error e

end Zlib
