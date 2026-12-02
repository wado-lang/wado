/-!
# DEFLATE decoding (RFC 1951)

The decoder is written from the text of RFC 1951 (`wado-compiler/ref/rfc1951.txt`)
and is meant to be read as the format's semantics: what output a bit string
denotes, or that it denotes none. It favours being plainly the RFC over being
fast, and the loops that consume input take fuel equal to the bits left, so
each one is a structural recursion a proof can unfold.

Where the RFC leaves a choice to the decoder, `Policy` names it.
-/

namespace Zlib

inductive Error where
  | truncated
  | reservedBlockType
  | storedLengthMismatch
  | oversubscribedCode
  | incompleteCode
  | missingEndOfBlock
  | tooManyLengthCodes
  | tooManyDistanceCodes
  | repeatWithoutPrevious
  | codeLengthsOverrun
  | invalidCode
  | invalidLengthSymbol
  | invalidDistanceSymbol
  | distanceTooFar
  | outOfFuel
  | header (what : String)
  | checksumMismatch
  | sizeMismatch
  deriving Repr, BEq, DecidableEq, Inhabited

/-- The decoder's choices where RFC 1951 is silent or loose. -/
structure Policy where
  /-- Accept a code whose lengths leave some bit strings unassigned. RFC 1951
  allows a single distance code of one bit (section 3.2.7); this widens that
  to every incomplete code. -/
  allowIncomplete : Bool := false
  /-- Accept `HDIST` of 31 or 32. The header admits them (section 3.2.7), but
  distance codes 30 and 31 never occur in valid data. -/
  allowHdistPast30 : Bool := false
  deriving Repr, Inhabited

structure State where
  pos : Nat
  out : ByteArray

abbrev Dec := ReaderT ByteArray (StateT State (Except Error))

/-- Bits of input left from the current position: the fuel each loop takes. -/
def bitsLeft : Dec Nat := do
  return (← read).size * 8 - (← get).pos

/-- One bit, least significant bit of each byte first (section 3.1.1). -/
def bit : Dec Nat := do
  let input ← read
  let pos ← modifyGet fun s => (s.pos, { s with pos := s.pos + 1 })
  let i := pos / 8
  if h : i < input.size then
    return ((input[i]'h >>> (pos % 8).toUInt8) &&& 1).toNat
  else throw .truncated

/-- `n` bits packed as a number, starting with its least significant bit
(section 3.1.1: data elements other than Huffman codes). -/
def bits : Nat → Dec Nat
  | 0 => pure 0
  | n + 1 => do
    let b ← bit
    let rest ← bits n
    return b + rest * 2

def emit (byte : UInt8) : Dec Unit :=
  modify fun s => { s with out := s.out.push byte }

/-! ## Canonical Huffman codes (section 3.2.2) -/

def maxBits : Nat := 15

/-- A canonical code, kept as what decoding needs: how many codes each length
has, and the symbols sorted by length and then by value, which is the order
section 3.2.2 hands out codes in. -/
structure Huffman where
  count : Array Nat
  symbol : Array Nat
  deriving Repr, Inhabited

def Huffman.ofLengths (lengths : Array Nat) : Huffman :=
  let count := lengths.foldl (fun c l => c.modify l (· + 1)) (Array.replicate (maxBits + 1) 0)
  let symbol := (List.range maxBits).foldl (init := #[]) fun acc l =>
    (List.range lengths.size).foldl (init := acc) fun acc s =>
      if lengths[s]! == l + 1 then acc.push s else acc
  { count := count.set! 0 0, symbol }

/-- How many bit strings of length `maxBits` no code is a prefix of, as a
negative number when the lengths ask for more codes than exist. -/
def Huffman.left (h : Huffman) : Int :=
  (List.range maxBits).foldl (init := (1 : Int)) fun left l =>
    left * 2 - h.count[l + 1]!

def Huffman.used (h : Huffman) : Nat := h.symbol.size

/-- Checks the lengths describe a prefix code. A complete code is always
accepted; RFC 1951 itself names one incomplete code, a single code of one bit
(section 3.2.7), which `singleBitAllowed` admits. -/
def Huffman.check (p : Policy) (h : Huffman) (singleBitAllowed : Bool) : Except Error Unit :=
  let left := h.left
  if left < 0 then .error .oversubscribedCode
  else if left == 0 || p.allowIncomplete then .ok ()
  else if singleBitAllowed && h.used == 1 && h.count[1]! == 1 then .ok ()
  else .error .incompleteCode

/-- Reads one code, most significant bit first (section 3.1.1), and returns its
symbol. Codes of one length are consecutive from the first code of that
length, which is `(first + count) * 2` of the length before (section 3.2.2,
step 2), so the code read so far either is one of them or is longer. -/
def Huffman.decode (h : Huffman) : Dec Nat :=
  go 1 0 0 0
where
  go (len code first index : Nat) : Dec Nat :=
    if len ≤ maxBits then do
      let code := code + (← bit)
      let count := h.count[len]!
      if first ≤ code && code < first + count then
        return h.symbol[index + (code - first)]!
      go (len + 1) (code * 2) ((first + count) * 2) (index + count)
    else throw .invalidCode
  termination_by maxBits + 1 - len

/-! ## Length and distance codes (section 3.2.5) -/

def lengthBase : Array Nat :=
  #[3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
    35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258]

def lengthExtra : Array Nat :=
  #[0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2,
    3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0]

def distBase : Array Nat :=
  #[1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193,
    257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577]

def distExtra : Array Nat :=
  #[0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6,
    7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13]

/-- Copies `len` bytes starting `dist` back from the end of the output; the
copy may overlap what it writes (section 3.2.3). -/
def copyBack (dist len : Nat) : Dec Unit := do
  let s ← get
  if dist == 0 || dist > s.out.size then throw .distanceTooFar
  let mut out := s.out
  set { s with out := ByteArray.empty }
  for _ in [0:len] do
    out := out.push out[out.size - dist]!
  modify fun s => { s with out }

/-- Literal/length symbols up to the end of the block (section 3.2.5). -/
def codes (lit dist : Huffman) : Nat → Dec Unit
  | 0 => throw .outOfFuel
  | fuel + 1 => do
    let sym ← lit.decode
    if sym < 256 then
      emit sym.toUInt8
      codes lit dist fuel
    else if sym == 256 then
      return
    else if sym > 285 then
      throw .invalidLengthSymbol
    else
      let i := sym - 257
      let len := lengthBase[i]! + (← bits lengthExtra[i]!)
      let d ← dist.decode
      if d ≥ 30 then throw .invalidDistanceSymbol
      let distance := distBase[d]! + (← bits distExtra[d]!)
      copyBack distance len
      codes lit dist fuel

/-! ## Block types (section 3.2.3) -/

def stored : Dec Unit := do
  modify fun s => { s with pos := (s.pos + 7) / 8 * 8 }
  let len ← bits 16
  let nlen ← bits 16
  if nlen != len ^^^ 0xFFFF then throw .storedLengthMismatch
  let input ← read
  let s ← get
  let start := s.pos / 8
  if start + len > input.size then throw .truncated
  set { s with pos := s.pos + len * 8, out := s.out ++ input.extract start (start + len) }

/-- Section 3.2.6. Literal/length symbols 286 and 287, and distance symbols 30
and 31, have codes here but never occur in valid data. -/
def fixedLit : Huffman :=
  Huffman.ofLengths <| Array.ofFn (n := 288) fun i =>
    if i.val < 144 then 8 else if i.val < 256 then 9 else if i.val < 280 then 7 else 8

def fixedDist : Huffman := Huffman.ofLengths (Array.replicate 30 5 ++ #[5, 5])

/-- The order code length code lengths arrive in (section 3.2.7). -/
def codeLengthOrder : Array Nat :=
  #[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]

def liftExcept (e : Except Error α) : Dec α :=
  match e with
  | .ok a => pure a
  | .error err => throw err

/-- Reads `total` code lengths with the code length code (section 3.2.7). -/
def readLengths (cl : Huffman) (total : Nat) : Nat → Array Nat → Dec (Array Nat)
  | 0, _ => throw .outOfFuel
  | fuel + 1, acc => do
    if acc.size ≥ total then return acc
    let sym ← cl.decode
    let acc ← if sym < 16 then pure (acc.push sym)
      else if sym == 16 then do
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

def dynamicTables (p : Policy) : Dec (Huffman × Huffman) := do
  let hlit := (← bits 5) + 257
  let hdist := (← bits 5) + 1
  let hclen := (← bits 4) + 4
  if hlit > 286 then throw .tooManyLengthCodes
  if hdist > 30 && !p.allowHdistPast30 then throw .tooManyDistanceCodes
  let mut clLengths := Array.replicate 19 0
  for i in [0:hclen] do
    clLengths := clLengths.set! codeLengthOrder[i]! (← bits 3)
  let cl := Huffman.ofLengths clLengths
  liftExcept (cl.check p false)
  let lengths ← readLengths cl (hlit + hdist) ((← bitsLeft) + 1) #[]
  let litLengths := lengths.extract 0 hlit
  if litLengths[256]! == 0 then throw .missingEndOfBlock
  let lit := Huffman.ofLengths litLengths
  let dist := Huffman.ofLengths (lengths.extract hlit (hlit + hdist))
  liftExcept (lit.check p true)
  -- A distance code with no lengths at all means the block is all literals
  -- (section 3.2.7); any distance symbol it meets is an invalid code.
  if dist.used != 0 then liftExcept (dist.check p true)
  return (lit, dist)

/-- Blocks up to and including the one with `BFINAL` set (section 3.2.3). -/
def blocks (p : Policy) : Nat → Dec Unit
  | 0 => throw .outOfFuel
  | fuel + 1 => do
    let final ← bit
    let btype ← bits 2
    match btype with
    | 0 => stored
    | 1 => codes fixedLit fixedDist ((← bitsLeft) + 1)
    | 2 => do
      let (lit, dist) ← dynamicTables p
      codes lit dist ((← bitsLeft) + 1)
    | _ => throw .reservedBlockType
    if final == 0 then blocks p fuel

/-- Decodes a raw DEFLATE stream starting at byte `start`, returning the
output and the bit position just past the final block. -/
def inflateAt (p : Policy) (input : ByteArray) (start : Nat) : Except Error (ByteArray × Nat) := do
  let (_, s) ← (blocks p (input.size * 8 + 1)).run input |>.run { pos := start * 8, out := .empty }
  return (s.out, s.pos)

def inflateRaw (p : Policy := {}) (input : ByteArray) : Except Error ByteArray :=
  (·.1) <$> inflateAt p input 0

end Zlib
