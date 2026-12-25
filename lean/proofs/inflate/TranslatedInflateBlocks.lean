import TranslatedInflateFixed
import TranslatedInflateCodesRun
import TranslatedInflateStored
import TranslatedInflateNew
import Zlib.Fuel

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
def blockOf (bt : Nat) : Dec Unit :=
  match bt with
  | 0 => stored
  | 1 => do codes fixedLit fixedDist ((← bitsLeft) + 1)
  | 2 => do
    let (lit, dist) ← dynamicTables
    codes lit dist ((← bitsLeft) + 1)
  | _ => throw .reservedBlockType

theorem blocks_eq (f : Nat) : blocks (f + 1) = (do
    let final ← bit
    let bt ← bits 2
    blockOf bt
    if final == 0 then blocks f) := by
  rw [blocks]
  congr 1; funext final; congr 1; funext bt
  rcases bt with _ | _ | _ | bt <;> simp only [blockOf, bind_assoc] <;> rfl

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

theorem codes_left (lit dist : Huffman) : Safe (bitsLeft >>= fun x => codes lit dist (x + 1)) := by
  intro e s
  rw [SafeAt, Dec.bind_run, bitsLeft_run]
  exact codes_within lit dist _ e s (Nat.lt_succ_self _)

theorem blockOf_safe (bt : Nat) : Safe (blockOf bt) := by
  unfold blockOf
  split
  · exact stored_safe
  · exact codes_left _ _
  · exact dynamicTables_safe.bind fun ⟨lit, dist⟩ => codes_left lit dist
  · exact throw_safe _ (by decide)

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

/-- Freeing a block of `S` other than the output's keeps the output, and
leaves a free block at least as large as the freed one. -/
theorem OutG.free {base s : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} {q m : Nat} (hpre : pre.size ≤ s) (h : OutG base s pre ((q, m) :: S) E Fr bytes out mem)
    (hFr : Supported Fr S) (hqS : ∀ x ∈ S, x.1 ≠ q) (F : Nat) (os al : Int32) :
    ∃ mem', Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat q) os al 0 mem F = .ok (0, mem') ∧
      OutG base s pre S E Fr bytes out mem' ∧ Spare m mem' := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  obtain ⟨hqm, hqP⟩ := hS _ (List.mem_cons_self ..)
  obtain ⟨mem', bs', bins', hr, hh', hbl, hsz, -, -, -, hko, hsp⟩ := realloc_free_ok mem F q m hh hqm os al
  have hw := hh.hwsz
  have hw' := hh'.hwsz
  have hin : ∀ x ∈ mem.blocks, x.1 ≠ q → x ∈ mem'.blocks := fun x hx hne => by
    rw [hbl, List.mem_filter]; exact ⟨hx, by simpa using hne⟩
  refine ⟨mem', hr, ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨by omega, by omega, b3, hFr mem mem' hF0 (by omega)
    fun x hx j hj1 hj2 => hko x.1 x.2 (hS x (List.mem_cons_of_mem _ hx)).1 (hqS x hx) j hj1 hj2, ?_, ?_,
    fun x hx => ⟨hin x (hS x (List.mem_cons_of_mem _ hx)).1 (hqS x hx), (hS x (List.mem_cons_of_mem _ hx)).2⟩,
    fun x hx => ?_, bs', bins', fr, k, hh', hfr, hk⟩, ?_⟩, bs', bins', fr, hh', hsp⟩
  · exact Holds.kept hpr (by omega) (Nat.le_refl _) (by omega) hown fun hPB => hko P B hPB (Ne.symm hqP)
  · rcases hown with hPB | hPB
    · exact .inl (hin _ hPB (Ne.symm hqP))
    · exact .inr hPB
  · rw [hbl, List.mem_filter] at hx
    have hxq : x.1 ≠ q := by simpa using hx.2
    rcases hA x hx.1 with h | h | h
    · exact .inl h
    · rcases List.mem_cons.mp h with rfl | h
      · exact absurd rfl hxq
      · exact .inr (.inl h)
    · exact .inr (.inr h)
  · exact Holds.kept hH (by omega) (Nat.le_add_right _ _) (by omega) hown fun hPB => hko P B hPB (Ne.symm hqP)

/-- Room for the table block: `t` more bytes of frontier, or none where a free
block holds it. -/
def TabRoom (t : Nat) (mem : Mem) : Prop := t = wide 5800 ∨ t = 0 ∧ Spare 5800 mem

/-- `InflateState::new` hands out the table block apart from the output's
and the blocks `S`, and keeps them, the frontier moving at most `t` past
`base`. -/
theorem OutG.new {base s B0 t : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (hpre : pre.size ≤ s) (h : OutG base s pre S E Fr bytes out mem) (ht : TabRoom t mem)
    (hFr : Supported Fr S)
    (hB0 : bytes.block.bytes = Int32.ofNat B0) (hroom : base + 2 * B0 + 1024 + wide 5800 < 2 ^ 32) (F : Nat)
    (hF : 2 ^ 27 + 33 < F) (next «end» : Int32) :
    ∃ mem' Q, «core:deflate/core:deflate/InflateState::new» next «end» mem F =
        .ok (TranslatedInflateNew.newState next «end» Q, mem') ∧
      (∀ x ∈ S, x.1 ≠ Q) ∧ OutG (base + t) s pre ((Q, 5800) :: S) E Fr bytes out mem' := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs0, bins0, fr, k, hh0, hfr, hk⟩,
    hH⟩ := h
  -- Allocate from the heap whose records hold the free block, if there is one.
  obtain ⟨bs, bins, hh, hfit⟩ : ∃ bs bins, Heap bs bins fr mem ∧
      (t = 0 → ∃ b ∈ bs, b.used = false ∧ wide 5800 ≤ b.size) := by
    rcases ht with rfl | ⟨rfl, bs, bins, fr2, hh2, hb⟩
    · exact ⟨bs0, bins0, hh0, fun h0 => absurd h0 (by decide)⟩
    · exact ⟨bs, bins, by rw [hh0.fr_eq hh2]; exact hh2, fun _ => hb⟩
  rw [e1] at hB0
  have hBB : B = B0 := i32_ofNat_inj hB0 (by omega) (by
    have := hh.hsz; have := (Owns.bound hh hown).2; omega)
  subst hBB
  have hk32 : k < 32 := Nat.lt_of_not_le fun hk' => by
    have := Nat.pow_le_pow_right (by decide : 0 < 2) hk'
    rcases hk with ⟨rfl, -⟩ | hk
    · omega
    · omega
  obtain ⟨mem', Q, bs', bins', fr', hn, hh', hfr', hbl, hsz, hap, -, -, hko, hre⟩ :=
    TranslatedInflateNew.new_ok mem F next «end» hh (by have := hh.length; omega) (by omega) (by omega)
  have hfrt : fr' ≤ base + t + 2 * B + 32 * k := by
    rcases ht with rfl | ⟨rfl, -⟩
    · omega
    · have := hre (hfit rfl); omega
  have hQ := hh'.block (show (Q, 5800) ∈ mem'.blocks by rw [hbl]; exact List.mem_cons_self ..)
  have hne : ∀ q m, (q, m) ∈ mem.blocks → q ≠ Q := fun q m hqm => by
    have := hh.block hqm; have := hap q m hqm; omega
  have hw := hh.hwsz
  have hw' := hh'.hwsz
  refine ⟨mem', Q, hn, fun x hx => hne x.1 x.2 (hS x hx).1, P, B, cap, e1, e2, e3, e4, e5, e6, e7,
    ⟨by omega, by omega, b3, hFr mem mem' hF0 hsz
      fun x hx j hj1 hj2 => hko x.1 x.2 (hS x hx).1 (hne x.1 x.2 (hS x hx).1) j hj1 hj2, ?_, ?_, ?_,
    fun x hx => ?_, bs', bins', fr', k, hh', hfrt, hk⟩, ?_⟩
  · exact Holds.kept hpr (by omega) (Nat.le_refl _) (by omega) hown fun hPB => hko P B hPB (hne P B hPB)
  · rcases hown with hPB | hPB
    · exact .inl (by rw [hbl]; exact List.mem_cons_of_mem _ hPB)
    · exact .inr hPB
  · intro x hx
    rcases List.mem_cons.mp hx with rfl | hx
    · refine ⟨by rw [hbl]; exact List.mem_cons_self .., fun e => ?_⟩
      rcases hown with hPB | ⟨rfl, rfl⟩
      · exact hne P B hPB e.symm
      · dsimp only at e; omega
    · exact ⟨by rw [hbl]; exact List.mem_cons_of_mem _ (hS x hx).1, (hS x hx).2⟩
  · rw [hbl, List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact .inr (.inl List.mem_cons_self)
    · exact (hA x hx).imp id (Or.imp_left (List.mem_cons_of_mem _))
  · exact Holds.kept hH (by omega) (Nat.le_add_right _ _) (by omega) hown fun hPB => hko P B hPB (hne P B hPB)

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

theorem stored_end {data : ByteArray} {w pos pos' : Nat} {out out' : ByteArray} (hpos : pos ≤ data.size * 8)
    (h : Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos', out'⟩) :
    pos' % 8 = 0 ∧ pos' ≤ data.size * 8 ∧ pos ≤ pos' ∧ out'.size + pos ≤ out.size + pos' := by
  rw [stored_spec data w pos out hpos] at h
  split at h
  · cases h
  split at h
  · cases h
  split at h
  · cases h
  simp only [EStateM.Result.ok.injEq, Zlib.State.mk.injEq, true_and] at h
  obtain ⟨rfl, rfl⟩ := h
  simp only [ByteArray.size_append, ByteArray.size_extract]
  omega

/-- What a pass leaves of the state for the next: the table block at `Q`, the
input's end, and the arrays the tables are read into. -/
structure Base (st : St) (data : ByteArray) (Q : Nat) : Prop where
  hc : st.codes = codesAt Q
  hm : st.«$moved» = false
  he : st.«end» = Int32.ofNat data.size
  hl : ∃ la, st.lens = { repr := la, used := Int32.ofNat 320 } ∧ la.size = 320
  hw : ∃ wa, st.work = { repr := wa, used := Int32.ofNat 288 } ∧ wa.size = 288

/-- Where the loop runs: the input's `data` at `Pi` in a block of `mi` bytes,
the table block at `Q`, and the output `o`, with room for an output within
`max` and `Lc`, and fuel for every pass. -/
structure Loop (input : Input) (data : ByteArray) (Pi mi Q : Nat) (o : Output) (base s mx Lc w F : Nat)
    (pre : ByteArray) : Prop where
  hpi : input.block.ptr = Int32.ofNat Pi
  hil : input.len = Int32.ofNat data.size
  hdi : data.size ≤ mi
  hPi : Pi + data.size < 2 ^ 32
  hPQ : Pi ≠ Q
  oq : Outq o pre s mx w
  hmem : base + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32
  hF : 2 ^ 27 + 33 < F
  hFd : data.size * 8 + 2 ^ 16 < F
  /-- Two passes a block, and a block a bit at most. -/
  hFl : 2 * (data.size * 8 + 1) + 1 < F

/-- The blocks the loop's frame reads: the table block and the input's. -/
def blks (Pi mi Q : Nat) : List (Nat × Nat) := [(Q, 5800), (Pi, mi)]

theorem setTabs_setTabs (st : St) (la wr : Array UInt16) (lb dO db : Int32) :
    setTabs (setTabs st la wr lb dO db) la wr lb dO db = setTabs st la wr lb dO db := rfl

/-- What the loop's frame reads: the input, and the fixed tables where the
state says the table block holds them. -/
def Kept (data : ByteArray) (Pi Q : Nat) (st : St) (mem : Mem) : Prop :=
  Holds Pi data 0 data.size mem ∧ (st.fixed = true → FixedTabs st st Q mem)

theorem kept_supported {data : ByteArray} {Pi mi Q : Nat} (st : St) (hdi : data.size ≤ mi) :
    Supported (Kept data Pi Q st) (blks Pi mi Q) := by
  refine Supported.and (Supported.mono (holds_supported Pi mi data hdi) (by simp [blks])) ?_
  intro mem mem' h hsz hS hfx
  obtain ⟨la0, wa0, wr, h1, h2, h3, hC1, hC2, hW1, hW2⟩ := h hfx
  refine ⟨la0, wa0, wr, h1, h2, h3, hC1, hC2, ?_, ?_⟩
  · exact words_supported (by simp [blks]) (fun k v hk => by have := lit_dom hC1 k v hk; omega) mem mem' hW1 hsz hS
  · refine words_supported (by simp [blks]) (fun k v hk => ?_) mem mem' hW2 hsz hS
    refine dist_dom (ts := litEnd (litLa la0) wa0 288) (.inl hC2) ?_ k v (by rw [(hC2.dist _).1]; exact hk)
    have := hC1.used_le 0; simp only [enoughOf, ↓reduceIte] at this; exact this


@[simp] theorem seek_moved (st : St) (data : ByteArray) (pos b : Nat) :
    (seek st data pos b).«$moved» = st.«$moved» := rfl
@[simp] theorem seek_codes (st : St) (data : ByteArray) (pos b : Nat) : (seek st data pos b).codes = st.codes := rfl
@[simp] theorem codesAt_moved (Q : Nat) : (codesAt Q).«$moved» = false := rfl

/-- Dropping the table block keeps the output in a block of the heap, and
leaves a free block at least as large as the table block. -/
theorem drop_reaches {X : Type} (v : X) {base s Pi mi Q : Nat} {pre : ByteArray} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {F : Nat} (hpre : pre.size ≤ s) (hFr : Supported Fr [(Pi, mi)]) (hPQ : Pi ≠ Q) :
    Reaches F (do «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» (codesAt Q).block; pure v)
      (OutG base s pre (blks Pi mi Q) E Fr bytes out)
      (fun r mem => r = v ∧ OutG base s pre [(Pi, mi)] E Fr bytes out mem ∧ Spare 5800 mem) := by
  intro mem h
  obtain ⟨mem', hr, h', hsp⟩ := OutG.free hpre h hFr (by simpa using hPQ) F (Int32.ofNat 5800) 16
  refine ⟨v, mem', ?_, rfl, h', hsp⟩
  simp only [«core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop», «core:linear/ALIGN»]
  simp only [bind, StateT.bind, ReaderT.bind, Except.bind, pure, StateT.pure, ReaderT.pure, Except.pure, hr]

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray}

/-- The blocks after a pass's block never shrink its output. -/
theorem stage_grows {w pos f bt fin pos' : Nat} {out0 out' : ByteArray} {R : Zlib.Result Unit}
    (hR : (blockOf bt >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out0⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8)
    (hb : blockOf bt ⟨data, w⟩ ⟨pos + 3, out0⟩ = .ok () ⟨pos', out'⟩) : out'.size ≤ R.state.out.size := by
  rw [Dec.bind_run, hb] at hR
  have hpos := ((blockOf_safe bt) ⟨data, w⟩ ⟨pos + 3, out0⟩).2.2 _ _ hb
  dsimp only at hR hpos
  subst hR
  by_cases hfin : fin = 0
  · simp only [hfin, beq_self_eq_true, ↓reduceIte]
    exact (blocks_within f ⟨data, w⟩ ⟨pos', out'⟩ (by unfold left; dsimp only; omega)).2.1
  · simp only [show (fin == 0) = false by simpa using hfin, Bool.false_eq_true, ↓reduceIte, Dec.pure_run]
    exact Nat.le_refl _

/-- An error a pass's block allows is one the whole run allows. -/
theorem errOk_stage {w pos f bt fin : Nat} {out0 : ByteArray} {R : Zlib.Result Unit}
    {e : «core:deflate/DeflateError»}
    (hR : (blockOf bt >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out0⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8)
    (h : ErrOk (blockOf bt ⟨data, w⟩ ⟨pos + 3, out0⟩) s mx e) : ErrOk R s mx e := by
  rcases hb : blockOf bt ⟨data, w⟩ ⟨pos + 3, out0⟩ with ⟨⟨⟩, ⟨pos', out'⟩⟩ | ⟨err, st'⟩
  · rw [hb] at h
    obtain ⟨hmx, rfl⟩ := h
    exact errOk_full (stage_grows hR hn hp hb) hmx
  · rw [Dec.bind_run, hb] at hR; subst hR; trivial

/-- `CapOk`'s bound on the whole run bounds a pass's block. -/
theorem capOk_stage {w pos f bt fin : Nat} {out0 : ByteArray} {R : Zlib.Result Unit}
    (hR : (blockOf bt >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out0⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hc : CapOk R s Lc) :
    CapOk (blockOf bt ⟨data, w⟩ ⟨pos + 3, out0⟩) s Lc := by
  rcases hb : blockOf bt ⟨data, w⟩ ⟨pos + 3, out0⟩ with ⟨⟨⟩, st'⟩ | ⟨err, st'⟩
  · exact cap_of (stage_grows hR hn hp hb) hc
  · rw [Dec.bind_run, hb] at hR; subst hR; exact hc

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
theorem outG_framed {bytes : Arr} {out : ByteArray} (hpre : pre.size ≤ s) (hdi : data.size ≤ mi) (hPQ : Pi ≠ Q) :
    Framed Q 0 1450 (OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out) := by
  intro k v mem mem' _ hk hst h
  have h' := h
  obtain ⟨P, B, cap, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, hS, -, bs, bins, fr, k', hh, -⟩, -⟩ := h'
  have hap := hh.apart (hS (Pi, mi) (by simp [blks])).1 (hS (Q, 5800) (by simp [blks])).1 hPQ
  exact OutG.touched hpre h hst.touched (q := Q) (m := 5800) (by simp [blks]) (by omega) (by omega)
    fun hF => Holds.touched hst.touched (by omega) hF

theorem seek_setTabs (st : St) (data : ByteArray) (p b : Nat) (la wr : Array UInt16) (lb dO db : Int32) :
    ({ seek (withArrs st la wr) data p b with
        lencode_off := Int32.ofNat 0, lenbits := lb, distcode_off := dO, distbits := db } : St) =
      seek (setTabs st la wr lb dO db) data p b := rfl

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
  Reaches.of_yields (Yields.pure _ _ _) (fun _ _ => trivial) h

/-- The loop's state before a block: `out` written, the buffer at `pos`, the
block's header not yet read, and the spec's run from there with `n` fuel
ending in `R`. -/
def At (data : ByteArray) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) (n : Nat) (x : IS × RU) (mem : Mem) : Prop :=
  ∃ st pos b out bytes lb, x = (withB z (seek st data pos b) (outWith o bytes (s + out.size)) .None lb, default) ∧
    Base st data Q ∧ Fits data pos b ∧ b < 8 ∧ s + out.size ≤ mx ∧
    OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes out mem ∧
    blocks n ⟨data, w⟩ ⟨pos, out⟩ = R ∧ data.size * 8 - pos < n

/-- How the loop leaves: with an error `ErrOk` allows and the table block
still the state's, or at the byte boundary past the final block where the spec
ends. -/
def Done (data : ByteArray) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) : Nat × (IS × RU) → Mem → Prop
  | (1, (z', .Err e)), mem => ErrOk R s mx e ∧ ∃ st o' blk lb bytes out, z' = withB z st o' blk lb ∧
      st.codes = codesAt Q ∧ st.«$moved» = false ∧ o' = outWith o bytes (s + out.size) ∧
      OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem
  | (1, (z', .Ok)), mem => ∃ st pos b out bytes, R = .ok () ⟨pos, out⟩ ∧ s + out.size ≤ mx ∧ Base st data Q ∧
      Fits data pos b ∧ b < 8 ∧
      z' = withB z (seek st data ((pos + 7) / 8 * 8) 0) (outWith o bytes (s + out.size)) .None true ∧
      OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem
  | _, _ => False

/-- What a pass from `At` with `n` fuel reaches. -/
abbrev Next (data : ByteArray) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) (n : Nat) : Step (IS × RU) → Mem → Prop
  | .next x', mem => ∃ n', n' < n ∧ At data Pi mi Q z o base s mx w pre E R n' x' mem
  | .done e y, mem => Done data Pi mi Q z o base s mx pre E R (e, y) mem

/-- The loop's state once a block's header is read: the pass that decodes the
block reaches what a pass from `At` with `n` fuel does. -/
def Mid (input : Input) (F : Nat) (data : ByteArray) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (R : Zlib.Result Unit) (n : Nat) (x : IS × RU) (mem : Mem) : Prop :=
  Reaches F (body input x) (fun m => m = mem) (Next data Pi mi Q z o base s mx w pre E R n)

theorem done_err {data : ByteArray} {Pi mi Q : Nat} {z : IS} {o : Output} {base s mx : Nat} {pre : ByteArray}
    {E : List (Nat × Nat)} {R : Zlib.Result Unit} {Fr : Mem → Prop} (hFr : ∀ m, Fr m → Holds Pi data 0 data.size m)
    (st' : St) (hc : st'.codes = codesAt Q) (hm : st'.«$moved» = false) (bytes : Arr) (out : ByteArray) (blk : OB)
    (lb : Bool) (e : «core:deflate/DeflateError») (he : ErrOk R s mx e) {mem : Mem}
    (h : OutG base s pre (blks Pi mi Q) E Fr bytes out mem) :
    Done data Pi mi Q z o base s mx pre E R (1, (withB z st' (outWith o bytes (s + out.size)) blk lb, .Err e)) mem :=
  ⟨he, st', _, blk, lb, bytes, out, rfl, hc, hm, rfl, OutG.imp h (hFr _)⟩

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {z : IS} {o : Output} {base s mx Lc w F : Nat}
  {pre : ByteArray}

/-- A pass whose block ends within `max` goes on to the next, or past the final
block leaves at the next byte boundary, where the spec ends. -/
theorem ok_tail {R : Zlib.Result Unit} {f bt fin pos pos' b' : Nat} {out0 out' : ByteArray}
    {st' : St} {bytes' : Arr}
    (hR : (blockOf bt >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out0⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hfin : fin < 2)
    (hok : blockOf bt ⟨data, w⟩ ⟨pos + 3, out0⟩ = .ok () ⟨pos', out'⟩)
    (hB : Base st' data Q) (hf : Fits data pos' b') (hb : b' < 8) (hs : s + out'.size ≤ mx) :
    Reaches F (tailN z (Int32.ofNat fin != 0) (seek st' data pos' b') (outWith o bytes' (s + out'.size)))
      (OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st') bytes' out')
      (Next data Pi mi Q z o base s mx w pre E R (f + 1)) := by
  rw [Dec.bind_run, hok] at hR
  dsimp only at hR
  have hpos := ((blockOf_safe bt) ⟨data, w⟩ ⟨pos + 3, out0⟩).2.2 _ _ hok
  dsimp only at hpos
  rcases (show fin = 0 ∨ fin = 1 by omega) with rfl | rfl
  · simp only [tailN, show (Int32.ofNat 0 != 0) = false by decide, Bool.false_eq_true, ↓reduceIte,
      beq_self_eq_true] at hR ⊢
    exact reaches_pure fun mem hm => ⟨f, by omega, st', pos', b', out', bytes', false, rfl, hB, hf, hb, hs, hm, hR,
      by omega⟩
  · simp only [tailN, show (Int32.ofNat 1 != 0) = true by decide, ↓reduceIte, show ((1 : Nat) == 0) = false from rfl,
      Bool.false_eq_true] at hR ⊢
    refine Reaches.bind_yields (drop_to_byte_boundary_yields st' data pos' b' F _ hf) (fun _ _ => trivial) ?_
    exact reaches_pure fun mem hm => ⟨st', pos', b', out', bytes', by rw [← hR]; rfl, hs, hB, hf, hb,
      by rw [Nat.mod_eq_of_lt hb, Nat.sub_self], OutG.imp hm And.left⟩

/-- The codes stage of a pass, from the tables `lt` and `dt` its block built,
and the pass's tail after it. -/
theorem codes_tail (L : Loop input data Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f bt fin pos pos' b' : Nat} {st : St} {la wr : Array UInt16} {lb dO db : Int32} {lt dt : Tab} {bytes : Arr}
    {out : ByteArray}
    (hR : (blockOf bt >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hfin : fin < 2)
    (hspec : blockOf bt ⟨data, w⟩ ⟨pos + 3, out⟩ =
      codes lt.huff dt.huff (data.size * 8 - pos' + 1) ⟨data, w⟩ ⟨pos', out⟩)
    (hB0 : Base st data Q) (hla : la.size = 320) (hwr : wr.size = 288)
    (hlc : TranslatedInflateDecode.Complete 1 lt.R0 lt.la lt.lo lt.n lt.wa) (hdc : DistOk dt.R0 dt.la dt.lo dt.n dt.wa)
    (hlo : lt.ts = 0) (hlb : lb = Int32.ofNat lt.root) (hdo : dO = Int32.ofNat dt.ts) (hdb : db = Int32.ofNat dt.droot)
    (hts : dt.ts ≤ 852) (hfx : st.fixed = true → ∀ m, Words Q (lt.words 1) m → Words Q dt.dwords m →
      FixedTabs (setTabs st la wr lb dO db) (setTabs st la wr lb dO db) Q m)
    (hf : Fits data pos' b') (hb : b' < 8) (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) :
    Reaches F («core:deflate/inflate_codes» (seek (setTabs st la wr lb dO db) data pos' b') input
        (outWith o bytes (s + out.size)) >>= tailC z (Int32.ofNat fin != 0))
      (OutG base s pre (blks Pi mi Q) E
        (fun m => Holds Pi data 0 data.size m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m) bytes out)
      (Next data Pi mi Q z o base s mx w pre E R (f + 1)) := by
  have hB : Base (setTabs st la wr lb dO db) data Q :=
    ⟨hB0.hc, hB0.hm, hB0.he, ⟨la, rfl, hla⟩, ⟨wr, rfl, hwr⟩⟩
  have cc : Codes (setTabs st la wr lb dO db) input data Pi Q lt dt
      (fun m => Holds Pi data 0 data.size m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m) :=
    ⟨hlc, hdc, by simp [setTabs, withArrs, hB0.hc, codesAt], by simp [setTabs, withArrs, hlo], hlb, hdo, hdb,
      fun _ h => h, L.hpi, hB0.he⟩
  have hFc : Supported (fun m => Holds Pi data 0 data.size m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m)
      (blks Pi mi Q) := Supported.and (Supported.mono (holds_supported Pi mi data L.hdi) (by simp [blks]))
    (Supported.and (words_supported (by simp [blks]) fun k v hk => by
        simp only [Tab.words, hlo] at hk; have := lit_dom hlc k v hk; omega)
      (words_supported (by simp [blks]) fun k v hk => by
        simp only [Tab.dwords] at hk; exact dist_dom hdc hts k v hk))
  have hK : ∀ m, Holds Pi data 0 data.size m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m →
      Kept data Pi Q (setTabs st la wr lb dO db) m := fun m h => ⟨h.1, fun e => hfx e m h.2.1 h.2.2⟩
  have hcc := capOk_stage hR hn hp hc
  rw [hspec] at hcc
  refine Reaches.bind (codes_runs cc L.oq ⟨hFc, L.hmem, L.hF⟩ pos' b' (data.size * 8 - pos' + 1) bytes out hf hb hs
    (Nat.lt_succ_self _) hcc (by have := L.hFd; omega)) ?_
  rintro ⟨r, st', o'⟩ mem hq
  cases r with
  | Ok =>
    obtain ⟨pos'', out'', hok, hs'', b'', bytes'', hf'', hb'', rfl, rfl, hO⟩ := hq
    exact ok_tail hR hn hp hfin (by rw [hspec]; exact hok) hB hf'' hb'' hs'' mem (OutG.imp hO (hK mem))
  | Err e =>
    obtain ⟨he, bytes'', out'', ⟨hc, hm, rfl⟩, hO⟩ := hq
    simp only [tailC]
    exact ⟨_, _, rfl, done_err (fun _ h => h.1) st' (hc.trans hB.hc) (hm.trans hB.hm) bytes'' out''
      .Coded _ e (errOk_stage hR hn hp (by rw [hspec]; exact he)) hO⟩

/-- A fixed block's codes stage and the pass's tail, from the tables
`load_fixed_tables` leaves. -/
theorem fixed_tail (L : Loop input data Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin pos b' : Nat} {st st' : St} {bytes : Arr} {out : ByteArray} {mem : Mem}
    (hR : (blockOf 1 >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hfin : fin < 2) (hB : Base st data Q)
    (hT : FixedTabs st st' Q mem)
    (hO : OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem)
    (hf : Fits data (pos + 3) b') (hb : b' < 8) (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) :
    Reaches F («core:deflate/inflate_codes» (seek st' data (pos + 3) b') input (outWith o bytes (s + out.size)) >>=
        tailC z (Int32.ofNat fin != 0))
      (fun m => m = mem) (Next data Pi mi Q z o base s mx w pre E R (f + 1)) := by
  intro m hm
  subst m
  obtain ⟨la0, wa0, wr, hla, hwr, rfl, hC1, hC2, hW1, hW2⟩ := hT
  let lt : Tab := ⟨9, litLa la0, 0, 288, wa0, 0⟩
  let dt : Tab := ⟨5, distLa la0, 0, 32, workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288,
    litEnd (litLa la0) wa0 288⟩
  have hspec : blockOf 1 ⟨data, w⟩ ⟨pos + 3, out⟩ =
      codes lt.huff dt.huff (data.size * 8 - (pos + 3) + 1) ⟨data, w⟩ ⟨pos + 3, out⟩ := by
    simp only [blockOf, Dec.bind_run, bitsLeft_run, left]
    simp only [Tab.huff, Tab.lens, lt, dt, litLa_lens la0 hla, distLa_lens la0 hla, fixedLit, fixedDist]
  have hfx : ∀ m, Words Q (lt.words 1) m → Words Q dt.dwords m →
      let st' := setTabs st (distLa la0) wr (Int32.ofNat (rootOf 9 (cntOf (litLa la0) 0 288)))
        (Int32.ofNat (litEnd (litLa la0) wa0 288)) (Int32.ofNat (rootOf 5 (cntOf (distLa la0) 0 32)))
      FixedTabs st' st' Q m := by
    intro m h1 h2
    simp only [lt, Tab.words] at h1
    simp only [dt, Tab.dwords] at h2
    rw [(hC2.dist _).1] at h2
    exact ⟨la0, wa0, wr, hla, hwr, (setTabs_setTabs ..).symm, hC1, hC2, h1, h2⟩
  exact codes_tail L hR hn hp hfin hspec hB (by rw [distLa_size, hla]) hwr (by simp only [lt]; exact hC1)
    (by simp only [dt]; exact .inl hC2) (by simp only [lt]) (by simp only [lt, Tab.root]) (by simp only [dt])
    (by simp only [dt, Tab.droot, (hC2.dist 0).2])
    (by have := hC1.used_le 0; simp only [enoughOf, ↓reduceIte] at this; simp only [dt]; exact this)
    (fun _ => hfx) hf hb hs hc _
    (OutG.imp hO fun h => ⟨h, by simp only [lt, Tab.words]; exact hW1,
      by simp only [dt, Tab.dwords]; rw [(hC2.dist _).1]; exact hW2⟩)

/-- A dynamic block's codes stage and the pass's tail, from what
`read_dynamic_tables` leaves. -/
theorem dyn_tail (L : Loop input data Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin pos pos' b' nlen ndist : Nat} {st : St} {la wl wr : Array UInt16} {dB : Int32} {bytes : Arr}
    {out : ByteArray} {mem : Mem}
    (hR : (blockOf 2 >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hfin : fin < 2) (hB : Base st data Q)
    (hRs : dynamicTables ⟨data, w⟩ ⟨pos + 3, out⟩ =
      .ok (Huffman.ofLengths (lensOf la 0 nlen), Huffman.ofLengths (lensOf la nlen ndist)) ⟨pos', out⟩)
    (hf : Fits data pos' b') (hb : b' < 8) (hla : la.size = 320) (hwr : wr.size = 288)
    (hC : TranslatedInflateDecode.Complete 1 9 la 0 nlen wl) (hWl : Words Q (tabOf 1 9 0 la 0 nlen wl) mem)
    (hO : OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem)
    (hD : DistTab la (workArr la 0 (cntOf la 0 nlen) wl nlen) nlen ndist (litEnd la wl nlen) dB Q mem)
    (hfx : st.fixed = false) (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) :
    Reaches F («core:deflate/inflate_codes» (seek (setTabs st la wr (Int32.ofNat (rootOf 9 (cntOf la 0 nlen)))
        (Int32.ofNat (litEnd la wl nlen)) dB) data pos' b') input (outWith o bytes (s + out.size)) >>=
        tailC z (Int32.ofNat fin != 0))
      (fun m => m = mem) (Next data Pi mi Q z o base s mx w pre E R (f + 1)) := by
  intro m hm
  subst m
  obtain ⟨hdc, hdB, hWd⟩ := hD
  let lt : Tab := ⟨9, la, 0, nlen, wl, 0⟩
  let dt : Tab := ⟨6, la, nlen, ndist, workArr la 0 (cntOf la 0 nlen) wl nlen, litEnd la wl nlen⟩
  have hspec : blockOf 2 ⟨data, w⟩ ⟨pos + 3, out⟩ =
      codes lt.huff dt.huff (data.size * 8 - pos' + 1) ⟨data, w⟩ ⟨pos', out⟩ := by
    simp only [blockOf, Dec.bind_run, hRs, bitsLeft_run, left]
    simp only [Tab.huff, Tab.lens, lt, dt]
  exact codes_tail L hR hn hp hfin hspec hB hla hwr (by simp only [lt]; exact hC) (by simp only [dt]; exact hdc)
    (by simp only [lt]) (by simp only [lt, Tab.root]) (by simp only [dt]) (by simp only [dt, Tab.droot, hdB])
    (by have := hC.used_le 0; simp only [enoughOf, ↓reduceIte] at this; simp only [dt]; exact this)
    (fun h => by rw [hfx] at h; exact absurd h (by decide)) hf hb hs hc _
    (OutG.imp hO fun h => ⟨h, by simp only [lt, Tab.words]; exact hWl, by simp only [dt, Tab.dwords]; exact hWd⟩)

/-- The pass that copies a stored block of `len` bytes from byte `q + 4`: what
the input holds of it, then on as `ok_tail` goes, or out where the input ends
first or the output passes `max`. -/
theorem stored_tail (L : Loop input data Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin pos q len : Nat} {st : St} {bytes : Arr} {out : ByteArray}
    (hR : (blockOf 0 >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hfin : fin < 2) (hB : Base st data Q)
    (hs31 : data.size < 2 ^ 31) (hl16 : len < 2 ^ 16) (h32 : q * 8 + 32 ≤ data.size * 8)
    (hspec : Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ =
      if data.size < q + 4 + len then .error .truncated ⟨data.size * 8, out ++ data.extract (q + 4) data.size⟩
      else .ok () ⟨q * 8 + 32 + len * 8, out ++ data.extract (q + 4) (q + 4 + len)⟩)
    (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) :
    Reaches F (body input (withB z (seek st data (q * 8 + 32) 0) (outWith o bytes (s + out.size))
        (.Stored (Int32.ofNat len)) (Int32.ofNat fin != 0), default))
      (OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes out)
      (Next data Pi mi Q z o base s mx w pre E R (f + 1)) := by
  rw [body_stored]
  simp only [seek_end, seek_next, hB.he, show (q * 8 + 32 + 0) / 8 = q + 4 by omega]
  rw [i32_sub _ _ (by omega), TranslatedStep.i32_min len (data.size - (q + 4)) (by omega) (by omega), pure_bind]
  obtain ⟨here, hh⟩ : ∃ here, here = min len (data.size - (q + 4)) := ⟨_, rfl⟩
  rw [← hh]
  have hext : (data.extract (q + 4) (q + 4 + here)).size = here := by rw [ByteArray.size_extract]; omega
  have hstate : (Result.state (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩)).out = out ++ data.extract (q + 4) (q + 4 + here) := by
    rw [hspec]
    by_cases h3 : data.size < q + 4 + len
    · simp only [h3, ↓reduceIte, Result.state, show q + 4 + here = data.size by omega]
    · simp only [h3, ↓reduceIte, Result.state, show here = len by omega]
  have hcap : s + out.size + here ≤ Lc := by
    have := capOk_stage hR hn hp hc
    simp only [CapOk] at this
    rw [show blockOf 0 = Zlib.stored from rfl, hstate, ByteArray.size_append, hext] at this
    omega
  have hfail : ∀ e, data.size < q + 4 + len → ErrOk R s mx e := fun e h3 =>
    errOk_stage hR hn hp (by
      show ErrOk (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩) s mx e
      rw [hspec]; simp only [h3, ↓reduceIte]; trivial)
  by_cases hfull : mx < s + out.size + here
  · refine Reaches.bind_yields (stored_full _ input (outWith o bytes (s + out.size)) (s + out.size) mx here F _ rfl
      L.oq.hm hs (by have := L.oq.hmx; omega) (by omega) hfull) (fun _ h => h) ?_
    simp only [tailS]
    refine fun _ h => ⟨_, _, rfl, done_err (fun _ h => h.1) _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _ ?_ h⟩
    by_cases h3 : data.size < q + 4 + len
    · exact hfail _ h3
    refine errOk_stage hR hn hp ?_
    show ErrOk (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩) s mx _
    rw [hspec]
    simp only [h3, ↓reduceIte]
    exact ⟨by rw [ByteArray.size_append, show len = here by omega, hext]; omega, rfl⟩
  have c : TranslatedInflateStored.Ctx st input o data Pi mx (Kept data Pi Q st) :=
    ⟨L.hpi, L.hil, hB.he, L.oq.hm, by have := L.oq.hmx; omega, fun _ h => h.1, L.hPi⟩
  have rm : Room base (min mx Lc) F (blks Pi mi Q) (Kept data Pi Q st) :=
    ⟨kept_supported st L.hdi, L.hmem, L.hF⟩
  have hq4 : (q * 8 + 32) / 8 = q + 4 := by omega
  refine Reaches.bind (stored_reaches c rm L.oq.hpre (q * 8 + 32) here bytes out hs31 (by omega) (by omega)
    (by omega) (Nat.le_min.mpr ⟨by omega, hcap⟩)) ?_
  rw [hq4]
  rintro a mem ⟨bytes', rfl, hO'⟩
  by_cases h3 : data.size < q + 4 + len
  · simp only [tailS, i32_lt here len (by omega) (by omega), show here < len by omega, decide_true, ↓reduceIte]
    exact ⟨_, _, rfl, done_err (fun _ h => h.1) _ (by exact hB.hc) (by exact hB.hm) bytes' _ _ _ _ (hfail _ h3) hO'⟩
  have hl : here = len := by omega
  subst hl
  simp only [tailS, i32_lt here here (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.false_eq_true,
    ↓reduceIte]
  have hok : blockOf 0 ⟨data, w⟩ ⟨pos + 3, out⟩ =
      .ok () ⟨q * 8 + 32 + here * 8, out ++ data.extract (q + 4) (q + 4 + here)⟩ := by
    show Zlib.stored _ _ = _
    rw [hspec]
    simp only [h3, ↓reduceIte]
  exact ok_tail hR hn hp hfin hok hB ⟨hs31, by omega, by omega, by omega⟩ (by omega)
    (by rw [ByteArray.size_append, hext]; omega) mem hO'

theorem mid_of {input : Input} {F : Nat} {x : IS × RU} {P : Mem → Prop} {mem : Mem} {n : Nat} {R : Zlib.Result Unit}
    {E : List (Nat × Nat)}
    (h : Reaches F (body input x) P (Next data Pi mi Q z o base s mx w pre E R n)) (hm : P mem) :
    Mid input F data Pi mi Q z o base s mx w pre E R n x mem :=
  fun m e => h m (e ▸ hm)

/-- A pass from `At`: the block's header, then the pass that decodes the block
in `Mid`; or out where the header fails. -/
theorem at_step (L : Loop input data Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) (n : Nat) (x : IS × RU) :
    Reaches F (body input x) (At data Pi mi Q z o base s mx w pre E R n x) (fun r mem => match r with
      | .next x' => Mid input F data Pi mi Q z o base s mx w pre E R n x' mem
      | .done e y => Done data Pi mi Q z o base s mx pre E R (e, y) mem) := by
  intro mem hA
  obtain ⟨st, pos, b, out, bytes, lb, rfl, hB, hf, hb, hs, hO, hR, hn⟩ := hA
  revert mem
  have hH0 : ∀ mem, OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem →
      Holds Pi data 0 data.size mem := fun mem ⟨_, _, _, _, _, _, _, _, _, _, h, _⟩ => h.2.2.2.1
  have hH : ∀ mem, OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes out mem →
      Holds Pi data 0 data.size mem := fun mem h => hH0 mem (OutG.imp h And.left)
  have hK : ∀ m, Kept data Pi Q st m → Holds Pi data 0 data.size m := fun _ h => h.1
  rw [body_none]
  simp only [«core:deflate/open_block», bind_assoc]
  refine Reaches.bind_yields (need_bits_checked_yields st data input Pi pos b 3 F L.hpi hf hB.he (by decide)
    (by have := L.hFd; omega)) hH ?_
  by_cases hp : pos + 3 ≤ data.size * 8
  · obtain ⟨f, rfl⟩ : ∃ f, n = f + 1 := ⟨n - 1, by omega⟩
    rw [blocks_head data w pos f out hp] at hR
    obtain ⟨hf1, hb1, hn1⟩ := fits_need hf hb (by decide : 3 ≤ 13) hp
    simp only [hp, ↓reduceIte, bind_assoc]
    generalize b + 8 * ((3 - b + 7) / 8) = b1 at hf1 hb1 hn1 ⊢
    obtain ⟨g1, g2, g3, g4⟩ := hf1
    refine Reaches.bind_yields (take_bits_yields st data pos b1 1 F _ ⟨g1, g2, g3, g4⟩ (by omega) (by decide))
      (fun _ _ => trivial) ?_
    refine Reaches.bind_yields (take_bits_yields st data (pos + 1) (b1 - 1) 2 F _
      ⟨g1, by omega, by omega, by omega⟩ (by omega) (by decide)) (fun _ _ => trivial) ?_
    have hf3 : Fits data (pos + 3) (b1 - 3) := ⟨g1, by omega, by omega, by omega⟩
    simp only [show pos + 1 + 2 = pos + 3 by omega, show b1 - 1 - 2 = b1 - 3 by omega]
    have hfin := lsb_lt data pos 1
    have hbt := lsb_lt data (pos + 1) 2
    generalize lsb data pos 1 = fin at hfin hR ⊢
    generalize lsb data (pos + 1) 2 = bt at hbt hR ⊢
    rcases (show bt = 0 ∨ bt = 1 ∨ bt = 2 ∨ bt = 3 by omega) with rfl | rfl | rfl | rfl
    · simp only [show (Int32.ofNat 0 == 0) = true by decide, ↓reduceIte, bind_assoc]
      refine Reaches.bind_yields (length_yields L.hpi hB.he (pos + 3) (b1 - 3) F hf3 (by omega)
        (by have := L.hF; omega)) hH ?_
      have hspec := stored_spec data w (pos + 3) out (by omega)
      obtain ⟨q, hq⟩ : ∃ q, q = (pos + 3 + 7) / 8 := ⟨_, rfl⟩
      obtain ⟨len, hlen⟩ : ∃ len, len = lsb data (q * 8) 16 := ⟨_, rfl⟩
      have hl16 : len < 2 ^ 16 := hlen ▸ lsb_lt data (q * 8) 16
      rw [← hq, ← hlen] at hspec ⊢
      have hfail : ∀ {e' s'} (e : «core:deflate/DeflateError»),
          Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ = .error e' s' → ErrOk R s mx e := fun e h =>
        errOk_stage hR hn hp (by
          show ErrOk (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩) s mx e
          rw [h]; trivial)
      by_cases h1 : data.size * 8 < q * 8 + 32
      · simp only [h1, ↓reduceIte] at hspec ⊢
        simp only [pure_bind, openedN]
        exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _ (hfail _ hspec) h⟩
      by_cases h2 : lsb data (q * 8 + 16) 16 ≠ len ^^^ 65535
      · simp only [h1, h2, ne_eq, not_false_eq_true, ↓reduceIte] at hspec ⊢
        simp only [pure_bind, openedN]
        exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _ (hfail _ hspec) h⟩
      simp only [h1, h2, ↓reduceIte] at hspec ⊢
      simp only [pure_bind, openedN]
      exact reaches_pure fun _ h => mid_of (stored_tail L hR hn hp hfin hB g1 hl16 (by omega) hspec hs hc) h
    · simp only [show (Int32.ofNat 1 == 0) = false by decide, show (Int32.ofNat 1 == 1) = true by decide,
        Bool.false_eq_true, ↓reduceIte]
      cases hfx : st.fixed with
      | true =>
        simp only [show (seek st data (pos + 3) (b1 - 3)).fixed = true from hfx, Bool.not_true, Bool.false_eq_true,
          ↓reduceIte, pure_bind, openedN]
        refine reaches_pure fun mem hO => mid_of (P := fun m => m = mem) ?_ rfl
        rw [body_coded]
        have hK : Kept data Pi Q st mem := let ⟨_, _, _, _, _, _, _, _, _, _, h, _⟩ := hO; h.2.2.2.1
        exact fixed_tail L hR hn hp hfin hB (hK.2 hfx) (OutG.imp hO And.left) hf3 (by omega) hs hc
      | false =>
        simp only [show (seek st data (pos + 3) (b1 - 3)).fixed = false from hfx, Bool.not_false, ↓reduceIte,
          bind_assoc, pure_bind]
        obtain ⟨la0, hl, hla⟩ := hB.hl
        obtain ⟨wa0, hw, hwa⟩ := hB.hw
        refine Reaches.bind ((fixed_reaches (seek st data (pos + 3) (b1 - 3)) la0 wa0 Q F _ hl hla hw hwa
          (by simp [hB.hc, codesAt]) (by simp [hB.hc, codesAt]) (outG_framed L.oq.hpre L.hdi L.hPQ)
          (by have := L.hF; omega)).mono (fun _ h => tbl_of (OutG.imp h And.left)) (fun _ _ h => h)) ?_
        rintro ⟨u, st'⟩ mem ⟨⟨la, wa, wr, hla, hwr, rfl, hT⟩, hO⟩
        simp only [openedN]
        refine ⟨_, _, rfl, mid_of (P := fun m' => m' = mem) ?_ rfl⟩
        rw [body_coded]
        exact fixed_tail (st := { st with fixed := true }) L hR hn hp hfin ⟨hB.hc, hB.hm, hB.he, hB.hl, hB.hw⟩
          ⟨la, wa, wr, hla, hwr, rfl, hT⟩ hO hf3 (by omega) hs hc
    · simp only [show (Int32.ofNat 2 == 0) = false by decide, show (Int32.ofNat 2 == 1) = false by decide,
        show (Int32.ofNat 2 == 2) = true by decide, Bool.false_eq_true, ↓reduceIte, bind_assoc]
      obtain ⟨la0, hl, hla⟩ := hB.hl
      obtain ⟨wa0, hw, hwa⟩ := hB.hw
      refine Reaches.bind ((dyn_reaches { st with fixed := false } data w input Pi Q (pos + 3) (b1 - 3) F out _ la0 wa0
        hl hla hw hwa (by simp [hB.hc, codesAt]) (by simp [hB.hc, codesAt]) L.hpi hB.he hf3 (by omega)
        (outG_framed L.oq.hpre L.hdi L.hPQ) hH0 L.hFd).mono (fun _ h => tbl_of (OutG.imp h And.left))
        (fun _ _ h => h)) ?_
      rintro ⟨r, st'⟩ mem hq
      cases r with
      | Ok =>
        obtain ⟨la, wl, wr, nlen, ndist, pos', b', dB, hRs, hf', hb', hla', hwr, rfl, hC, hWl, hO, hD⟩ := hq
        simp only [pure_bind, openedN]
        refine ⟨_, _, rfl, mid_of (P := fun m' => m' = mem) ?_ rfl⟩
        rw [body_coded, seek_setTabs]
        exact dyn_tail (st := { st with fixed := false }) L hR hn hp hfin ⟨hB.hc, hB.hm, hB.he, hB.hl, hB.hw⟩ hRs hf'
          hb' hla' hwr hC hWl hO hD rfl hs hc
      | Err e =>
        obtain ⟨hc, hm, hO, e', s', hRs⟩ := hq
        simp only [pure_bind, openedN]
        refine ⟨_, _, rfl, done_err (fun _ h => h) _ (by exact hc.trans hB.hc) (by exact hm.trans hB.hm) bytes out _ _ e
          (errOk_stage hR hn hp ?_) hO⟩
        simp only [blockOf, Dec.bind_run, hRs]; trivial
    · simp only [show (Int32.ofNat 3 == 0) = false by decide, show (Int32.ofNat 3 == 1) = false by decide,
        show (Int32.ofNat 3 == 2) = false by decide, Bool.false_eq_true, ↓reduceIte, pure_bind, openedN]
      exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _ (errOk_stage hR hn hp (by
        rw [show blockOf 3 ⟨data, w⟩ ⟨pos + 3, out⟩ = .error .reservedBlockType ⟨pos + 3, out⟩ from
          Dec.throw_run _ _ _]; trivial)) h⟩
  · simp only [hp, ↓reduceIte, pure_bind, openedN]
    obtain ⟨f, rfl⟩ : ∃ f, n = f + 1 := ⟨n - 1, by omega⟩
    obtain ⟨e, _, he⟩ := blocks_short data w pos f out (by omega)
    exact fun _ h => ⟨_, _, rfl, done_err hK _ (by exact hB.hc) (by exact hB.hm) bytes out _ _ _ (by rw [← hR, he]; trivial) h⟩

/-- Two passes a block: `At` before the header, `Mid` past it. -/
def Inv (input : Input) (F : Nat) (data : ByteArray) (Pi mi Q : Nat) (z : IS) (o : Output) (base s mx w : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (R : Zlib.Result Unit) (k : Nat) (x : IS × RU) (mem : Mem) : Prop :=
  (∃ n, k = 2 * n + 1 ∧ At data Pi mi Q z o base s mx w pre E R n x mem) ∨
    (∃ n, k = 2 * n ∧ Mid input F data Pi mi Q z o base s mx w pre E R n x mem)

/-- `decode_blocks`'s loop ends where the spec's `blocks` does, or fails
where `ErrOk` allows. -/
theorem loop_runs (L : Loop input data Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) (x : IS × RU) :
    Reaches F (Wado.loop x (body input)) (At data Pi mi Q z o base s mx w pre E R (data.size * 8 + 1) x)
      (Done data Pi mi Q z o base s mx pre E R) := by
  refine (loop_measure (body input) (Inv input F data Pi mi Q z o base s mx w pre E R)
    (Done data Pi mi Q z o base s mx pre E R) F (fun k x => ?_) _ x L.hFl).mono
    (fun _ h => .inl ⟨_, rfl, h⟩) (fun _ _ h => h)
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

/-- `decode_blocks`, on a stream `z` with no block in hand, decodes the blocks
from `pos` as the spec's `blocks` does: to the byte boundary past the final
block, or out on an error `ErrOk` allows. -/
theorem decode_blocks_runs (L : Loop input data Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} (z : IS)
    (hst : z.state = seek st data pos b) (hout : z.output = outWith o bytes (s + out.size)) (hblk : z.block = .None)
    (hB : Base st data Q) (hf : Fits data pos b) (hb : b < 8) (hs : s + out.size ≤ mx)
    (hR : blocks (data.size * 8 + 1) ⟨data, w⟩ ⟨pos, out⟩ = R) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_blocks» z input)
      (OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes out)
      (fun r mem => Done data Pi mi Q z o base s mx pre E R (1, (r.2, r.1)) mem) := by
  have hz : z = withB z (seek st data pos b) (outWith o bytes (s + out.size)) .None z.last_block := by
    rw [← hst, ← hout, ← hblk]; cases z; rfl
  simp only [«core:deflate/core:deflate/InflateStream::decode_blocks»]
  refine Reaches.bind ((loop_runs (z := z) L R hc _).mono (fun mem h => ⟨st, pos, b, out, bytes, z.last_block,
    by rw [← hz], hB, hf, hb, hs, h, hR, by omega⟩) (fun _ _ h => h)) ?_
  rintro ⟨e, y, ret⟩ mem hD
  rcases e with _ | _ | e
  · exact hD.elim
  · exact ⟨_, _, rfl, hD⟩
  · exact hD.elim

end

end TranslatedInflateBlocks
