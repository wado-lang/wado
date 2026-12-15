import Zlib.BlockWrite
import Zlib.GzipWrite

/-!
# Writing the zlib (RFC 1950) and gzip (RFC 1952) containers

A container holds a raw DEFLATE stream between bytes of its own. The stream
ends inside a byte, which `packBits` pads with zero bits, and the container's
next field starts at the byte after it (`rawAt`).
-/

namespace Zlib.ContainerWrite

open Encode BlockWrite

/-! ## Bits as bytes -/

theorem bitsVal_congr {l1 l2 : List Bool} (h : ∀ r : Nat, l1[r]?.getD false = l2[r]?.getD false) :
    bitsVal l1 = bitsVal l2 := by
  apply Nat.eq_of_testBit_eq
  intro r
  rw [Nat.testBit_eq_decide_div_mod_eq, Nat.testBit_eq_decide_div_mod_eq, bitsVal_bit, bitsVal_bit, h]

/-- Byte `j` of one packing equals byte `k` of another where their bits do. -/
theorem packBits_byte (bs1 bs2 : List Bool) (j k : Nat) (hj : j < (packBits bs1).size) (hk : k < (packBits bs2).size)
    (h : ∀ r < 8, bs1[8 * j + r]?.getD false = bs2[8 * k + r]?.getD false) : (packBits bs1)[j] = (packBits bs2)[k] := by
  rw [packBits_getElem _ _ hj, packBits_getElem _ _ hk]
  congr 1
  apply bitsVal_congr
  intro r
  by_cases hr : r < 8
  · simpa [List.getElem?_take, List.getElem?_drop, hr] using h r hr
  · simp [List.getElem?_take, hr]

/-- Bits that fill whole bytes pack apart from what follows them. -/
theorem packBits_append (x y : List Bool) (hx : x.length % 8 = 0) :
    packBits (x ++ y) = packBits x ++ packBits y := by
  apply ByteArray.ext_getElem (by simp [packBits_size, ByteArray.size_append]; omega)
  intro k hk hk'
  have hs : (packBits x).size = x.length / 8 := by rw [packBits_size]; omega
  by_cases hkx : k < (packBits x).size
  · rw [ByteArray.getElem_append_left hkx]
    refine packBits_byte _ _ _ _ hk hkx fun r hr => ?_
    rw [List.getElem?_append_left (by omega)]
  · rw [ByteArray.getElem_append_right (by omega)]
    refine packBits_byte _ _ _ _ hk (by simp [ByteArray.size_append] at hk'; omega) fun r hr => ?_
    rw [List.getElem?_append_right (by omega)]
    congr 2
    omega

/-- Zero bits up to the next byte boundary change no byte. -/
theorem packBits_pad (s : List Bool) (n : Nat) (hn : s.length + n ≤ (s.length + 7) / 8 * 8) :
    packBits (s ++ List.replicate n false) = packBits s := by
  apply ByteArray.ext_getElem (by simp [packBits_size]; omega)
  intro k hk hk'
  refine packBits_byte _ _ _ _ hk hk' fun r hr => ?_
  by_cases h : 8 * k + r < s.length
  · rw [List.getElem?_append_left h]
  · rw [List.getElem?_append_right (by omega), List.getElem?_eq_none (l := s) (by omega)]
    by_cases h' : 8 * k + r - s.length < n <;> simp [h']

theorem packBits_bytesBits (a : List UInt8) : packBits (bytesBits a) = bytesOf a := by
  have h := extract_bytesBits [] [] a rfl
  simp only [List.nil_append, List.append_nil, List.length_nil, Nat.zero_div, Nat.zero_add] at h
  rw [show a.length = (packBits (bytesBits a)).size by rw [packBits_size, bytesBits_length]; omega,
    ByteArray.extract_zero_size] at h
  exact h

/-! ## The raw stream at a byte -/

theorem padBits_add8 (p : Nat) : padBits (p + 8) = padBits p := by
  simp only [padBits]
  congr 1
  omega

theorem bits_add8 (p : Nat) (final : Bool) (b : Block) : b.bits (p + 8) final = b.bits p final := by
  cases b <;> simp [Block.bits, storedBlock, show p + 8 + 3 = p + 3 + 8 by omega, padBits_add8]

/-- What a block writes depends on its bit position only within a byte. -/
theorem stream_add8 : ∀ (bs : List Block) (p : Nat), stream (p + 8) bs = stream p bs
  | [], _ => rfl
  | [b], p => by simp [stream, bits_add8]
  | b :: b' :: rest, p => by
    have e : ∀ q, stream q (b :: b' :: rest) = b.bits q false ++ stream (q + (b.bits q false).length) (b' :: rest) :=
      fun q => by rw [stream]; exact List.cons_ne_nil _ _
    rw [e, e, bits_add8, show p + 8 + (b.bits p false).length = p + (b.bits p false).length + 8 by omega,
      stream_add8 (b' :: rest)]

theorem stream_byte (bs : List Block) : ∀ k, stream (8 * k) bs = stream 0 bs
  | 0 => rfl
  | k + 1 => by rw [show 8 * (k + 1) = 8 * k + 8 by omega, stream_add8, stream_byte bs k]

/-- The bytes holding a stream, between any others, and how they read. -/
theorem packBits_between (a b : List UInt8) (s : List Bool) :
    bytesOf a ++ packBits s ++ bytesOf b =
      packBits (bytesBits a ++ (s ++ (List.replicate ((s.length + 7) / 8 * 8 - s.length) false ++ bytesBits b))) := by
  rw [packBits_append _ _ (by rw [bytesBits_length]; omega), packBits_bytesBits, ← List.append_assoc,
    packBits_append _ _ (by simp; omega), packBits_bytesBits, packBits_pad _ _ (by omega), ByteArray.append_assoc]

/-- Blocks that write tokens, between any bytes, inflate from the byte where
they start to what the tokens expand to; the index returned is that of the byte
after the one holding their last bit. -/
theorem rawAt_stream (a b : List UInt8) (bs : List Block) (hne : bs ≠ []) (w : Nat) (hok : ∀ b ∈ bs, b.Ok w)
    (res : List UInt8) (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) :
    rawAt (bytesOf a ++ packBits (stream 0 bs) ++ bytesOf b) a.length w =
      .ok (bytesOf res, a.length + (packBits (stream 0 bs)).size) := by
  have hlen := stream_length bs 0
  rw [packBits_between]
  generalize hpost : List.replicate _ false ++ bytesBits b = post
  have hsize := packBits_size (bytesBits a ++ (stream 0 bs ++ post))
  simp only [List.length_append, bytesBits_length] at hsize
  have hr := stream_runs w bs (8 * a.length) [] res ((packBits (bytesBits a ++ (stream 0 bs ++ post))).size * 8 + 1)
    hne hok hex (by omega) (bytesBits a) post (by rw [bytesBits_length])
  rw [stream_byte] at hr
  simp only [rawAt, inflateAt]
  rw [show (ByteArray.empty) = bytesOf [] from rfl, Nat.mul_comm a.length 8, ← List.append_assoc]
  rw [← List.append_assoc] at hr hsize
  simp only [ReaderT.run, StateT.run]
  rw [hr]
  simp [bind, Except.bind, pure, Except.pure, packBits_size]
  omega

theorem bytesOf_toList (x : ByteArray) : bytesOf x.data.toList = x := by simp [bytesOf]

/-- `rawAt_stream` with its bytes in a `ByteArray`. -/
theorem rawAt_between (a b : ByteArray) (bs : List Block) (hne : bs ≠ []) (w : Nat) (hok : ∀ b ∈ bs, b.Ok w)
    (res : List UInt8) (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) :
    rawAt (a ++ packBits (stream 0 bs) ++ b) a.size w = .ok (bytesOf res, a.size + (packBits (stream 0 bs)).size) := by
  have h := rawAt_stream a.data.toList b.data.toList bs hne w hok res hex
  rw [bytesOf_toList, bytesOf_toList, Array.length_toList] at h
  exact h

/-! ## zlib (RFC 1950) -/

/-- `v` in four bytes, "MOST-significant byte first". -/
def be32 (v : UInt32) : ByteArray :=
  ⟨#[(v.toNat / 16777216 % 256).toUInt8, (v.toNat / 65536 % 256).toUInt8, (v.toNat / 256 % 256).toUInt8,
    (v.toNat % 256).toUInt8]⟩

theorem be32_size (v : UInt32) : (be32 v).size = 4 := rfl

theorem u32be_at {x : ByteArray} {i : Nat} {v : UInt32} (h : At x i (be32 v)) : u32be x i = .ok v := by
  have b0 := h.byte (k := 0) (by rw [be32_size]; decide) "truncated trailer"
  have b1 := h.byte (k := 1) (by rw [be32_size]; decide) "truncated trailer"
  have b2 := h.byte (k := 2) (by rw [be32_size]; decide) "truncated trailer"
  have b3 := h.byte (k := 3) (by rw [be32_size]; decide) "truncated trailer"
  simp only [u32be, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range', b0, b1, b2, b3,
    List.forIn_cons, List.forIn_nil, bind, Except.bind, pure, Except.pure]
  have e0 : (be32 v)[0]! = (v.toNat / 16777216 % 256).toUInt8 := rfl
  have e1 : (be32 v)[1]! = (v.toNat / 65536 % 256).toUInt8 := rfl
  have e2 : (be32 v)[2]! = (v.toNat / 256 % 256).toUInt8 := rfl
  have e3 : (be32 v)[3]! = (v.toNat % 256).toUInt8 := rfl
  rw [e0, e1, e2, e3, toNat_toUInt8 (Nat.mod_lt _ (by decide)), toNat_toUInt8 (Nat.mod_lt _ (by decide)),
    toNat_toUInt8 (Nat.mod_lt _ (by decide)), toNat_toUInt8 (Nat.mod_lt _ (by decide))]
  have := v.toNat_lt
  congr 1
  apply UInt32.toNat_inj.mp
  simp only [Nat.toUInt32_eq, UInt32.toNat_ofNat', Nat.reducePow]
  omega

/-- CMF and FLG as section 2.3 requires a decompressor to check them: CM 8,
CINFO at most 7, the check bits that make `CMF*256 + FLG` "a multiple of 31",
and no preset dictionary. -/
def ZlibHeaderOk (cmf flg : Nat) : Prop :=
  cmf < 256 ∧ flg < 256 ∧ cmf % 16 = 8 ∧ cmf / 16 ≤ 7 ∧ (cmf * 256 + flg) % 31 = 0 ∧ flg &&& 0x20 = 0

/-- A zlib stream: CMF and FLG, the blocks, then the ADLER32 of `out`. -/
def zlibBytes (cmf flg : Nat) (bs : List Block) (out : ByteArray) : ByteArray :=
  ⟨#[cmf.toUInt8, flg.toUInt8]⟩ ++ packBits (stream 0 bs) ++ be32 (adler32 out)

/-- `zlibAt` reads a zlib stream back, whatever follows it, when its ADLER32 is
of what the blocks' tokens expand to and their distances reach no further than
CINFO's window: its output is that expansion, and it ends after ADLER32. -/
theorem zlibAt_zlibBytes (cmf flg : Nat) (hh : ZlibHeaderOk cmf flg) (bs : List Block) (hne : bs ≠ [])
    (hok : ∀ b ∈ bs, b.Ok (2 ^ (cmf / 16 + 8))) (res : List UInt8)
    (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) (rest : ByteArray) :
    zlibAt (zlibBytes cmf flg bs (bytesOf res) ++ rest) 0 = .ok (bytesOf res, (zlibBytes cmf flg bs (bytesOf res)).size) := by
  obtain ⟨hc, hf, hcm, hci, h31, hfd⟩ := hh
  unfold zlibBytes
  generalize hH : (⟨#[cmf.toUInt8, flg.toUInt8]⟩ : ByteArray) = H
  have hHs : H.size = 2 := by rw [← hH]; rfl
  have hx := (at_self (H ++ packBits (stream 0 bs) ++ be32 (adler32 (bytesOf res))) rest)
  have b0 := hx.left.left.byte (k := 0) (by rw [hHs]; decide) "truncated header"
  have b1 := hx.left.left.byte (k := 1) (by rw [hHs]; decide) "truncated header"
  have hT := hx.right
  have e0 : H[0]!.toNat = cmf := by rw [← hH]; exact toNat_toUInt8 hc
  have e1 : H[1]!.toNat = flg := by rw [← hH]; exact toNat_toUInt8 hf
  rw [e0, Nat.add_zero] at b0
  rw [e1] at b1
  rw [Nat.zero_add, ByteArray.size_append, hHs] at hT
  have hraw := rawAt_between H (be32 (adler32 (bytesOf res)) ++ rest) bs hne _ hok res hex
  rw [hHs, ← ByteArray.append_assoc] at hraw
  simp only [zlibAt, b0, b1, show (cmf % 16 != 8) = false by simp [hcm], show ¬ cmf / 16 > 7 by omega,
    show ((cmf * 256 + flg) % 31 != 0) = false by simp [h31], show (flg &&& 0x20 != 0) = false by simp [hfd],
    bind, Except.bind, Bool.false_eq_true, ↓reduceIte, Nat.zero_add, hraw, u32be_at hT, bne_self_eq_false,
    pure, Except.pure]
  simp [ByteArray.size_append, hHs, be32_size]

/-! ## gzip (RFC 1952) -/

theorem le32_size (v : UInt32) : (le32 v).size = 4 := by simp [le32, ByteArray.size_append, le16_size]

theorem byteAt_lt (x : ByteArray) (j : Nat) (w : String) (hj : j < x.size) : byteAt x j w = .ok x[j]!.toNat := by
  simp [byteAt, hj]

theorem u32le_at {x : ByteArray} {i : Nat} {v : UInt32} (h : At x i (le32 v)) : u32le x i = .ok v := by
  have hs := h.1
  rw [le32_size] at hs
  rw [← le32At_at h]
  simp only [u32le, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    byteAt_lt x _ _ (show i + 0 < x.size by omega), byteAt_lt x _ _ (show i + 1 < x.size by omega),
    byteAt_lt x _ _ (show i + 2 < x.size by omega), byteAt_lt x _ _ (show i + 3 < x.size by omega),
    List.forIn_cons, List.forIn_nil, bind, Except.bind, pure, Except.pure, le32At, get!_eq]
  rw [Nat.add_zero]
  congr 2
  omega

/-- A gzip member: its header, the blocks, then the CRC32 and ISIZE of `out`. -/
def gzipBytes (h : GzipHeader) (bs : List Block) (out : ByteArray) : ByteArray :=
  headerBytes h ++ packBits (stream 0 bs) ++ (le32 (crc32 out) ++ le32 out.size.toUInt32)

/-- `gzipAt` reads a gzip member back, whatever follows it, when its CRC32 and
ISIZE are of what the blocks' tokens expand to: its output is that expansion,
and it ends after ISIZE. -/
theorem gzipAt_gzipBytes (h : GzipHeader) (hw : WellFormed h) (bs : List Block) (hne : bs ≠ [])
    (hok : ∀ b ∈ bs, b.Ok 32768) (res : List UInt8) (hex : Lz77.expand (bs.flatMap Block.tokens) = some res)
    (rest : ByteArray) :
    gzipAt (gzipBytes h bs (bytesOf res) ++ rest) 0 = .ok (bytesOf res, (gzipBytes h bs (bytesOf res)).size) := by
  unfold gzipBytes
  generalize hT : le32 (crc32 (bytesOf res)) ++ le32 (bytesOf res).size.toUInt32 = T
  have hTs : T.size = 8 := by rw [← hT, ByteArray.size_append, le32_size, le32_size]
  have hx := (at_self (headerBytes h ++ packBits (stream 0 bs) ++ T) rest).right
  rw [Nat.zero_add, ByteArray.size_append, ← hT] at hx
  have hc := hx.left
  have hl := hx.right
  rw [le32_size] at hl
  rw [hT] at hc hl
  have hend : gzipHeaderEnd (headerBytes h ++ packBits (stream 0 bs) ++ T ++ rest) 0 = .ok (headerBytes h).size := by
    rw [gzipHeaderEnd_eq, ByteArray.append_assoc, ByteArray.append_assoc, gzipHeader_headerBytes h hw]
    rfl
  have hraw := rawAt_between (headerBytes h) (T ++ rest) bs hne 32768 hok res hex
  rw [← ByteArray.append_assoc] at hraw
  simp only [gzipAt, hend, show ¬ (headerBytes h).size > (headerBytes h ++ packBits (stream 0 bs) ++ T ++ rest).size by
      simp [ByteArray.size_append]; omega,
    bind, Except.bind, ↓reduceIte, hraw, u32le_at hc, u32le_at hl, bne_self_eq_false, Bool.false_eq_true,
    pure, Except.pure]
  simp [ByteArray.size_append, hTs]

/-! ## Through `decode` and `decompress` -/

theorem extract_rest (a rest : ByteArray) : (a ++ rest).extract a.size (a.size + rest.size) = rest :=
  ByteArray.extract_append_eq_right rfl rfl

theorem members_end (x out : ByteArray) (fuel : Nat) : decompress.members x out x.size fuel = .ok (out, x.size) := by
  have h : startsGzipMember x x.size = false := by simp [startsGzipMember]; omega
  cases fuel <;> simp [decompress.members, h]

/-- `decode` reads a zlib stream back and hands back the bytes after it. -/
theorem decode_zlibBytes (cmf flg : Nat) (hh : ZlibHeaderOk cmf flg) (bs : List Block) (hne : bs ≠ [])
    (hok : ∀ b ∈ bs, b.Ok (2 ^ (cmf / 16 + 8))) (res : List UInt8)
    (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) (rest : ByteArray) :
    decode .zlib (zlibBytes cmf flg bs (bytesOf res) ++ rest) = .ok (bytesOf res, rest) := by
  simp [decode, decodeAt, zlibAt_zlibBytes cmf flg hh bs hne hok res hex rest, bind, Except.bind, pure, Except.pure,
    extract_rest]

/-- `decode` reads a gzip member back and hands back the bytes after it. -/
theorem decode_gzipBytes (h : GzipHeader) (hw : WellFormed h) (bs : List Block) (hne : bs ≠ [])
    (hok : ∀ b ∈ bs, b.Ok 32768) (res : List UInt8) (hex : Lz77.expand (bs.flatMap Block.tokens) = some res)
    (rest : ByteArray) :
    decode .gzip (gzipBytes h bs (bytesOf res) ++ rest) = .ok (bytesOf res, rest) := by
  simp [decode, decodeAt, gzipAt_gzipBytes h hw bs hne hok res hex rest, bind, Except.bind, pure, Except.pure,
    extract_rest]

/-- A stream that is the whole input: `decode` returns its output with nothing
after it, and `decompress` its output. -/
theorem reads_whole {fmt : Format} {D out : ByteArray} (h : decodeAt fmt D 0 = .ok (out, D.size)) :
    decode fmt D = .ok (out, .empty) ∧ decompress fmt D = .ok out := by
  constructor
  · have := extract_rest D .empty
    rw [ByteArray.append_empty, ByteArray.size_empty, Nat.add_zero] at this
    simp [decode, h, bind, Except.bind, pure, Except.pure, this]
  · cases fmt <;> simp [decompress, h, members_end, bind, Except.bind, pure, Except.pure]

/-- A zlib stream that is the whole input is read as one stream. -/
theorem zlibAt_whole (cmf flg : Nat) (hh : ZlibHeaderOk cmf flg) (bs : List Block) (hne : bs ≠ [])
    (hok : ∀ b ∈ bs, b.Ok (2 ^ (cmf / 16 + 8))) (res : List UInt8)
    (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) :
    decodeAt .zlib (zlibBytes cmf flg bs (bytesOf res)) 0 =
      .ok (bytesOf res, (zlibBytes cmf flg bs (bytesOf res)).size) := by
  have h := zlibAt_zlibBytes cmf flg hh bs hne hok res hex .empty
  rwa [ByteArray.append_empty] at h

/-- Raw blocks that are the whole input are read as one stream, with a window
of 32768 bytes. -/
theorem rawAt_whole (bs : List Block) (hne : bs ≠ []) (hok : ∀ b ∈ bs, b.Ok 32768) (res : List UInt8)
    (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) :
    decodeAt .raw (packBits (stream 0 bs)) 0 = .ok (bytesOf res, (packBits (stream 0 bs)).size) := by
  have h := rawAt_between .empty .empty bs hne 32768 hok res hex
  simp only [ByteArray.empty_append, ByteArray.append_empty, ByteArray.size_empty, Nat.zero_add] at h
  exact h

/-- A gzip member that is the whole input is read as one stream. -/
theorem gzipAt_whole (h : GzipHeader) (hw : WellFormed h) (bs : List Block) (hne : bs ≠ [])
    (hok : ∀ b ∈ bs, b.Ok 32768) (res : List UInt8) (hex : Lz77.expand (bs.flatMap Block.tokens) = some res) :
    decodeAt .gzip (gzipBytes h bs (bytesOf res)) 0 = .ok (bytesOf res, (gzipBytes h bs (bytesOf res)).size) := by
  have hg := gzipAt_gzipBytes h hw bs hne hok res hex .empty
  rwa [ByteArray.append_empty] at hg

/-- info: 'Zlib.ContainerWrite.zlibAt_zlibBytes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms zlibAt_zlibBytes

/-- info: 'Zlib.ContainerWrite.gzipAt_gzipBytes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms gzipAt_gzipBytes

/-- info: 'Zlib.ContainerWrite.decode_zlibBytes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_zlibBytes

/-- info: 'Zlib.ContainerWrite.decode_gzipBytes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_gzipBytes

/-- info: 'Zlib.ContainerWrite.reads_whole' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms reads_whole

/-- info: 'Zlib.ContainerWrite.zlibAt_whole' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms zlibAt_whole

/-- info: 'Zlib.ContainerWrite.gzipAt_whole' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms gzipAt_whole

/-- info: 'Zlib.ContainerWrite.rawAt_whole' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms rawAt_whole

end Zlib.ContainerWrite
