import TranslatedInflateBlocks
import TranslatedCrc32
import TranslatedAdler32

/-!
# `InflateStream::decode_body` decodes a member's blocks and sums them

`decode_body` runs `decode_blocks`, then extends the member's checksum and size
over what it wrote.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedLinear TranslatedInflateBlocks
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

/-- `extend_checksum` over the `out` a member wrote at `s`, from the checksum
the member started from: the member's checksum, the cells aside. -/
theorem extend_eq (fmt : Fmt) (bytes : Lin) (P s : Nat) (out : ByteArray) (F : Nat)
    (hp : bytes.block.ptr = Int32.ofNat P) (hs : s + out.size < 2 ^ 31) (hF1 : max out.size 256 < F)
    (hF2 : out.size / 16 + 2049 ≤ F) (mem : Mem) (hm : Holds (P + s) out 0 out.size mem) :
    ∃ c, «core:deflate/extend_checksum» fmt (initChk fmt) bytes (Int32.ofNat s) (Int32.ofNat out.size) mem F =
      .ok (chkOf fmt out, { mem with cells := c }) := by
  have hh := holds_placed hm
  cases fmt with
  | Raw => exact ⟨mem.cells, rfl⟩
  | Zlib =>
    simp only [«core:deflate/extend_checksum»]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (lowered_eq bytes mem F)]
    have had := TranslatedAdler32.unchecked_yields (placed s out)
      { ptr := bytes.block.ptr, len := bytes.len, owned_bytes := 0, released := ⟨mem.cells.size⟩, owner := .Some bytes }
      P 1 0 s out.size F hp (by decide) (by decide) hs hF2 { mem with cells := mem.cells.push 0 }
      ⟨hh, by simp⟩
    rw [show initChk .Zlib = UInt32.ofNat (0 * 65536 + 1) from rfl, TranslatedAllocator.bind_ok _ _ _ _ _ _ had]
    simp only [Bool.not_true, Bool.not_false, Bool.false_eq_true, ↓reduceIte]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (drop_view_eq _ _ F rfl (by simp))]
    refine ⟨(mem.cells.push 0).set! mem.cells.size 1, ?_⟩
    show (pure _ : M UInt32) _ F = _
    rw [TranslatedAllocator.pure_ok]
    have hg : TranslatedAdler32.G (placed s out) 1 0 s out.size = TranslatedAdler32.G out 1 0 0 out.size :=
      go_congr _ _ _ _ _ _ _ fun i hi => by rw [placed_get s out i hi, Nat.zero_add]
    rw [hg, chkOf, TranslatedAdler32.spec_eq_G]
  | Gzip =>
    simp only [«core:deflate/extend_checksum»]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (lowered_eq bytes mem F)]
    have hcrc := TranslatedCrc32.unchecked_yields (placed s out)
      { ptr := bytes.block.ptr, len := bytes.len, owned_bytes := 0, released := ⟨mem.cells.size⟩, owner := .Some bytes }
      P s out.size F (initChk .Gzip) hp hs hF1 { mem with cells := mem.cells.push 0 } ⟨hh, by simp⟩
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hcrc]
    simp only [Bool.not_true, Bool.not_false, Bool.false_eq_true, ↓reduceIte]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (drop_view_eq _ _ F rfl (by simp))]
    refine ⟨(mem.cells.push 0).set! mem.cells.size 1, ?_⟩
    show (pure _ : M UInt32) _ F = _
    rw [TranslatedAllocator.pure_ok]
    have hg : go crcByte (placed s out) out.size s (initChk .Gzip ^^^ 0xFFFFFFFF) =
        go crcByte out out.size 0 (initChk .Gzip ^^^ 0xFFFFFFFF) :=
      go_congr _ _ _ _ _ _ _ fun i hi => by rw [placed_get s out i hi, Nat.zero_add]
    rw [hg, chkOf, crc32, foldl_go]
    rfl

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
def BodyDone (data : ByteArray) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) : RU × IS → Mem → Prop
  | (.Err e, z'), mem => ErrOk R s mx e ∧ ∃ st o' blk lb bytes out ck tot,
      z' = { withB z st o' blk lb with checksum := ck, total := tot } ∧
      st.codes = codesAt Q ∧ st.«$moved» = false ∧ o' = outWith o bytes (s + out.size) ∧
      OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem
  | (.Ok, z'), mem => ∃ st pos b out bytes, R = .ok () ⟨pos, out⟩ ∧ s + out.size ≤ mx ∧ Base st data Q ∧
      Fits data pos b ∧ b < 8 ∧
      z' = { withB z (seek st data ((pos + 7) / 8 * 8) 0) (outWith o bytes (s + out.size)) .None true with
        checksum := chkOf z.format out, total := UInt32.ofNat out.size } ∧
      OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes out mem

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray}
  {E : List (Nat × Nat)}

/-- `decode_body`, on a member's stream `z` whose blocks start at `pos`,
decodes them as the spec's `blocks` does, and sums what they write. -/
theorem decode_body_runs (L : Loop input data Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) {st : St} {pos b : Nat} {bytes : Arr} (z : IS)
    (hst : z.state = seek st data pos b) (hout : z.output = outWith o bytes s) (hblk : z.block = .None)
    (hB : Base st data Q) (hf : Fits data pos b) (hb : b < 8) (hs : s ≤ mx)
    (hR : blocks (data.size * 8 + 1) ⟨data, w⟩ ⟨pos, .empty⟩ = R) (hck : z.checksum = initChk z.format)
    (htot : z.total = 0) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_body» z input)
      (OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes .empty)
      (BodyDone data Pi mi Q z o base s mx pre E R) := by
  have hmx := L.oq.hmx
  simp only [«core:deflate/core:deflate/InflateStream::decode_body»]
  refine Reaches.bind (decode_blocks_runs L R hc z hst (by rw [hout]; simp) hblk hB hf hb (by simpa using hs) hR) ?_
  rintro ⟨r, z'⟩ mem hD
  rcases r with _ | e
  · obtain ⟨st', pos', b', out', bytes', hRo, hs', hB', hf', hb', rfl, hO⟩ := hD
    obtain ⟨P, B, cap, hp, -, -, -, -, -, -, -, hH⟩ := id hO
    have hlen : Int32.ofNat (s + out'.size) - Int32.ofNat s = Int32.ofNat out'.size := by
      rw [i32_sub _ _ (by omega), Nat.add_sub_cancel_left]
    obtain ⟨c, hx⟩ := extend_eq z.format bytes' P s out' F (by rw [hp]) (by omega) (by omega) (by omega) mem hH
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    refine ⟨_, _, rfl, st', pos', b', out', bytes', hRo, hs', hB', hf', hb', ?_, OutG.recells (fun _ _ h => h) hO c⟩
    simp only [withB, outWith, htot, cast_i32_u32 _ (show out'.size < 2 ^ 31 by omega), UInt32.zero_add]
  · obtain ⟨he, st', o', blk, lb, bytes', out', rfl, hc', hm', rfl, hO⟩ := hD
    obtain ⟨P, B, cap, hp, -, hcap, hcB, hB31, -, -, -, hH⟩ := id hO
    have hlen : Int32.ofNat (s + out'.size) - Int32.ofNat s = Int32.ofNat out'.size := by
      rw [i32_sub _ _ (by omega), Nat.add_sub_cancel_left]
    obtain ⟨c, hx⟩ := extend_eq z.format bytes' P s out' F (by rw [hp]) (by omega) (by omega) (by omega) mem hH
    simp only [withB, outWith, hout, hck, hlen]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hx]
    exact ⟨_, _, rfl, he, st', _, blk, lb, bytes', out', _, _, rfl, hc', hm', rfl,
      OutG.recells (fun _ _ h => h) hO c⟩

end

end TranslatedInflateStream
