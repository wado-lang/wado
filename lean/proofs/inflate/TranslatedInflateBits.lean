import Zlib.Canonical
import TranslatedLinear

/-!
# `core:deflate`'s bit buffer, as `wado lean` translates it, reads the spec's bits

An `InflateState` keeps the input's next bits in `hold`, `bits` of them, and
pulls whole bytes from `next`. `seek` relates that to the spec decoder's bit
position: `hold` is the `bits` bits from the position, least significant first
(RFC 1951 section 3.1.1), and `next` is the byte after them.
-/

open Wado Translated Zlib.Canonical TranslatedLinear

namespace TranslatedInflateBits

/-- The `n` bits of `data` from bit `pos`, the first the least significant. -/
def lsb (data : ByteArray) (pos : Nat) : Nat → Nat
  | 0 => 0
  | n + 1 => lsb data pos n + bitAt data (pos + n) * 2 ^ n

theorem lsb_lt (data : ByteArray) (pos : Nat) : ∀ n, lsb data pos n < 2 ^ n
  | 0 => by simp [lsb]
  | n + 1 => by
    have := lsb_lt data pos n
    have := bitAt_lt data (pos + n)
    rw [lsb, Nat.pow_succ]
    have : bitAt data (pos + n) * 2 ^ n ≤ 1 * 2 ^ n := Nat.mul_le_mul_right _ (by omega)
    omega

theorem lsb_add (data : ByteArray) (pos m : Nat) :
    ∀ n, lsb data pos (m + n) = lsb data pos m + lsb data (pos + m) n * 2 ^ m
  | 0 => by simp [lsb]
  | n + 1 => by
    rw [← Nat.add_assoc, lsb, lsb_add data pos m n, lsb, Nat.add_mul, Nat.pow_add, Nat.add_assoc pos m n]
    rw [Nat.mul_assoc, Nat.mul_comm (2 ^ n)]
    omega

theorem lsb_mod (data : ByteArray) (pos m n : Nat) (h : m ≤ n) :
    lsb data pos n % 2 ^ m = lsb data pos m := by
  obtain ⟨d, rfl⟩ := Nat.exists_eq_add_of_le h
  rw [lsb_add, Nat.add_mul_mod_self_right, Nat.mod_eq_of_lt (lsb_lt _ _ _)]

theorem lsb_div (data : ByteArray) (pos m n : Nat) (h : m ≤ n) :
    lsb data pos n / 2 ^ m = lsb data (pos + m) (n - m) := by
  obtain ⟨d, rfl⟩ := Nat.exists_eq_add_of_le h
  rw [lsb_add, Nat.add_sub_cancel_left, Nat.add_mul_div_right _ _ (Nat.two_pow_pos m),
    Nat.div_eq_of_lt (lsb_lt _ _ _), Nat.zero_add]

/-- The first `n` bits from a byte boundary are the byte's low `n` bits. -/
theorem lsb_byte_mod (data : ByteArray) (i : Nat) :
    ∀ n, n ≤ 8 → lsb data (8 * i) n = data[i]!.toNat % 2 ^ n
  | 0, _ => by simp [lsb, Nat.mod_one]
  | n + 1, h => by
    rw [lsb, lsb_byte_mod data i n (by omega), Nat.mod_pow_succ, bitAt,
      show (8 * i + n) / 8 = i by omega, show (8 * i + n) % 8 = n by omega, Nat.shiftRight_eq_div_pow,
      Nat.mul_comm (2 ^ n), Zlib.get!_eq]

/-- Eight bits from a byte boundary are the byte. -/
theorem lsb_byte (data : ByteArray) (i : Nat) : lsb data (8 * i) 8 = data[i]!.toNat := by
  rw [lsb_byte_mod data i 8 (Nat.le_refl _), Nat.mod_eq_of_lt data[i]!.toNat_lt]

/-! ## The buffer -/

abbrev State := «core:deflate/InflateState»
abbrev Input := «core:linear/LinearArray<u8>»

/-- `st` with its buffer holding the `b` bits of `data` from bit `pos`. -/
def seek (st : State) (data : ByteArray) (pos b : Nat) : State :=
  { st with next := Int32.ofNat ((pos + b) / 8), hold := UInt64.ofNat (lsb data pos b), bits := Int32.ofNat b }

@[simp] theorem seek_hold (st : State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).hold = UInt64.ofNat (lsb data pos b) := rfl

@[simp] theorem seek_bits (st : State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).bits = Int32.ofNat b := rfl

@[simp] theorem seek_next (st : State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).next = Int32.ofNat ((pos + b) / 8) := rfl

@[simp] theorem seek_end (st : State) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).«end» = st.«end» := rfl

/-- A buffer of `b` bits from `pos` ends on a byte boundary within `data`, and
the piece from byte `a` it is read from, which the decoder counts in `i32`, has
fewer than `2 ^ 31` bytes. -/
def FitsIn (data : ByteArray) (a pos b : Nat) : Prop :=
  data.size - a < 2 ^ 31 ∧ (pos + b) % 8 = 0 ∧ pos + b ≤ data.size * 8 ∧ b ≤ 64

/-- `FitsIn` for all the input at once. -/
def Fits (data : ByteArray) (pos b : Nat) : Prop := FitsIn data 0 pos b

theorem lsb_lt_pow (data : ByteArray) (pos b m : Nat) (hb : b ≤ m) : lsb data pos b < 2 ^ m :=
  Nat.lt_of_lt_of_le (lsb_lt data pos b) (Nat.pow_le_pow_right (by decide) hb)

/-! ## A piece of the input

`InflateStream::update` decodes each piece of its input from a buffer of its
own, `data.extract a data.size`: what was left unread before it, then the piece,
where `data` is all the input it has been given. The bit buffer keeps the bits
it held across pieces, and a rewind to a symbol's start keeps bits pulled from
bytes before `a`. So the buffer's position is one in the whole input, and only
`next` counts from the piece. Decoding all the input at once is the piece from
`a = 0`. -/

/-- `st` with its buffer holding the `b` bits of `data` from bit `pos`, and
`next` counted from byte `a`, where the piece decoded from starts. -/
def seekIn (st : State) (data : ByteArray) (a pos b : Nat) : State :=
  { seek st data pos b with next := Int32.ofNat ((pos + b) / 8 - a) }

theorem seekIn_zero (st : State) (data : ByteArray) (pos b : Nat) : seekIn st data 0 pos b = seek st data pos b := by
  simp [seekIn, seek]

theorem bitAt_append (data more : ByteArray) (p : Nat) (h : p < data.size * 8) :
    bitAt (data ++ more) p = bitAt data p := by
  have h1 : p / 8 < data.size := by omega
  have h2 : p / 8 < (data ++ more).size := by rw [ByteArray.size_append]; omega
  have : (data ++ more).get! (p / 8) = data.get! (p / 8) := by
    simp only [ByteArray.get!, ByteArray.data_append]
    rw [getElem!_pos (data.data ++ more.data) _ (by simpa using h2), getElem!_pos data.data _ (by simpa using h1),
      Array.getElem_append_left]
  simp only [bitAt, this]

theorem lsb_append (data more : ByteArray) (p : Nat) : ∀ n, p + n ≤ data.size * 8 →
    lsb (data ++ more) p n = lsb data p n
  | 0, _ => rfl
  | n + 1, h => by rw [lsb, lsb, lsb_append data more p n (by omega), bitAt_append data more _ (by omega)]

/-- A bit of the input without its first `d` bytes is the bit `8 * d` further on. -/
theorem bitAt_drop (data : ByteArray) (d p : Nat) :
    bitAt (data.extract d data.size) p = bitAt data (p + 8 * d) := by
  unfold bitAt
  rw [show (p + 8 * d) / 8 = d + p / 8 by omega, show (p + 8 * d) % 8 = p % 8 by omega]
  congr 3
  simp only [ByteArray.get!]
  by_cases h : p / 8 < data.size - d
  · rw [getElem!_pos (data.extract d data.size).data _ (by simpa using h),
      getElem!_pos data.data _ (by simp; omega)]
    simp [ByteArray.data_extract]
  · rw [getElem!_neg (data.extract d data.size).data _ (by simpa using h),
      getElem!_neg data.data _ (by simp; omega)]

theorem lsb_drop (data : ByteArray) (d p : Nat) : ∀ n,
    lsb (data.extract d data.size) p n = lsb data (p + 8 * d) n
  | 0 => rfl
  | n + 1 => by simp only [lsb, lsb_drop data d p n, bitAt_drop, Nat.add_right_comm]

/-- Bits the buffer holds are the same in any input that starts with `data`. -/
theorem seekIn_append (st : State) (data more : ByteArray) (a pos b : Nat) (h : pos + b ≤ data.size * 8) :
    seekIn st (data ++ more) a pos b = seekIn st data a pos b := by
  simp only [seekIn, seek, lsb_append data more pos b h]

/-- A stop's state in `data`, once its unread bytes start the next piece and
`more` follows them: the same buffer in `data ++ more`, with `next` counted
from the byte past the buffer and `end` the next piece's. -/
theorem seekIn_reanchor (st : State) (data more : ByteArray) (a pos b : Nat) (e : Int32)
    (h : pos + b ≤ data.size * 8) :
    { seekIn st data a pos b with next := 0, «end» := e } =
      seekIn { st with «end» := e } (data ++ more) ((pos + b) / 8) pos b := by
  rw [seekIn_append _ data more _ _ _ h]
  simp only [seekIn, seek, Nat.sub_self]; rfl

@[simp] theorem seekIn_codes (st : State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).codes = st.codes := rfl

@[simp] theorem seekIn_hold (st : State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).hold = UInt64.ofNat (lsb data pos b) := rfl

@[simp] theorem seekIn_bits (st : State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).bits = Int32.ofNat b := rfl

@[simp] theorem seekIn_next (st : State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).next = Int32.ofNat ((pos + b) / 8 - a) := rfl

@[simp] theorem seekIn_end (st : State) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).«end» = st.«end» := rfl

theorem drop_bits_in_returns (st : State) (data : ByteArray) (a pos b n F : Nat) (H : Mem → Prop)
    (hf : FitsIn data a pos b) (hn : n ≤ b) (hn64 : n < 64) :
    Returns F («core:deflate/core:deflate/InflateState::drop_bits» (seekIn st data a pos b) (Int32.ofNat n))
      ((), seekIn st data a (pos + n) (b - n)) H := by
  obtain ⟨hs, -, -, hb⟩ := hf
  simp only [«core:deflate/core:deflate/InflateState::drop_bits», seekIn, seek, cast_i32_u64 n (by omega),
    u64_shr _ _ (lsb_lt_pow data pos b 64 hb) hn64, lsb_div data pos n b hn, i32_sub b n hn,
    show pos + n + (b - n) = pos + b by omega]
  exact Returns.pure _ _ _

theorem take_bits_in_returns (st : State) (data : ByteArray) (a pos b n F : Nat) (H : Mem → Prop)
    (hf : FitsIn data a pos b) (hn : n ≤ b) (hn31 : n < 31) :
    Returns F («core:deflate/core:deflate/InflateState::take_bits» (seekIn st data a pos b) (Int32.ofNat n))
      (Int32.ofNat (lsb data pos n), seekIn st data a (pos + n) (b - n)) H := by
  have hb := hf.2.2.2
  simp only [«core:deflate/core:deflate/InflateState::take_bits», «core:deflate/low_bits», seekIn_hold, u64_lit,
    cast_i32_u64 n (by omega), u64_low (lsb data pos b) n (lsb_lt_pow data pos b 64 hb) (by omega),
    lsb_mod data pos n b hn, cast_u64_i32 _ (lsb_lt_pow data pos n 31 (by omega)),
    pure_bind]
  exact Returns.bind (drop_bits_in_returns st data a pos b n F H hf hn (by omega)) (Returns.pure _ _ _)

/-! ## Pulling bytes -/

/-- A byte pulled into a buffer that ends on its boundary is the next eight bits. -/
theorem pull_hold (data : ByteArray) (pos c : Nat) (hc : c ≤ 56) (ha : (pos + c) % 8 = 0) :
    UInt64.ofNat (lsb data pos c) ||| (Wado.cast data[(pos + c) / 8]! : UInt64) <<<
        (Wado.cast (Int32.ofNat c) : UInt64) = UInt64.ofNat (lsb data pos (c + 8)) := by
  have hbyte := data[(pos + c) / 8]!.toNat_lt
  have hp : 2 ^ c ≤ 2 ^ 56 := Nat.pow_le_pow_right (by decide) hc
  have hb8 := lsb_byte data ((pos + c) / 8)
  rw [show 8 * ((pos + c) / 8) = pos + c by omega] at hb8
  rw [cast_u8_u64, cast_i32_u64 c (by omega), u64_or_shl _ _ _ (lsb_lt data pos c) (by omega)
    (by calc data[(pos + c) / 8]!.toNat * 2 ^ c < 256 * 2 ^ 56 :=
            Nat.mul_lt_mul_of_lt_of_le hbyte hp (Nat.two_pow_pos _)
          _ = 2 ^ 64 := by decide),
    lsb_add, hb8, Nat.add_comm]

/-! ## Pulling bytes from a piece of the input -/

/-- The piece's next byte, pulled into a buffer that ends on its boundary, is
the input's next eight bits, whether or not the bits held come from the piece. -/
theorem pull_hold_extract (data : ByteArray) (a e pos c : Nat) (hc : c ≤ 56) (ha : (pos + c) % 8 = 0)
    (hlo : a ≤ (pos + c) / 8) (hi : (pos + c) / 8 - a < (data.extract a e).size) :
    UInt64.ofNat (lsb data pos c) ||| (Wado.cast (data.extract a e)[(pos + c) / 8 - a]! : UInt64) <<<
        (Wado.cast (Int32.ofNat c) : UInt64) = UInt64.ofNat (lsb data pos (c + 8)) := by
  rw [extract_get! data a e _ hi, show a + ((pos + c) / 8 - a) = (pos + c) / 8 by omega]
  exact pull_hold data pos c hc ha

abbrev Unit' := «core:prelude/option.wado/Result<(),core:deflate/DeflateError>»

/-- The input buffer at `Pi` holds the piece of `data` from byte `a`. -/
abbrev Piece (data : ByteArray) (a Pi : Nat) (mem : Mem) : Prop :=
  Holds Pi (data.extract a data.size) 0 (data.extract a data.size).size mem

/-- The piece from byte 0 is all the input. -/
theorem piece_zero {data : ByteArray} {Pi : Nat} {mem : Mem} : Piece data 0 Pi mem ↔ Holds Pi data 0 data.size mem := by
  simp only [Piece, ByteArray.extract_zero_size]

/-- `need_bits` on a piece of the input from byte `a` pulls a byte at a time
until `n` bits are held, and fails where the input ends first: where `data` has
fewer than `n` bits from `pos`. -/
theorem need_bits_in_returns (st : State) (data : ByteArray) (input : Input) (P a pos b n F : Nat)
    (hp : input.block.ptr = Int32.ofNat P) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b)
    (he : st.«end» = Int32.ofNat (data.size - a)) (hn : n ≤ 57) (hF : 8 < F) :
    Returns F («core:deflate/core:deflate/InflateState::need_bits$unchecked» (seekIn st data a pos b) input
        (Int32.ofNat n))
      (if pos + n ≤ data.size * 8 then ((.Ok : Unit'), seekIn st data a pos (b + 8 * ((n - b + 7) / 8)))
       else (.Err .TruncatedDeflateData, seekIn st data a pos (data.size * 8 - pos)))
      (Piece data a P) := by
  obtain ⟨hs, ha, hw, hb⟩ := hf
  have hsz : (data.extract a data.size).size = data.size - a := by simp
  simp only [«core:deflate/core:deflate/InflateState::need_bits$unchecked»,
    «core:deflate/core:deflate/InflateState::need_bits$unchecked$loop_1».eq_unfold]
  let k := if pos + n ≤ data.size * 8 then (n - b + 7) / 8 else data.size - (pos + b) / 8
  have hk : ∀ i, i < k → b + 8 * i < n ∧ (pos + b) / 8 + i < data.size := by
    intro i hi; simp only [k] at hi; split at hi <;> omega
  refine Returns.bind (loop_leaves _ _ (fun i => (seekIn st data a pos (b + 8 * i), default)) k F
    (if pos + n ≤ data.size * 8 then 0 else 1) (seekIn st data a pos (b + 8 * k),
      if pos + n ≤ data.size * 8 then default else .Err .TruncatedDeflateData)
    (by simp [seekIn, seek]) (by simp only [k]; split <;> omega) ?_ ?_) ?_
  · intro i hi
    obtain ⟨hlt, hin⟩ := hk i hi
    simp (disch := omega) only [seekIn, seek, he, i32_lt, i32_beq, decide_true,
      Bool.not_true, Bool.false_eq_true, ↓reduceIte, hlt,
      show ¬ (pos + (b + 8 * i)) / 8 - a = data.size - a by omega, decide_false]
    refine Returns.bind (input_at_returns (data.extract a data.size) input P _ F hp (by rw [hsz]; omega)) ?_
    refine Returns.pure_of_eq ?_
    simp only [pull_hold_extract data a data.size pos (b + 8 * i) (by omega) (by omega) (by omega)
      (by rw [hsz]; omega), i32_lit, i32_add]
    congr 4
    omega
  · simp only [k]
    by_cases hin : pos + n ≤ data.size * 8
    · simp (disch := omega) only [hin, ↓reduceIte, seekIn, seek, i32_lt,
        show ¬ b + 8 * ((n - b + 7) / 8) < n by omega, decide_false, Bool.not_false]
      exact Returns.pure _ _ _
    · simp (disch := omega) only [hin, ↓reduceIte, seekIn, seek, he, i32_lt, i32_beq,
        show b + 8 * (data.size - (pos + b) / 8) < n by omega,
        show (pos + (b + 8 * (data.size - (pos + b) / 8))) / 8 - a = data.size - a by omega,
        decide_true, Bool.not_true, Bool.false_eq_true]
      exact Returns.pure _ _ _
  · simp only [k]
    by_cases hin : pos + n ≤ data.size * 8
    · simp only [hin, ↓reduceIte, show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true]
      exact Returns.pure _ _ _
    · simp only [hin, ↓reduceIte, show ((1 : Nat) == 1) = true from rfl,
        show b + 8 * (data.size - (pos + b) / 8) = data.size * 8 - pos by omega]
      exact Returns.pure _ _ _

theorem need_bits_checked_in_returns (st : State) (data : ByteArray) (input : Input) (P a pos b n F : Nat)
    (hp : input.block.ptr = Int32.ofNat P) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b)
    (he : st.«end» = Int32.ofNat (data.size - a)) (hn : n ≤ 57) (hF : 8 < F) :
    Returns F («core:deflate/core:deflate/InflateState::need_bits» (seekIn st data a pos b) input (Int32.ofNat n))
      (if pos + n ≤ data.size * 8 then ((.Ok : Unit'), seekIn st data a pos (b + 8 * ((n - b + 7) / 8)))
       else (.Err .TruncatedDeflateData, seekIn st data a pos (data.size * 8 - pos)))
      (Piece data a P) := by
  simp (disch := omega) only [«core:deflate/core:deflate/InflateState::need_bits», i32_lit, i32_le, hn,
    decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  refine Returns.bind (need_bits_in_returns st data input P a pos b n F hp hf hlo he hn hF) ?_
  split <;> exact Returns.pure _ _ _

theorem need_bits_checked_returns (st : State) (data : ByteArray) (input : Input) (P pos b n F : Nat)
    (hp : input.block.ptr = Int32.ofNat P) (hf : Fits data pos b)
    (he : st.«end» = Int32.ofNat data.size) (hn : n ≤ 57) (hF : 8 < F) :
    Returns F («core:deflate/core:deflate/InflateState::need_bits» (seek st data pos b) input (Int32.ofNat n))
      (if pos + n ≤ data.size * 8 then ((.Ok : Unit'), seek st data pos (b + 8 * ((n - b + 7) / 8)))
       else (.Err .TruncatedDeflateData, seek st data pos (data.size * 8 - pos)))
      (Holds P data 0 data.size) := by
  have h := need_bits_checked_in_returns st data input P 0 pos b n F hp hf (by omega) (by rw [he, Nat.sub_zero]) hn hF
  rw [show Piece data 0 P = Holds P data 0 data.size from funext fun _ => propext piece_zero] at h
  simp only [seekIn_zero] at h
  exact h

/-- Dropping to a byte boundary moves the position as a stored block's start
does (RFC 1951 section 3.2.4). -/
theorem drop_to_byte_boundary_in_returns (st : State) (data : ByteArray) (a pos b F : Nat) (H : Mem → Prop)
    (hf : FitsIn data a pos b) :
    Returns F («core:deflate/core:deflate/InflateState::drop_to_byte_boundary» (seekIn st data a pos b))
      ((), seekIn st data a ((pos + 7) / 8 * 8) (b - b % 8)) H := by
  obtain ⟨hs, ha, hw, hb⟩ := hf
  simp only [«core:deflate/core:deflate/InflateState::drop_to_byte_boundary», seekIn_bits,
    show (7 : Int32) = Int32.ofNat (2 ^ 3 - 1) from rfl, i32_and_low b 3 (by decide)]
  refine Returns.bind (drop_bits_in_returns st data a pos b (b % 2 ^ 3) F H ⟨hs, ha, hw, hb⟩ (Nat.mod_le _ _)
    (by omega)) ?_
  rw [show pos + b % 2 ^ 3 = (pos + 7) / 8 * 8 by omega, show b - b % 2 ^ 3 = b - b % 8 by rfl]
  exact Returns.pure _ _ _

/-! ## The spec's bits -/

theorem lsb_succ (data : ByteArray) (pos n : Nat) :
    lsb data pos (n + 1) = bitAt data pos + lsb data (pos + 1) n * 2 := by
  rw [Nat.add_comm n 1, lsb_add]; simp [lsb]

/-- The spec reads the same `n` bits, least significant first. -/
theorem bits_run (input : ByteArray) (w : Nat) :
    ∀ n (s : Zlib.State), s.pos + n ≤ input.size * 8 →
      Zlib.bits n ⟨input, w⟩ s = .ok (lsb input s.pos n) { s with pos := s.pos + n }
  | 0, s, _ => by simp [Zlib.bits, lsb]
  | n + 1, s, h => by
    have hs : s.pos / 8 < input.size := by omega
    simp only [Zlib.bits, Zlib.Dec.bind_run, bit_run input s hs]
    rw [bits_run input w n _ (by dsimp only; omega)]
    simp only [lsb_succ, Zlib.Dec.pure_run, Nat.add_assoc, Nat.add_comm 1 n]

/-- The spec fails where the input holds fewer than `n` bits from the position,
one bit past the input's end and with its output kept. -/
theorem bits_trunc (input : ByteArray) (w : Nat) :
    ∀ n (s : Zlib.State), s.pos ≤ input.size * 8 → input.size * 8 < s.pos + n →
      Zlib.bits n ⟨input, w⟩ s = .error .truncated { s with pos := input.size * 8 + 1 }
  | 0, s, _, h => by omega
  | n + 1, s, _, h => by
    by_cases hs : s.pos / 8 < input.size
    · simp only [Zlib.bits, Zlib.Dec.bind_run, bit_run input s hs]
      rw [bits_trunc input w n _ (by dsimp only; omega) (by dsimp only; omega)]
    · simp only [Zlib.bits, Zlib.Dec.bind_run, bit_trunc input s hs, show s.pos = input.size * 8 by omega]

end TranslatedInflateBits
