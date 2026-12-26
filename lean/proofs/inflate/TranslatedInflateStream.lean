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
  hB : Base st data Q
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
theorem kept_pos {data : ByteArray} {Pi Q : Nat} {st : St} (n e : Int32) (h : UInt64) (b : Int32) {mem : Mem}
    (hk : Kept data Pi Q st mem) : Kept data Pi Q { st with next := n, «end» := e, hold := h, bits := b } mem := by
  refine ⟨hk.1, fun hf => ?_⟩
  obtain ⟨la0, wa0, wr, h1, h2, h3, rest⟩ := hk.2 hf
  refine ⟨la0, wa0, wr, h1, h2, ?_, rest⟩
  cases st
  simp only [TranslatedInflateDynamic.setTabs, TranslatedInflateDynamic.withArrs,
    «core:deflate/InflateState».mk.injEq] at h3 ⊢
  simp only [h3, and_self]

theorem kept_seek {data : ByteArray} {Pi Q : Nat} {st : St} (p b : Nat) {mem : Mem}
    (hk : Kept data Pi Q st mem) : Kept data Pi Q (seek st data p b) mem :=
  kept_pos _ st.«end» _ _ hk

theorem base_pos {data : ByteArray} {Q : Nat} {st : St} (n : Int32) (h : UInt64) (b : Int32) (hB : Base st data Q) :
    Base { st with next := n, hold := h, bits := b } data Q :=
  ⟨hB.hc, hB.hm, hB.he, hB.hl, hB.hw⟩

def withWin (o : Output) (w : Int32) : Output := { o with window := w }

/-- The stream `z` past a member's end. -/
def ended (z : IS) (st : St) (o : Output) (lb : Bool) (c tt : UInt32) (h : «core:deflate/GzipHeader») : IS :=
  { z with
    state := st, output := o, part := .End, block := .None, last_block := lb, checksum := c, total := tt,
    header := h }

/-- How `decode_whole` leaves the member at `t`, for the spec's stream there:
past it with the spec's output within `max`, or on an error where the spec
errs or passes `max`. The stream's other fields are `z`'s, and the table block
the state's. `Hd` holds of the header a member that ends leaves. -/
def WDone (fmt : Fmt) (data : ByteArray) (t : Nat) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (Hd : «core:deflate/GzipHeader» → Prop) : RI × IS → Mem → Prop
  | (.Ok k, z'), mem => ∃ out t' st bytes w' c tt h lb, decodeAt (specFmt fmt) data t = .ok (out, t') ∧
      k = Int32.ofNat t' ∧ s + out.size ≤ mx ∧
      z' = ended z st (outWith (withWin o w') bytes (s + out.size)) lb c tt h ∧
      Base st data Q ∧ st.hold = 0 ∧ st.bits = 0 ∧ Hd h ∧
      OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes out mem
  | (.Err e, z'), mem => (∀ r, decodeAt (specFmt fmt) data t = .ok r → mx < s + r.1.size ∧ e = .OutputExceedsMax) ∧
      ∃ st bytes out w' blk lb p c tt h,
      z' = { z with
        state := st, output := outWith (withWin o w') bytes (s + out.size), part := p,
        block := blk, last_block := lb, checksum := c, total := tt, header := h } ∧
      st.codes = codesAt Q ∧ st.«$moved» = false ∧
      OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc F : Nat} {pre : ByteArray}
  {E : List (Nat × Nat)}

theorem len_eq (L : Loop input data Pi mi Q o base s mx Lc w F pre) :
    «core:linear/core:linear/LinearArray<u8>::len» input = pure (Int32.ofNat data.size) := by
  simp only [«core:linear/core:linear/LinearArray<u8>::len», L.hil]

end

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
        | (.Err e, z') => z'.part ≠ .Header ∧ z'.part ≠ .End ∧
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
    · obtain ⟨hh, he, hq⟩ := hq
      cases e
      all_goals first
        | exact ⟨_, _, rfl, hq _ fun _ => rfl⟩
        | (dsimp only
           cases hp : z'.part <;> simp only [hp] at hh he ⊢ <;>
             first
               | exact (hh rfl).elim
               | exact (he rfl).elim
               | exact ⟨_, _, rfl, hq _ fun h => (h rfl).elim⟩)

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc F : Nat} {pre : ByteArray}
  {E : List (Nat × Nat)}

/-- `decode_whole` decodes the raw stream at `t` as `rawAt` does. -/
theorem decode_whole_raw (L : Loop input data Pi mi Q o base s mx Lc 32768 F pre) {t : Nat}
    (hc : CapOk (inflateRun data t) s Lc) {z : IS} {bytes : Arr} {st : St} (fr : Fresh data Q .Raw z o bytes s st)
    (hpart : z.part = .Body) (ht : t ≤ data.size) (hds : data.size < 2 ^ 31) (hs : s ≤ mx) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t))
      (OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes .empty)
      (WDone .Raw data t Pi mi Q z o base s mx pre E (fun _ => True)) := by
  refine decode_whole_of L.hil (by rw [fr.hfmt]; simpa [least] using ht) hds (decode_parts_of ?_)
  have hst : (startAt z t data.size).state = seek st data (t * 8) 0 := by
    simp only [startAt, fr.hst]; exact seek_start st data t fr.hhold fr.hbits fr.hB.he
  refine loopN_step' (by omega)
    (S' := fun s' mem => ∃ z', s' = ({ z' with part := if z'.format == .Raw then .End else .Trailer }, default) ∧
      BodyDone data Pi mi Q (startAt z t data.size) o base s mx pre E (inflateRun data t) (.Ok, z') mem) ?_ ?_
  · rw [parts_body input (startAt z t data.size) default hpart]
    refine Reaches.bind (decode_body_runs L (inflateRun data t) hc (startAt z t data.size) hst fr.hout fr.hblk fr.hB
      ⟨hds, by omega, by omega, by omega⟩ (by decide) hs rfl (by simp [startAt, fr.hck, fr.hfmt]) fr.htot hFo) ?_
    rintro ⟨r, z'⟩ mem hD
    rcases r with _ | e
    · exact ⟨_, mem, rfl, z', rfl, hD⟩
    · refine ⟨_, mem, rfl, ?_⟩
      obtain ⟨he, st', o', blk, lb, bytes', out', ck, tot, rfl, hc', hm', rfl, hO⟩ := hD
      refine ⟨rfl, ?_⟩
      have hp' : (withB (startAt z t data.size) st' (outWith o bytes' (s + out'.size)) blk lb).part = .Body := hpart
      dsimp only
      refine ⟨?_, ?_, fun e' he' => ?_⟩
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
      · exact ⟨st', bytes', out', o.window, blk, lb, z.part, ck, tot, z.header, rfl, hc', hm', hO⟩
  · rintro ⟨z1, r1⟩ mem ⟨z', hz, hD⟩
    obtain ⟨st0, pos, b, out, bytes', hR, hs', hB', hf', hb', rfl, hO⟩ := hD
    simp only [Prod.mk.injEq] at hz
    obtain ⟨rfl, rfl⟩ := hz
    refine loop_end (P := fun m => m = mem) (by omega) (by simp only [withB, startAt, fr.hfmt]; rfl) ?_ mem rfl
    rintro _ rfl
    refine ⟨rfl, ?_⟩
    have hq : (pos + 7) / 8 * 8 / 8 = (pos + 7) / 8 := Nat.mul_div_cancel _ (by decide)
    refine ⟨out, (pos + 7) / 8, seek st0 data ((pos + 7) / 8 * 8) 0, bytes', o.window, chkOf z.format out,
      UInt32.ofNat out.size, z.header, true, ?_, ?_, hs', ?_, base_pos _ _ _ hB', ?_, rfl, trivial,
      OutG.imp hO (kept_seek _ _)⟩
    · simp only [specFmt, decodeAt, rawAt, inflateAt, hR, bind, Except.bind, pure, Except.pure]
    · simp only [withB, startAt, seek_next, Nat.add_zero, hq]
    · simp only [withB, startAt, ended, withWin, fr.hfmt]; rfl
    · simp [lsb]

end

end TranslatedInflateStream
