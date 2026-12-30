import TranslatedInflateBlocks
import TranslatedCrc32
import TranslatedAdler32
import TranslatedInflateCopy

/-!
# `InflateStream::decode_body` decodes a member's blocks and sums them

`decode_body` runs `decode_blocks`, then extends the member's checksum and size
over what it wrote.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedLinear TranslatedInflateBlocks
  TranslatedInflateCopy
  TranslatedInflateReserve TranslatedInflateGrow TranslatedInflateFast TranslatedInflateNew

namespace TranslatedInflateStream

abbrev Fmt := «core:deflate/Format»

/-- The checksum a fresh member starts from. -/
def initChk : Fmt → UInt32
  | .Raw => 0
  | .Zlib => 1
  | .Gzip => 0

theorem initial_checksum_eq (f : Fmt) : «core:deflate/initial_checksum» f = pure (initChk f) := by
  cases f <;> rfl

/-- The checksum a member's trailer checks, of the member's output. -/
def chkOf : Fmt → ByteArray → UInt32
  | .Raw, _ => 0
  | .Zlib, out => adler32 out
  | .Gzip, out => crc32 out

/-- `out`, `s` bytes into a block: what the block's bytes from its start read
as, past the `s` before it. -/
def placed (s : Nat) (out : ByteArray) : ByteArray := ⟨Array.replicate s 0⟩ ++ out

theorem placed_size (s : Nat) : (⟨Array.replicate s 0⟩ : ByteArray).size = s := by
  simp [ByteArray.size]

theorem placed_get (s : Nat) (out : ByteArray) (i : Nat) (hi : i < out.size) :
    (placed s out)[s + i]! = out[i]! := by
  rw [placed, TranslatedInflateStored.append_get! _ _ _ (by rw [placed_size]; omega), placed_size]
  simp only [show ¬ s + i < s by omega, ↓reduceIte, Nat.add_sub_cancel_left]

theorem holds_placed {P s : Nat} {out : ByteArray} {mem : Mem} (h : Holds (P + s) out 0 out.size mem) :
    Holds P (placed s out) s (s + out.size) mem := by
  obtain ⟨h1, h2, h3⟩ := h
  refine ⟨by omega, by omega, fun k hk1 hk2 => ?_⟩
  have := h3 (k - s) (Nat.zero_le _) (by omega)
  rw [show P + s + (k - s) = P + k by omega, ← placed_get s out (k - s) (by omega),
    show s + (k - s) = k by omega] at this
  exact this

/-- What memory holds of the bytes past `out`, where it holds `out` and them. -/
theorem holds_suffix {P s : Nat} {out y : ByteArray} {mem : Mem}
    (h : Holds (P + s) (out ++ y) 0 (out ++ y).size mem) : Holds (P + (s + out.size)) y 0 y.size mem := by
  obtain ⟨h1, h2, h3⟩ := h
  rw [ByteArray.size_append] at h1 h2
  refine ⟨by omega, by omega, fun k _ hk => ?_⟩
  have := h3 (out.size + k) (Nat.zero_le _) (by rw [ByteArray.size_append]; omega)
  rwa [show P + s + (out.size + k) = P + (s + out.size) + k by omega, Zlib.Window.append_get_right] at this

theorem modStep_lt (d : ByteArray) : ∀ n q (s : Nat × Nat), s.1 < 65521 → s.2 < 65521 →
    (go TranslatedAdler32.modStep d n q s).1 < 65521 ∧ (go TranslatedAdler32.modStep d n q s).2 < 65521
  | 0, _, _, h1, h2 => ⟨h1, h2⟩
  | n + 1, q, _, _, _ => modStep_lt d n (q + 1) _ (Nat.mod_lt _ (by decide)) (Nat.mod_lt _ (by decide))

/-- `extend_checksum` over the `out` a member wrote at `s`, from its checksum
of the output `X` before it: the checksum of `X` then `out`. -/
theorem extend_from (fmt : Fmt) (X : ByteArray) (bytes : Lin) (P s : Nat) (out : ByteArray) (F : Nat)
    (hp : bytes.block.ptr = Int32.ofNat P) (hs : s + out.size < 2 ^ 31) (hF1 : max out.size 256 < F)
    (hF2 : out.size / 16 + 2049 ≤ F) (mem : Mem) (hm : Holds (P + s) out 0 out.size mem) :
    «core:deflate/extend_checksum» fmt (chkOf fmt X) bytes (Int32.ofNat s) (Int32.ofNat out.size) mem F =
      .ok (chkOf fmt (X ++ out), mem) := by
  have hh := holds_placed hm
  cases fmt with
  | Raw => rfl
  | Zlib =>
    simp only [«core:deflate/extend_checksum»]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (lowered_eq bytes mem F)]
    have hlt := modStep_lt X X.size 0 (1, 0) (by decide) (by decide)
    have had := TranslatedAdler32.unchecked_returns (placed s out) (viewOf bytes)
      P (TranslatedAdler32.G X 1 0 0 X.size).1 (TranslatedAdler32.G X 1 0 0 X.size).2 s out.size F hp hlt.1 hlt.2
      hs hF2 mem hh
    rw [show chkOf .Zlib X = _ from TranslatedAdler32.spec_eq_G X, TranslatedAllocator.bind_ok _ _ _ _ _ _ had,
      TranslatedAllocator.bind_ok _ _ _ _ _ _ (finish_eq bytes mem F)]
    show (pure _ : M UInt32) _ F = _
    rw [TranslatedAllocator.pure_ok]
    have hg : TranslatedAdler32.G (placed s out) (TranslatedAdler32.G X 1 0 0 X.size).1
        (TranslatedAdler32.G X 1 0 0 X.size).2 s out.size =
        TranslatedAdler32.G (X ++ out) 1 0 0 (X ++ out).size := by
      simp only [TranslatedAdler32.G, go_append]
      exact go_congr _ _ _ _ _ _ _ fun i hi => by rw [placed_get s out i hi, Nat.zero_add]
    rw [hg, chkOf, TranslatedAdler32.spec_eq_G]
  | Gzip =>
    simp only [«core:deflate/extend_checksum»]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (lowered_eq bytes mem F)]
    have hcrc := TranslatedCrc32.unchecked_returns (placed s out) (viewOf bytes)
      P s out.size F (chkOf .Gzip X) hp hs hF1 mem hh
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hcrc,
      TranslatedAllocator.bind_ok _ _ _ _ _ _ (finish_eq bytes mem F)]
    show (pure _ : M UInt32) _ F = _
    rw [TranslatedAllocator.pure_ok]
    have hg : go crcByte (placed s out) out.size s (chkOf .Gzip X ^^^ 0xFFFFFFFF) =
        go crcByte out out.size 0 (chkOf .Gzip X ^^^ 0xFFFFFFFF) :=
      go_congr _ _ _ _ _ _ _ fun i hi => by rw [placed_get s out i hi, Nat.zero_add]
    rw [hg, chkOf, chkOf, crc32, crc32, foldl_go, foldl_go, go_append, UInt32.xor_assoc, UInt32.xor_self,
      UInt32.xor_zero]

theorem chkOf_empty (fmt : Fmt) : chkOf fmt .empty = initChk fmt := by cases fmt <;> rfl

<<<<<<< HEAD
/-- `extend_checksum` over the `out` a member wrote at `s`, from the checksum
the member started from: the member's checksum. -/
theorem extend_eq (fmt : Fmt) (bytes : Lin) (P s : Nat) (out : ByteArray) (F : Nat)
    (hp : bytes.block.ptr = Int32.ofNat P) (hs : s + out.size < 2 ^ 31) (hF1 : max out.size 256 < F)
    (hF2 : out.size / 16 + 2049 ≤ F) (mem : Mem) (hm : Holds (P + s) out 0 out.size mem) :
    «core:deflate/extend_checksum» fmt (initChk fmt) bytes (Int32.ofNat s) (Int32.ofNat out.size) mem F =
      .ok (chkOf fmt out, mem) := by
  have h := extend_from fmt .empty bytes P s out F hp hs hF1 hF2 mem hm
  rwa [chkOf_empty, ByteArray.empty_append] at h
||||||| 1f1d39c1f67
/-- `extend_checksum` over the `out` a member wrote at `s`, from the checksum
the member started from: the member's checksum, the cells aside. -/
theorem extend_eq (fmt : Fmt) (bytes : Lin) (P s : Nat) (out : ByteArray) (F : Nat)
    (hp : bytes.block.ptr = Int32.ofNat P) (hs : s + out.size < 2 ^ 31) (hF1 : max out.size 256 < F)
    (hF2 : out.size / 16 + 2049 ≤ F) (mem : Mem) (hm : Holds (P + s) out 0 out.size mem) :
    ∃ c, «core:deflate/extend_checksum» fmt (initChk fmt) bytes (Int32.ofNat s) (Int32.ofNat out.size) mem F =
      .ok (chkOf fmt out, { mem with cells := c }) := by
  have h := extend_from fmt .empty bytes P s out F hp hs hF1 hF2 mem hm
  rwa [chkOf_empty, ByteArray.empty_append] at h
=======
/-- Of an output that holds `out` and then `y`: `y` is under 2^31 bytes, and
`extend_checksum` over it, from the checksum of `X`, is the checksum of `X`
then `y`, the cells aside. -/
theorem OutG.extend {base s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out y : ByteArray} {mem : Mem} {F : Nat} (fmt : Fmt) (X : ByteArray)
    (h : OutG base s pre S E Fr bytes (out ++ y) mem) (hF : 2 ^ 31 < F) :
    y.size < 2 ^ 31 ∧ ∃ c, «core:deflate/extend_checksum» fmt (chkOf fmt X) bytes (Int32.ofNat (s + out.size))
      (Int32.ofNat y.size) mem F = .ok (chkOf fmt (X ++ y), { mem with cells := c }) := by
  obtain ⟨P, B, cap, hp, -, hcap, hcB, hB31, -, -, -, hH⟩ := h
  have hy : (out ++ y).size = out.size + y.size := ByteArray.size_append
  exact ⟨by omega, extend_from fmt X bytes P (s + out.size) y F (by rw [hp]) (by omega) (by omega) (by omega) mem
    (holds_suffix hH)⟩
>>>>>>> origin/main

<<<<<<< HEAD
/-- How `decode_body` leaves: as `decode_blocks` does, with the member's
checksum and size past its last block. -/
||||||| 1f1d39c1f67
/-- The output and the heap around it read no cell. -/
theorem OutG.recells {base s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (hFr : ∀ m (c : Array Int), Fr m → Fr { m with cells := c })
    (h : OutG base s pre S E Fr bytes out mem) (c : Array Int) :
    OutG base s pre S E Fr bytes out { mem with cells := c } := by
  obtain ⟨P, B, cap, h1, h2, h3, h4, h5, h6, h7, ⟨hb1, hb2, hb3, hF, hp, hO, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  exact ⟨P, B, cap, h1, h2, h3, h4, h5, h6, h7, ⟨hb1, hb2, hb3, hFr _ c hF, hp, hO, hS, hA, bs, bins, fr, k,
    TranslatedAllocator.heap_recell hh c, hfr, hk⟩, hH⟩

/-- How `decode_body` leaves: as `decode_blocks` does, with the member's
checksum and size past its last block. -/
=======
/-- The output and the heap around it read no cell. -/
theorem OutG.recells {base s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (hFr : ∀ m (c : Array Int), Fr m → Fr { m with cells := c })
    (h : OutG base s pre S E Fr bytes out mem) (c : Array Int) :
    OutG base s pre S E Fr bytes out { mem with cells := c } := by
  obtain ⟨P, B, cap, h1, h2, h3, h4, h5, h6, h7, ⟨hb1, hb2, hb3, hF, hp, hO, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  exact ⟨P, B, cap, h1, h2, h3, h4, h5, h6, h7, ⟨hb1, hb2, hb3, hFr _ c hF, hp, hO, hS, hA, bs, bins, fr, k,
    TranslatedAllocator.heap_recell hh c, hfr, hk⟩, hH⟩

/-- How `decode_body` leaves, from a member's output `out0` with the checksum
of `X` and the size `t`: as `decode_blocks` does, with the output `out0` and
the bytes `y` it wrote, the checksum of `X` then `y`, and the size `t` plus
`y`'s. -/
def BodyFrom (data : ByteArray) (a Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) (run0 : Run) (out0 X : ByteArray) (t : UInt32) :
    RU × IS → Mem → Prop
  | (.Err e, z'), mem => ErrOk R s mx e ∧ ∃ st o' blk lb bytes y,
      z' = { withB z st o' blk lb with checksum := chkOf z.format (X ++ y), total := t + UInt32.ofNat y.size } ∧
      st.codes = codesAt Q ∧ st.«$moved» = false ∧ o' = outWith o bytes (s + (out0 ++ y).size) ∧
      OutG base s pre (blks Pi mi Q) E (Piece data a Pi) bytes (out0 ++ y) mem ∧
      (e = .TruncatedDeflateData → Stop data a w run0 Q st blk lb (out0 ++ y) mem ∧ s + (out0 ++ y).size ≤ mx)
  | (.Ok, z'), mem => ∃ st pos b bytes y, R = .ok () ⟨pos, out0 ++ y⟩ ∧ s + (out0 ++ y).size ≤ mx ∧
      Base st data a Q ∧ FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧
      z' = { withB z (seekIn st data a ((pos + 7) / 8 * 8) 0) (outWith o bytes (s + (out0 ++ y).size)) .None true
        with checksum := chkOf z.format (X ++ y), total := t + UInt32.ofNat y.size } ∧
      OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes (out0 ++ y) mem

/-- How `decode_body` leaves a member it decodes whole: as `decode_blocks`
does, with the member's checksum and size past its last block. -/
>>>>>>> origin/main
def BodyDone (data : ByteArray) (a Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) (run0 : Run) : RU × IS → Mem → Prop
  | (.Err e, z'), mem => ErrOk R s mx e ∧ ∃ st o' blk lb bytes out ck tot,
      z' = { withB z st o' blk lb with checksum := ck, total := tot } ∧
      st.codes = codesAt Q ∧ st.«$moved» = false ∧ o' = outWith o bytes (s + out.size) ∧
      OutG base s pre (blks Pi mi Q) E (Piece data a Pi) bytes out mem ∧
      (e = .TruncatedDeflateData → Stop data a w run0 Q st blk lb out mem ∧ s + out.size ≤ mx)
  | (.Ok, z'), mem => ∃ st pos b out bytes, R = .ok () ⟨pos, out⟩ ∧ s + out.size ≤ mx ∧ Base st data a Q ∧
      FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧
      z' = { withB z (seekIn st data a ((pos + 7) / 8 * 8) 0) (outWith o bytes (s + out.size)) .None true with
        checksum := chkOf z.format out, total := UInt32.ofNat out.size } ∧
      OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem

theorem BodyFrom.whole {data : ByteArray} {a Pi mi Q : Nat} {z : IS} {o : Output} {base s mx w : Nat}
    {pre : ByteArray} {E : List (Nat × Nat)} {R : Zlib.Result Unit} {run0 : Run} {r : RU × IS} {mem : Mem}
    (h : BodyFrom data a Pi mi Q z o base s mx w pre E R run0 .empty .empty 0 r mem) :
    BodyDone data a Pi mi Q z o base s mx w pre E R run0 r mem := by
  obtain ⟨_ | e, z'⟩ := r
  · obtain ⟨st, pos, b, bytes, y, hR, hs, hB, hf, hlo, hb, rfl, hO⟩ := h
    rw [ByteArray.empty_append] at hR hs hO
    refine ⟨st, pos, b, y, bytes, hR, hs, hB, hf, hlo, hb, ?_, hO⟩
    simp only [ByteArray.empty_append, UInt32.zero_add]
  · obtain ⟨he, st, o', blk, lb, bytes, y, rfl, hc, hm, rfl, hO, hS⟩ := h
    rw [ByteArray.empty_append] at hO hS
    exact ⟨he, st, _, blk, lb, bytes, y, _, _, rfl, hc, hm, by rw [ByteArray.empty_append], hO, hS⟩

section
variable {input : Input} {data : ByteArray} {a Pi mi Q : Nat} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray}
  {E : List (Nat × Nat)}

/-- `decode_body`, on a member's stream `z` stopped at `pos` in the piece of
the input from byte `a` with `out` written, the block `z.block` in hand, and
the checksum of `X` and the size `t` so far, decodes on as the spec's run `k`
from there does, and sums what it writes. -/
theorem decode_body_resumes (L : Loop input data a Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} {k : Dec Unit} (z : IS)
    (X : ByteArray) (t : UInt32) (hst : z.state = st) (hout : z.output = outWith o bytes (s + out.size))
    (hseek : st = seekIn st data a pos b) (hB : Base st data a Q) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b)
    (hb : b < 8) (hs : s + out.size ≤ mx) (hR : k ⟨data, w⟩ ⟨pos, out⟩ = R) (hck : z.checksum = chkOf z.format X)
    (htot : z.total = t) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_body» z input)
      (fun mem => OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧
        Cont st Q mem pos b z.block z.last_block k)
      (BodyFrom data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out X t) := by
  simp only [«core:deflate/core:deflate/InflateStream::decode_body»]
  refine Reaches.bind (decode_blocks_resumes L R hc z hst hout hseek hB hf hlo hb hs hR) ?_
  rintro ⟨r, z'⟩ mem hD
  have hlen : ∀ y : ByteArray, Int32.ofNat (s + (out ++ y).size) - Int32.ofNat (s + out.size) =
      Int32.ofNat y.size := fun y => by
    rw [ByteArray.size_append, i32_sub _ _ (by omega), show s + (out.size + y.size) - (s + out.size) = y.size by omega]
  rcases r with _ | e
  · obtain ⟨st', pos', b', out', bytes', hRo, hs', hB', hf', hlo', hb', rfl, hO, y, rfl⟩ := hD
    obtain ⟨hy, c, hx⟩ := OutG.extend z.format X hO hFo
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    refine ⟨_, _, rfl, st', pos', b', bytes', y, hRo, hs', hB', hf', hlo', hb', ?_,
      OutG.recells (fun _ _ h => h) hO c⟩
    simp only [withB, outWith, htot, cast_i32_u32 _ hy]
  · obtain ⟨he, st', o', blk, lb, bytes', out', rfl, hc', hm', rfl, hO, hS, y, rfl⟩ := hD
    obtain ⟨hy, c, hx⟩ := OutG.extend z.format X hO hFo
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    refine ⟨_, _, rfl, he, st', _, blk, lb, bytes', y, ?_, hc', hm', rfl,
      OutG.recells (fun _ _ h => h) hO c, fun h => ⟨(hS h).1.recells c, (hS h).2⟩⟩
    simp only [withB, outWith, htot, cast_i32_u32 _ hy]

/-- `decode_body`, on a member's stream `z` whose blocks start at `pos` in the
piece of the input from byte `a`, decodes them as the spec's `blocks` does, and
sums what they write. -/
theorem decode_body_runs (L : Loop input data a Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) {st : St} {pos b : Nat} {bytes : Arr} (z : IS)
    (hst : z.state = seekIn st data a pos b) (hout : z.output = outWith o bytes s) (hblk : z.block = .None)
    (hB : Base st data a Q) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hs : s ≤ mx)
    (hR : blocks (data.size * 8 + 1) ⟨data, w⟩ ⟨pos, .empty⟩ = R) (hck : z.checksum = initChk z.format)
    (htot : z.total = 0) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_body» z input)
      (OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes .empty)
      (BodyDone data a Pi mi Q z o base s mx w pre E R (restFrom data w ⟨pos, .empty⟩)) := by
<<<<<<< HEAD
  have hmx := L.oq.hmx
  simp only [«core:deflate/core:deflate/InflateStream::decode_body»]
  refine Reaches.bind (decode_blocks_runs L R hc z hst (by rw [hout]; simp) hblk hB hf hlo hb (by simpa using hs)
    hR) ?_
  rintro ⟨r, z'⟩ mem hD
  rcases r with _ | e
  · obtain ⟨st', pos', b', out', bytes', hRo, hs', hB', hf', hlo', hb', rfl, hO⟩ := hD
    obtain ⟨P, B, cap, hp, -, -, -, -, -, -, -, hH⟩ := id hO
    have hlen : Int32.ofNat (s + out'.size) - Int32.ofNat s = Int32.ofNat out'.size := by
      rw [i32_sub _ _ (by omega), Nat.add_sub_cancel_left]
    have hx := extend_eq z.format bytes' P s out' F (by rw [hp]) (by omega) (by omega) (by omega) mem hH
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    refine ⟨_, _, rfl, st', pos', b', out', bytes', hRo, hs', hB', hf', hlo', hb', ?_, hO⟩
    simp only [withB, outWith, htot, cast_i32_u32 _ (show out'.size < 2 ^ 31 by omega), UInt32.zero_add]
  · obtain ⟨he, st', o', blk, lb, bytes', out', rfl, hc', hm', rfl, hO, hS⟩ := hD
    obtain ⟨P, B, cap, hp, -, hcap, hcB, hB31, -, -, -, hH⟩ := id hO
    have hlen : Int32.ofNat (s + out'.size) - Int32.ofNat s = Int32.ofNat out'.size := by
      rw [i32_sub _ _ (by omega), Nat.add_sub_cancel_left]
    have hx := extend_eq z.format bytes' P s out' F (by rw [hp]) (by omega) (by omega) (by omega) mem hH
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    exact ⟨_, _, rfl, he, st', _, blk, lb, bytes', out', _, _, rfl, hc', hm', rfl, hO, hS⟩
||||||| 1f1d39c1f67
  have hmx := L.oq.hmx
  simp only [«core:deflate/core:deflate/InflateStream::decode_body»]
  refine Reaches.bind (decode_blocks_runs L R hc z hst (by rw [hout]; simp) hblk hB hf hlo hb (by simpa using hs)
    hR) ?_
  rintro ⟨r, z'⟩ mem hD
  rcases r with _ | e
  · obtain ⟨st', pos', b', out', bytes', hRo, hs', hB', hf', hlo', hb', rfl, hO⟩ := hD
    obtain ⟨P, B, cap, hp, -, -, -, -, -, -, -, hH⟩ := id hO
    have hlen : Int32.ofNat (s + out'.size) - Int32.ofNat s = Int32.ofNat out'.size := by
      rw [i32_sub _ _ (by omega), Nat.add_sub_cancel_left]
    obtain ⟨c, hx⟩ := extend_eq z.format bytes' P s out' F (by rw [hp]) (by omega) (by omega) (by omega) mem hH
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    refine ⟨_, _, rfl, st', pos', b', out', bytes', hRo, hs', hB', hf', hlo', hb', ?_,
      OutG.recells (fun _ _ h => h) hO c⟩
    simp only [withB, outWith, htot, cast_i32_u32 _ (show out'.size < 2 ^ 31 by omega), UInt32.zero_add]
  · obtain ⟨he, st', o', blk, lb, bytes', out', rfl, hc', hm', rfl, hO, hS⟩ := hD
    obtain ⟨P, B, cap, hp, -, hcap, hcB, hB31, -, -, -, hH⟩ := id hO
    have hlen : Int32.ofNat (s + out'.size) - Int32.ofNat s = Int32.ofNat out'.size := by
      rw [i32_sub _ _ (by omega), Nat.add_sub_cancel_left]
    obtain ⟨c, hx⟩ := extend_eq z.format bytes' P s out' F (by rw [hp]) (by omega) (by omega) (by omega) mem hH
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    exact ⟨_, _, rfl, he, st', _, blk, lb, bytes', out', _, _, rfl, hc', hm', rfl,
      OutG.recells (fun _ _ h => h) hO c, fun h => (hS h).recells c⟩
=======
  have hpos : pos ≤ data.size * 8 := by have := hf.2.2.1; omega
  refine (decode_body_resumes (out := .empty) (k := Zlib.Resume.rest) L R hc z .empty 0 hst (by rw [hout]; simp) rfl
    (hB.of rfl rfl rfl rfl rfl) hf hlo hb (by simpa using hs) ?_ (by rw [hck, chkOf_empty]) htot hFo).mono
    (fun _ h => ⟨OutG.imp h fun h => ⟨h.1, fun e => fixedTabs_seekIn data a pos b (h.2 e)⟩, by rw [hblk]; rfl⟩)
    (fun _ _ h => BodyFrom.whole h)
  rw [← hR]; exact rest_blocks (by omega)
>>>>>>> origin/main

end

/-! ## `decode_parts` -/

abbrev Part := «core:deflate/Part»
abbrev RP := «core:prelude/option.wado/Result<core:deflate/Part,core:deflate/DeflateError>»

/-- A pass of `decode_parts`'s loop: one part of the member. -/
def parts (input : Input) : IS × RU → Wado.M (Step (IS × RU)) :=
  «core:deflate/core:deflate/InflateStream::decode_parts$loop_1» input

/-- What a pass does once a part's reader answered the next part. -/
def nextPart (r : RU) : RP × IS → Wado.M (Step (IS × RU))
  | (.Ok p, z') => pure (.next ({ z' with part := p }, r))
  | (.Err e, z') => pure (.done 1 (z', .Err e))

/-- What a pass does once the part it ran ended, with `p` the part after it. -/
def afterPart (r : RU) (p : IS → Part) : RU × IS → Wado.M (Step (IS × RU))
  | (.Ok, z') => pure (.next ({ z' with part := p z' }, r))
  | (.Err e, z') => pure (.done 1 (z', .Err e))

theorem parts_header (input : Input) (z : IS) (r : RU) (h : z.part = .Header) :
    parts input (z, r) = «core:deflate/core:deflate/InflateStream::read_header» z input >>= nextPart r := by
  simp only [parts, «core:deflate/core:deflate/InflateStream::decode_parts$loop_1», h]
  congr 1
  funext ⟨res, z'⟩
  rcases res with p | e <;> rfl

theorem parts_fields (input : Input) (z : IS) (r : RU) (fl : UInt8) (h : z.part = .Fields fl) :
    parts input (z, r) = «core:deflate/core:deflate/InflateStream::open_field» z input fl >>= nextPart r := by
  simp only [parts, «core:deflate/core:deflate/InflateStream::decode_parts$loop_1», h]
  congr 1
  funext ⟨res, z'⟩
  rcases res with p | e <;> rfl

theorem parts_body (input : Input) (z : IS) (r : RU) (h : z.part = .Body) :
    parts input (z, r) = «core:deflate/core:deflate/InflateStream::decode_body» z input >>=
      afterPart r (fun z' => if z'.format == .Raw then .End else .Trailer) := by
  simp only [parts, «core:deflate/core:deflate/InflateStream::decode_parts$loop_1», h]
  congr 1
  funext ⟨res, z'⟩
  rcases res with _ | e <;> rfl

theorem parts_trailer (input : Input) (z : IS) (r : RU) (h : z.part = .Trailer) :
    parts input (z, r) = «core:deflate/core:deflate/InflateStream::check_trailer» z input >>=
      afterPart r (fun _ => .End) := by
  simp only [parts, «core:deflate/core:deflate/InflateStream::decode_parts$loop_1», h]
  congr 1
  funext ⟨res, z'⟩
  rcases res with _ | e <;> rfl

theorem parts_end (input : Input) (z : IS) (r : RU) (h : z.part = .End) :
    parts input (z, r) = pure (.done 1 (z, .Ok)) := by
  simp only [parts, «core:deflate/core:deflate/InflateStream::decode_parts$loop_1», h]

/-- A pass that goes on to `S'`, then a loop from there with `G` fuel that
reaches `Q`: the loop from the pass with one more. -/
theorem loopN_step {σ : Type} {body : σ → M (Step σ)} {G F : Nat} {s : σ} {P : Mem → Prop}
    {Q : Nat × σ → Mem → Prop} {S' : σ → Mem → Prop}
    (h1 : Reaches F (body s) P (fun r mem => match r with
      | .next s' => S' s' mem
      | .done e z => Q (e, z) mem))
    (h2 : ∀ s', Reaches F (loopN body G s') (S' s') Q) :
    Reaches F (loopN body (G + 1) s) P Q := by
  intro mem hm
  obtain ⟨r, mem1, e1, h1⟩ := h1 mem hm
  simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, e1]
  cases r with
  | next s' => exact h2 s' mem1 h1
  | done e z => exact ⟨(e, z), mem1, rfl, h1⟩

theorem reaches_loop {σ : Type} {body : σ → M (Step σ)} {F : Nat} {s : σ} {P : Mem → Prop}
    {Q : Nat × σ → Mem → Prop} (h : Reaches F (loopN body F s) P Q) : Reaches F (Wado.loop s body) P Q :=
  fun mem hm => h mem hm

/-- `decode_parts`, from a loop that leaves with exit `1`. -/
theorem decode_parts_of {input : Input} {F : Nat} {z : IS} {P : Mem → Prop} {Q : RU × IS → Mem → Prop}
    (h : Reaches F (loopN (parts input) F (z, default)) P
      (fun r mem => r.1 = 1 ∧ Q (r.2.2, r.2.1) mem)) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input) P Q := by
  simp only [«core:deflate/core:deflate/InflateStream::decode_parts»]
  refine Reaches.bind (reaches_loop h) ?_
  rintro ⟨e, z', r⟩ mem ⟨rfl, hq⟩
  exact ⟨_, mem, rfl, hq⟩

theorem loopN_step' {σ : Type} {body : σ → M (Step σ)} {G F : Nat} {s : σ} {P : Mem → Prop}
    {Q : Nat × σ → Mem → Prop} {S' : σ → Mem → Prop} (hG : 1 ≤ G)
    (h1 : Reaches F (body s) P (fun r mem => match r with
      | .next s' => S' s' mem
      | .done e z => Q (e, z) mem))
    (h2 : ∀ s', Reaches F (loopN body (G - 1) s') (S' s') Q) :
    Reaches F (loopN body G s) P Q := by
  obtain ⟨G', rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
  exact loopN_step h1 h2

/-- The last pass, at `End`. -/
theorem loop_end {input : Input} {G F : Nat} {z : IS} {r : RU} {P : Mem → Prop} {Q : Nat × (IS × RU) → Mem → Prop}
    (hG : 1 ≤ G) (h : z.part = .End) (hQ : ∀ mem, P mem → Q (1, (z, .Ok)) mem) :
    Reaches F (loopN (parts input) G (z, r)) P Q :=
  loopN_step' (S' := fun _ _ => False) hG (by rw [parts_end input z r h]; exact reaches_pure hQ)
    fun _ _ h => h.elim

/-! ## A member's stream -/

/-- The spec's format of a stream's. -/
def specFmt : Fmt → Zlib.Format
  | .Raw => .raw
  | .Zlib => .zlib
  | .Gzip => .gzip

/-- A stream at a member's start: no part of it read, its checksum and size
fresh, and its state's buffer empty, the table block at `Q`. -/
structure Fresh (data : ByteArray) (Q : Nat) (fmt : Fmt) (z : IS) (o : Output) (bytes : Arr) (s : Nat) (st : St) :
    Prop where
  hfmt : z.format = fmt
  hck : z.checksum = initChk fmt
  htot : z.total = 0
  hblk : z.block = .None
  hst : z.state = st
  hB : Base st data 0 Q
  hhold : st.hold = 0
  hbits : st.bits = 0
  hout : z.output = outWith o bytes s
  hwin : z.window = 32768

theorem seek_start (st : St) (data : ByteArray) (t : Nat) (hh : st.hold = 0) (hb : st.bits = 0)
    (he : st.«end» = Int32.ofNat data.size) :
    { st with next := Int32.ofNat t, «end» := Int32.ofNat data.size } = seek st data (t * 8) 0 := by
  cases st
  simp only at hh hb he
  subst hh hb he
  simp only [seek, lsb, Nat.add_zero, Nat.mul_div_cancel _ (show 0 < 8 by decide)]
  rfl

/-- The tables a state keeps, past a move of its position. -/
theorem kept_pos {data : ByteArray} {a Pi Q : Nat} {st : St} (n e : Int32) (h : UInt64) (b : Int32) {mem : Mem}
    (hk : Kept data a Pi Q st mem) : Kept data a Pi Q { st with next := n, «end» := e, hold := h, bits := b } mem :=
  ⟨hk.1, fun hf => fixedTabs_pos n e h b (hk.2 hf)⟩

theorem kept_seek {data : ByteArray} {a Pi Q : Nat} {st : St} (p b : Nat) {mem : Mem}
    (hk : Kept data a Pi Q st mem) : Kept data a Pi Q (seekIn st data a p b) mem :=
  kept_pos (st := st) _ st.«end» _ _ hk

theorem base_pos {data : ByteArray} {a Q : Nat} {st : St} (n : Int32) (h : UInt64) (b : Int32)
    (hB : Base st data a Q) : Base { st with next := n, hold := h, bits := b } data a Q :=
  hB.of rfl rfl rfl rfl rfl

def withWin (o : Output) (w : Int32) : Output := { o with window := w }

/-- The stream `z` past a member's end. -/
def ended (z : IS) (st : St) (o : Output) (lb : Bool) (c tt : UInt32) (h : «core:deflate/GzipHeader») : IS :=
  { z with
    state := st, output := o, part := .End, block := .None, last_block := lb, checksum := c, total := tt,
    header := h }

/-- How `decode_whole` leaves the member at `t`, for the spec's stream there:
past it with the spec's output within `max`, or on an error where the spec
errs or passes `max`. The stream's other fields are `z`'s, and the table block
the state's. `Hd` holds of the header a member that ends leaves, only a zlib
header changes the window, and the member ends within the input. -/
def WDone (fmt : Fmt) (data : ByteArray) (t : Nat) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (Hd : «core:deflate/GzipHeader» → Prop) : RI × IS → Mem → Prop
  | (.Ok k, z'), mem => ∃ out t' st bytes w' c tt h lb, decodeAt (specFmt fmt) data t = .ok (out, t') ∧
      k = Int32.ofNat t' ∧ s + out.size ≤ mx ∧
      z' = ended z st (outWith (withWin o w') bytes (s + out.size)) lb c tt h ∧
      Base st data 0 Q ∧ st.hold = 0 ∧ st.bits = 0 ∧ Hd h ∧
      OutG base s pre (blks Pi mi Q) E (Kept data 0 Pi Q st) bytes out mem ∧ (fmt ≠ .Zlib → w' = o.window) ∧
      t' ≤ data.size
  | (.Err e, z'), mem => (∀ r, decodeAt (specFmt fmt) data t = .ok r → mx < s + r.1.size ∧ e = .OutputExceedsMax) ∧
      ∃ st bytes out w' blk lb p c tt h,
      z' = { z with
        state := st, output := outWith (withWin o w') bytes (s + out.size), part := p,
        block := blk, last_block := lb, checksum := c, total := tt, header := h } ∧
      st.codes = codesAt Q ∧ st.«$moved» = false ∧
      OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem

/-- The bytes a member of the format takes at least. -/
def least : Fmt → Nat
  | .Raw => 0
  | .Zlib => 6
  | .Gzip => 10

/-- The stream `decode_whole` hands `decode_parts`: the state over the input
from `t` to `n`. -/
def startAt (z : IS) (t n : Nat) : IS := { z with state := { z.state with next := Int32.ofNat t, «end» := Int32.ofNat n } }

/-- `decode_whole` on an input that holds the least a member takes from `t`:
`decode_parts` from `t`, then its error named after the part it stopped in. -/
theorem decode_whole_of {input : Input} {data : ByteArray} {F t : Nat} {z : IS} {P : Mem → Prop}
    {Q : RI × IS → Mem → Prop} (hl : input.len = Int32.ofNat data.size) (ht : t + least z.format ≤ data.size)
    (hds : data.size < 2 ^ 31)
    (h : Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» (startAt z t data.size) input) P
      (fun r mem => match r with
        | (.Ok, z') => Q (.Ok z'.state.next, z') mem
        | (.Err e, z') => (e = .TruncatedDeflateData → z'.part ≠ .Header ∧ z'.part ≠ .End) ∧
            ∀ e', (e ≠ .TruncatedDeflateData → e' = e) → Q (.Err e', z') mem)) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t)) P Q := by
  simp only [«core:deflate/core:deflate/InflateStream::decode_whole»,
    «core:linear/core:linear/LinearArray<u8>::len», hl, pure_bind, i32_sub _ _ (show t ≤ data.size by omega)]
  have h31 : data.size - t < 2 ^ 31 := by omega
  split <;> rename_i hf <;> simp only [least, hf] at ht
  all_goals first
    | (rw [show (0 : Int32) = Int32.ofNat 0 from rfl]
       simp only [i32_lt _ _ h31 (show 0 < 2 ^ 31 by decide), show ¬ data.size - t < 0 by omega, decide_false,
         Bool.false_eq_true, ↓reduceIte])
    | (rw [show (6 : Int32) = Int32.ofNat 6 from rfl]
       simp only [i32_lt _ _ h31 (show 6 < 2 ^ 31 by decide), show ¬ data.size - t < 6 by omega, decide_false,
         Bool.false_eq_true, ↓reduceIte])
    | (rw [show (10 : Int32) = Int32.ofNat 10 from rfl]
       simp only [i32_lt _ _ h31 (show 10 < 2 ^ 31 by decide), show ¬ data.size - t < 10 by omega, decide_false,
         Bool.false_eq_true, ↓reduceIte])
  all_goals
    refine Reaches.bind h ?_
    rintro ⟨r, z'⟩ mem hq
    rcases r with _ | e
    · exact ⟨_, _, rfl, hq⟩
    · obtain ⟨hhe, hq⟩ := hq
      cases e
      all_goals first
        | exact ⟨_, _, rfl, hq _ fun _ => rfl⟩
        | (obtain ⟨hh, he⟩ := hhe rfl
           dsimp only
           cases hp : z'.part <;> simp only [hp] at hh he ⊢ <;>
             first
               | exact (hh rfl).elim
               | exact (he rfl).elim
               | exact ⟨_, _, rfl, hq _ fun h => (h rfl).elim⟩)

/-! ## A member's fixed fields -/

/-- The `n` bytes at `t`, least significant first. -/
abbrev lev (data : ByteArray) (t n : Nat) : Nat := digits 8 (fun k => data[t + k]!.toNat) n

/-- The stream past `n` more bytes of the input. -/
def skip (z : IS) (n : Int32) : IS := { z with state := { z.state with next := z.state.next + n } }

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

theorem take_u16 (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {t : Nat} (hn : z.state.next = Int32.ofNat t) (he : z.state.«end» = Int32.ofNat data.size)
    (ht : t + 2 ≤ data.size) (hds : data.size < 2 ^ 31) :
    Returns F («core:deflate/core:deflate/InflateStream::take_field<u16>» z input)
      (.Ok (UInt16.ofNat (lev data t 2)), skip z 2) (Holds Pi data 0 data.size) := by
  have e : «core:linear/core:linear/LinearArray<u8>::load_at<u16>» input (Int32.ofNat t) =
      Builtin.load (Int32.ofNat Pi + Int32.ofNat t) := by
    wado_step [«core:linear/core:linear/LinearArray<u8>::load_at<u16>»,
      «core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u16>», «core:linear/core:linear/LinearArray<u8>::len»,
      Builtin.size_of, hil, hpi, show Bits.width UInt16 = 2 from rfl]
  intro mem hm
  have hl := load_returns (α := UInt16) Pi t data 0 data.size F (Nat.zero_le _) ht (by decide) mem hm
  wado_step [«core:deflate/core:deflate/InflateStream::take_field<u16>», Builtin.size_of, hn, he,
    show Bits.width UInt16 = 2 from rfl, skip]
  rw [e, TranslatedAllocator.bind_ok _ _ _ _ _ _ hl]
  rfl

theorem take_u32 (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {t : Nat} (hn : z.state.next = Int32.ofNat t) (he : z.state.«end» = Int32.ofNat data.size)
    (ht : t + 4 ≤ data.size) (hds : data.size < 2 ^ 31) :
    Returns F («core:deflate/core:deflate/InflateStream::take_field<u32>» z input)
      (.Ok (UInt32.ofNat (lev data t 4)), skip z 4) (Holds Pi data 0 data.size) := by
  have e : «core:linear/core:linear/LinearArray<u8>::load_at<u32>» input (Int32.ofNat t) =
      Builtin.load (Int32.ofNat Pi + Int32.ofNat t) := by
    wado_step [«core:linear/core:linear/LinearArray<u8>::load_at<u32>»,
      «core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u32>», «core:linear/core:linear/LinearArray<u8>::len»,
      Builtin.size_of, hil, hpi, show Bits.width UInt32 = 4 from rfl]
  intro mem hm
  have hl := load_returns (α := UInt32) Pi t data 0 data.size F (Nat.zero_le _) ht (by decide) mem hm
  wado_step [«core:deflate/core:deflate/InflateStream::take_field<u32>», Builtin.size_of, hn, he,
    show Bits.width UInt32 = 4 from rfl, skip]
  rw [e, TranslatedAllocator.bind_ok _ _ _ _ _ _ hl]
  rfl

theorem take_u64 (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {t : Nat} (hn : z.state.next = Int32.ofNat t) (he : z.state.«end» = Int32.ofNat data.size)
    (ht : t + 8 ≤ data.size) (hds : data.size < 2 ^ 31) :
    Returns F («core:deflate/core:deflate/InflateStream::take_field<u64>» z input)
      (.Ok (UInt64.ofNat (lev data t 8)), skip z 8) (Holds Pi data 0 data.size) := by
  have e : «core:linear/core:linear/LinearArray<u8>::load_at<u64>» input (Int32.ofNat t) =
      Builtin.load (Int32.ofNat Pi + Int32.ofNat t) := by
    wado_step [«core:linear/core:linear/LinearArray<u8>::load_at<u64>»,
      «core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u64>», «core:linear/core:linear/LinearArray<u8>::len»,
      Builtin.size_of, hil, hpi, show Bits.width UInt64 = 8 from rfl]
  intro mem hm
  have hl := load_returns (α := UInt64) Pi t data 0 data.size F (Nat.zero_le _) ht (by decide) mem hm
  wado_step [«core:deflate/core:deflate/InflateStream::take_field<u64>», Builtin.size_of, hn, he,
    show Bits.width UInt64 = 8 from rfl, skip]
  rw [e, TranslatedAllocator.bind_ok _ _ _ _ _ _ hl]
  rfl

theorem take_u32_short (z : IS) {t : Nat} (hn : z.state.next = Int32.ofNat t)
    (he : z.state.«end» = Int32.ofNat data.size) (ht : t ≤ data.size) (hs : data.size < t + 4)
    (hds : data.size < 2 ^ 31) :
    «core:deflate/core:deflate/InflateStream::take_field<u32>» z input = pure (.Err .TruncatedDeflateData, z) := by
  have := hds
  wado_step [«core:deflate/core:deflate/InflateStream::take_field<u32>», Builtin.size_of, hn, he,
    show Bits.width UInt32 = 4 from rfl]

theorem take_u64_short (z : IS) {t : Nat} (hn : z.state.next = Int32.ofNat t)
    (he : z.state.«end» = Int32.ofNat data.size) (ht : t ≤ data.size) (hs : data.size < t + 8)
    (hds : data.size < 2 ^ 31) :
    «core:deflate/core:deflate/InflateStream::take_field<u64>» z input = pure (.Err .TruncatedDeflateData, z) := by
  have := hds
  wado_step [«core:deflate/core:deflate/InflateStream::take_field<u64>», Builtin.size_of, hn, he,
    show Bits.width UInt64 = 8 from rfl]

end

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc F : Nat} {pre : ByteArray}
  {E : List (Nat × Nat)}

/-- How `decode_parts` leaves a raw stream it resumes in the body: as
`decode_body` does, and past the stream's end where that ends. -/
def RawFrom (B : RU × IS → Mem → Prop) : RU × IS → Mem → Prop
  | (.Ok, z'), mem => ∃ z'', z' = { z'' with part := .End } ∧ B (.Ok, z'') mem
  | (.Err e, z'), mem => B (.Err e, z') mem

/-- `decode_parts`, on a raw stream `z` stopped in its body as
`decode_body_resumes` takes it, decodes on as that does: past the stream's end
where the blocks end, and where they fail, with the failure that leaves. -/
theorem decode_parts_raw_resumes {a w : Nat} (L : Loop input data a Pi mi Q o base s mx Lc w F pre)
    (R : Zlib.Result Unit) (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} {k : Dec Unit}
    (z : IS) (X : ByteArray) (t : UInt32) (hfmt : z.format = .Raw) (hpart : z.part = .Body) (hst : z.state = st)
    (hout : z.output = outWith o bytes (s + out.size)) (hseek : st = seekIn st data a pos b) (hB : Base st data a Q)
    (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hs : s + out.size ≤ mx)
    (hR : k ⟨data, w⟩ ⟨pos, out⟩ = R) (hck : z.checksum = chkOf z.format X) (htot : z.total = t) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input)
      (fun mem => OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧
        Cont st Q mem pos b z.block z.last_block k)
      (RawFrom (BodyFrom data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out X
        t)) := by
  refine decode_parts_of (loopN_step' (by omega)
    (S' := fun s' mem => ∃ z', s' = ({ z' with part := if z'.format == .Raw then .End else .Trailer }, default) ∧
      z'.format = .Raw ∧
      BodyFrom data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out X t (.Ok, z')
        mem) ?_ ?_)
  · rw [parts_body input z default hpart]
    refine Reaches.bind (decode_body_resumes L R hc z X t hst hout hseek hB hf hlo hb hs hR hck htot hFo) ?_
    rintro ⟨_ | e, z'⟩ mem hD
    · refine ⟨_, mem, rfl, _, rfl, ?_, hD⟩
      obtain ⟨_, _, _, _, _, _, _, _, _, _, _, rfl, _⟩ := hD
      exact hfmt
    · exact ⟨_, mem, rfl, rfl, hD⟩
  · rintro ⟨z1, r1⟩ mem ⟨z', hz, hraw, hD⟩
    simp only [Prod.mk.injEq] at hz
    obtain ⟨rfl, rfl⟩ := hz
    exact loop_end (P := fun m => m = mem) (by omega) (by simp only [hraw]; rfl)
      (fun _ h => ⟨rfl, z', by simp only [hraw]; rfl, h ▸ hD⟩) mem rfl

/-- `decode_whole` decodes the raw stream at `t` as `rawAt` does. -/
theorem decode_whole_raw (L : Loop input data 0 Pi mi Q o base s mx Lc 32768 F pre) {t : Nat}
    (hc : CapOk (inflateRun data t) s Lc) {z : IS} {bytes : Arr} {st : St} (fr : Fresh data Q .Raw z o bytes s st)
    (hpart : z.part = .Body) (ht : t ≤ data.size) (hds : data.size < 2 ^ 31) (hs : s ≤ mx) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t))
      (OutG base s pre (blks Pi mi Q) E (Kept data 0 Pi Q st) bytes .empty)
      (WDone .Raw data t Pi mi Q z o base s mx pre E (fun _ => True)) := by
  refine decode_whole_of L.hil (by rw [fr.hfmt]; simpa [least] using ht) hds ?_
  have hst : (startAt z t data.size).state = seekIn st data 0 (t * 8) 0 := by
    simp only [startAt, fr.hst, seekIn_zero]; exact seek_start st data t fr.hhold fr.hbits fr.hB.he
  refine (decode_parts_raw_resumes (out := .empty) (k := Zlib.Resume.rest) L (inflateRun data t) hc
    (startAt z t data.size) .empty 0 (by simp [startAt, fr.hfmt]) hpart hst (by simp [startAt, fr.hout]) rfl
    (fr.hB.of rfl rfl rfl rfl rfl) ⟨hds, by omega, by omega, by omega⟩ (Nat.zero_le _) (by decide)
    (by simpa using hs) (rest_blocks (by omega)) (by simp [startAt, fr.hck, fr.hfmt, chkOf_empty]) fr.htot
    hFo).mono (fun _ h => ⟨OutG.imp h (kept_seek _ _), by simp only [startAt, fr.hblk]; rfl⟩) ?_
  rintro ⟨_ | e, z'⟩ mem h
  · obtain ⟨z'', rfl, hD⟩ := h
    obtain ⟨st0, pos, b, out, bytes', hR, hs', hB', hf', -, hb', rfl, hO⟩ := BodyFrom.whole hD
    have hq : (pos + 7) / 8 * 8 / 8 = (pos + 7) / 8 := Nat.mul_div_cancel _ (by decide)
    refine ⟨out, (pos + 7) / 8, seekIn st0 data 0 ((pos + 7) / 8 * 8) 0, bytes', o.window, chkOf z.format out,
      UInt32.ofNat out.size, z.header, true, ?_, ?_, hs', ?_, base_pos (st := st0) _ _ _ hB', ?_, rfl, trivial,
      OutG.imp hO (kept_seek _ _), fun _ => rfl, by have := hf'.2.2.1; omega⟩
    · simp only [specFmt, decodeAt, rawAt, inflateAt, hR, bind, Except.bind, pure, Except.pure]
    · simp only [withB, startAt, seekIn_next, Nat.add_zero, Nat.sub_zero, hq]
    · simp only [withB, startAt, ended, withWin, fr.hfmt]
    · simp [seekIn, lsb]
  · simp only [RawFrom] at h
    obtain ⟨he, st', o', blk, lb, bytes', out', ck, tot, rfl, hc', hm', rfl, hO, -⟩ := BodyFrom.whole h
    have hp' : (withB (startAt z t data.size) st' (outWith o bytes' (s + out'.size)) blk lb).part = .Body := hpart
    refine ⟨fun _ => ⟨?_, ?_⟩, fun e' he' => ?_⟩
    · rw [hp']; intro h; cases h
    · rw [hp']; intro h; cases h
    refine ⟨?_, ?_⟩
    · intro r hr
      simp only [specFmt, decodeAt, rawAt, inflateAt] at hr
      revert he hr
      rcases inflateRun data t with ⟨⟨⟩, ⟨pos', out''⟩⟩ | ⟨err, st''⟩
      · rintro ⟨h1, rfl⟩ hr
        simp only [bind, Except.bind, pure, Except.pure, Except.ok.injEq] at hr
        subst hr
        exact ⟨h1, he' fun h => nomatch h⟩
      · intro _ hr; simp [bind, Except.bind] at hr
    · exact ⟨st', bytes', out', o.window, blk, lb, z.part, ck, tot, z.header, rfl, hc', hm',
        OutG.imp hO piece_zero.mp⟩

end

/-! ## Bytes of a field -/

theorem cast_u16_u8 (n : Nat) : (Wado.cast (UInt16.ofNat n) : UInt8) = UInt8.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt8.ofInt, UInt16.toNat_ofNat']
  apply UInt8.toNat_inj.mp
  simp
  omega

theorem u16_shr (n k : Nat) (h : n < 2 ^ 16) (hk : k < 16) :
    UInt16.ofNat n >>> UInt16.ofNat k = UInt16.ofNat (n / 2 ^ k) := by
  apply UInt16.toNat_inj.mp
  rw [UInt16.toNat_shiftRight, UInt16.toNat_ofNat', UInt16.toNat_ofNat', UInt16.toNat_ofNat',
    Nat.mod_eq_of_lt h, Nat.mod_eq_of_lt (show k < 2 ^ 16 by omega), Nat.mod_eq_of_lt hk,
    Nat.shiftRight_eq_div_pow, Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Nat.div_le_self n _) h)]

theorem lev_two (data : ByteArray) (t : Nat) : lev data t 2 = data[t]!.toNat + data[t + 1]!.toNat * 256 := by
  rw [lev, digits_succ, digits_succ, show digits 8 (fun k => data[t + k]!.toNat) 0 = 0 from rfl]
  simp only [Nat.add_zero, Nat.zero_add, Nat.mul_zero, Nat.pow_zero, Nat.mul_one]

theorem lev_four (data : ByteArray) (t : Nat) :
    lev data t 4 = data[t]!.toNat + data[t + 1]!.toNat * 256 + data[t + 2]!.toNat * 65536 +
      data[t + 3]!.toNat * 16777216 := by
  rw [lev, digits_succ, digits_succ, digits_succ, digits_succ,
    show digits 8 (fun k => data[t + k]!.toNat) 0 = 0 from rfl]
  simp only [Nat.add_zero, Nat.zero_add, Nat.mul_zero, Nat.pow_zero, Nat.mul_one]

theorem u8_byte0 (x y : UInt8) : UInt8.ofNat (x.toNat + y.toNat * 256) = x := by
  apply UInt8.toNat_inj.mp; simp only [UInt8.toNat_ofNat']; have := x.toNat_lt; omega

theorem u8_byte1 (x y : UInt8) : UInt8.ofNat ((x.toNat + y.toNat * 256) / 2 ^ 8) = y := by
  apply UInt8.toNat_inj.mp; simp only [UInt8.toNat_ofNat']; have := x.toNat_lt; have := y.toNat_lt; omega

theorem nat_and_65280 (m : Nat) : m &&& 65280 = m / 256 % 256 * 256 := by
  have hlo : ∀ i < 8, (65280 : Nat).testBit i = false := by decide
  have hmid : ∀ j < 8, (65280 : Nat).testBit (8 + j) = true := by decide
  apply Nat.eq_of_testBit_eq
  intro i
  rw [Nat.testBit_and, show (256 : Nat) = 2 ^ 8 from rfl, Nat.testBit_mul_two_pow, Nat.testBit_mod_two_pow]
  by_cases h : 8 ≤ i
  · obtain ⟨j, rfl⟩ : ∃ j, i = 8 + j := ⟨i - 8, by omega⟩
    rw [Nat.testBit_div_two_pow, Nat.add_sub_cancel_left, Nat.add_comm j 8]
    by_cases hj : j < 8
    · simp [hmid j hj, hj]
    · have : (65280 : Nat).testBit (8 + j) = false :=
        Nat.testBit_lt_two_pow (Nat.lt_of_lt_of_le (show 65280 < 2 ^ 16 by decide)
          (Nat.pow_le_pow_right (by decide) (by omega)))
      simp [this, hj]
  · simp [hlo i (by omega), h]

theorem u32_or (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    UInt32.ofNat a ||| UInt32.ofNat b = UInt32.ofNat (a ||| b) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_or, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt ha,
    Nat.mod_eq_of_lt hb, Nat.mod_eq_of_lt (Nat.or_lt_two_pow ha hb)]

theorem u32_and (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    UInt32.ofNat a &&& UInt32.ofNat b = UInt32.ofNat (a &&& b) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_and, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt ha,
    Nat.mod_eq_of_lt hb, Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt Nat.and_le_left ha)]

theorem nat_or_low (x y k : Nat) (h : y < 2 ^ k) : x * 2 ^ k ||| y = x * 2 ^ k + y := by
  rw [Nat.mul_comm, Nat.two_pow_add_eq_or_of_lt h]

/-- Four bytes, each in its own byte of the number. -/
theorem u32_bytes (a b c d : Nat) (ha : a < 256) (hb : b < 256) (hc : c < 256) (hd : d < 256) :
    UInt32.ofNat (a * 16777216) ||| UInt32.ofNat (b * 65536) ||| UInt32.ofNat (c * 256) ||| UInt32.ofNat d =
      UInt32.ofNat (((a * 256 + b) * 256 + c) * 256 + d) := by
  rw [u32_or _ _ (by omega) (by omega), nat_or_low a (b * 65536) 24 (by omega),
    show a * 2 ^ 24 + b * 65536 = (a * 256 + b) * 2 ^ 16 by omega,
    u32_or _ _ (by omega) (by omega), nat_or_low _ (c * 256) 16 (by omega),
    show (a * 256 + b) * 2 ^ 16 + c * 256 = ((a * 256 + b) * 256 + c) * 2 ^ 8 by omega,
    u32_or _ _ (by omega) (by omega), nat_or_low _ d 8 (by omega),
    show ((a * 256 + b) * 256 + c) * 2 ^ 8 = ((a * 256 + b) * 256 + c) * 256 by rfl]

/-- Swapping the four bytes of a number reads them in the other order. -/
theorem u32_bswap (n : Nat) (hn : n < 2 ^ 32) :
    (UInt32.ofNat n <<< (24 : UInt32) ||| (UInt32.ofNat n &&& (65280 : UInt32)) <<< (8 : UInt32) |||
      (UInt32.ofNat n >>> (8 : UInt32)) &&& (65280 : UInt32) ||| UInt32.ofNat n >>> (24 : UInt32)) =
      UInt32.ofNat (((n % 256 * 256 + n / 256 % 256) * 256 + n / 65536 % 256) * 256 + n / 16777216) := by
  rw [show (24 : UInt32) = UInt32.ofNat 24 from rfl, show (8 : UInt32) = UInt32.ofNat 8 from rfl,
    show (65280 : UInt32) = UInt32.ofNat 65280 from rfl, u32_shl _ _ (by decide),
    u32_and _ _ hn (by decide), u32_shl _ _ (by decide), u32_shr _ _ hn (by decide),
    u32_and _ _ (by omega) (by decide), u32_shr _ _ hn (by decide), nat_and_65280, nat_and_65280]
  simp only [Nat.reducePow] at hn ⊢
  have ha : n % 256 < 256 := Nat.mod_lt _ (by decide)
  have hb : n / 256 % 256 < 256 := Nat.mod_lt _ (by decide)
  have hc : n / 65536 % 256 < 256 := Nat.mod_lt _ (by decide)
  have hd : n / 16777216 < 256 := by omega
  have e1 : UInt32.ofNat (n * 16777216) = UInt32.ofNat (n % 256 * 16777216) := by
    apply UInt32.toNat_inj.mp; simp only [UInt32.toNat_ofNat']; omega
  have e2 : n / 256 % 256 * 256 * 256 = n / 256 % 256 * 65536 := by omega
  have e3 : n / 256 / 256 % 256 * 256 = n / 65536 % 256 * 256 := by rw [Nat.div_div_eq_div_mul]
  rw [e1, e2, e3]
  exact u32_bytes _ _ _ _ ha hb hc hd

/-! ## The zlib header and trailer -/

theorem u8_and_15 (x : UInt8) : (x &&& 15 != 8) = !decide (x.toNat % 16 = 8) := by
  have : (x &&& 15).toNat = x.toNat % 16 := by
    rw [UInt8.toNat_and, show (15 : UInt8).toNat = 2 ^ 4 - 1 from rfl, Nat.and_two_pow_sub_one_eq_mod]
  by_cases h : x.toNat % 16 = 8
  · have e : x &&& 15 = 8 := UInt8.toNat_inj.mp (by rw [this, h]; rfl)
    simp [e, h]
  · have e : x &&& 15 ≠ 8 := fun e => h (by rw [← this, e]; rfl)
    simp [e, h]

theorem u8_and_32 (x : UInt8) : (x &&& 32 != 0) = !decide (x.toNat &&& 32 = 0) := by
  have : (x &&& 32).toNat = x.toNat &&& 32 := UInt8.toNat_and _ _
  by_cases h : x.toNat &&& 32 = 0
  · have e : x &&& 32 = 0 := UInt8.toNat_inj.mp (by rw [this, h]; rfl)
    simp [e, h]
  · have e : x &&& 32 ≠ 0 := fun e => h (by rw [← this, e]; rfl)
    simp [e, h]

/-- RFC 1950's header checks, on `CMF` and `FLG`. -/
def HdrOk (c f : Nat) : Prop := c % 16 = 8 ∧ ¬ c / 16 > 7 ∧ (c * 256 + f) % 31 = 0 ∧ f &&& 32 = 0

instance (c f : Nat) : Decidable (HdrOk c f) := by unfold HdrOk; infer_instance

/-- `zlib_window` answers the window where the header is one the spec reads,
and elsewhere an error other than truncation. -/
theorem zlib_window_eq (c f : UInt8) : ∃ r, «core:deflate/zlib_window» c f = pure r ∧
    (HdrOk c.toNat f.toNat → r = .Ok (Int32.ofNat (2 ^ (c.toNat / 16 + 8)))) ∧
    (¬ HdrOk c.toNat f.toNat → ∃ e, r = .Err e ∧ e ≠ .TruncatedDeflateData) := by
  have hc := UInt8.toNat_lt c
  have hf := UInt8.toNat_lt f
  have hrem : (WDiv.rem ((Wado.cast c : Int32) * (256 : Int32) + (Wado.cast f : Int32)) (31 : Int32) : M Int32) =
      pure (Int32.ofNat ((c.toNat * 256 + f.toNat) % 31)) := by
    rw [cast_u8_i32, cast_u8_i32, show (256 : Int32) = Int32.ofNat 256 from rfl, i32_mul, i32_add,
      show (31 : Int32) = Int32.ofNat 31 from rfl, i32_rem _ _ (by omega) (by omega) (by omega)]
  have hbad : ∀ x, x < 31 → (Int32.ofNat x != 0) = !decide (x = 0) := fun x hx => by
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, TranslatedInflateTableEdge.i32_bne _ _ (by omega) (by omega)]
    simp
  have hci : (Wado.cast c : Int32) >>> (4 : Int32) = Int32.ofNat (c.toNat / 16) := by
    rw [cast_u8_i32, show (4 : Int32) = Int32.ofNat 4 from rfl, i32_shr _ _ (by omega) (by omega)]
  have hgt : decide (Int32.ofNat (c.toNat / 16) > (7 : Int32)) = decide (c.toNat / 16 > 7) := by
    simp only [GT.gt, decide_eq_decide]
    rw [show (7 : Int32) = Int32.ofNat 7 from rfl, i32_lt _ _ (by omega) (by omega)]
  simp only [«core:deflate/zlib_window», pure_bind, hrem, hbad _ (Nat.mod_lt _ (by omega)), u8_and_15, hci, hgt,
    u8_and_32]
  by_cases hh : HdrOk c.toNat f.toNat
  · obtain ⟨h1, h2, h3, h4⟩ := id hh
    have hwin : (1 : Int32) <<< (Int32.ofNat (c.toNat / 16) + 8) = Int32.ofNat (2 ^ (c.toNat / 16 + 8)) := by
      rw [show (8 : Int32) = Int32.ofNat 8 from rfl, i32_add, show (1 : Int32) = Int32.ofNat 1 from rfl,
        i32_shl _ _ (by omega), Nat.one_mul]
    simp only [h1, h2, h3, h4, decide_true, decide_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte, hwin]
    exact ⟨_, rfl, fun _ => rfl, fun h => absurd hh h⟩
  · by_cases h1 : c.toNat % 16 = 8 <;> by_cases h2 : c.toNat / 16 > 7 <;>
      by_cases h3 : (c.toNat * 256 + f.toNat) % 31 = 0 <;> by_cases h4 : f.toNat &&& 32 = 0 <;>
      first
        | refine absurd ?_ hh; refine ⟨?_, ?_, ?_, ?_⟩ <;> assumption
        | simp only [h1, h2, h3, h4, decide_true, decide_false, Bool.not_true, Bool.not_false, Bool.false_eq_true,
            ↓reduceIte]
          exact ⟨_, rfl, fun h => absurd h hh, fun _ => ⟨_, rfl, fun h => nomatch h⟩⟩

/-- The zlib stream past its header, with the window the header declares. -/
def zlibOpened (z : IS) (w : Nat) : IS :=
  { skip z 2 with output := { z.output with window := Int32.ofNat w } }

/-- `read_header` on a zlib stream at `t`: its header, read as the spec
reads it. -/
theorem read_header_zlib {input : Input} {data : ByteArray} {Pi F : Nat} (hpi : input.block.ptr = Int32.ofNat Pi)
    (hil : input.len = Int32.ofNat data.size) (z : IS) {t : Nat} (hf : z.format = .Zlib)
    (hn : z.state.next = Int32.ofNat t) (he : z.state.«end» = Int32.ofNat data.size) (ht : t + 2 ≤ data.size)
    (hds : data.size < 2 ^ 31) (hw : z.window = 32768) :
    ∃ r, Returns F («core:deflate/core:deflate/InflateStream::read_header» z input) r (Holds Pi data 0 data.size) ∧
      (HdrOk data[t]!.toNat data[t + 1]!.toNat →
        r = (.Ok .Body, zlibOpened z (2 ^ (data[t]!.toNat / 16 + 8)))) ∧
      (¬ HdrOk data[t]!.toNat data[t + 1]!.toNat → ∃ e, r = (.Err e, skip z 2) ∧ e ≠ .TruncatedDeflateData) := by
  obtain ⟨r, hr1, hok, hbad⟩ := zlib_window_eq data[t]! data[t + 1]!
  have hfz : (z.format == .Zlib) = true := by rw [hf]; rfl
  have hv : lev data t 2 < 2 ^ 16 := by rw [lev_two]; have := data[t]!.toNat_lt; have := data[t + 1]!.toNat_lt; omega
  have hcast : (Wado.cast (UInt16.ofNat (lev data t 2)) : UInt8) = data[t]! := by
    rw [cast_u16_u8, lev_two, u8_byte0]
  have hcast' : (Wado.cast (UInt16.ofNat (lev data t 2) >>> (8 : UInt16)) : UInt8) = data[t + 1]! := by
    rw [show (8 : UInt16) = UInt16.ofNat 8 from rfl, u16_shr _ _ hv (by decide), cast_u16_u8, lev_two, u8_byte1]
  by_cases hh : HdrOk data[t]!.toNat data[t + 1]!.toNat
  · refine ⟨_, fun mem hm => ?_, fun _ => rfl, fun h => absurd hh h⟩
    have hw15 : 2 ^ (data[t]!.toNat / 16 + 8) ≤ 32768 :=
      Nat.pow_le_pow_right (n := 2) (by decide) (show data[t]!.toNat / 16 + 8 ≤ 15 by have := hh.2.1; omega)
    simp only [«core:deflate/core:deflate/InflateStream::read_header», hfz, ↓reduceIte]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (take_u16 hpi hil z hn he ht hds mem hm)]
    simp only [hcast, hcast', hr1, hok hh, pure_bind, skip, hw, show (32768 : Int32) = Int32.ofNat 32768 from rfl,
      TranslatedStep.i32_min (2 ^ (data[t]!.toNat / 16 + 8)) 32768 (by omega) (by omega), Nat.min_eq_left hw15,
      zlibOpened]
    rfl
  · obtain ⟨e, rfl, hne⟩ := hbad hh
    refine ⟨_, fun mem hm => ?_, fun h => absurd h hh, fun _ => ⟨e, rfl, hne⟩⟩
    simp only [«core:deflate/core:deflate/InflateStream::read_header», hfz, ↓reduceIte]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (take_u16 hpi hil z hn he ht hds mem hm)]
    simp only [hcast, hcast', hr1, pure_bind]
    rfl

/-- The number RFC 1950 stores at `t`, most significant byte first. -/
def u32v (data : ByteArray) (t : Nat) : Nat :=
  ((data[t]!.toNat * 256 + data[t + 1]!.toNat) * 256 + data[t + 2]!.toNat) * 256 + data[t + 3]!.toNat

theorem swap_bytes (a b c d : Nat) (ha : a < 256) (hb : b < 256) (hc : c < 256) :
    (((a + b * 256 + c * 65536 + d * 16777216) % 256 * 256 + (a + b * 256 + c * 65536 + d * 16777216) / 256 % 256) *
        256 + (a + b * 256 + c * 65536 + d * 16777216) / 65536 % 256) * 256 +
      (a + b * 256 + c * 65536 + d * 16777216) / 16777216 = ((a * 256 + b) * 256 + c) * 256 + d := by
  have e0 : (a + b * 256 + c * 65536 + d * 16777216) % 256 = a := by omega
  have e1 : (a + b * 256 + c * 65536 + d * 16777216) / 256 % 256 = b := by omega
  have e2 : (a + b * 256 + c * 65536 + d * 16777216) / 65536 % 256 = c := by omega
  have e3 : (a + b * 256 + c * 65536 + d * 16777216) / 16777216 = d := by omega
  rw [e0, e1, e2, e3]

/-- `check_trailer` on a zlib stream at `q`: the trailer compared with the
checksum where it is all in the input. -/
theorem check_trailer_zlib {input : Input} {data : ByteArray} {Pi F : Nat} (hpi : input.block.ptr = Int32.ofNat Pi)
    (hil : input.len = Int32.ofNat data.size) (z : IS) {q : Nat} (hf : z.format = .Zlib)
    (hn : z.state.next = Int32.ofNat q) (he : z.state.«end» = Int32.ofNat data.size) (hq : q ≤ data.size)
    (hds : data.size < 2 ^ 31) :
    ∃ r, Returns F («core:deflate/core:deflate/InflateStream::check_trailer» z input) r (Holds Pi data 0 data.size) ∧
      (q + 4 ≤ data.size →
        r = (if z.checksum != UInt32.ofNat (u32v data q) then .Err .Adler32Mismatch else .Ok, skip z 4)) ∧
      (data.size < q + 4 → r = (.Err .TruncatedDeflateData, z)) := by
  have hfz : (z.format == .Zlib) = true := by rw [hf]; rfl
  by_cases h4 : q + 4 ≤ data.size
  · refine ⟨_, fun mem hm => ?_, fun _ => rfl, fun h => absurd h4 (by omega)⟩
    have h0 := data[q]!.toNat_lt
    have h1 := data[q + 1]!.toNat_lt
    have h2 := data[q + 2]!.toNat_lt
    have h3 := data[q + 3]!.toNat_lt
    have hl : lev data q 4 < 2 ^ 32 := by rw [lev_four]; omega
    have hsw : (UInt32.ofNat (lev data q 4) <<< (24 : UInt32) |||
        (UInt32.ofNat (lev data q 4) &&& (65280 : UInt32)) <<< (8 : UInt32) |||
        (UInt32.ofNat (lev data q 4) >>> (8 : UInt32)) &&& (65280 : UInt32) |||
        UInt32.ofNat (lev data q 4) >>> (24 : UInt32)) = UInt32.ofNat (u32v data q) := by
      rw [u32_bswap _ hl, lev_four, u32v, swap_bytes _ _ _ _ h0 h1 h2]
    simp only [«core:deflate/core:deflate/InflateStream::check_trailer», hfz, ↓reduceIte]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (take_u32 hpi hil z hn he h4 hds mem hm)]
    dsimp only
    rw [hsw]
    simp only [skip]
    by_cases hc : (z.checksum != UInt32.ofNat (u32v data q)) = true
    · simp only [hc, ↓reduceIte]; rfl
    · simp only [hc, Bool.false_eq_true, ↓reduceIte]; rfl
  · refine ⟨_, fun mem _ => ?_, fun h => absurd h h4, fun _ => rfl⟩
    simp only [«core:deflate/core:deflate/InflateStream::check_trailer», hfz, ↓reduceIte,
      take_u32_short z hn he hq (by omega) hds, pure_bind]
    rfl

/-! ## The spec's zlib stream at `t` -/

theorem zlibAt_bad (data : ByteArray) (t : Nat) (h2 : t + 2 ≤ data.size)
    (h : ¬ HdrOk data[t]!.toNat data[t + 1]!.toNat) (r) : zlibAt data t ≠ .ok r := by
  simp only [zlibAt, byteAt, show t < data.size by omega, show t + 1 < data.size by omega, dite_true,
    getElem!_pos data t (by omega), getElem!_pos data (t + 1) (by omega)] at h ⊢
  generalize data[t].toNat = c at h ⊢
  generalize data[t + 1].toNat = f at h ⊢
  unfold HdrOk at h
  by_cases h1 : c % 16 = 8 <;> by_cases h2 : c / 16 > 7 <;> by_cases h3 : (c * 256 + f) % 31 = 0 <;>
    by_cases h4 : f &&& 32 = 0 <;> simp_all [bind, Except.bind, throw, throwThe, MonadExceptOf.throw]
  all_goals split <;> simp

theorem u32be_ok (data : ByteArray) (t : Nat) (h : t + 4 ≤ data.size) :
    u32be data t = .ok (UInt32.ofNat (u32v data t)) := by
  simp only [u32be, u32v, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons, List.forIn_nil, Nat.zero_mul, Nat.zero_add, Nat.add_zero, show t < data.size by omega,
    show t + 1 < data.size by omega, show t + (1 + 1) < data.size by omega,
    show t + (1 + 1 + 1) < data.size by omega, dite_true, getElem!_pos data t (by omega),
    getElem!_pos data (t + 1) (by omega), getElem!_pos data (t + 2) (by omega), getElem!_pos data (t + 3) (by omega)]
  rfl

theorem u32be_short (data : ByteArray) (t : Nat) (h : data.size < t + 4) (v) : u32be data t ≠ .ok v := by
  have : ¬ t < data.size ∨ (t < data.size ∧ ¬ t + 1 < data.size) ∨ (t + 1 < data.size ∧ ¬ t + (1 + 1) < data.size) ∨
      (t + (1 + 1) < data.size ∧ ¬ t + (1 + 1 + 1) < data.size) := by omega
  simp only [u32be, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons]
  rcases this with h0 | ⟨h0, h1⟩ | ⟨h0, h1⟩ | ⟨h0, h1⟩
  · simp [h0, bind, Except.bind]
  · simp [h0, h1, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, show t + 1 < data.size by omega, bind, Except.bind, pure, Except.pure]

/-- The spec's zlib stream at `t` past a good header: the blocks from `t + 2`,
then the trailer. -/
theorem zlibAt_run (data : ByteArray) (t : Nat) (h2 : t + 2 ≤ data.size)
    (h : HdrOk data[t]!.toNat data[t + 1]!.toNat) :
    zlibAt data t = match inflateRun data (t + 2) (2 ^ (data[t]!.toNat / 16 + 8)) with
      | .ok () st => do
        if (← u32be data ((st.pos + 7) / 8)) != adler32 st.out then throw .checksumMismatch
        return (st.out, (st.pos + 7) / 8 + 4)
      | .error e _ => .error e := by
  obtain ⟨h1, h2', h3, h4⟩ := h
  simp only [zlibAt, byteAt, show t < data.size by omega, show t + 1 < data.size by omega, dite_true,
    getElem!_pos data t (by omega), getElem!_pos data (t + 1) (by omega)] at h1 h2' h3 h4 ⊢
  simp only [h1, h2', h3, h4, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, bind, Except.bind, rawAt, inflateAt,
    inflateRun, pure, Except.pure]
  rcases blocks (data.size * 8 + 1) ⟨data, 2 ^ (data[t].toNat / 16 + 8)⟩ ⟨(t + 2) * 8, .empty⟩ with
    ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> rfl

/-! ## A zlib member -/

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc F : Nat} {pre : ByteArray}
  {E : List (Nat × Nat)}

/-- The loop's frame, with the window a zlib header declares. -/
theorem loop_withWin {a : Nat} (L : Loop input data a Pi mi Q o base s mx Lc 32768 F pre) {w : Nat}
    (hw : w ≤ 32768) : Loop input data a Pi mi Q (withWin o (Int32.ofNat w)) base s mx Lc w F pre :=
  { L with oq := ⟨L.oq.hs, L.oq.hpre, L.oq.hm, rfl, by omega, L.oq.hmx⟩ }

/-- A stream that stopped short of its member's end, as `WDone` reads it. -/
theorem stopped {z z' : IS} {O : Output} (hf : z'.format = z.format) (hw : z'.window = z.window)
    (hh : z'.header = z.header) (hm : z'.«$moved» = z.«$moved») (hu : z'.unread = z.unread)
    (hfl : z'.failed = z.failed) (hk : z'.keeps_header = z.keeps_header) (ho : z'.output = O) :
    z' = { z with
      state := z'.state, output := O, part := z'.part, block := z'.block, last_block := z'.last_block,
      checksum := z'.checksum, total := z'.total, header := z.header } := by
  cases z
  cases z'
  simp only at hf hw hh hm hu hfl hk ho ⊢
  subst hf hw hh hm hu hfl hk ho
  rfl

/-- A stream at its member's end, as `WDone` reads it. -/
theorem ended_of {z z' : IS} {O : Output} (hf : z'.format = z.format) (hw : z'.window = z.window)
    (hm : z'.«$moved» = z.«$moved») (hu : z'.unread = z.unread) (hfl : z'.failed = z.failed)
    (hk : z'.keeps_header = z.keeps_header) (hp : z'.part = .End) (hb : z'.block = .None) (ho : z'.output = O) :
    z' = ended z z'.state O z'.last_block z'.checksum z'.total z'.header := by
  cases z
  cases z'
  simp only at hf hw hm hu hfl hk hp hb ho ⊢
  subst hf hw hm hu hfl hk hp hb ho
  rfl

/-- `decode_whole` decodes the zlib stream at `t` as `zlibAt` does. -/
theorem decode_whole_zlib (L : Loop input data 0 Pi mi Q o base s mx Lc 32768 F pre) {t : Nat}
    (hc : CapOk (inflateRun data (t + 2) (2 ^ (data[t]!.toNat / 16 + 8))) s Lc) {z : IS} {bytes : Arr} {st : St}
    (fr : Fresh data Q .Zlib z o bytes s st) (hpart : z.part = .Header) (ht : t + 6 ≤ data.size)
    (hds : data.size < 2 ^ 31) (hs : s ≤ mx) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t))
      (OutG base s pre (blks Pi mi Q) E (Kept data 0 Pi Q st) bytes .empty)
      (WDone .Zlib data t Pi mi Q z o base s mx pre E (fun _ => True)) := by
  refine decode_whole_of L.hil (by rw [fr.hfmt]; simpa [least] using ht) hds (decode_parts_of ?_)
  have hf0 : (startAt z t data.size).format = .Zlib := fr.hfmt
  obtain ⟨r, hy, hok, hbad⟩ := read_header_zlib (F := F) L.hpi L.hil (startAt z t data.size) hf0 rfl rfl
    (by omega) hds fr.hwin
  have hP : ∀ mem, OutG base s pre (blks Pi mi Q) E (Kept data 0 Pi Q st) bytes .empty mem →
      Holds Pi data 0 data.size mem := fun _ h => (OutG.fr h).whole
  by_cases hh : HdrOk data[t]!.toNat data[t + 1]!.toNat
  · obtain rfl := hok hh
    have hw : 2 ^ (data[t]!.toNat / 16 + 8) ≤ 32768 :=
      Nat.pow_le_pow_right (n := 2) (by decide) (show data[t]!.toNat / 16 + 8 ≤ 15 by have := hh.2.1; omega)
    have hspec := zlibAt_run data t (by omega) hh
    generalize 2 ^ (data[t]!.toNat / 16 + 8) = w at hc hy hw hspec
    have L' := loop_withWin L hw
    have hz1 : ∀ z1 : IS, z1 = { zlibOpened (startAt z t data.size) w with part := .Body } →
        Reaches F (loopN (parts input) (F - 1) (z1, default))
          (OutG base s pre (blks Pi mi Q) E (Kept data 0 Pi Q st) bytes .empty)
          (fun r mem => r.1 = 1 ∧ match (r.2.2, r.2.1) with
            | (.Ok, z') => WDone .Zlib data t Pi mi Q z o base s mx pre E (fun _ => True) (.Ok z'.state.next, z') mem
            | (.Err e, z') => (e = .TruncatedDeflateData → z'.part ≠ .Header ∧ z'.part ≠ .End) ∧
                ∀ e', (e ≠ .TruncatedDeflateData → e' = e) →
                  WDone .Zlib data t Pi mi Q z o base s mx pre E (fun _ => True) (.Err e', z') mem) := by
      rintro z1 rfl
      have hst1 : ({ zlibOpened (startAt z t data.size) w with part := .Body } : IS).state =
          seekIn st data 0 ((t + 2) * 8) 0 := by
        simp only [zlibOpened, skip, startAt, fr.hst, show (2 : Int32) = Int32.ofNat 2 from rfl, i32_add,
          seekIn_zero]
        exact seek_start st data (t + 2) fr.hhold fr.hbits fr.hB.he
      refine loopN_step' (by omega) (S' := fun s' mem => ∃ z', s' = ({ z' with
          part := if z'.format == .Raw then .End else .Trailer }, default) ∧
        BodyDone data 0 Pi mi Q { zlibOpened (startAt z t data.size) w with part := .Body }
          (withWin o (Int32.ofNat w)) base s mx w pre E (inflateRun data (t + 2) w)
          (restFrom data w ⟨(t + 2) * 8, .empty⟩)
          (.Ok, z') mem) ?_ ?_
      · rw [parts_body input _ default rfl]
        refine Reaches.bind (decode_body_runs L' (inflateRun data (t + 2) w) hc _ hst1
          (by simp only [zlibOpened, startAt, fr.hout]; rfl) fr.hblk fr.hB ⟨hds, by omega, by omega, by omega⟩
          (Nat.zero_le _) (by decide) hs rfl (by simp [zlibOpened, skip, startAt, fr.hck, fr.hfmt]) fr.htot hFo) ?_
        rintro ⟨r, z'⟩ mem hD
        rcases r with _ | e
        · exact ⟨_, mem, rfl, z', rfl, hD⟩
        · refine ⟨_, mem, rfl, ?_⟩
          obtain ⟨he, st', o', blk, lb, bytes', out', ck, tot, rfl, hc', hm', rfl, hO, -⟩ := hD
          refine ⟨rfl, ?_⟩
          dsimp only
          refine ⟨fun _ => ⟨fun h => (nomatch h), fun h => (nomatch h)⟩, fun e' he' =>
            ⟨?_, st', bytes', out', Int32.ofNat w, blk, lb, .Body, ck, tot, z.header, rfl, hc', hm',
              OutG.imp hO piece_zero.mp⟩⟩
          intro r hr
          simp only [specFmt, decodeAt, hspec] at hr
          revert he hr
          rcases inflateRun data (t + 2) w with ⟨⟨⟩, ⟨pos', out''⟩⟩ | ⟨err, st''⟩
          · rintro ⟨h1, rfl⟩ hr
            refine ⟨?_, he' fun h => nomatch h⟩
            simp only [bind, Except.bind] at hr
            rcases hu : u32be data ((pos' + 7) / 8) with _ | v <;> simp only [hu] at hr
            · cases hr
            · split at hr
              · cases hr
              · cases hr; exact h1
          · intro _ hr; cases hr
      · rintro ⟨Z2, r2⟩ mem ⟨z', hz, hD⟩
        obtain ⟨st0, pos, b, out, bytes', hR, hs', hB', hf', -, hb', hz', hO⟩ := hD
        simp only [Prod.mk.injEq] at hz
        obtain ⟨hZ, rfl⟩ := hz
        have hq8 : (pos + 7) / 8 * 8 / 8 = (pos + 7) / 8 := Nat.mul_div_cancel _ (by decide)
        have hqd : (pos + 7) / 8 ≤ data.size := by obtain ⟨-, h1, h2, -⟩ := hf'; omega
        have hst2 : Z2.state = seek st0 data ((pos + 7) / 8 * 8) 0 := by rw [hZ, hz', seekIn_zero]; rfl
        have hf2 : Z2.format = .Zlib := by rw [hZ, hz']; exact fr.hfmt
        have hn2 : Z2.state.next = Int32.ofNat ((pos + 7) / 8) := by
          rw [hst2]; simp only [seek_next, Nat.add_zero, hq8]
        have he2 : Z2.state.«end» = Int32.ofNat data.size := by rw [hst2]; exact hB'.he
        have hpt : Z2.part = .Trailer := by
          rw [hZ, hz']; simp only [withB, zlibOpened, skip, startAt, fr.hfmt]; rfl
        have hck2 : Z2.checksum = adler32 out := by rw [hZ, hz']; simp [chkOf, zlibOpened, skip, startAt, fr.hfmt]
        have hout2 : Z2.output = outWith (withWin o (Int32.ofNat w)) bytes' (s + out.size) := by rw [hZ, hz']; rfl
        have hblk2 : Z2.block = .None := by rw [hZ, hz']; rfl
        have hsm : Z2.format = z.format ∧ Z2.window = z.window ∧ Z2.header = z.header ∧ Z2.«$moved» = z.«$moved» ∧
            Z2.unread = z.unread ∧ Z2.failed = z.failed ∧ Z2.keeps_header = z.keeps_header := by
          rw [hZ, hz']; exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
        obtain ⟨hs1, hs2, hs3, hs4, hs5, hs6, hs7⟩ := hsm
        obtain ⟨r3, hy3, hok3, hsh3⟩ := check_trailer_zlib (F := F) L.hpi L.hil Z2 hf2 hn2 he2 hqd hds
        rw [hR] at hspec
        dsimp only at hspec
        have hP2 : ∀ m, m = mem → Holds Pi data 0 data.size m := fun _ h => h ▸ (OutG.fr hO).whole
        by_cases h4 : (pos + 7) / 8 + 4 ≤ data.size
        · obtain rfl := hok3 h4
          rw [u32be_ok data _ h4] at hspec
          by_cases hc3 : (Z2.checksum != UInt32.ofNat (u32v data ((pos + 7) / 8))) = true
          · have hc3' : (UInt32.ofNat (u32v data ((pos + 7) / 8)) != adler32 out) = true := by
              rw [bne_comm, ← hck2]; exact hc3
            simp only [hc3, ↓reduceIte] at hy3
            refine (loopN_step' (P := fun m => m = mem) (S' := fun _ _ => False) (by omega) ?_
              fun _ _ h => h.elim) mem rfl
            rw [parts_trailer input Z2 default hpt]
            refine Reaches.bind_returns hy3 hP2 (reaches_pure fun m hm => ?_)
            subst hm
            refine ⟨rfl, ?_⟩
            dsimp only
            refine ⟨fun h => (nomatch h), fun e' he' => ⟨fun r hr => ?_, (skip Z2 4).state, bytes', out,
              Int32.ofNat w, _, _, _, _, _, _, stopped hs1 hs2 hs3 hs4 hs5 hs6 hs7 hout2, ?_, ?_,
              OutG.imp hO Kept.whole⟩⟩
            · simp only [specFmt, decodeAt, hspec, bind, Except.bind, hc3', ↓reduceIte] at hr
              cases hr
            · rw [show (skip Z2 4).state.codes = Z2.state.codes from rfl, hst2]; exact hB'.hc
            · rw [show (skip Z2 4).state.«$moved» = Z2.state.«$moved» from rfl, hst2]; exact hB'.hm
          · have hc3' : (UInt32.ofNat (u32v data ((pos + 7) / 8)) != adler32 out) = false := by
              rw [bne_comm, ← hck2]; simpa using hc3
            simp only [hc3, Bool.false_eq_true, ↓reduceIte] at hy3
            refine (loopN_step' (P := fun m => m = mem)
              (S' := fun s' m => s' = ({ skip Z2 4 with part := .End }, default) ∧ m = mem) (by omega) ?_ ?_) mem rfl
            · rw [parts_trailer input Z2 default hpt]
              exact Reaches.bind_returns hy3 hP2 (reaches_pure fun m hm => ⟨rfl, hm⟩)
            · rintro _ m ⟨rfl, rfl⟩
              refine loop_end (P := fun x => x = m) (by omega) rfl ?_ m rfl
              rintro _ rfl
              refine ⟨rfl, ?_⟩
              dsimp only
              subst hZ hz'
              refine ⟨out, (pos + 7) / 8 + 4, _, bytes', Int32.ofNat w, _, _, _, _, ?_, ?_, hs', ended_of rfl rfl rfl rfl
                rfl rfl rfl rfl rfl, base_pos (st := st0) _ _ _ hB', by simp [skip, withB, lsb], rfl, trivial,
                OutG.imp hO fun h => kept_pos (st := st0) _ _ _ _ h, fun h => absurd rfl h, h4⟩
              · simp only [specFmt, decodeAt, hspec, bind, Except.bind, hc3', Bool.false_eq_true, ↓reduceIte,
                  pure, Except.pure]
              · simp only [skip, withB, seekIn_next, Nat.add_zero, Nat.sub_zero, hq8,
                  show (4 : Int32) = Int32.ofNat 4 from rfl, i32_add]
        · obtain rfl := hsh3 (by omega)
          refine (loopN_step' (P := fun m => m = mem) (S' := fun _ _ => False) (by omega) ?_
            fun _ _ h => h.elim) mem rfl
          rw [parts_trailer input Z2 default hpt]
          refine Reaches.bind_returns hy3 hP2 (reaches_pure fun m hm => ?_)
          subst hm
          refine ⟨rfl, ?_⟩
          dsimp only
          refine ⟨fun _ => ⟨by rw [hpt]; exact fun h => (nomatch h), by rw [hpt]; exact fun h => (nomatch h)⟩,
            fun e' _ => ⟨fun r hr => ?_, Z2.state, bytes', out, Int32.ofNat w, _, _, _, _, _, _,
              stopped hs1 hs2 hs3 hs4 hs5 hs6 hs7 hout2, ?_, ?_, OutG.imp hO Kept.whole⟩⟩
          · simp only [specFmt, decodeAt, hspec, bind, Except.bind] at hr
            rcases hu : u32be data ((pos + 7) / 8) with _ | v
            · rw [hu] at hr; cases hr
            · exact absurd hu (u32be_short data _ (by omega) v)
          · rw [hst2]; exact hB'.hc
          · rw [hst2]; exact hB'.hm
    refine loopN_step' (by omega) (S' := fun s' mem => s' = ({ zlibOpened (startAt z t data.size) w with
      part := .Body }, default) ∧ OutG base s pre (blks Pi mi Q) E (Kept data 0 Pi Q st) bytes .empty mem) ?_ ?_
    · rw [parts_header input (startAt z t data.size) default hpart]
      exact Reaches.bind_returns hy hP (reaches_pure fun mem hm => ⟨rfl, hm⟩)
    · rintro _ mem ⟨rfl, hm⟩
      exact hz1 _ rfl mem hm
  · obtain ⟨e, rfl, hne⟩ := hbad hh
    refine loopN_step' (S' := fun _ _ => False) (by omega) ?_ fun _ _ h => h.elim
    rw [parts_header input (startAt z t data.size) default hpart]
    refine Reaches.bind_returns hy hP (reaches_pure fun mem hm => ?_)
    refine ⟨rfl, fun h => absurd h hne, fun e' he' => ?_⟩
    obtain rfl := he' hne
    refine ⟨fun r hr => absurd hr (zlibAt_bad data t (by omega) hh r), _, bytes, .empty, o.window, _, _, _, _, _,
      _, stopped rfl rfl rfl rfl rfl rfl rfl (by simp only [skip, startAt, fr.hout]; rfl), ?_, ?_,
      OutG.imp hm Kept.whole⟩
    · simp only [skip, startAt, fr.hst, fr.hB.hc]
    · simp only [skip, startAt, fr.hst, fr.hB.hm]

end

end TranslatedInflateStream
