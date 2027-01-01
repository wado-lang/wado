import TranslatedInflateFixed
import TranslatedInflateCodesRun
import TranslatedInflateStored
import TranslatedInflateNew
import Zlib.Fuel
import Zlib.Prefix

/-!
# `InflateStream::decode_blocks` runs the spec's `blocks`

Each block takes two passes of `decode_blocks`'s loop: one reads the block's
header, the next the block, as a pass of the spec's `blocks` does. The table
block stays the state's on every exit, for the stream's owner to drop.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedLinear

namespace TranslatedInflateBlocks

abbrev RI := «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>»
abbrev St := TranslatedInflateBits.State

open TranslatedInflateSymbol Zlib.Canonical Zlib.Fuel TranslatedInflateGrow TranslatedInflateReserve
  TranslatedInflateOutput TranslatedInflateTableRun TranslatedAllocator TranslatedInflateFast

/-- What a pass of `blocks` reads after its three header bits. -/
abbrev blockOf : Nat → Dec Unit := Zlib.Resume.body

theorem blocks_eq (f : Nat) : blocks (f + 1) = (do
    let final ← bit
    let bt ← bits 2
    blockOf bt
    if final == 0 then blocks f) := by
  rw [blocks]
  congr 1; funext final; congr 1; funext bt
  rcases bt with _ | _ | _ | bt <;> simp only [blockOf, Zlib.Resume.body, Zlib.Resume.codesRest, bind_assoc] <;> rfl

theorem blocks_head (data : ByteArray) (w pos f : Nat) (out : ByteArray) (h : pos + 3 ≤ data.size * 8) :
    blocks (f + 1) ⟨data, w⟩ ⟨pos, out⟩ =
      (blockOf (lsb data (pos + 1) 2) >>= fun _ => if lsb data pos 1 == 0 then blocks f else pure ())
        ⟨data, w⟩ ⟨pos + 3, out⟩ := by
  rw [blocks_eq, Dec.bind_run, bit_run data _ (by dsimp only; omega)]
  dsimp only
  rw [Dec.bind_run, bits_run data w 2 _ (by dsimp only; omega)]
  simp [lsb]

theorem blocks_short (data : ByteArray) (w pos f : Nat) (out : ByteArray) (h : data.size * 8 < pos + 3) :
    ∃ e st, blocks (f + 1) ⟨data, w⟩ ⟨pos, out⟩ = .error e st := by
  rw [blocks_eq, Dec.bind_run]
  by_cases hb : pos / 8 < data.size
  · rw [bit_run data _ hb]
    dsimp only
    rw [Dec.bind_run, bits_trunc data w 2 _ (by dsimp only; omega) (by dsimp only; omega)]
    exact ⟨_, _, rfl⟩
  · rw [bit_trunc data _ hb]
    exact ⟨_, _, rfl⟩

/-! ## Frames -/

theorem Supported.and {A B : Mem → Prop} {S : List (Nat × Nat)} (ha : Supported A S) (hb : Supported B S) :
    Supported (fun m => A m ∧ B m) S :=
  fun mem mem' h hsz hS => ⟨ha mem mem' h.1 hsz hS, hb mem mem' h.2 hsz hS⟩

theorem Supported.mono {Fr : Mem → Prop} {S S' : List (Nat × Nat)} (h : Supported Fr S) (hS : ∀ x ∈ S, x ∈ S') :
    Supported Fr S' :=
  fun mem mem' hF hsz hk => h mem mem' hF hsz fun x hx => hk x (hS x hx)

/-- Table words below index 1450 lie in the table block of 5800 bytes. -/
theorem words_supported {Q : Nat} {f : Nat → Option Nat} {S : List (Nat × Nat)} (hQ : (Q, 5800) ∈ S)
    (hd : ∀ k v, f k = some v → k < 1450) : Supported (Words Q f) S := by
  intro mem mem' h hsz hS k v hk
  obtain ⟨h1, h2, h3⟩ := h k v hk
  have := hd k v hk
  refine ⟨by omega, h2, fun t ht => ?_⟩
  have hj := hS _ hQ (Q + 4 * k + t) (by simp only; omega) (by simp only; omega)
  rw [hj.1, hj.2]
  exact h3 t ht

/-- The frame around the output holds. -/
theorem OutG.fr {base s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (h : OutG base s pre S E Fr bytes out mem) : Fr mem := by
  obtain ⟨_, _, _, -, -, -, -, -, -, -, ⟨-, -, -, hF, -⟩, -⟩ := h
  exact hF

theorem OutG.imp {base s : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr Fr' : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (h : OutG base s pre S E Fr bytes out mem) (hF : Fr mem → Fr' mem) :
    OutG base s pre S E Fr' bytes out mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hA⟩, hH⟩ := h
  exact ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF hF0, hA⟩, hH⟩

/-- A write within another block of `S` keeps the output. -/
theorem OutG.touched {base s : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr Fr' : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem mem' : Mem} {a w q m : Nat} (hpre : pre.size ≤ s) (h : OutG base s pre S E Fr bytes out mem)
    (ht : Touched a w mem mem') (hq : (q, m) ∈ S) (h1 : q ≤ a) (h2 : a + w ≤ q + m) (hF : Fr mem → Fr' mem') :
    OutG base s pre S E Fr' bytes out mem' := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  have ht' := ht
  obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht'
  obtain ⟨hqm, hqP⟩ := hS _ hq
  have hd : a + w ≤ P ∨ P + B ≤ a := by
    rcases hown with hPB | ⟨rfl, rfl⟩
    · have := hh.apart hqm hPB hqP; omega
    · omega
  refine ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨by omega, by omega, b3, hF hF0, hpr.touched ht (by omega), ?_,
    fun x hx => t3 ▸ hS x hx, fun x hx => hA x (t3 ▸ hx), bs, bins, fr, k, hh.touched ht hqm h1 h2, hfr, hk⟩,
    Holds.touched ht (by omega) hH⟩
  unfold Owns; rw [t3]; exact hown

/-! ## Where the tables lie -/

open TranslatedInflateDecode TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTable
  TranslatedInflateTableEdge TranslatedInflateTablePre TranslatedInflateDynamic

theorem tab_dom (ct R0 ts : Nat) (la : Array UInt16) (lo n : Nat) (wa : Array UInt16) (k v : Nat)
    (h : tabOf ct R0 ts la lo n wa k = some v) :
    k < ts + (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa n)) (cntOf la lo n)
      (offOf (cntOf la lo n) 16)).used :=
  ((run_dom _ _ _).2.2.2 k v h).2

theorem lit_dom {R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa : Array UInt16} (h : Complete 1 R0 la lo n wa) :
    ∀ k v, tabOf 1 R0 0 la lo n wa k = some v → k < 852 := fun k v hk => by
  have := tab_dom _ _ _ _ _ _ _ k v hk
  have := h.used_le 0
  simp only [enoughOf, ↓reduceIte] at this
  omega

/-- A one-code distance table is a root of one bit. -/
theorem one_used (R0 ts : Nat) (c : Nat → Nat) (wa : Array UInt16) (hone : offOf c 16 = 1) (hc1 : c 1 = 1) :
    (run (paramsOf 2 R0 ts c wa) c 1).used = 2 := by
  obtain ⟨-, hd1, hb1, hroot⟩ := one_facts c hone hc1
  simp [TranslatedInflateTable.run, step, start, St.Opening, St.done', St.cnt', paramsOf, hd1, hb1, hroot, hc1]

theorem dist_dom {R0 ts : Nat} {la : Array UInt16} {lo n : Nat} {wa : Array UInt16} (h : DistOk R0 la lo n wa)
    (hts : ts ≤ 852) : ∀ k v, distWords R0 ts la lo n wa k = some v → k < 1450 := fun k v hk => by
  rcases h with hc | hs
  · rw [(hc.dist ts).1] at hk
    have := tab_dom _ _ _ _ _ _ _ k v hk
    have := hc.used_le ts
    simp only [enoughOf, show (2 : Nat) ≠ 1 by decide, ↓reduceIte] at this
    omega
  unfold distWords at hk
  by_cases h0 : offOf (cntOf la lo n) 16 = 0
  · simp only [h0, ↓reduceIte] at hk
    by_cases h1 : k = ts + 1
    · omega
    by_cases h2 : k = ts
    · omega
    simp only [h1, h2, ↓reduceIte] at hk
    cases hk
  have hone : offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1 := by
    rcases hs.2.2.2 with h | h
    · exact absurd h h0
    · exact h
  simp only [hone, and_self, ↓reduceIte] at hk
  by_cases h1 : k = ts + 1
  · omega
  simp only [Nat.one_ne_zero, h1, ↓reduceIte] at hk
  have := tab_dom _ _ _ _ _ _ _ k v hk
  rw [hone.1, one_used R0 ts _ _ hone.1 hone.2] at this
  omega

/-! ## The loop -/

open TranslatedInflateNew TranslatedInflateStored TranslatedInflateCodesRun

/-- What a pass leaves of the state for the next: the table block at `Q`, the
end of the piece of the input from byte `a`, and the arrays the tables are read
into. -/
structure Base (st : St) (data : ByteArray) (a Q : Nat) : Prop where
  hc : st.codes = codesAt Q
  hm : st.«$moved» = false
  he : st.«end» = Int32.ofNat (data.size - a)
  ha : Arrs st

/-- `Base` reads only the fields it names. -/
theorem Base.of {st st' : St} {data : ByteArray} {a Q : Nat} (hB : Base st data a Q) (hc : st'.codes = st.codes)
    (hm : st'.«$moved» = st.«$moved») (he : st'.«end» = st.«end») (hl : st'.lens = st.lens)
    (hw : st'.work = st.work) : Base st' data a Q :=
  ⟨hc.trans hB.hc, hm.trans hB.hm, he.trans hB.he, ⟨by rw [hl]; exact hB.ha.hl, by rw [hw]; exact hB.ha.hw⟩⟩

/-- Where the loop runs: the piece of the input's `data` from byte `a` at `Pi`
in a block of `mi` bytes, the table block at `Q`, and the output `o`, with room
for an output within `max` and `Lc`, and fuel for every pass. -/
structure Loop (input : Input) (data : ByteArray) (a Pi mi Q : Nat) (o : Output) (base s mx Lc w F : Nat)
    (pre : ByteArray) : Prop where
  hpi : input.block.ptr = Int32.ofNat Pi
  hil : input.len = Int32.ofNat (data.size - a)
  hdi : data.size - a ≤ mi
  hPi : Pi + (data.size - a) < 2 ^ 32
  hPQ : Pi ≠ Q
  oq : Outq o pre s mx w
  hmem : base + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32
  hF : 2 ^ 27 + 33 < F
  hFd : data.size * 8 + 2 ^ 16 < F
  /-- Two passes a block, and a block a bit at most, from a block's header or
  from within a block. -/
  hFl : 2 * (data.size * 8 + 2) < F

/-- The blocks the loop's frame reads: the table block and the input's. -/
def blks (Pi mi Q : Nat) : List (Nat × Nat) := [(Q, 5800), (Pi, mi)]

theorem setTabs_setTabs (st : St) (la wr : Array UInt16) (lb dO db : Int32) :
    setTabs (setTabs st la wr lb dO db) la wr lb dO db = setTabs st la wr lb dO db := rfl

theorem piece_supported (data : ByteArray) (a Pi mi Q : Nat) (hdi : data.size - a ≤ mi) :
    Supported (Piece data a Pi) (blks Pi mi Q) :=
  Supported.mono (holds_supported Pi mi _ (by simp only [ByteArray.size_extract]; omega)) (by simp [blks])

/-- What the loop's frame reads: the input's piece, and the fixed tables where
the state says the table block holds them. -/
def Kept (data : ByteArray) (a Pi Q : Nat) (st : St) (mem : Mem) : Prop :=
  Piece data a Pi mem ∧ (st.fixed = true → FixedTabs st st Q mem)

/-- What the frame from byte 0 keeps of all the input. -/
theorem Kept.whole {data : ByteArray} {Pi Q : Nat} {st : St} {mem : Mem} (h : Kept data 0 Pi Q st mem) :
    Holds Pi data 0 data.size mem :=
  piece_zero.mp h.1

/-- The fixed tables read only the table block. -/
theorem fixedTabs_supported {Q : Nat} {S : List (Nat × Nat)} (st : St) (hQ : (Q, 5800) ∈ S) :
    Supported (fun mem => st.fixed = true → FixedTabs st st Q mem) S := by
  intro mem mem' h hsz hS hfx
  obtain ⟨la0, wa0, wr, h1, h2, h3, hC1, hC2, hW1, hW2⟩ := h hfx
  refine ⟨la0, wa0, wr, h1, h2, h3, hC1, hC2, ?_, ?_⟩
  · exact words_supported hQ (fun k v hk => by have := lit_dom hC1 k v hk; omega) mem mem' hW1 hsz hS
  · refine words_supported hQ (fun k v hk => ?_) mem mem' hW2 hsz hS
    refine dist_dom (ts := litEnd (litLa la0) wa0 288) (.inl hC2) ?_ k v (by rw [(hC2.dist _).1]; exact hk)
    have := hC1.used_le 0; simp only [enoughOf, ↓reduceIte] at this; exact this

theorem kept_supported {data : ByteArray} {a Pi mi Q : Nat} (st : St) (hdi : data.size - a ≤ mi) :
    Supported (Kept data a Pi Q st) (blks Pi mi Q) :=
  Supported.and (piece_supported data a Pi mi Q hdi) (fixedTabs_supported st (by simp [blks]))

@[simp] theorem seekIn_moved (st : St) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).«$moved» = st.«$moved» := rfl
@[simp] theorem seekIn_fixed (st : St) (data : ByteArray) (a pos b : Nat) :
    (seekIn st data a pos b).fixed = st.fixed := rfl
@[simp] theorem codesAt_moved (Q : Nat) : (codesAt Q).«$moved» = false := rfl

section
variable {input : Input} {data : ByteArray} {a Pi mi Q : Nat} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray}

/-- What is left of a block from a point in it, as the spec reads it: it never
runs out of fuel or loses output, and where it succeeds, it ends no earlier
than it started and succeeds the same on more input; and it only appends to
the output. -/
structure Rem (m : Dec Unit) : Prop where
  safe : Zlib.Fuel.Safe m
  ext : Zlib.Extend.Extends m m
  grows : Zlib.Window.Grows m

theorem body_ext : ∀ bt, Zlib.Extend.Extends (blockOf bt) (blockOf bt)
  | 0 => Zlib.Extend.stored_ext
  | 1 => Zlib.Resume.codesRest_ext _ _
  | 2 => Zlib.Extend.dynamicTables_ext.bind fun _ => Zlib.Resume.codesRest_ext _ _
  | _ + 3 => .of_same fun _ _ _ _ => rfl

theorem rem_body (bt : Nat) : Rem (blockOf bt) :=
  ⟨Zlib.Resume.body_safe bt, body_ext bt, Zlib.Window.grows.body bt⟩

theorem rem_codesRest {lit dist : Huffman} : Rem (Zlib.Resume.codesRest lit dist) :=
  ⟨Zlib.Resume.codesRest_safe _ _, Zlib.Resume.codesRest_ext _ _, Zlib.Window.grows.codesRest _ _⟩

theorem rem_copy {len : Nat} : Rem (Zlib.Extend.copy len) :=
  ⟨Zlib.Extend.copy_safe len, Zlib.Extend.copy_ext len, Zlib.Window.grows.copy len⟩

/-- The spec's run from `s0` through what is left of a block, `m`, then, unless
the block's `BFINAL` `fin` says it was the last, the blocks after it with `f`
fuel, ends in `R`. -/
structure Stage (data : ByteArray) (w : Nat) (m : Dec Unit) (fin f : Nat) (s0 : Zlib.State)
    (R : Zlib.Result Unit) : Prop where
  rem : Rem m
  hR : (m >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ s0 = R
  hn : data.size * 8 - s0.pos < f
  hfin : fin < 2

/-- Past a part of a stage's block that reads the same on more input, the
stage from `s1` on. -/
theorem Stage.past {m m' : Dec Unit} {fin f : Nat} {s0 s1 : Zlib.State} {R : Zlib.Result Unit}
    (g : Stage data w m fin f s0 R) (hm : Rem m')
    (h : ∀ more (k : Unit → Dec Unit), (m >>= k) ⟨data ++ more, w⟩ s0 = (m' >>= k) ⟨data ++ more, w⟩ s1)
    (hp : s0.pos ≤ s1.pos) : Stage data w m' fin f s1 R := by
  have := h .empty fun _ => if fin == 0 then blocks f else pure ()
  simp only [ByteArray.append_empty] at this
  exact ⟨hm, this ▸ g.hR, by have := g.hn; omega, g.hfin⟩

/-- The blocks after a stage's block never shrink its output. -/
theorem Stage.grows {m : Dec Unit} {fin f pos' : Nat} {s0 : Zlib.State} {out' : ByteArray} {R : Zlib.Result Unit}
    (g : Stage data w m fin f s0 R) (hb : m ⟨data, w⟩ s0 = .ok () ⟨pos', out'⟩) : out'.size ≤ R.state.out.size := by
  have hR := g.hR
  rw [Dec.bind_run, hb] at hR
  have hpos := (g.rem.safe ⟨data, w⟩ s0).2.2 _ _ hb
  dsimp only at hR hpos
  subst hR
  by_cases hfin : fin = 0
  · simp only [hfin, beq_self_eq_true, ↓reduceIte]
    exact (blocks_within f ⟨data, w⟩ ⟨pos', out'⟩ (by have := g.hn; unfold left; dsimp only; omega)).2.1
  · simp only [show (fin == 0) = false by simpa using hfin, Bool.false_eq_true, ↓reduceIte, Dec.pure_run]
    exact Nat.le_refl _

/-- An error a stage's block allows is one the whole run allows. -/
theorem Stage.errOk {m : Dec Unit} {fin f : Nat} {s0 : Zlib.State} {R : Zlib.Result Unit}
    {e : «core:deflate/DeflateError»} (g : Stage data w m fin f s0 R) (h : ErrOk (m ⟨data, w⟩ s0) s mx e) :
    ErrOk R s mx e := by
  rcases hb : m ⟨data, w⟩ s0 with ⟨⟨⟩, ⟨pos', out'⟩⟩ | ⟨err, st'⟩
  · rw [hb] at h
    obtain ⟨hmx, rfl⟩ := h
    exact errOk_full (g.grows hb) hmx
  · rw [hb] at h
    have hR := g.hR
    rw [Dec.bind_run, hb] at hR; subst hR; exact h

/-- `CapOk`'s bound on the whole run bounds a stage's block. -/
theorem Stage.capOk {m : Dec Unit} {fin f : Nat} {s0 : Zlib.State} {R : Zlib.Result Unit}
    (g : Stage data w m fin f s0 R) (hc : CapOk R s Lc) : CapOk (m ⟨data, w⟩ s0) s Lc := by
  rcases hb : m ⟨data, w⟩ s0 with ⟨⟨⟩, ⟨pos', out'⟩⟩ | ⟨err, st'⟩
  · exact cap_of (g.grows hb) hc
  · have hR := g.hR
    rw [Dec.bind_run, hb] at hR; subst hR; exact hc

/-- The table block, empty, under the output. -/
theorem tbl_of {Fr : Mem → Prop} {bytes : Arr} {out : ByteArray} {mem : Mem}
    (h : OutG base s pre (blks Pi mi Q) E Fr bytes out mem) :
    Tbl Q 1450 (fun _ => none) (OutG base s pre (blks Pi mi Q) E Fr bytes out) mem := by
  have h' := h
  obtain ⟨P, B, cap, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, hS, -, bs, bins, fr, k, hh, -⟩, -⟩ := h'
  have := hh.block (hS (Q, 5800) (by simp [blks])).1
  have := hh.hwsz
  exact ⟨by omega, by omega, by omega, fun _ _ e => absurd e (by simp), h⟩

/-- A store into the table block keeps the output and the input. -/
theorem outG_framed {bytes : Arr} {out : ByteArray} (hpre : pre.size ≤ s) (hdi : data.size - a ≤ mi)
    (hPQ : Pi ≠ Q) : Framed Q 0 1450 (OutG base s pre (blks Pi mi Q) E (Piece data a Pi) bytes out) := by
  intro k v mem mem' _ hk hst h
  have h' := h
  obtain ⟨P, B, cap, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, hS, -, bs, bins, fr, k', hh, -⟩, -⟩ := h'
  have hap := hh.apart (hS (Pi, mi) (by simp [blks])).1 (hS (Q, 5800) (by simp [blks])).1 hPQ
  have hpc : (data.extract a data.size).size = data.size - a := by simp
  exact OutG.touched hpre h hst.touched (q := Q) (m := 5800) (by simp [blks]) (by omega) (by omega)
    fun hF => Holds.touched hst.touched (by omega) hF

theorem seekIn_setTabs (st : St) (data : ByteArray) (a p b : Nat) (la wr : Array UInt16) (lb dO db : Int32) :
    ({ seekIn (withArrs st la wr) data a p b with
        lencode_off := Int32.ofNat 0, lenbits := lb, distcode_off := dO, distbits := db } : St) =
      seekIn (setTabs st la wr lb dO db) data a p b := rfl

end

/-! ## The stream's passes -/

abbrev IS := «core:deflate/InflateStream»
abbrev RU := «core:prelude/option.wado/Result<(),core:deflate/DeflateError>»
abbrev OB := «core:deflate/OpenBlock»
abbrev OR := «core:prelude/option.wado/Result<[bool,core:prelude/option.wado/Option<i32>],core:deflate/DeflateError>»

/-- The stream `z` with the decoder's state, the output, and the block in hand. -/
def withB (z : IS) (st : St) (o : Output) (b : OB) (lb : Bool) : IS :=
  { z with state := st, output := o, block := b, last_block := lb }

/-- A pass of `decode_blocks`'s loop: a block's header, or the block. -/
def body (input : Input) : IS × RU → Wado.M (Step (IS × RU)) :=
  «core:deflate/core:deflate/InflateStream::decode_blocks$loop_1» input

/-- What a pass does past a whole block: on to the next, or past the final
block to the next byte boundary and out. -/
def tailN (z : IS) (lb : Bool) (st : St) (o : Output) : Wado.M (Step (IS × RU)) :=
  if lb then do
    let (_, st') ← «core:deflate/core:deflate/InflateState::drop_to_byte_boundary» st
    pure (.done 1 (withB z st' o .None lb, .Ok))
  else pure (.next (withB z st o .None lb, default))

/-- What a pass does once `open_block` read a block's header: back to where
the header starts on an error, else on to the block. -/
def openedN (z : IS) (st0 : St) (o : Output) (lb : Bool) : OR × St → Wado.M (Step (IS × RU))
  | (.Err e, st) =>
    pure (.done 1 (withB z { st with next := st0.next, hold := st0.hold, bits := st0.bits } o .None lb, .Err e))
  | (.Ok (last, .Some len), st) => pure (.next (withB z st o (.Stored len) last, default))
  | (.Ok (last, .None), st) => pure (.next (withB z st o .Coded last, default))

/-- What a pass does once `inflate_codes` decoded a block. -/
def tailC (z : IS) (lb : Bool) : Unit' × St × Output → Wado.M (Step (IS × RU))
  | (.Ok, st', o') => tailN z lb st' o'
  | (.Err e, st', o') => pure (.done 1 (withB z st' o' .Coded lb, .Err e))

/-- What a pass does once `inflate_stored` copied `here` of a stored block's
`len` bytes. -/
def tailS (z : IS) (lb : Bool) (len here : Int32) : Unit' × St × Output → Wado.M (Step (IS × RU))
  | (.Err e, st', o') => pure (.done 1 (withB z st' o' (.Stored len) lb, .Err e))
  | (.Ok, st', o') =>
    if decide (here < len) then
      pure (.done 1 (withB z st' o' (.Stored (len - here)) lb, .Err .TruncatedDeflateData))
    else tailN z lb st' o'

theorem body_none (input : Input) (z : IS) (st : St) (o : Output) (lb : Bool) :
    body input (withB z st o .None lb, default) = «core:deflate/open_block» st input >>= openedN z st o lb := by
  simp only [body, «core:deflate/core:deflate/InflateStream::decode_blocks$loop_1», withB,
    «core:deflate/core:deflate/InflateState::position», «core:deflate/core:deflate/InflateState::rewind», pure_bind]
  congr 1
  funext ⟨r, st'⟩
  rcases r with ⟨last, _ | len⟩ | e <;> rfl

theorem body_coded (input : Input) (z : IS) (st : St) (o : Output) (lb : Bool) :
    body input (withB z st o .Coded lb, default) = «core:deflate/inflate_codes» st input o >>= tailC z lb := by
  simp only [body, «core:deflate/core:deflate/InflateStream::decode_blocks$loop_1», withB]
  congr 1
  funext ⟨r, st', o'⟩
  rcases r with _ | e
  · cases lb <;> rfl
  · rfl

theorem body_stored (input : Input) (z : IS) (st : St) (o : Output) (lb : Bool) (len : Int32) :
    body input (withB z st o (.Stored len) lb, default) =
      «core:prelude/numeric.wado/i32::min» len (st.«end» - st.next) >>= fun here =>
        «core:deflate/inflate_stored» st input o here >>= tailS z lb len here := by
  simp only [body, «core:deflate/core:deflate/InflateStream::decode_blocks$loop_1», withB]
  congr 1
  funext here
  congr 1
  funext ⟨r, st', o'⟩
  rcases r with _ | e
  · by_cases h : here < len <;> cases lb <;> simp [tailS, tailN, withB, h] <;> rfl
  · rfl

theorem reaches_pure {α : Type} {F : Nat} {a : α} {P : Mem → Prop} {S : α → Mem → Prop}
    (h : ∀ mem, P mem → S a mem) : Reaches F (pure a : Wado.M α) P S :=
  Reaches.of_returns (Returns.pure _ _ _) (fun _ _ => trivial) h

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

theorem loopN_step' {σ : Type} {body : σ → M (Step σ)} {G F : Nat} {s : σ} {P : Mem → Prop}
    {Q : Nat × σ → Mem → Prop} {S' : σ → Mem → Prop} (hG : 1 ≤ G)
    (h1 : Reaches F (body s) P (fun r mem => match r with
      | .next s' => S' s' mem
      | .done e z => Q (e, z) mem))
    (h2 : ∀ s', Reaches F (loopN body (G - 1) s') (S' s') Q) :
    Reaches F (loopN body G s) P Q := by
  obtain ⟨G', rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
  exact loopN_step h1 h2

theorem reaches_loop {σ : Type} {body : σ → M (Step σ)} {F : Nat} {s : σ} {P : Mem → Prop}
    {Q : Nat × σ → Mem → Prop} (h : Reaches F (loopN body F s) P Q) : Reaches F (Wado.loop s body) P Q :=
  fun mem hm => h mem hm

/-- A spec run, as what it ends in on the input followed by each `more`. -/
abbrev Run := ByteArray → Zlib.Result Unit

/-- `rest` from `s`, as a `Run` on `data`. -/
def restFrom (data : ByteArray) (w : Nat) (s : Zlib.State) : Run := fun more => Zlib.Resume.rest ⟨data ++ more, w⟩ s

/-- The loop's state before a block: `out` written, the buffer at `pos`, the
bits held reaching the piece's first byte, the block's header not yet read, and
the spec's run from there with `n` fuel ending in `R`. On the input followed by
any more, `rest` from `pos` ends as `run0` does. `out` is the output `out0` the
loop started from, and more. -/
def At (data : ByteArray) (a Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) (run0 : Run) (out0 : ByteArray) (n : Nat) (x : IS × RU)
    (mem : Mem) : Prop :=
  ∃ st pos b out bytes lb, x = (withB z (seekIn st data a pos b) (outWith o bytes (s + out.size)) .None lb, default) ∧
    Base st data a Q ∧ FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧ s + out.size ≤ mx ∧
    OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧
    blocks n ⟨data, w⟩ ⟨pos, out⟩ = R ∧ data.size * 8 - pos < n ∧
    (∀ more, run0 more = Zlib.Resume.rest ⟨data ++ more, w⟩ ⟨pos, out⟩) ∧ ∃ y, out = out0 ++ y

/-- What follows a block whose `BFINAL` the stream holds as `lb`. -/
def afterB (lb : Bool) : Dec Unit := if lb then pure () else Zlib.Resume.rest

theorem after_afterB {fin : Nat} (h : fin < 2) : Zlib.Resume.after fin = afterB (Int32.ofNat fin != 0) := by
  rcases (show fin = 0 ∨ fin = 1 by omega) with rfl | rfl <;> rfl

/-- How the spec goes on from a stop at `pos` with `b` bits held and the block
`blk` in hand, `lb` its `BFINAL`: from the next block's header; through the `r`
bytes left of a stored block, from a byte boundary with no bits held; or
through a compressed block by tables `lt` and `dt` whose offsets and root
widths `st`'s fields hold, whose words `mem` holds in the table block at `Q`,
and which are the fixed tables where `st` says so. -/
def Cont (st : St) (Q : Nat) (mem : Mem) (pos b : Nat) : OB → Bool → Dec Unit → Prop
  | .None, _, k => k = Zlib.Resume.rest
  | .Stored len, lb, k => ∃ r, len = Int32.ofNat r ∧ r < 2 ^ 16 ∧ pos % 8 = 0 ∧ b = 0 ∧
      k = (Zlib.Extend.copy r >>= fun _ => afterB lb)
  | .Coded, lb, k => ∃ lt dt : Tab, TranslatedInflateDecode.Complete 1 lt.R0 lt.la lt.lo lt.n lt.wa ∧
      DistOk dt.R0 dt.la dt.lo dt.n dt.wa ∧ lt.ts = 0 ∧ dt.ts ≤ 852 ∧ st.lencode_off = Int32.ofNat lt.ts ∧
      st.lenbits = Int32.ofNat lt.root ∧ st.distcode_off = Int32.ofNat dt.ts ∧ st.distbits = Int32.ofNat dt.droot ∧
      Words Q (lt.words 1) mem ∧ Words Q dt.dwords mem ∧
      (st.fixed = true → ∀ m, Words Q (lt.words 1) m → Words Q dt.dwords m → FixedTabs st st Q m) ∧
      k = (Zlib.Resume.codesRest lt.huff dt.huff >>= fun _ => afterB lb)

/-- Where a stop on short input leaves the stream: its state `st`, as `Base`
says and with the fixed tables where it says so, holds the bits from `pos`,
the output is `out`, and on the input followed by any more, `run0` ends as the
spec's run from `pos` that `blk` and `lb` say (`Cont`) does. -/
def Stop (data : ByteArray) (a w : Nat) (run0 : Run) (Q : Nat) (st : St) (blk : OB) (lb : Bool)
    (out : ByteArray) (mem : Mem) : Prop :=
  ∃ pos b k, st = seekIn st data a pos b ∧ Base st data a Q ∧ (st.fixed = true → FixedTabs st st Q mem) ∧
    FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧ Cont st Q mem pos b blk lb k ∧
    ∀ more, run0 more = k ⟨data ++ more, w⟩ ⟨pos, out⟩

/-- The most bits of `data` a stop leaves after it: a block's header and the
dynamic tables after it, the longest stretch the spec reads before it can stop
again, 7203 bits rounded up to whole bytes. -/
def unreadBits : Nat := 7208

/-- A stop fewer than `unreadBits` bits short of the end of `data`. -/
def Near (data : ByteArray) (a : Nat) (st : St) : Prop :=
  ∃ pos b, st = seekIn st data a pos b ∧ FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ data.size * 8 < pos + unreadBits

/-- The bytes a stop leaves from where its state's `next` points. -/
theorem Near.unread {data : ByteArray} {a : Nat} {st : St} (h : Near data a st) {c : Nat}
    (hn : st.next = Int32.ofNat (c - a)) (hac : a ≤ c) (hc : c ≤ data.size) : data.size - c ≤ unreadBits / 8 := by
  obtain ⟨pos, b, hst, hf, hlo, hN⟩ := h
  have h1 : st.next = Int32.ofNat ((pos + b) / 8 - a) := by rw [hst]; rfl
  have := hf.1; have := hf.2.2.1
  have := i32_ofNat_inj (h1.symm.trans hn) (by omega) (by omega)
  simp only [unreadBits] at hN ⊢
  omega

theorem afterB_grows (lb : Bool) : Zlib.Window.Grows (afterB lb) := by
  unfold afterB; split
  · exact Zlib.Window.grows.pure _
  · exact Zlib.Window.grows.rest

/-- What follows a stop only appends. -/
theorem Cont.grows {st : St} {Q : Nat} {mem : Mem} {pos b : Nat} {blk : OB} {lb : Bool} {k : Dec Unit}
    (h : Cont st Q mem pos b blk lb k) : Zlib.Window.Grows k := by
  cases blk with
  | None => rw [show k = Zlib.Resume.rest from h]; exact Zlib.Window.grows.rest
  | Stored =>
    obtain ⟨r, -, -, -, -, rfl⟩ := h
    exact Zlib.Window.grows.bind (Zlib.Window.grows.copy r) fun _ => afterB_grows lb
  | Coded =>
    obtain ⟨lt, dt, -, -, -, -, -, -, -, -, -, -, -, rfl⟩ := h
    exact Zlib.Window.grows.bind (Zlib.Window.grows.codesRest _ _) fun _ => afterB_grows lb

/-- What follows a stop writes, from more input, what it writes from less and
more. -/
theorem Cont.prefixes {st : St} {Q : Nat} {mem : Mem} {pos b : Nat} {blk : OB} {lb : Bool} {k : Dec Unit}
    (h : Cont st Q mem pos b blk lb k) : Zlib.Prefix.Prefixes k k := by
  have hA : Zlib.Prefix.Prefixes (afterB lb) (afterB lb) := by
    unfold afterB; split
    · exact Zlib.Prefix.pure_pre _
    · exact Zlib.Prefix.rest_pre
  have hG := afterB_grows lb
  cases blk with
  | None => rw [show k = Zlib.Resume.rest from h]; exact Zlib.Prefix.rest_pre
  | Stored =>
    obtain ⟨r, -, -, -, -, rfl⟩ := h
    exact .bind (Zlib.Extend.copy_ext r) (Zlib.Prefix.copy_pre r) (fun _ => hA) fun _ => hG
  | Coded =>
    obtain ⟨lt, dt, -, -, -, -, -, -, -, -, -, -, -, rfl⟩ := h
    exact .bind (Zlib.Resume.codesRest_ext _ _) (Zlib.Prefix.codesRest_pre _ _) (fun _ => hA) fun _ => hG

/-- What follows a stop ends on more input where it ends on less. -/
theorem Cont.extends {st : St} {Q : Nat} {mem : Mem} {pos b : Nat} {blk : OB} {lb : Bool} {k : Dec Unit}
    (h : Cont st Q mem pos b blk lb k) : Zlib.Extend.Extends k k := by
  have hA : Zlib.Extend.Extends (afterB lb) (afterB lb) := by
    unfold afterB; split
    · exact Zlib.Extend.pure_ext _
    · exact Zlib.Resume.rest_ext
  cases blk with
  | None => rw [show k = Zlib.Resume.rest from h]; exact Zlib.Resume.rest_ext
  | Stored =>
    obtain ⟨r, -, -, -, -, rfl⟩ := h
    exact .bind (Zlib.Extend.copy_ext r) fun _ => hA
  | Coded =>
    obtain ⟨lt, dt, -, -, -, -, -, -, -, -, -, -, -, rfl⟩ := h
    exact .bind (Zlib.Resume.codesRest_ext _ _) fun _ => hA

/-- From a stop, a run that ends on some input ends the same on more. -/
theorem Stop.ends {data : ByteArray} {a w Q : Nat} {run0 : Run} {st : St} {blk : OB} {lb : Bool}
    {out : ByteArray} {mem : Mem} (h : Stop data a w run0 Q st blk lb out mem) {x : ByteArray} {s' : Zlib.State}
    (hx : run0 x = .ok () s') (y : ByteArray) : run0 (x ++ y) = .ok () s' := by
  obtain ⟨pos, b, k, -, -, -, -, -, -, hk, hr⟩ := h
  rw [hr] at hx ⊢
  rw [← ByteArray.append_assoc]
  exact hk.extends.ok hx

/-- From a stop, the run on more input writes what the run on less writes, and
more. -/
theorem Stop.prefix {data : ByteArray} {a w Q : Nat} {run0 : Run} {st : St} {blk : OB} {lb : Bool}
    {out : ByteArray} {mem : Mem} (h : Stop data a w run0 Q st blk lb out mem) (x y : ByteArray) :
    ∃ z, (Zlib.Result.state (run0 (x ++ y))).out = (Zlib.Result.state (run0 x)).out ++ z := by
  obtain ⟨pos, b, k, -, -, -, -, -, -, hk, hr⟩ := h
  rw [hr, hr, ← ByteArray.append_assoc]
  exact hk.prefixes (data ++ x) y w ⟨pos, out⟩

/-- From a stop, the run writes what was written before it, and more. -/
theorem Stop.out_le {data : ByteArray} {a w Q : Nat} {run0 : Run} {st : St} {blk : OB} {lb : Bool}
    {out : ByteArray} {mem : Mem} (h : Stop data a w run0 Q st blk lb out mem) (x : ByteArray) :
    out.size ≤ (Zlib.Result.state (run0 x)).out.size := by
  obtain ⟨pos, b, k, -, -, -, -, -, -, hk, hr⟩ := h
  obtain ⟨y, hy⟩ := hk.grows ⟨data ++ x, w⟩ ⟨pos, out⟩
  rw [hr, hy, ByteArray.size_append]
  exact Nat.le_add_right _ _

/-- What is left of a block reads only the table block. -/
theorem Cont.supported {Q : Nat} {S : List (Nat × Nat)} (st : St) (pos b : Nat) (blk : OB) (lb : Bool)
    (k : Dec Unit) (hQ : (Q, 5800) ∈ S) : Supported (fun mem => Cont st Q mem pos b blk lb k) S := by
  intro mem mem' h hsz hS
  cases blk with
  | None => exact h
  | Stored => exact h
  | Coded =>
    obtain ⟨lt, dt, h1, h2, h3, h4, h5, h6, h7, h8, hW1, hW2, h9, h10⟩ := h
    refine ⟨lt, dt, h1, h2, h3, h4, h5, h6, h7, h8, ?_, words_supported hQ (dist_dom h2 h4) mem mem' hW2 hsz hS,
      h9, h10⟩
    refine words_supported hQ (fun k v hk => ?_) mem mem' hW1 hsz hS
    simp only [Tab.words, h3] at hk
    have := lit_dom h1 k v hk
    omega

/-- A stop reads only the table block. -/
theorem Stop.supported {data : ByteArray} {a w Q : Nat} {run0 : Run} {st : St} {blk : OB} {lb : Bool}
    {out : ByteArray} {S : List (Nat × Nat)} (hQ : (Q, 5800) ∈ S) :
    Supported (Stop data a w run0 Q st blk lb out) S := fun mem mem' h hsz hS =>
  let ⟨pos, b, k, h1, hB, hT, h2, h3, h4, hk, h5⟩ := h
  ⟨pos, b, k, h1, hB, fixedTabs_supported st hQ mem mem' hT hsz hS, h2, h3, h4,
    Cont.supported st pos b blk lb k hQ mem mem' hk hsz hS, h5⟩

/-- How the loop leaves: with an error `ErrOk` allows and the table block
still the state's, at a `Stop` within `max` where the input ran out; or at the byte boundary
past the final block where the spec ends. Either way, with the output `out0`
the loop started from, and more. -/
def Done (data : ByteArray) (a Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) (run0 : Run) (out0 : ByteArray) : Nat × (IS × RU) → Mem → Prop
  | (1, (z', .Err e)), mem => ErrOk R s mx e ∧ ∃ st o' blk lb bytes out, z' = withB z st o' blk lb ∧
      st.codes = codesAt Q ∧ st.«$moved» = false ∧ o' = outWith o bytes (s + out.size) ∧
      OutG base s pre (blks Pi mi Q) E (Piece data a Pi) bytes out mem ∧
      (e = .TruncatedDeflateData → Stop data a w run0 Q st blk lb out mem ∧ s + out.size ≤ mx ∧ Near data a st) ∧
      ∃ y, out = out0 ++ y
  | (1, (z', .Ok)), mem => ∃ st pos b out bytes, R = .ok () ⟨pos, out⟩ ∧ s + out.size ≤ mx ∧ Base st data a Q ∧
      FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧
      z' = withB z (seekIn st data a ((pos + 7) / 8 * 8) 0) (outWith o bytes (s + out.size)) .None true ∧
      OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧ ∃ y, out = out0 ++ y
  | _, _ => False

/-- What a pass from `At` with `n` fuel reaches. -/
abbrev Next (data : ByteArray) (a Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) (run0 : Run) (out0 : ByteArray) (n : Nat) :
    Step (IS × RU) → Mem → Prop
  | .next x', mem => ∃ n', n' < n ∧ At data a Pi mi Q z o base s mx w pre E R run0 out0 n' x' mem
  | .done e y, mem => Done data a Pi mi Q z o base s mx w pre E R run0 out0 (e, y) mem

/-- The loop's state once a block's header is read: the pass that decodes the
block reaches what a pass from `At` with `n` fuel does. -/
def Mid (input : Input) (F : Nat) (data : ByteArray) (a Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (R : Zlib.Result Unit) (run0 : Run) (out0 : ByteArray) (n : Nat)
    (x : IS × RU) (mem : Mem) : Prop :=
  Reaches F (body input x) (fun m => m = mem) (Next data a Pi mi Q z o base s mx w pre E R run0 out0 n)

theorem done_err {data : ByteArray} {a Pi mi Q : Nat} {z : IS} {o : Output} {base s mx w : Nat} {pre : ByteArray}
    {E : List (Nat × Nat)} {R : Zlib.Result Unit} {run0 : Run} {out0 : ByteArray} {Fr : Mem → Prop}
    (hFr : ∀ m, Fr m → Piece data a Pi m)
    (st' : St) (hc : st'.codes = codesAt Q) (hm : st'.«$moved» = false) (bytes : Arr) (out : ByteArray) (blk : OB)
    (lb : Bool) (e : «core:deflate/DeflateError») (he : ErrOk R s mx e)
    {mem : Mem} (hstop : e = .TruncatedDeflateData → Stop data a w run0 Q st' blk lb out mem ∧ s + out.size ≤ mx ∧
      Near data a st')
    (hP : ∃ y, out = out0 ++ y) (h : OutG base s pre (blks Pi mi Q) E Fr bytes out mem) :
    Done data a Pi mi Q z o base s mx w pre E R run0 out0
      (1, (withB z st' (outWith o bytes (s + out.size)) blk lb, .Err e)) mem :=
  ⟨he, st', _, blk, lb, bytes, out, rfl, hc, hm, rfl, OutG.imp h (hFr _), hstop, hP⟩

/-- A stop where the pass rewinds to the block's header. -/
theorem stop_header {data : ByteArray} {a w pos b Q : Nat} {run0 : Run} {out : ByteArray} {st : St}
    {lb : Bool} {mem : Mem} (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8)
    (h0 : ∀ more, run0 more = Zlib.Resume.rest ⟨data ++ more, w⟩ ⟨pos, out⟩)
    (hst : st = seekIn st data a pos b) (hB : Base st data a Q) (hT : st.fixed = true → FixedTabs st st Q mem) :
    Stop data a w run0 Q st .None lb out mem :=
  ⟨pos, b, _, hst, hB, hT, hf, hlo, hb, rfl, h0⟩

/-- The fixed tables are where they were, whatever bits are held. -/
theorem fixedTabs_seekIn {st : St} {Q : Nat} {mem : Mem} (data : ByteArray) (a p b : Nat)
    (h : FixedTabs st st Q mem) : FixedTabs (seekIn st data a p b) (seekIn st data a p b) Q mem :=
  let ⟨la0, wa0, wr, h1, h2, h3, h4⟩ := h
  ⟨la0, wa0, wr, h1, h2, congrArg (seekIn · data a p b) h3, h4⟩

/-- The fixed tables are where they were, wherever the state's buffer is. -/
theorem fixedTabs_pos {st : St} {Q : Nat} {mem : Mem} (n e : Int32) (h : UInt64) (b : Int32)
    (hT : FixedTabs st st Q mem) :
    FixedTabs { st with next := n, «end» := e, hold := h, bits := b }
      { st with next := n, «end» := e, hold := h, bits := b } Q mem := by
  obtain ⟨la0, wa0, wr, h1, h2, h3, rest⟩ := hT
  refine ⟨la0, wa0, wr, h1, h2, ?_, rest⟩
  cases st
  simp only [TranslatedInflateDynamic.setTabs, TranslatedInflateDynamic.withArrs,
    «core:deflate/InflateState».mk.injEq] at h3 ⊢
  simp only [h3, and_self]

/-- How the spec goes on from a stop reads no field of the buffer. -/
theorem Cont.pos {st : St} {Q : Nat} {mem : Mem} {pos b : Nat} {blk : OB} {lb : Bool} {k : Dec Unit} (n e : Int32)
    (h : UInt64) (bb : Int32) (hc : Cont st Q mem pos b blk lb k) :
    Cont { st with next := n, «end» := e, hold := h, bits := bb } Q mem pos b blk lb k := by
  cases blk with
  | None => exact hc
  | Stored _ => exact hc
  | Coded =>
    obtain ⟨lt, dt, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, hT, hk⟩ := hc
    exact ⟨lt, dt, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10,
      fun hf m w1 w2 => fixedTabs_pos n e h bb (hT hf m w1 w2), hk⟩

/-- A stop in `data`, once its unread bytes from `a'` start the next piece
and `piece` follows them: the same stop in `data ++ piece`, with `next` counted
from `a'` and `end` the piece's, where the run goes on through `piece`. -/
theorem Stop.reanchor {data : ByteArray} {a w Q : Nat} {run0 : Run} {st : St} {blk : OB} {lb : Bool}
    {out : ByteArray} {mem : Mem} (piece : ByteArray) (a' : Nat) (h : Stop data a w run0 Q st blk lb out mem)
    (hn : st.next = Int32.ofNat (a' - a)) (ha : a ≤ a') (ha' : a' ≤ data.size)
    (h31 : (data ++ piece).size - a' < 2 ^ 31) :
    Stop (data ++ piece) a' w (fun more => run0 (piece ++ more)) Q
      { st with next := 0, «end» := Int32.ofNat ((data ++ piece).size - a') } blk lb out mem := by
  obtain ⟨pos, b, k, hst, hB, hT, hf, hlo, hb, hk, hrun⟩ := h
  have hpb : (pos + b) / 8 = a' := by
    have h1 : st.next = Int32.ofNat ((pos + b) / 8 - a) := by rw [hst]; rfl
    have := hf.1; have := hf.2.2.1
    have := i32_ofNat_inj (h1.symm.trans hn) (by omega) (by omega)
    omega
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have hE : { st with next := 0, «end» := Int32.ofNat ((data ++ piece).size - a') } =
      seekIn { st with next := 0, «end» := Int32.ofNat ((data ++ piece).size - a') } (data ++ piece) a' pos b := by
    conv => lhs; rw [hst]
    rw [seekIn_reanchor st data piece a pos b _ hf.2.2.1, hpb]
    rfl
  have hT' := fun hf => fixedTabs_pos 0 (Int32.ofNat ((data ++ piece).size - a')) st.hold st.bits (hT hf)
  have hk' := hk.pos 0 (Int32.ofNat ((data ++ piece).size - a')) st.hold st.bits
  have := hf.2.2.1
  refine ⟨pos, b, k, hE, ⟨hB.hc, hB.hm, rfl, ⟨hB.ha.hl, hB.ha.hw⟩⟩, hT',
    ⟨h31, hf.2.1, by omega, hf.2.2.2⟩, by omega, hb, hk', fun more => ?_⟩
  show run0 (piece ++ more) = _
  rw [hrun, ByteArray.append_assoc]

/-- A block's header the input holds: `rest` goes on with the block. -/
theorem rest_at {data : ByteArray} {w pos : Nat} {out : ByteArray} (more : ByteArray) (hp : pos + 3 ≤ data.size * 8) :
    Zlib.Resume.rest ⟨data ++ more, w⟩ ⟨pos, out⟩ =
      (blockOf (lsb data (pos + 1) 2) >>= fun _ => Zlib.Resume.after (lsb data pos 1))
        ⟨data ++ more, w⟩ ⟨pos + 3, out⟩ := by
  have h1 : bit ⟨data, w⟩ ⟨pos, out⟩ = .ok (lsb data pos 1) ⟨pos + 1, out⟩ := by
    have := bits_run data w 1 ⟨pos, out⟩ (by dsimp only; omega)
    simp only [Zlib.bits, Dec.bind_run] at this
    rw [bit_run data _ (by dsimp only; omega)] at this ⊢
    simpa using this
  exact Zlib.Resume.rest_head h1 (bits_run data w 2 ⟨pos + 1, out⟩ (by dsimp only; omega))

/-- A stored block's `LEN` and `NLEN` the input holds and agree. -/
theorem storedHead_run (data : ByteArray) (w p : Nat) (out : ByteArray) (h : (p + 7) / 8 * 8 + 32 ≤ data.size * 8)
    (hn : ¬ lsb data ((p + 7) / 8 * 8 + 16) 16 ≠ lsb data ((p + 7) / 8 * 8) 16 ^^^ 65535) :
    Zlib.Extend.storedHead ⟨data, w⟩ ⟨p, out⟩ = .ok (lsb data ((p + 7) / 8 * 8) 16) ⟨(p + 7) / 8 * 8 + 32, out⟩ := by
  unfold Zlib.Extend.storedHead
  simp only [Dec.bind_run, Dec.modify_run]
  rw [bits_run data w 16 _ (by dsimp only; omega)]
  dsimp only
  rw [bits_run data w 16 _ (by dsimp only; omega)]
  simp only [ne_eq, Decidable.not_not] at hn
  simp [hn]

/-- `len` bytes of a stored block from byte `q`: what the input holds of them,
then the failure where it ends first. -/
theorem copy_spec (data : ByteArray) (w q len : Nat) (out : ByteArray) :
    Zlib.Extend.copy len ⟨data, w⟩ ⟨q * 8, out⟩ =
      if data.size < q + len then .error .truncated ⟨data.size * 8, out ++ data.extract q data.size⟩
      else .ok () ⟨q * 8 + len * 8, out ++ data.extract q (q + len)⟩ := by
  by_cases h : data.size < q + len <;>
    simp [Zlib.Extend.copy, Dec.bind_run, Dec.read_run, Dec.get_run, Dec.set_run, Dec.throw_run,
      show q * 8 / 8 = q by omega, h]

/-- On the input followed by any more, `run0` goes on as what is left of a
block, `m`, from `s`, then what its `BFINAL` `fin` says follows. -/
def Past (data : ByteArray) (w : Nat) (run0 : Run) (m : Dec Unit) (fin : Nat) (s : Zlib.State) : Prop :=
  ∀ more, run0 more = (m >>= fun _ => Zlib.Resume.after fin) ⟨data ++ more, w⟩ s

theorem Past.past {data : ByteArray} {w : Nat} {run0 : Run} {m m' : Dec Unit} {fin : Nat} {s0 s1 : Zlib.State}
    (hres : Past data w run0 m fin s0)
    (h : ∀ more (k : Unit → Dec Unit), (m >>= k) ⟨data ++ more, w⟩ s0 = (m' >>= k) ⟨data ++ more, w⟩ s1) :
    Past data w run0 m' fin s1 :=
  fun more => (hres more).trans (h more _)

section
variable {input : Input} {data : ByteArray} {a Pi mi Q : Nat} {z : IS} {o : Output} {base s mx Lc w F : Nat}
  {pre : ByteArray} {run0 : Run} {out0 : ByteArray}

/-- `out` extends `out0` where `out` extends something that does. -/
theorem prefix_trans {out1 out : ByteArray} (h1 : ∃ y, out1 = out0 ++ y) (h2 : ∃ x, out = out1 ++ x) :
    ∃ y, out = out0 ++ y := by
  obtain ⟨y, rfl⟩ := h1
  obtain ⟨x, rfl⟩ := h2
  exact ⟨y ++ x, ByteArray.append_assoc⟩

/-- Where what is left of a block succeeds, its output extends `out0` if the
output it started from does. -/
theorem Rem.prefix {m : Dec Unit} (r : Rem m) {s0 : Zlib.State} {pos' : Nat} {out' : ByteArray}
    (hok : m ⟨data, w⟩ s0 = .ok () ⟨pos', out'⟩) (hP : ∃ y, s0.out = out0 ++ y) : ∃ y, out' = out0 ++ y :=
  prefix_trans hP (by have := r.grows ⟨data, w⟩ s0; rwa [hok] at this)

/-- A pass whose block ends within `max` goes on to the next, or past the final
block leaves at the next byte boundary, where the spec ends. -/
theorem ok_tail {R : Zlib.Result Unit} {m : Dec Unit} {f fin pos' b' : Nat} {s0 : Zlib.State} {out' : ByteArray}
    {st' : St} {bytes' : Arr} (g : Stage data w m fin f s0 R) (hres : Past data w run0 m fin s0)
    (hok : m ⟨data, w⟩ s0 = .ok () ⟨pos', out'⟩) (hP : ∃ y, s0.out = out0 ++ y)
    (hB : Base st' data a Q) (hf : FitsIn data a pos' b') (hlo : 8 * a ≤ pos' + b') (hb : b' < 8)
    (hs : s + out'.size ≤ mx) :
    Reaches F (tailN z (Int32.ofNat fin != 0) (seekIn st' data a pos' b') (outWith o bytes' (s + out'.size)))
      (OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st') bytes' out')
      (Next data a Pi mi Q z o base s mx w pre E R run0 out0 (f + 1)) := by
  have hR := g.hR
  rw [Dec.bind_run, hok] at hR
  dsimp only at hR
  have hpos := (g.rem.safe ⟨data, w⟩ s0).2.2 _ _ hok
  dsimp only at hpos
  have hn := g.hn
  have hP' := g.rem.prefix hok hP
  rcases (show fin = 0 ∨ fin = 1 by have := g.hfin; omega) with rfl | rfl
  · simp only [tailN, show (Int32.ofNat 0 != 0) = false by decide, Bool.false_eq_true, ↓reduceIte,
      beq_self_eq_true] at hR ⊢
    exact reaches_pure fun mem hm => ⟨f, by omega, st', pos', b', out', bytes', false, rfl, hB, hf, hlo, hb, hs, hm,
      hR, by omega, fun more => (hres more).trans (Zlib.Resume.resume g.rem.ext hok), hP'⟩
  · simp only [tailN, show (Int32.ofNat 1 != 0) = true by decide, ↓reduceIte, show ((1 : Nat) == 0) = false from rfl,
      Bool.false_eq_true] at hR ⊢
    refine Reaches.bind_returns (drop_to_byte_boundary_in_returns st' data a pos' b' F _ hf) (fun _ _ => trivial) ?_
    exact reaches_pure fun mem hm => ⟨st', pos', b', out', bytes', by rw [← hR]; rfl, hs, hB, hf, hlo, hb,
      by rw [Nat.mod_eq_of_lt hb, Nat.sub_self], hm, hP'⟩

/-- The codes stage of a pass, from the tables `lt` and `dt` its block built,
and the pass's tail after it. -/
theorem codes_tail (L : Loop input data a Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin pos' b' : Nat} {st : St} {la wr : Array UInt16} {lb dO db : Int32} {lt dt : Tab} {bytes : Arr}
    {out : ByteArray} (g : Stage data w (Zlib.Resume.codesRest lt.huff dt.huff) fin f ⟨pos', out⟩ R)
    (hres : Past data w run0 (Zlib.Resume.codesRest lt.huff dt.huff) fin ⟨pos', out⟩)
    (hB0 : Base st data a Q) (hla : la.size = 320) (hwr : wr.size = 288)
    (hlc : TranslatedInflateDecode.Complete 1 lt.R0 lt.la lt.lo lt.n lt.wa) (hdc : DistOk dt.R0 dt.la dt.lo dt.n dt.wa)
    (hlo : lt.ts = 0) (hlb : lb = Int32.ofNat lt.root) (hdo : dO = Int32.ofNat dt.ts) (hdb : db = Int32.ofNat dt.droot)
    (hts : dt.ts ≤ 852) (hfx : st.fixed = true → ∀ m, Words Q (lt.words 1) m → Words Q dt.dwords m →
      FixedTabs (setTabs st la wr lb dO db) (setTabs st la wr lb dO db) Q m)
    (hf : FitsIn data a pos' b') (hlo' : 8 * a ≤ pos' + b') (hb : b' < 8) (hs : s + out.size ≤ mx)
    (hc : CapOk R s Lc) (hP : ∃ y, out = out0 ++ y) :
    Reaches F («core:deflate/inflate_codes» (seekIn (setTabs st la wr lb dO db) data a pos' b') input
        (outWith o bytes (s + out.size)) >>= tailC z (Int32.ofNat fin != 0))
      (OutG base s pre (blks Pi mi Q) E
        (fun m => Piece data a Pi m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m) bytes out)
      (Next data a Pi mi Q z o base s mx w pre E R run0 out0 (f + 1)) := by
  have hB : Base (setTabs st la wr lb dO db) data a Q :=
    ⟨hB0.hc, hB0.hm, hB0.he, ⟨⟨la, rfl, hla⟩, ⟨wr, rfl, hwr⟩⟩⟩
  have cc : Codes (setTabs st la wr lb dO db) input data a Pi Q lt dt
      (fun m => Piece data a Pi m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m) :=
    ⟨hlc, hdc, by simp [setTabs, withArrs, hB0.hc, codesAt], by simp [setTabs, withArrs, hlo], hlb, hdo, hdb,
      fun _ h => h, L.hpi, hB0.he⟩
  have hFc : Supported (fun m => Piece data a Pi m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m)
      (blks Pi mi Q) := Supported.and (piece_supported data a Pi mi Q L.hdi)
    (Supported.and (words_supported (by simp [blks]) fun k v hk => by
        simp only [Tab.words, hlo] at hk; have := lit_dom hlc k v hk; omega)
      (words_supported (by simp [blks]) fun k v hk => by
        simp only [Tab.dwords] at hk; exact dist_dom hdc hts k v hk))
  have hK : ∀ m, Piece data a Pi m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m →
      Kept data a Pi Q (setTabs st la wr lb dO db) m := fun m h => ⟨h.1, fun e => hfx e m h.2.1 h.2.2⟩
  have hspec : Zlib.Resume.codesRest lt.huff dt.huff ⟨data, w⟩ ⟨pos', out⟩ =
      codes lt.huff dt.huff (data.size * 8 - pos' + 1) ⟨data, w⟩ ⟨pos', out⟩ := Zlib.Resume.codesRest_eq _ _ _ _
  have hcc := g.capOk hc
  rw [hspec] at hcc
  refine Reaches.bind (codes_runs cc L.oq ⟨hFc, L.hmem, L.hF⟩ pos' b' (data.size * 8 - pos' + 1) bytes out hf
    hlo' hb hs (Nat.lt_succ_self _) hcc (by have := L.hFd; omega)) ?_
  rintro ⟨r, st', o'⟩ mem hq
  cases r with
  | Ok =>
    obtain ⟨pos'', out'', hok, hs'', b'', bytes'', hf'', hlo'', hb'', hst, rfl, hO⟩ := hq
    subst hst
    exact ok_tail g hres (by rw [hspec]; exact hok) hP hB hf'' hlo'' hb'' hs'' mem (OutG.imp hO (hK mem))
  | Err e =>
    obtain ⟨he, bytes'', out'', hpx, ⟨hk, rfl⟩, hO, htr⟩ := hq
    simp only [tailC]
    refine ⟨_, _, rfl, done_err (fun _ h => h.1) st' ((congrArg (·.codes) hk).trans hB.hc)
      ((congrArg (·.«$moved») hk).trans hB.hm) bytes'' out''
      .Coded _ e (g.errOk (by rw [hspec]; exact he)) (fun h => ?_) (prefix_trans hP hpx) hO⟩
    -- The codes stop at a point `Rel` says the block's data resumes from.
    obtain ⟨hs2, p2, b2, hf2, hlo2, hb2, hst, hRel⟩ := htr h
    subst hst
    have hW := OutG.fr hO
    have hfx' := fun e m h1 h2 => fixedTabs_seekIn data a p2 b2 (hfx e m h1 h2)
    refine ⟨⟨p2, b2, _, rfl, hB.of rfl rfl rfl rfl rfl, fun e => hfx' e _ hW.2.1 hW.2.2, hf2, hlo2, hb2,
      ⟨lt, dt, hlc, hdc, hlo, hts, cc.hlo, cc.hlb, cc.hdo, cc.hdb, hW.2.1, hW.2.2, hfx', rfl⟩, fun more => ?_⟩, hs2,
      p2, b2, rfl, hf2, hlo2, by have := hRel.2; simp only [unreadBits]; omega⟩
    rw [hres, after_afterB g.hfin, Dec.bind_run, Dec.bind_run, hRel.1.2.1 more]

/-- A fixed block's codes stage and the pass's tail, from the tables
`load_fixed_tables` leaves. -/
theorem fixed_tail (L : Loop input data a Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin pos b' : Nat} {st st' : St} {bytes : Arr} {out : ByteArray} {mem : Mem}
    (g : Stage data w (blockOf 1) fin f ⟨pos + 3, out⟩ R) (hres : Past data w run0 (blockOf 1) fin ⟨pos + 3, out⟩)
    (hB : Base st data a Q) (hT : FixedTabs st st' Q mem)
    (hO : OutG base s pre (blks Pi mi Q) E (Piece data a Pi) bytes out mem)
    (hf : FitsIn data a (pos + 3) b') (hlo : 8 * a ≤ pos + 3 + b') (hb : b' < 8) (hs : s + out.size ≤ mx)
    (hc : CapOk R s Lc) (hP : ∃ y, out = out0 ++ y) :
    Reaches F («core:deflate/inflate_codes» (seekIn st' data a (pos + 3) b') input
        (outWith o bytes (s + out.size)) >>= tailC z (Int32.ofNat fin != 0))
      (fun m => m = mem) (Next data a Pi mi Q z o base s mx w pre E R run0 out0 (f + 1)) := by
  intro m hm
  subst m
  obtain ⟨la0, wa0, wr, hla, hwr, rfl, hC1, hC2, hW1, hW2⟩ := hT
  let lt : Tab := ⟨9, litLa la0, 0, 288, wa0, 0⟩
  let dt : Tab := ⟨5, distLa la0, 0, 32, workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288,
    litEnd (litLa la0) wa0 288⟩
  have hfx : ∀ m, Words Q (lt.words 1) m → Words Q dt.dwords m →
      let st' := setTabs st (distLa la0) wr (Int32.ofNat (rootOf 9 (cntOf (litLa la0) 0 288)))
        (Int32.ofNat (litEnd (litLa la0) wa0 288)) (Int32.ofNat (rootOf 5 (cntOf (distLa la0) 0 32)))
      FixedTabs st' st' Q m := by
    intro m h1 h2
    simp only [lt, Tab.words] at h1
    simp only [dt, Tab.dwords] at h2
    rw [(hC2.dist _).1] at h2
    exact ⟨la0, wa0, wr, hla, hwr, (setTabs_setTabs ..).symm, hC1, hC2, h1, h2⟩
  have hbody : blockOf 1 = Zlib.Resume.codesRest lt.huff dt.huff := by
    simp only [blockOf, Zlib.Resume.body, Tab.huff, Tab.lens, lt, dt, litLa_lens la0 hla, distLa_lens la0 hla,
      fixedLit, fixedDist]
  exact codes_tail L (g.past rem_codesRest (fun _ _ => by rw [hbody]) (Nat.le_refl _))
    (hres.past fun _ _ => by rw [hbody]) hB (by rw [distLa_size, hla]) hwr (by simp only [lt]; exact hC1)
    (by simp only [dt]; exact .inl hC2) (by simp only [lt]) (by simp only [lt, Tab.root]) (by simp only [dt])
    (by simp only [dt, Tab.droot, (hC2.dist 0).2])
    (by have := hC1.used_le 0; simp only [enoughOf, ↓reduceIte] at this; simp only [dt]; exact this)
    (fun _ => hfx) hf hlo hb hs hc hP _
    (OutG.imp hO fun h => ⟨h, by simp only [lt, Tab.words]; exact hW1,
      by simp only [dt, Tab.dwords]; rw [(hC2.dist _).1]; exact hW2⟩)

/-- A dynamic block's codes stage and the pass's tail, from what
`read_dynamic_tables` leaves. -/
theorem dyn_tail (L : Loop input data a Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin pos pos' b' nlen ndist : Nat} {st : St} {la wl wr : Array UInt16} {dB : Int32} {bytes : Arr}
    {out : ByteArray} {mem : Mem}
    (g : Stage data w (blockOf 2) fin f ⟨pos + 3, out⟩ R) (hres : Past data w run0 (blockOf 2) fin ⟨pos + 3, out⟩)
    (hB : Base st data a Q)
    (hRs : dynamicTables ⟨data, w⟩ ⟨pos + 3, out⟩ =
      .ok (Huffman.ofLengths (lensOf la 0 nlen), Huffman.ofLengths (lensOf la nlen ndist)) ⟨pos', out⟩)
    (hf : FitsIn data a pos' b') (hlo : 8 * a ≤ pos' + b') (hb : b' < 8) (hla : la.size = 320)
    (hwr : wr.size = 288)
    (hC : TranslatedInflateDecode.Complete 1 9 la 0 nlen wl) (hWl : Words Q (tabOf 1 9 0 la 0 nlen wl) mem)
    (hO : OutG base s pre (blks Pi mi Q) E (Piece data a Pi) bytes out mem)
    (hD : DistTab la (workArr la 0 (cntOf la 0 nlen) wl nlen) nlen ndist (litEnd la wl nlen) dB Q mem)
    (hfx : st.fixed = false) (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) (hP : ∃ y, out = out0 ++ y) :
    Reaches F («core:deflate/inflate_codes» (seekIn (setTabs st la wr (Int32.ofNat (rootOf 9 (cntOf la 0 nlen)))
        (Int32.ofNat (litEnd la wl nlen)) dB) data a pos' b') input (outWith o bytes (s + out.size)) >>=
        tailC z (Int32.ofNat fin != 0))
      (fun m => m = mem) (Next data a Pi mi Q z o base s mx w pre E R run0 out0 (f + 1)) := by
  intro m hm
  subst m
  obtain ⟨hdc, hdB, hWd⟩ := hD
  let lt : Tab := ⟨9, la, 0, nlen, wl, 0⟩
  let dt : Tab := ⟨6, la, nlen, ndist, workArr la 0 (cntOf la 0 nlen) wl nlen, litEnd la wl nlen⟩
  have hbody : ∀ more (k : Unit → Dec Unit), (blockOf 2 >>= k) ⟨data ++ more, w⟩ ⟨pos + 3, out⟩ =
      (Zlib.Resume.codesRest lt.huff dt.huff >>= k) ⟨data ++ more, w⟩ ⟨pos', out⟩ :=
    fun _ _ => Zlib.Resume.body_dynamic hRs
  have hp' : pos + 3 ≤ pos' := (Fuel.dynamicTables_safe ⟨data, w⟩ ⟨pos + 3, out⟩).2.2 _ _ hRs
  exact codes_tail L (g.past rem_codesRest hbody hp') (hres.past hbody) hB hla hwr (by simp only [lt]; exact hC)
    (by simp only [dt]; exact hdc) (by simp only [lt]) (by simp only [lt, Tab.root]) (by simp only [dt])
    (by simp only [dt, Tab.droot, hdB])
    (by have := hC.used_le 0; simp only [enoughOf, ↓reduceIte] at this; simp only [dt]; exact this)
    (fun h => by rw [hfx] at h; exact absurd h (by decide)) hf hlo hb hs hc hP _
    (OutG.imp hO fun h => ⟨h, by simp only [lt, Tab.words]; exact hWl, by simp only [dt, Tab.dwords]; exact hWd⟩)

/-- The pass that copies the `len` bytes left of a stored block from byte `q`:
what the input holds of them, then on as `ok_tail` goes, or out where the input
ends first or the output passes `max`. -/
theorem copy_tail (L : Loop input data a Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin q len : Nat} {st : St} {bytes : Arr} {out : ByteArray}
    (g : Stage data w (Zlib.Extend.copy len) fin f ⟨q * 8, out⟩ R)
    (hres : Past data w run0 (Zlib.Extend.copy len) fin ⟨q * 8, out⟩) (hB : Base st data a Q)
    (hs31 : data.size - a < 2 ^ 31) (hl16 : len < 2 ^ 16) (hlo : a ≤ q) (hq : q ≤ data.size)
    (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) (hP : ∃ y, out = out0 ++ y) :
    Reaches F (body input (withB z (seekIn st data a (q * 8) 0) (outWith o bytes (s + out.size))
        (.Stored (Int32.ofNat len)) (Int32.ofNat fin != 0), default))
      (OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out)
      (Next data a Pi mi Q z o base s mx w pre E R run0 out0 (f + 1)) := by
  have hq8 : q * 8 / 8 = q := by omega
  have hspec := copy_spec data w q len out
  rw [body_stored]
  simp only [seekIn_end, seekIn_next, hB.he, show (q * 8 + 0) / 8 = q by omega]
  rw [i32_sub _ _ (by omega), show data.size - a - (q - a) = data.size - q by omega,
    TranslatedStep.i32_min len (data.size - q) (by omega) (by omega), pure_bind]
  obtain ⟨here, hh⟩ : ∃ here, here = min len (data.size - q) := ⟨_, rfl⟩
  rw [← hh]
  have hext : (data.extract q (q + here)).size = here := by rw [ByteArray.size_extract]; omega
  have hstate : (Result.state (Zlib.Extend.copy len ⟨data, w⟩ ⟨q * 8, out⟩)).out =
      out ++ data.extract q (q + here) := by
    rw [hspec]
    by_cases h3 : data.size < q + len
    · simp only [h3, ↓reduceIte, Result.state, show q + here = data.size by omega]
    · simp only [h3, ↓reduceIte, Result.state, show here = len by omega]
  have hcap : s + out.size + here ≤ Lc := by
    have := g.capOk hc
    simp only [CapOk] at this
    rw [hstate, ByteArray.size_append, hext] at this
    omega
  have hfail : ∀ e, data.size < q + len →
      (e = .TruncatedDeflateData ∨ (mx < s + out.size + here ∧ e = .OutputExceedsMax)) → ErrOk R s mx e :=
    fun e h3 he => g.errOk (by
      rw [hspec]; simp only [h3, ↓reduceIte]
      refine fun _ => he.imp id fun ⟨h, h'⟩ => ⟨?_, h'⟩
      rw [ByteArray.size_append, ByteArray.size_extract]; omega)
  by_cases hfull : mx < s + out.size + here
  · refine Reaches.bind_returns (stored_full _ input (outWith o bytes (s + out.size)) (s + out.size) mx here F _ rfl
      L.oq.hm hs (by have := L.oq.hmx; omega) (by omega) hfull) (fun _ h => h) ?_
    simp only [tailS]
    refine fun _ h => ⟨_, _, rfl, done_err (fun _ h => h.1) _ (by exact hB.hc) (by exact hB.hm) bytes out _ _
      .OutputExceedsMax ?_ nofun hP h⟩
    by_cases h3 : data.size < q + len
    · exact hfail _ h3 (.inr ⟨hfull, rfl⟩)
    refine g.errOk ?_
    rw [hspec]
    simp only [h3, ↓reduceIte]
    exact ⟨by rw [ByteArray.size_append, show len = here by omega, hext]; omega, rfl⟩
  have hpc : (data.extract a data.size).size = data.size - a := by simp
  have cx : TranslatedInflateStored.Ctx st input o (data.extract a data.size) Pi mx (Kept data a Pi Q st) :=
    ⟨L.hpi, by rw [hpc]; exact L.hil, by rw [hpc]; exact hB.he, L.oq.hm, by have := L.oq.hmx; omega,
      fun _ h => h.1, by rw [hpc]; exact L.hPi⟩
  have rm : Room base (min mx Lc) F (blks Pi mi Q) (Kept data a Pi Q st) :=
    ⟨kept_supported st L.hdi, L.hmem, L.hF⟩
  refine Reaches.bind (stored_in_reaches cx rm L.oq.hpre (q * 8) here bytes out hs31 (by omega) (by omega)
    (by omega) (by omega) (Nat.le_min.mpr ⟨by omega, hcap⟩)) ?_
  rw [hq8]
  rintro r mem ⟨bytes', rfl, hO'⟩
  by_cases h3 : data.size < q + len
  · simp only [tailS, i32_lt here len (by omega) (by omega), show here < len by omega, decide_true, ↓reduceIte]
    refine ⟨_, _, rfl, done_err (fun _ h => h.1) _ (by exact hB.hc) (by exact hB.hm) bytes' _ _ _ _
      (hfail _ h3 (.inl rfl)) (fun _ => ?_) (prefix_trans hP ⟨_, rfl⟩) hO'⟩
    -- The copy stops within the block, with the rest of its bytes still to come.
    refine ⟨?_, by simp only [ByteArray.size_append, ByteArray.size_extract]; omega, q * 8 + here * 8, 0, rfl,
      ⟨hs31, by omega, by omega, by omega⟩, by omega, by simp only [unreadBits]; omega⟩
    refine ⟨q * 8 + here * 8, 0, _, rfl, hB.of rfl rfl rfl rfl rfl,
      fun e => fixedTabs_seekIn data a _ 0 ((OutG.fr hO').2 e), ⟨hs31, by omega, by omega, by omega⟩, by omega,
      by omega, ⟨len - here, i32_sub _ _ (by omega), by omega, by omega, rfl, rfl⟩, fun more => ?_⟩
    have hcopy := Zlib.Resume.copy_resume (k := fun _ => afterB (Int32.ofNat fin != 0)) (more := more)
      (input := data) (w := w) (here := here) (r := len - here) (s := ⟨q * 8, out⟩)
      (s' := ⟨q * 8 + here * 8, out ++ data.extract q (q + here)⟩)
      (by simp only [copy_spec, show ¬ data.size < q + here by omega, ↓reduceIte])
    rw [Nat.add_sub_cancel' (by omega : here ≤ len)] at hcopy
    rw [hres, after_afterB g.hfin]
    exact hcopy
  have hl : here = len := by omega
  subst hl
  simp only [tailS, i32_lt here here (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.false_eq_true,
    ↓reduceIte]
  have hok : Zlib.Extend.copy here ⟨data, w⟩ ⟨q * 8, out⟩ =
      .ok () ⟨q * 8 + here * 8, out ++ data.extract q (q + here)⟩ := by
    rw [hspec]
    simp only [h3, ↓reduceIte]
  exact ok_tail g hres hok hP hB ⟨hs31, by omega, by omega, by omega⟩ (by omega) (by omega)
    (by rw [ByteArray.size_append, hext]; omega) mem hO'

theorem mid_of {input : Input} {F : Nat} {x : IS × RU} {P : Mem → Prop} {mem : Mem} {n : Nat} {R : Zlib.Result Unit}
    {E : List (Nat × Nat)}
    (h : Reaches F (body input x) P (Next data a Pi mi Q z o base s mx w pre E R run0 out0 n)) (hm : P mem) :
    Mid input F data a Pi mi Q z o base s mx w pre E R run0 out0 n x mem :=
  fun m e => h m (e ▸ hm)

set_option maxHeartbeats 400000 in
/-- A pass from `At`: the block's header, then the pass that decodes the block
in `Mid`; or out where the header fails. -/
theorem at_step (L : Loop input data a Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) (n : Nat) (x : IS × RU) :
    Reaches F (body input x) (At data a Pi mi Q z o base s mx w pre E R run0 out0 n x) (fun r mem => match r with
      | .next x' => Mid input F data a Pi mi Q z o base s mx w pre E R run0 out0 n x' mem
      | .done e y => Done data a Pi mi Q z o base s mx w pre E R run0 out0 (e, y) mem) := by
  intro mem hA
  obtain ⟨st, pos, b, out, bytes, lb, rfl, hB, hf, hlo, hb, hs, hO, hR, hn, h0, hP⟩ := hA
  revert mem
  have hH0 : ∀ mem, OutG base s pre (blks Pi mi Q) E (Piece data a Pi) bytes out mem →
      Piece data a Pi mem := fun mem ⟨_, _, _, _, _, _, _, _, _, _, h, _⟩ => h.2.2.2.1
  have hH : ∀ mem, OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem →
      Piece data a Pi mem := fun mem h => hH0 mem (OutG.imp h And.left)
  have hK : ∀ m, Kept data a Pi Q st m → Piece data a Pi m := fun _ h => h.1
  -- A failed header rewinds to where it starts.
  have hS0 : ∀ {mem} (lb' : Bool), OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem →
      Stop data a w run0 Q (seekIn st data a pos b) .None lb' out mem := fun _ h =>
    stop_header hf hlo hb h0 rfl (hB.of rfl rfl rfl rfl rfl) fun e => fixedTabs_seekIn data a pos b ((OutG.fr h).2 e)
  have hN0 : data.size * 8 < pos + unreadBits → Near data a (seekIn st data a pos b) := fun h => ⟨pos, b, rfl, hf, hlo, h⟩
  rw [body_none]
  simp only [«core:deflate/open_block», bind_assoc]
  refine Reaches.bind_returns (need_bits_checked_in_returns st data input Pi a pos b 3 F L.hpi hf hlo hB.he
    (by decide) (by have := L.hFd; omega)) hH ?_
  by_cases hp : pos + 3 ≤ data.size * 8
  · obtain ⟨f, rfl⟩ : ∃ f, n = f + 1 := ⟨n - 1, by omega⟩
    rw [blocks_head data w pos f out hp] at hR
    have hres := fun more => (h0 more).trans (rest_at more hp)
    obtain ⟨hf1, hb1, hn1⟩ := fits_need hf hb (by decide : 3 ≤ 13) hp
    have hbb : b ≤ b + 8 * ((3 - b + 7) / 8) := Nat.le_add_right _ _
    simp only [hp, ↓reduceIte, bind_assoc]
    generalize b + 8 * ((3 - b + 7) / 8) = b1 at hf1 hb1 hn1 hbb ⊢
    obtain ⟨g1, g2, g3, g4⟩ := hf1
    refine Reaches.bind_returns (take_bits_in_returns st data a pos b1 1 F _ ⟨g1, g2, g3, g4⟩ (by omega)
      (by decide)) (fun _ _ => trivial) ?_
    refine Reaches.bind_returns (take_bits_in_returns st data a (pos + 1) (b1 - 1) 2 F _
      ⟨g1, by omega, by omega, by omega⟩ (by omega) (by decide)) (fun _ _ => trivial) ?_
    have hf3 : FitsIn data a (pos + 3) (b1 - 3) := ⟨g1, by omega, by omega, by omega⟩
    have hlo3 : 8 * a ≤ pos + 3 + (b1 - 3) := by omega
    simp only [show pos + 1 + 2 = pos + 3 by omega, show b1 - 1 - 2 = b1 - 3 by omega]
    have hfin := lsb_lt data pos 1
    have hbt := lsb_lt data (pos + 1) 2
    generalize lsb data pos 1 = fin at hfin hR hres ⊢
    generalize lsb data (pos + 1) 2 = bt at hbt hR hres ⊢
    have g : Stage data w (blockOf bt) fin f ⟨pos + 3, out⟩ R := ⟨rem_body bt, hR, by dsimp only; omega, hfin⟩
    clear hR
    rcases (show bt = 0 ∨ bt = 1 ∨ bt = 2 ∨ bt = 3 by omega) with rfl | rfl | rfl | rfl
    · simp only [show (Int32.ofNat 0 == 0) = true by decide, ↓reduceIte, bind_assoc]
      refine Reaches.bind_returns (length_in_returns L.hpi hB.he (pos + 3) (b1 - 3) F hlo3 hf3 (by omega)
        (by have := L.hF; omega)) hH ?_
      have hspec := stored_spec data w (pos + 3) out (by omega)
      obtain ⟨q, hq⟩ : ∃ q, q = (pos + 3 + 7) / 8 := ⟨_, rfl⟩
      obtain ⟨len, hlen⟩ : ∃ len, len = lsb data (q * 8) 16 := ⟨_, rfl⟩
      have hl16 : len < 2 ^ 16 := hlen ▸ lsb_lt data (q * 8) 16
      rw [← hq, ← hlen] at hspec ⊢
      have hfail : ∀ {e' s'} (e : «core:deflate/DeflateError»),
          Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ = .error e' s' → (e' = .truncated → e = .TruncatedDeflateData) →
            ErrOk R s mx e := fun e h he =>
        g.errOk (by
          show ErrOk (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩) s mx e
          rw [h]; exact errOk_err he)
      by_cases h1 : data.size * 8 < q * 8 + 32
      · simp only [h1, ↓reduceIte] at hspec ⊢
        simp only [pure_bind, openedN]
        exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _
          (hfail _ hspec fun _ => rfl) (fun _ => ⟨hS0 _ h, hs, hN0 (by simp only [unreadBits]; omega)⟩) hP h⟩
      by_cases h2 : lsb data (q * 8 + 16) 16 ≠ len ^^^ 65535
      · simp only [h1, h2, ne_eq, not_false_eq_true, ↓reduceIte] at hspec ⊢
        simp only [pure_bind, openedN]
        exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _
          (hfail _ hspec nofun) nofun hP h⟩
      have hhead : Zlib.Extend.storedHead ⟨data, w⟩ ⟨pos + 3, out⟩ = .ok len ⟨q * 8 + 32, out⟩ := by
        have := storedHead_run data w (pos + 3) out (by omega) (by rw [← hq, ← hlen]; exact h2)
        rwa [← hq, ← hlen] at this
      simp only [h1, h2, ↓reduceIte, pure_bind, openedN]
      rw [show q * 8 + 32 = (q + 4) * 8 by omega] at hhead ⊢
      have hbody := fun more (k : Unit → Dec Unit) => Zlib.Resume.body_stored (k := k) (more := more) hhead
      exact reaches_pure fun _ h => mid_of (copy_tail L (g.past rem_copy hbody (by dsimp only; omega))
        (Past.past hres hbody) hB g1 hl16 (by omega) (by omega) hs hc hP) h
    · simp only [show (Int32.ofNat 1 == 0) = false by decide, show (Int32.ofNat 1 == 1) = true by decide,
        Bool.false_eq_true, ↓reduceIte]
      cases hfx : st.fixed with
      | true =>
        simp only [seekIn_fixed, hfx, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, openedN]
        refine reaches_pure fun mem hO => mid_of (P := fun m => m = mem) ?_ rfl
        rw [body_coded]
        have hK : Kept data a Pi Q st mem := let ⟨_, _, _, _, _, _, _, _, _, _, h, _⟩ := hO; h.2.2.2.1
        exact fixed_tail L g hres hB (hK.2 hfx) (OutG.imp hO And.left) hf3 hlo3 (by omega) hs hc hP
      | false =>
        simp only [seekIn_fixed, hfx, Bool.not_false, ↓reduceIte, bind_assoc, pure_bind]
        obtain ⟨la0, hl, hla⟩ := hB.ha.hl
        obtain ⟨wa0, hw, hwa⟩ := hB.ha.hw
        refine Reaches.bind ((fixed_reaches (seekIn st data a (pos + 3) (b1 - 3)) la0 wa0 Q F _ hl hla hw hwa
          (by simp [hB.hc, codesAt]) (by simp [hB.hc, codesAt]) (outG_framed L.oq.hpre L.hdi L.hPQ)
          (by have := L.hF; omega)).mono (fun _ h => tbl_of (OutG.imp h And.left)) (fun _ _ h => h)) ?_
        rintro ⟨u, st'⟩ mem ⟨⟨la, wa, wr, hla, hwr, rfl, hT⟩, hO⟩
        simp only [openedN]
        refine ⟨_, _, rfl, mid_of (P := fun m' => m' = mem) ?_ rfl⟩
        rw [body_coded]
        exact fixed_tail (st := { st with fixed := true }) L g hres (hB.of rfl rfl rfl rfl rfl)
          ⟨la, wa, wr, hla, hwr, rfl, hT⟩ hO hf3 hlo3 (by omega) hs hc hP
    · simp only [show (Int32.ofNat 2 == 0) = false by decide, show (Int32.ofNat 2 == 1) = false by decide,
        show (Int32.ofNat 2 == 2) = true by decide, Bool.false_eq_true, ↓reduceIte, bind_assoc]
      obtain ⟨la0, hl, hla⟩ := hB.ha.hl
      obtain ⟨wa0, hw, hwa⟩ := hB.ha.hw
      refine Reaches.bind ((dyn_reaches { st with fixed := false } data w input Pi Q a (pos + 3) (b1 - 3) F out _ la0
        wa0 hl hla hw hwa (by simp [hB.hc, codesAt]) (by simp [hB.hc, codesAt]) L.hpi hB.he hf3 hlo3 (by omega)
        (outG_framed L.oq.hpre L.hdi L.hPQ) hH0 L.hFd).mono
        (fun _ h => tbl_of (OutG.imp h And.left)) (fun _ _ h => h)) ?_
      rintro ⟨r, st'⟩ mem hq
      cases r with
      | Ok =>
        obtain ⟨la, wl, wr, nlen, ndist, pos', b', dB, hRs, hf', hlo', hb', hla', hwr, rfl, hC, hWl, hO, hD⟩ := hq
        simp only [pure_bind, openedN]
        refine ⟨_, _, rfl, mid_of (P := fun m' => m' = mem) ?_ rfl⟩
        rw [body_coded, seekIn_setTabs]
        exact dyn_tail (st := { st with fixed := false }) L g hres (hB.of rfl rfl rfl rfl rfl) hRs hf'
          hlo' hb' hla' hwr hC hWl hO hD rfl hs hc hP
      | Err e =>
        obtain ⟨hc, hm, hO, hsh, e', s', hRs, he⟩ := hq
        simp only [pure_bind, openedN]
        refine ⟨_, _, rfl, done_err (fun _ h => h) _ (by exact hc.trans hB.hc) (by exact hm.trans hB.hm) bytes out _ _ e
          (g.errOk ?_) (fun h => ?_) hP hO⟩
        rotate_left
        · -- The tables were cut short: the arrays keep their sizes, and `fixed` is off.
          obtain ⟨hS, hnear⟩ := hsh h
          refine ⟨stop_header hf hlo hb h0 rfl
            ⟨hc.trans hB.hc, hm.trans hB.hm, hS.he.trans hB.he, ⟨hS.ha.hl, hS.ha.hw⟩⟩ fun e => ?_, hs,
            pos, b, rfl, hf, hlo, by simp only [unreadBits]; omega⟩
          have := e.symm.trans hS.hfx
          simp at this
        simp only [blockOf, Zlib.Resume.body, Dec.bind_run, hRs]; exact errOk_err he
    · simp only [show (Int32.ofNat 3 == 0) = false by decide, show (Int32.ofNat 3 == 1) = false by decide,
        show (Int32.ofNat 3 == 2) = false by decide, Bool.false_eq_true, ↓reduceIte, pure_bind, openedN]
      exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _ (g.errOk (by
        rw [show blockOf 3 ⟨data, w⟩ ⟨pos + 3, out⟩ = .error .reservedBlockType ⟨pos + 3, out⟩ from
          Dec.throw_run _ _ _]; exact errOk_err nofun)) nofun hP h⟩
  · simp only [hp, ↓reduceIte, pure_bind, openedN]
    obtain ⟨f, rfl⟩ : ∃ f, n = f + 1 := ⟨n - 1, by omega⟩
    obtain ⟨e, _, he⟩ := blocks_short data w pos f out (by omega)
    exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _
      (by rw [← hR, he]; exact errOk_err fun _ => rfl) (fun _ => ⟨hS0 _ h, hs, hN0 (by simp only [unreadBits]; omega)⟩)
      hP h⟩

/-- A state already holding tables at offset 0 is what `setTabs` makes of them. -/
theorem setTabs_self {st : St} {la wr : Array UInt16} (hl : st.lens = { repr := la, used := Int32.ofNat 320 })
    (hw : st.work = { repr := wr, used := Int32.ofNat 288 }) (ho : st.lencode_off = Int32.ofNat 0) :
    setTabs st la wr st.lenbits st.distcode_off st.distbits = st := by
  cases st
  dsimp only at hl hw ho
  subst hl hw ho
  rfl

/-- The blocks from `pos`, given fuel past every bit left there. -/
theorem rest_blocks {data : ByteArray} {w f pos : Nat} {out : ByteArray} (hn : data.size * 8 - pos < f) :
    Zlib.Resume.rest ⟨data, w⟩ ⟨pos, out⟩ = blocks f ⟨data, w⟩ ⟨pos, out⟩ := by
  rw [Zlib.Resume.rest_eq]
  exact Zlib.Resume.blocks_fuel (Nat.lt_succ_self _) (by simp only [Zlib.Fuel.left]; omega)

/-- What follows a block from `pos`, given fuel past every bit left there. -/
theorem then_after {m : Dec Unit} (hm : Rem m) {data : ByteArray} {w f fin pos : Nat} {out : ByteArray}
    (hn : data.size * 8 - pos < f) :
    (m >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos, out⟩ =
      (m >>= fun _ => Zlib.Resume.after fin) ⟨data, w⟩ ⟨pos, out⟩ := by
  refine Zlib.Resume.bind_congr_ok fun _ t ht => ?_
  have hp := (hm.safe ⟨data, w⟩ ⟨pos, out⟩).2.2 _ _ ht
  dsimp only at hp
  simp only [Zlib.Resume.after]
  split
  · exact (rest_blocks (by omega)).symm
  · rfl

/-- The pass from a stop with a stored or compressed block in hand reaches
what a pass from `At` does. -/
theorem held_mid (L : Loop input data a Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} {blk : OB} {lb : Bool}
    {k : Dec Unit} {mem : Mem} (hst : st = seekIn st data a pos b) (hB : Base st data a Q)
    (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hs : s + out.size ≤ mx)
    (hO : OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem)
    (hk : Cont st Q mem pos b blk lb k) (hblk : blk ≠ .None) (hR : k ⟨data, w⟩ ⟨pos, out⟩ = R) :
    Mid input F data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out
      (data.size * 8 + 1 + 1) (withB z st (outWith o bytes (s + out.size)) blk lb, default) mem := by
  have hP : ∃ y, out = out ++ y := ⟨.empty, ByteArray.append_empty.symm⟩
  obtain ⟨fin, hfin, rfl⟩ : ∃ fin, fin < 2 ∧ (Int32.ofNat fin != 0) = lb := by
    cases lb
    · exact ⟨0, by decide, by decide⟩
    · exact ⟨1, by decide, by decide⟩
  have hpos : pos ≤ data.size * 8 := by have := hf.2.2.1; omega
  cases blk with
  | None => exact absurd rfl hblk
  | Stored len =>
    obtain ⟨r, rfl, hr, hp8, rfl, rfl⟩ := hk
    obtain ⟨q, rfl⟩ : ∃ q, pos = q * 8 := ⟨pos / 8, by omega⟩
    have g : Stage data w (Zlib.Extend.copy r) fin (data.size * 8 + 1) ⟨q * 8, out⟩ R :=
      ⟨rem_copy, by rw [← hR, then_after rem_copy (by omega), after_afterB hfin], by dsimp only; omega, hfin⟩
    have hres : Past data w (fun more => (Zlib.Extend.copy r >>= fun _ => afterB (Int32.ofNat fin != 0))
        ⟨data ++ more, w⟩ ⟨q * 8, out⟩) (Zlib.Extend.copy r) fin ⟨q * 8, out⟩ := fun _ => by
      dsimp only; rw [after_afterB hfin]
    rw [hst]
    exact mid_of (copy_tail L g hres hB hf.1 hr (by omega) (by omega) hs hc hP) hO
  | Coded =>
    obtain ⟨lt, dt, hlc, hdc, hlo0, hts, ho, hlb, hdo, hdb, hW1, hW2, hfx, rfl⟩ := hk
    obtain ⟨la, hl, hla⟩ := hB.ha.hl
    obtain ⟨wr, hw, hwr⟩ := hB.ha.hw
    have hself := setTabs_self hl hw (by rw [ho, hlo0])
    have g : Stage data w (Zlib.Resume.codesRest lt.huff dt.huff) fin (data.size * 8 + 1) ⟨pos, out⟩ R :=
      ⟨rem_codesRest, by rw [← hR, then_after rem_codesRest (by omega), after_afterB hfin], by dsimp only; omega,
        hfin⟩
    have hres : Past data w (fun more => (Zlib.Resume.codesRest lt.huff dt.huff >>= fun _ =>
        afterB (Int32.ofNat fin != 0)) ⟨data ++ more, w⟩ ⟨pos, out⟩) (Zlib.Resume.codesRest lt.huff dt.huff) fin
        ⟨pos, out⟩ := fun _ => by
      dsimp only; rw [after_afterB hfin]
    have hst' : st = seekIn (setTabs st la wr st.lenbits st.distcode_off st.distbits) data a pos b := by
      rw [hself]; exact hst
    refine mid_of (P := OutG base s pre (blks Pi mi Q) E
      (fun m => Piece data a Pi m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m) bytes out) ?_
      (OutG.imp hO fun h => ⟨h.1, hW1, hW2⟩)
    rw [body_coded, hst']
    exact codes_tail L g hres hB hla hwr hlc hdc hlo0 hlb hdo hdb hts (by rw [hself]; exact hfx) hf hlo hb hs hc
      hP

/-- Two passes a block: `At` before the header, `Mid` past it. -/
def Inv (input : Input) (F : Nat) (data : ByteArray) (a Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (R : Zlib.Result Unit) (run0 : Run) (out0 : ByteArray) (k : Nat)
    (x : IS × RU) (mem : Mem) : Prop :=
  (∃ n, k = 2 * n + 1 ∧ At data a Pi mi Q z o base s mx w pre E R run0 out0 n x mem) ∨
    (∃ n, k = 2 * n ∧ Mid input F data a Pi mi Q z o base s mx w pre E R run0 out0 n x mem)

/-- `decode_blocks`'s loop ends where the spec's `blocks` does, or fails
where `ErrOk` allows. -/
theorem loop_runs (L : Loop input data a Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) (k : Nat) (hk : k < F) (x : IS × RU) :
    Reaches F (Wado.loop x (body input)) (Inv input F data a Pi mi Q z o base s mx w pre E R run0 out0 k x)
      (Done data a Pi mi Q z o base s mx w pre E R run0 out0) := by
  refine loop_measure (body input) (Inv input F data a Pi mi Q z o base s mx w pre E R run0 out0)
    (Done data a Pi mi Q z o base s mx w pre E R run0 out0) F (fun k x => ?_) k x hk
  intro mem hI
  rcases hI with ⟨n, rfl, hA⟩ | ⟨n, rfl, hM⟩
  · obtain ⟨r, mem', e, hq⟩ := at_step L R hc n x mem hA
    refine ⟨r, mem', e, ?_⟩
    cases r with
    | next x' => exact ⟨2 * n, by omega, .inr ⟨n, rfl, hq⟩⟩
    | done e y => exact hq
  · obtain ⟨r, mem', e, hq⟩ := hM mem rfl
    refine ⟨r, mem', e, ?_⟩
    cases r with
    | next x' =>
      obtain ⟨n', hn', hA⟩ := hq
      exact ⟨2 * n' + 1, by omega, .inl ⟨n', rfl, hA⟩⟩
    | done e y => exact hq

/-- `decode_blocks`, on a stream `z` stopped at `pos` in the piece of the input
from byte `a` with the block `z.block` in hand, decodes on as the spec's run
`k` from there does (`Cont`): to the byte boundary past the final block, or out
on an error `ErrOk` allows, at a `Stop` from which `k` resumes on more input
where it ran out. -/
theorem decode_blocks_resumes (L : Loop input data a Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} {k : Dec Unit} (z : IS)
    (hst : z.state = st) (hout : z.output = outWith o bytes (s + out.size)) (hseek : st = seekIn st data a pos b)
    (hB : Base st data a Q) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hs : s + out.size ≤ mx)
    (hR : k ⟨data, w⟩ ⟨pos, out⟩ = R) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_blocks» z input)
      (fun mem => OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧
        Cont st Q mem pos b z.block z.last_block k)
      (fun r mem => Done data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out
        (1, (r.2, r.1)) mem) := by
  have hz : z = withB z st (outWith o bytes (s + out.size)) z.block z.last_block := by
    rw [← hst, ← hout]; cases z; rfl
  have hpos : pos ≤ data.size * 8 := by have := hf.2.2.1; omega
  have hF := L.hFl
  simp only [«core:deflate/core:deflate/InflateStream::decode_blocks»]
  refine Reaches.bind (Q := Done data a Pi mi Q z o base s mx w pre E R
    (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out) (fun mem ⟨hO, hk⟩ => ?_) ?_
  · by_cases hN : z.block = .None
    · rw [hN] at hk
      subst hk
      refine loop_runs L R hc (2 * (data.size * 8 + 1) + 1) (by omega) _ mem (.inl ⟨_, rfl, st, pos, b, out, bytes,
        z.last_block, by rw [← hseek, ← hN, ← hz], hB, hf, hlo, hb, hs, hO, ?_, by omega, fun _ => rfl,
        .empty, ByteArray.append_empty.symm⟩)
      rw [← hR]; exact (rest_blocks (by omega)).symm
    · have hM := held_mid (z := z) L R hc hseek hB hf hlo hb hs hO hk hN hR
      rw [← hz] at hM
      exact loop_runs L R hc (2 * (data.size * 8 + 1 + 1)) (by omega) _ mem (.inr ⟨_, rfl, hM⟩)
  · rintro ⟨e, y, ret⟩ mem hD
    rcases e with _ | _ | e
    · exact hD.elim
    · exact ⟨_, _, rfl, hD⟩
    · exact hD.elim

end

/-- `decode_blocks` on no input, from a stream between two blocks with its bits
read to the start of the input, pauses reading the next block's header, the
stream and the memory as they were. -/
theorem decode_blocks_empty (input : Input) (z : IS) {F : Nat} (hpi : input.block.ptr = Int32.ofNat 0)
    (hblk : z.block = .None) (hst : seek z.state .empty 0 0 = z.state) (he : z.state.«end» = Int32.ofNat 0)
    (hF : 2 ^ 16 < F) {P : Mem → Prop} :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_blocks» z input) P
      (fun r mem => P mem ∧ r = (.Err .TruncatedDeflateData, z)) := by
  have hz : z = withB z (seek z.state .empty 0 0) z.output .None z.last_block := by
    rw [hst, ← hblk]
    rfl
  simp only [«core:deflate/core:deflate/InflateStream::decode_blocks»]
  rw [hz]
  have hloop : Reaches F (Wado.loop (withB z (seek z.state .empty 0 0) z.output .None z.last_block,
      (default : RU)) (body input)) P (fun r m => P m ∧
        r = (1, (withB z (seek z.state .empty 0 0) z.output .None z.last_block, .Err .TruncatedDeflateData))) := by
    refine reaches_loop (loopN_step' (S' := fun _ _ => False) (by omega) ?_ (fun _ _ h => h.elim))
    rw [body_none]
    simp only [«core:deflate/open_block», bind_assoc]
    refine Reaches.bind_returns (need_bits_checked_returns z.state .empty input 0 0 0 3 F hpi
      ⟨by decide, rfl, Nat.le_refl _, by decide⟩ he (by decide) (by omega))
      (fun _ _ => ⟨Nat.zero_le _, by decide, fun k _ hk => absurd hk (Nat.not_lt_zero _)⟩) ?_
    simp only [show ¬ (0 + 3 ≤ ByteArray.empty.size * 8) by decide, ↓reduceIte, pure_bind, openedN]
    refine reaches_pure fun m hm => ⟨hm, ?_⟩
    simp only [withB, seek]
  refine Reaches.bind hloop ?_
  rintro ⟨e, y, ret⟩ m ⟨hm, hr⟩
  simp only [Prod.mk.injEq] at hr
  obtain ⟨rfl, rfl, rfl⟩ := hr
  simp only [show ((1 : Nat) == 1) = true from rfl, ↓reduceIte]
  exact ⟨_, m, rfl, hm, rfl⟩

end TranslatedInflateBlocks
