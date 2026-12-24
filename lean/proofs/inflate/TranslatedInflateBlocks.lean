import TranslatedInflateFixed
import TranslatedInflateCodesRun
import TranslatedInflateStored
import TranslatedInflateNew
import Zlib.Fuel

/-!
# `inflate_raw_ex` runs the spec's `blocks`

Each pass of `inflate_raw_ex`'s loop reads a block's header and the block, as a
pass of the spec's `blocks` does. On every error the loop drops the table
block before it leaves.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedLinear

namespace TranslatedInflateBlocks

abbrev RI := «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>»
abbrev St := TranslatedInflateBits.State

/-- A pass of `inflate_raw_ex`'s loop: one block. -/
def rawBody (input : Input) : Output × St × RI → Wado.M (Step (Output × St × RI)) :=
  «core:deflate/inflate_raw_ex$loop_1» input

set_option linter.unusedVariables false in
theorem raw_eq (input : Input) (input_offset input_length : Int32) (output : Output) :
    «core:deflate/inflate_raw_ex» input input_offset input_length output = (do
      let mut output := output
      let mut «$returned» : RI := default
      let mut state : St :=(← «core:deflate/core:deflate/InflateState::new» input_offset (input_offset + input_length))
      output := { output with start := output.len }
      let («$exit_17», «$state_18») ← Wado.loop (output, state, «$returned») (rawBody input)
      (output, state, «$returned») := «$state_18»
      if «$exit_17» == 1 then
        return («$returned», output)
      let («$result_19», «$lent_20») ← «core:deflate/core:deflate/InflateState::drop_to_byte_boundary» state
      state := «$lent_20»
      let «$drop_spill_20» : RI := («core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Ok (state.next - input_offset))
      if (!state.«$moved») then
        if (!state.codes.«$moved») then
          if (!state.codes.block.«$moved») then
            let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» state.codes.block)
            pure ()
          state := { state with codes := { state.codes with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») } }
          pure ()
        state := { state with codes := ({ (default : «core:linear/LinearArray<i32>») with «$moved» := true } : «core:linear/LinearArray<i32>») }
        pure ()
      return («$drop_spill_20», output)) := by
  rfl

/-! ## The spec's pass -/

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

/-- The blocks the loop's frame reads: the table block and the input's. -/
def blks (Pi mi Q : Nat) : List (Nat × Nat) := [(Q, 5800), (Pi, mi)]

/-- The loop's state before a pass: `out` written, the buffer at `pos`, and the
spec's run from there with `n` fuel ending in `R`. -/
def At (data : ByteArray) (Pi mi Q : Nat) (o : Output) (base s mx w : Nat) (pre : ByteArray) (E : List (Nat × Nat))
    (R : Zlib.Result Unit)
    (n : Nat) (x : Output × St × RI) (mem : Mem) : Prop :=
  ∃ st pos b out bytes, x = (outWith o bytes (s + out.size), seek st data pos b, default) ∧ Base st data Q ∧
    Fits data pos b ∧ b < 8 ∧ s + out.size ≤ mx ∧
    OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem ∧
    blocks n ⟨data, w⟩ ⟨pos, out⟩ = R ∧ data.size * 8 - pos < n

/-- How the loop leaves: with an error `ErrOk` allows and the table block
dropped, or past the final block where the spec ends. -/
def Done (data : ByteArray) (Pi mi Q : Nat) (o : Output) (base s mx : Nat) (pre : ByteArray) (E : List (Nat × Nat))
    (R : Zlib.Result Unit) :
    Nat × (Output × St × RI) → Mem → Prop
  | (1, (o', _, ret)), mem => ∃ e, ret = .Err e ∧ ErrOk R s mx e ∧ ∃ bytes out,
      o' = outWith o bytes (s + out.size) ∧ OutG base s pre [(Pi, mi)] E (Holds Pi data 0 data.size) bytes out mem
  | (0, (o', st', ret)), mem => ret = default ∧ ∃ st pos b out bytes, R = .ok () ⟨pos, out⟩ ∧
      s + out.size ≤ mx ∧ Base st data Q ∧ Fits data pos b ∧ b < 8 ∧ st' = seek st data pos b ∧
      o' = outWith o bytes (s + out.size) ∧ OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem
  | _, _ => False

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

/-- An error leaves the loop once the table block is dropped. -/
theorem exit_err (L : Loop input data Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {N : Output × St × RI → Mem → Prop} (st' : St) (bytes : Arr) (out : ByteArray) (e : «core:deflate/DeflateError»)
    (he : ErrOk R s mx e) :
    Reaches F («core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» (codesAt Q).block >>= fun _ =>
        pure (Step.done 1 (outWith o bytes (s + out.size), st',
<<<<<<< HEAD
          «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Err e)))
      (OutG base s pre (blks Pi mi Q) (Holds Pi data 0 data.size) bytes out) (fun r mem => match r with
||||||| 3ff3fb7d3
          «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err e)))
      (OutG base s pre (blks Pi mi Q) (Holds Pi data 0 data.size) bytes out) (fun r mem => match r with
=======
          «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err e)))
      (OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out) (fun r mem => match r with
>>>>>>> origin/main
        | .next x' => N x' mem
        | .done e z => Done data Pi mi Q o base s mx pre E R (e, z) mem) :=
  (drop_reaches _ L.oq.hpre (holds_supported Pi mi data L.hdi) L.hPQ).mono (fun _ h => h)
    fun _ _ ⟨h1, h2, _⟩ => by subst h1; exact ⟨e, rfl, he, bytes, out, rfl, h2⟩

/-- What a pass does once its block is read: on to the next pass, out of the
loop past the `last` block, or out on an error once the table block is dropped. -/
def tailOf (last : Bool) (x : Unit' × St × Output) : Wado.M (Step (Output × St × RI)) :=
  match x.fst with
  | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Ok =>
    if last = true then pure (Step.done 0 (x.2.snd, x.2.fst, default))
    else pure (Step.next (x.2.snd, x.2.fst, default))
  | «core:prelude/option.wado/Result<(),core:deflate/DeflateError>».Err e =>
    if (!x.2.fst.«$moved») = true then
      if (!x.2.fst.codes.«$moved») = true then
        if (!x.2.fst.codes.block.«$moved») = true then do
          «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» x.2.fst.codes.block
          pure (Step.done 1 (x.2.snd,
            { x.2.fst with codes := { (default : «core:linear/LinearArray<i32>») with «$moved» := true } },
            «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Err e))
        else pure (Step.done 1 (x.2.snd,
          { x.2.fst with codes := { (default : «core:linear/LinearArray<i32>») with «$moved» := true } },
          «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Err e))
      else pure (Step.done 1 (x.2.snd,
        { x.2.fst with codes := { (default : «core:linear/LinearArray<i32>») with «$moved» := true } },
        «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Err e))
    else pure (Step.done 1 (x.2.snd, x.2.fst, «core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Err e))

/-- What a pass does once `open_block` read the block's header. -/
def opened (input : Input) (o : Output) :
    «core:prelude/option.wado/Result<[bool,core:prelude/option.wado/Option<i32>],core:deflate/DeflateError>» × St →
    Wado.M (Step (Output × St × RI))
  | (.Err e, st) => tailOf false (.Err e, st, o)
  | (.Ok (last, .Some len), st) =>
    if decide (len > st.«end» - st.next) = true then tailOf last (.Err .TruncatedDeflateData, st, o)
    else «core:deflate/inflate_stored» st input o len >>= tailOf last
  | (.Ok (last, .None), st) => «core:deflate/inflate_codes» st input o >>= tailOf last

theorem raw_opens (input : Input) (o : Output) (st : St) :
    rawBody input (o, st, default) = «core:deflate/open_block» st input >>= opened input o := by
  simp only [rawBody, «core:deflate/inflate_raw_ex$loop_1»]
  congr 1
  funext ⟨r, st'⟩
  rcases r with ⟨last, _ | len⟩ | e <;> rfl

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

/-- A pass whose block ends within `max` goes on to the next, or past the final
block leaves where the spec ends. -/
theorem ok_tail {R : Zlib.Result Unit} {f bt fin pos pos' b' : Nat} {out0 out' : ByteArray}
    {st' : St} {bytes' : Arr}
    (hR : (blockOf bt >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out0⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hfin : fin < 2)
    (hok : blockOf bt ⟨data, w⟩ ⟨pos + 3, out0⟩ = .ok () ⟨pos', out'⟩)
    (hB : Base st' data Q) (hf : Fits data pos' b') (hb : b' < 8) (hs : s + out'.size ≤ mx) :
    Reaches F (if (Int32.ofNat fin != 0) = true then
        pure (Step.done 0 (outWith o bytes' (s + out'.size), seek st' data pos' b', default))
      else pure (Step.next (outWith o bytes' (s + out'.size), seek st' data pos' b', default)))
      (OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes' out')
      (fun r mem => match r with
        | .next x' => ∃ n', n' < f + 1 ∧ At data Pi mi Q o base s mx w pre E R n' x' mem
        | .done e z => Done data Pi mi Q o base s mx pre E R (e, z) mem) := by
  rw [Dec.bind_run, hok] at hR
  dsimp only at hR
  have hpos := ((blockOf_safe bt) ⟨data, w⟩ ⟨pos + 3, out0⟩).2.2 _ _ hok
  dsimp only at hpos
  rcases (show fin = 0 ∨ fin = 1 by omega) with rfl | rfl
  · simp only [show (Int32.ofNat 0 != 0) = false by decide, Bool.false_eq_true, ↓reduceIte,
      beq_self_eq_true] at hR ⊢
    exact Reaches.of_yields (Yields.pure _ _ _) (fun _ _ => trivial) fun mem hm =>
      ⟨f, by omega, st', pos', b', out', bytes', rfl, hB, hf, hb, hs, hm, hR, by omega⟩
  · simp only [show (Int32.ofNat 1 != 0) = true by decide, ↓reduceIte, show ((1 : Nat) == 0) = false from rfl,
      Bool.false_eq_true] at hR ⊢
    exact Reaches.of_yields (Yields.pure _ _ _) (fun _ _ => trivial) fun mem hm =>
      ⟨rfl, st', pos', b', out', bytes', by rw [← hR]; rfl, hs, hB, hf, hb, rfl, rfl, hm⟩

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

/-- The state once a block's tables are built: the lengths `la` and the work
array `wr`, the tables' offsets and root bits. -/
def setTabs (st : St) (la wr : Array UInt16) (lb dO db : Int32) : St :=
  { withArrs st la wr with lencode_off := Int32.ofNat 0, lenbits := lb, distcode_off := dO, distbits := db }

theorem seek_setTabs (st : St) (data : ByteArray) (p b : Nat) (la wr : Array UInt16) (lb dO db : Int32) :
    ({ withArrs (seek st data p b) la wr with
        lencode_off := Int32.ofNat 0, lenbits := lb, distcode_off := dO, distbits := db } : St) =
      seek (setTabs st la wr lb dO db) data p b := rfl

theorem seek_setTabs' (st : St) (data : ByteArray) (p b : Nat) (la wr : Array UInt16) (lb dO db : Int32) :
    ({ seek (withArrs st la wr) data p b with
        lencode_off := Int32.ofNat 0, lenbits := lb, distcode_off := dO, distbits := db } : St) =
      seek (setTabs st la wr lb dO db) data p b := rfl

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
    (hts : dt.ts ≤ 852) (hf : Fits data pos' b') (hb : b' < 8) (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) :
<<<<<<< HEAD
    Reaches F («core:deflate/inflate_codes» (seek (setTabs st la wr lb dO db) data pos' b') input
        (outWith o bytes (s + out.size)) >>=
        tailOf (Int32.ofNat fin != 0))
      (OutG base s pre (blks Pi mi Q)
||||||| 3ff3fb7d3
    Reaches F («core:zlib/inflate_codes» (seek (setTabs st la wr lb dO db) data pos' b') input
        (outWith o bytes (s + out.size)) >>= tailOf fin)
      (OutG base s pre (blks Pi mi Q)
=======
    Reaches F («core:zlib/inflate_codes» (seek (setTabs st la wr lb dO db) data pos' b') input
        (outWith o bytes (s + out.size)) >>= tailOf fin)
      (OutG base s pre (blks Pi mi Q) E
>>>>>>> origin/main
        (fun m => Holds Pi data 0 data.size m ∧ Words Q (lt.words 1) m ∧ Words Q dt.dwords m) bytes out)
      (fun r mem => match r with
        | .next x' => ∃ n', n' < f + 1 ∧ At data Pi mi Q o base s mx w pre E R n' x' mem
        | .done e z => Done data Pi mi Q o base s mx pre E R (e, z) mem) := by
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
  have hcc := capOk_stage hR hn hp hc
  rw [hspec] at hcc
  refine Reaches.bind (codes_runs cc L.oq ⟨hFc, L.hmem, L.hF⟩ pos' b' (data.size * 8 - pos' + 1) bytes out hf hb hs
    (Nat.lt_succ_self _) hcc (by have := L.hFd; omega)) ?_
  rintro ⟨r, st', o'⟩ mem hq
  cases r with
  | Ok =>
    obtain ⟨pos'', out'', hok, hs'', b'', bytes'', hf'', hb'', rfl, rfl, hO⟩ := hq
    exact ok_tail hR hn hp hfin (by rw [hspec]; exact hok) hB hf'' hb'' hs'' mem
      (OutG.imp hO fun h => (cc.hW mem h).1)
  | Err e =>
    obtain ⟨he, bytes'', out'', ⟨hc, hm, rfl⟩, hO⟩ := hq
    dsimp only at hc hm
    simp only [tailOf, hc, hm, hB.hc, hB.hm, codesAt_moved, Bool.not_false, ↓reduceIte]
    exact exit_err L _ bytes'' out'' e (errOk_stage hR hn hp (by rw [hspec]; exact he)) mem
      (OutG.imp hO fun h => (cc.hW mem h).1)

/-- A fixed block's codes stage and the pass's tail, from what
`load_fixed_tables` leaves. -/
theorem fixed_tail (L : Loop input data Pi mi Q o base s mx Lc w F pre) {R : Zlib.Result Unit}
    {f fin pos b' : Nat} {st : St} {la0 wa0 wr : Array UInt16} {bytes : Arr} {out : ByteArray} {mem : Mem}
    (hR : (blockOf 1 >>= fun _ => if fin == 0 then blocks f else pure ()) ⟨data, w⟩ ⟨pos + 3, out⟩ = R)
    (hn : data.size * 8 - pos < f + 1) (hp : pos + 3 ≤ data.size * 8) (hfin : fin < 2) (hB : Base st data Q)
    (hla : la0.size = 320) (hwr : wr.size = 288) (hC1 : TranslatedInflateDecode.Complete 1 9 (litLa la0) 0 288 wa0)
    (hC2 : TranslatedInflateDecode.Complete 2 5 (distLa la0) 0 32
      (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288))
    (hW1 : Words Q (tabOf 1 9 0 (litLa la0) 0 288 wa0) mem)
    (hT2 : Tbl Q 1450 (tabOf 2 5 (litEnd (litLa la0) wa0 288) (distLa la0) 0 32
      (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288))
      (OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out) mem)
    (hf : Fits data (pos + 3) b') (hb : b' < 8) (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) :
    Reaches F («core:deflate/inflate_codes» (seek (setTabs st (distLa la0) wr
        (Int32.ofNat (rootOf 9 (cntOf (litLa la0) 0 288))) (Int32.ofNat (litEnd (litLa la0) wa0 288))
        (Int32.ofNat (rootOf 5 (cntOf (distLa la0) 0 32)))) data (pos + 3) b') input
        (outWith o bytes (s + out.size)) >>=
        tailOf (Int32.ofNat fin != 0))
      (fun m => m = mem) (fun r mem => match r with
        | .next x' => ∃ n', n' < f + 1 ∧ At data Pi mi Q o base s mx w pre E R n' x' mem
        | .done e z => Done data Pi mi Q o base s mx pre E R (e, z) mem) := by
  intro m hm
  subst m
  let lt : Tab := ⟨9, litLa la0, 0, 288, wa0, 0⟩
  let dt : Tab := ⟨5, distLa la0, 0, 32, workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288,
    litEnd (litLa la0) wa0 288⟩
  have hspec : blockOf 1 ⟨data, w⟩ ⟨pos + 3, out⟩ =
      codes lt.huff dt.huff (data.size * 8 - (pos + 3) + 1) ⟨data, w⟩ ⟨pos + 3, out⟩ := by
    simp only [blockOf, Dec.bind_run, bitsLeft_run, left]
    simp only [Tab.huff, Tab.lens, lt, dt, litLa_lens la0 hla, distLa_lens la0 hla, fixedLit, fixedDist]
  exact codes_tail L hR hn hp hfin hspec hB (by rw [distLa_size, hla]) hwr (by simp only [lt]; exact hC1)
    (by simp only [dt]; exact .inl hC2) (by simp only [lt]) (by simp only [lt, Tab.root]) (by simp only [dt])
    (by simp only [dt, Tab.droot, (hC2.dist 0).2])
    (by have := hC1.used_le 0; simp only [enoughOf, ↓reduceIte] at this; simp only [dt]; exact this) hf hb hs hc _
    (OutG.imp hT2.2.2.2.2 fun h => ⟨h, by simp only [lt, Tab.words]; exact hW1,
      by simp only [dt, Tab.dwords]; rw [(hC2.dist _).1]; exact hT2.2.2.2.1⟩)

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
    (hs : s + out.size ≤ mx) (hc : CapOk R s Lc) :
    Reaches F («core:deflate/inflate_codes» (seek (setTabs st la wr (Int32.ofNat (rootOf 9 (cntOf la 0 nlen)))
        (Int32.ofNat (litEnd la wl nlen)) dB) data pos' b') input (outWith o bytes (s + out.size)) >>=
        tailOf (Int32.ofNat fin != 0))
      (fun m => m = mem) (fun r mem => match r with
        | .next x' => ∃ n', n' < f + 1 ∧ At data Pi mi Q o base s mx w pre E R n' x' mem
        | .done e z => Done data Pi mi Q o base s mx pre E R (e, z) mem) := by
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
    (by have := hC.used_le 0; simp only [enoughOf, ↓reduceIte] at this; simp only [dt]; exact this) hf hb hs hc _
    (OutG.imp hO fun h => ⟨h, by simp only [lt, Tab.words]; exact hWl, by simp only [dt, Tab.dwords]; exact hWd⟩)

theorem raw_step (L : Loop input data Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) (n : Nat) (x : Output × St × RI) :
    Reaches F (rawBody input x) (At data Pi mi Q o base s mx w pre E R n x) (fun r mem => match r with
      | .next x' => ∃ n', n' < n ∧ At data Pi mi Q o base s mx w pre E R n' x' mem
      | .done e z => Done data Pi mi Q o base s mx pre E R (e, z) mem) := by
  intro mem hA
  obtain ⟨st, pos, b, out, bytes, rfl, hB, hf, hb, hs, hO, hR, hn⟩ := hA
  revert mem
<<<<<<< HEAD
  have hH : ∀ mem, OutG base s pre (blks Pi mi Q) (Holds Pi data 0 data.size) bytes out mem →
      Holds Pi data 0 data.size mem := fun mem ⟨_, _, _, _, _, _, _, _, _, h, _⟩ => h.2.2.2.1
  rw [raw_opens]
  simp only [«core:deflate/open_block», bind_assoc]
||||||| 3ff3fb7d3
  have hH : ∀ mem, OutG base s pre (blks Pi mi Q) (Holds Pi data 0 data.size) bytes out mem →
      Holds Pi data 0 data.size mem := fun mem ⟨_, _, _, _, _, _, _, _, _, h, _⟩ => h.2.2.2.1
  simp only [rawBody]
=======
  have hH : ∀ mem, OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes out mem →
      Holds Pi data 0 data.size mem := fun mem ⟨_, _, _, _, _, _, _, _, _, _, h, _⟩ => h.2.2.2.1
  simp only [rawBody]
>>>>>>> origin/main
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
        simp only [pure_bind, opened, tailOf, seek_moved, seek_codes, hB.hm, hB.hc, codesAt_moved, Bool.not_false,
          ↓reduceIte]
        exact exit_err L _ bytes out _ (hfail _ hspec)
      by_cases h2 : lsb data (q * 8 + 16) 16 ≠ len ^^^ 65535
      · simp only [h1, h2, ne_eq, not_false_eq_true, ↓reduceIte] at hspec ⊢
        simp only [pure_bind, opened, tailOf, seek_moved, seek_codes, hB.hm, hB.hc, codesAt_moved, Bool.not_false,
          ↓reduceIte]
        exact exit_err L _ bytes out _ (hfail _ hspec)
      simp only [h1, h2, ↓reduceIte] at hspec ⊢
      simp (disch := omega) only [pure_bind, opened, seek_end, seek_next, hB.he, i32_sub, gt_iff_lt, i32_lt,
        show (q * 8 + 32 + 0) / 8 = q + 4 by omega]
      by_cases h3 : data.size < q + 4 + len
      · simp only [h3, ↓reduceIte] at hspec
        simp only [show data.size - (q + 4) < len by omega, decide_true, tailOf, seek_moved, seek_codes, hB.hm, hB.hc,
          codesAt_moved, Bool.not_false, ↓reduceIte]
        exact exit_err L _ bytes out _ (hfail _ hspec)
      simp only [h3, ↓reduceIte] at hspec
      simp only [show ¬ data.size - (q + 4) < len by omega, decide_false, Bool.false_eq_true, ↓reduceIte]
      have hsz : (data.extract (q + 4) (q + 4 + len)).size = len := by
        rw [ByteArray.size_extract]; omega
      by_cases hfull : mx < s + out.size + len
      · refine Reaches.bind_yields (stored_full _ input (outWith o bytes (s + out.size)) (s + out.size) mx len F _ rfl
          L.oq.hm hs (by have := L.oq.hmx; omega) (by omega) hfull) (fun _ h => h) ?_
        simp only [tailOf, seek_moved, seek_codes, hB.hm, hB.hc, codesAt_moved, Bool.not_false, ↓reduceIte]
        refine exit_err L _ bytes out _ (errOk_stage hR hn hp ?_)
        show ErrOk (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩) s mx _
        rw [hspec]
        exact ⟨by simp only [ByteArray.size_append, hsz]; omega, rfl⟩
      have c : TranslatedInflateStored.Ctx st input o data Pi mx (Holds Pi data 0 data.size) :=
        ⟨L.hpi, L.hil, hB.he, L.oq.hm, by have := L.oq.hmx; omega, fun _ h => h, L.hPi⟩
      have rm : Room base (min mx Lc) F (blks Pi mi Q) (Holds Pi data 0 data.size) :=
        ⟨Supported.mono (holds_supported Pi mi data L.hdi) (by simp [blks]), L.hmem, L.hF⟩
<<<<<<< HEAD
      have hcap := cap_of (stage_grows hR hn hp hspec) hc
      rw [ByteArray.size_append, hsz] at hcap
      have hq4 : (q * 8 + 32) / 8 = q + 4 := by omega
      refine Reaches.bind (stored_reaches c rm L.oq.hpre (q * 8 + 32) len bytes out g1 (by omega) (by omega) (by omega)
        (Nat.le_min.mpr ⟨by omega, by omega⟩)) ?_
      rw [hq4]
      rintro a mem ⟨bytes', rfl, hO'⟩
      exact ok_tail hR hn hp hfin hspec hB ⟨g1, by omega, by omega, by omega⟩ (by omega)
        (by rw [ByteArray.size_append, hsz]; omega) mem hO'
||||||| 3ff3fb7d3
      by_cases hgood : ∃ pos' out', Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ = .ok () ⟨pos', out'⟩ ∧
          s + out'.size ≤ mx
      · obtain ⟨pos', out', hok, hmx⟩ := hgood
        have hend := stored_end (by omega) hok
        refine Reaches.bind (stored_ok c rm L.oq.hpre w (pos + 3) (b1 - 3) bytes out out' pos' hf3 (by omega) hok hmx
          (Nat.le_min.mpr ⟨hmx, cap_of (stage_grows hR hn hp hok) hc⟩)) ?_
        rintro a mem ⟨bytes', rfl, hO'⟩
        refine (?_ : Reaches F _ (OutG base s pre (blks Pi mi Q) (Holds Pi data 0 data.size) bytes' out') _) mem hO'
        dsimp only
        exact ok_tail hR hn hp hfin hok hB ⟨g1, by omega, hend.2.1, by omega⟩ (by omega) hmx
      · have hbad : ∀ pos' out', Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ = .ok () ⟨pos', out'⟩ →
            mx < s + out'.size := fun pos' out' h => Nat.lt_of_not_le fun hle => hgood ⟨pos', out', h, hle⟩
        have c' : TranslatedInflateStored.Ctx st input (outWith o bytes (s + out.size)) data Pi mx
            (Holds Pi data 0 data.size) := { c with hm := L.oq.hm }
        obtain ⟨e, p', b', hy, he⟩ := stored_err c' w (pos + 3) (b1 - 3) F out hf3 (by omega) rfl hs
          (by have := L.hF; omega) hbad
        refine Reaches.bind_yields hy hH ?_
        dsimp only
        simp only [seek_moved, seek_codes, hB.hm, hB.hc, codesAt_moved, Bool.not_false,
          ↓reduceIte]
        refine exit_err L _ bytes out e (errOk_stage hR hn hp ?_)
        show ErrOk (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩) s mx e
        rcases hst : Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ with ⟨⟨⟩, ⟨p2, o2⟩⟩ | ⟨err, st'⟩
        · refine ⟨hbad _ _ hst, ?_⟩
          rcases he with he | ⟨e', _, he'⟩
          · exact he
          · rw [hst] at he'; cases he'
        · trivial
=======
      by_cases hgood : ∃ pos' out', Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ = .ok () ⟨pos', out'⟩ ∧
          s + out'.size ≤ mx
      · obtain ⟨pos', out', hok, hmx⟩ := hgood
        have hend := stored_end (by omega) hok
        refine Reaches.bind (stored_ok c rm L.oq.hpre w (pos + 3) (b1 - 3) bytes out out' pos' hf3 (by omega) hok hmx
          (Nat.le_min.mpr ⟨hmx, cap_of (stage_grows hR hn hp hok) hc⟩)) ?_
        rintro a mem ⟨bytes', rfl, hO'⟩
        refine (?_ : Reaches F _ (OutG base s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes' out') _) mem hO'
        dsimp only
        exact ok_tail hR hn hp hfin hok hB ⟨g1, by omega, hend.2.1, by omega⟩ (by omega) hmx
      · have hbad : ∀ pos' out', Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ = .ok () ⟨pos', out'⟩ →
            mx < s + out'.size := fun pos' out' h => Nat.lt_of_not_le fun hle => hgood ⟨pos', out', h, hle⟩
        have c' : TranslatedInflateStored.Ctx st input (outWith o bytes (s + out.size)) data Pi mx
            (Holds Pi data 0 data.size) := { c with hm := L.oq.hm }
        obtain ⟨e, p', b', hy, he⟩ := stored_err c' w (pos + 3) (b1 - 3) F out hf3 (by omega) rfl hs
          (by have := L.hF; omega) hbad
        refine Reaches.bind_yields hy hH ?_
        dsimp only
        simp only [seek_moved, seek_codes, hB.hm, hB.hc, codesAt_moved, Bool.not_false,
          ↓reduceIte]
        refine exit_err L _ bytes out e (errOk_stage hR hn hp ?_)
        show ErrOk (Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩) s mx e
        rcases hst : Zlib.stored ⟨data, w⟩ ⟨pos + 3, out⟩ with ⟨⟨⟩, ⟨p2, o2⟩⟩ | ⟨err, st'⟩
        · refine ⟨hbad _ _ hst, ?_⟩
          rcases he with he | ⟨e', _, he'⟩
          · exact he
          · rw [hst] at he'; cases he'
        · trivial
>>>>>>> origin/main
    · simp only [show (Int32.ofNat 1 == 0) = false by decide, show (Int32.ofNat 1 == 1) = true by decide,
        Bool.false_eq_true, ↓reduceIte, bind_assoc]
      show Reaches F («core:deflate/core:deflate/InflateState::load_fixed_tables» (seek st data (pos + 3) (b1 - 3)) >>=
        fun x => «core:deflate/inflate_codes» x.2 input (outWith o bytes (s + out.size)) >>=
          tailOf (Int32.ofNat fin != 0)) _ _
      obtain ⟨la0, hl, hla⟩ := hB.hl
      obtain ⟨wa0, hw, hwa⟩ := hB.hw
      refine Reaches.bind ((fixed_reaches (seek st data (pos + 3) (b1 - 3)) la0 wa0 Q F _ hl hla hw hwa
        (by simp [hB.hc, codesAt]) (by simp [hB.hc, codesAt]) (outG_framed L.oq.hpre L.hdi L.hPQ)
        (by have := L.hF; omega)).mono (fun _ h => tbl_of h) (fun _ _ h => h)) ?_
      rintro ⟨u, st'⟩ mem ⟨wr, hwr, rfl, hC1, hC2, hW1, hT2⟩
      rw [seek_setTabs]
      exact fixed_tail L hR hn hp hfin hB hla hwr hC1 hC2 hW1 hT2 hf3 (by omega) hs hc mem rfl
    · simp only [show (Int32.ofNat 2 == 0) = false by decide, show (Int32.ofNat 2 == 1) = false by decide,
        show (Int32.ofNat 2 == 2) = true by decide, Bool.false_eq_true, ↓reduceIte, bind_assoc]
      obtain ⟨la0, hl, hla⟩ := hB.hl
      obtain ⟨wa0, hw, hwa⟩ := hB.hw
      refine Reaches.bind ((dyn_reaches st data w input Pi Q (pos + 3) (b1 - 3) F out _ la0 wa0 hl hla hw hwa
        (by simp [hB.hc, codesAt]) (by simp [hB.hc, codesAt]) L.hpi hB.he hf3 (by omega)
        (outG_framed L.oq.hpre L.hdi L.hPQ) hH L.hFd).mono (fun _ h => tbl_of h) (fun _ _ h => h)) ?_
      rintro ⟨r, st'⟩ mem hq
      cases r with
      | Ok =>
        obtain ⟨la, wl, wr, nlen, ndist, pos', b', dB, hRs, hf', hb', hla', hwr, rfl, hC, hWl, hO, hD⟩ := hq
        rw [seek_setTabs']
        exact dyn_tail L hR hn hp hfin hB hRs hf' hb' hla' hwr hC hWl hO hD hs hc mem rfl
      | Err e =>
        obtain ⟨hc, hm, hO, e', s', hRs⟩ := hq
        simp only [pure_bind, opened, tailOf, hc, hm, hB.hm, hB.hc, codesAt_moved, Bool.not_false, ↓reduceIte]
        refine exit_err L _ bytes out e (errOk_stage hR hn hp ?_) mem hO
        simp only [blockOf, Dec.bind_run, hRs]; trivial
    · simp only [show (Int32.ofNat 3 == 0) = false by decide, show (Int32.ofNat 3 == 1) = false by decide,
        show (Int32.ofNat 3 == 2) = false by decide, Bool.false_eq_true, ↓reduceIte, pure_bind, opened, tailOf,
        seek_moved, seek_codes, hB.hm, hB.hc, codesAt_moved, Bool.not_false]
      exact exit_err L _ bytes out _ (errOk_stage hR hn hp (by
        rw [show blockOf 3 ⟨data, w⟩ ⟨pos + 3, out⟩ = .error .reservedBlockType ⟨pos + 3, out⟩ from
          Dec.throw_run _ _ _]; trivial))
  · simp only [hp, ↓reduceIte, pure_bind, opened, tailOf, seek_moved, seek_codes, hB.hm, hB.hc, codesAt_moved,
      Bool.not_false]
    obtain ⟨f, rfl⟩ : ∃ f, n = f + 1 := ⟨n - 1, by omega⟩
    obtain ⟨e, _, he⟩ := blocks_short data w pos f out (by omega)
    exact exit_err L _ bytes out _ (by rw [← hR, he]; trivial)

/-- `inflate_raw_ex`'s loop ends where the spec's `blocks` does, or fails
where `ErrOk` allows. -/
theorem loop_runs (L : Loop input data Pi mi Q o base s mx Lc w F pre) (R : Zlib.Result Unit)
    (hc : CapOk R s Lc) (x : Output × St × RI) :
    Reaches F (Wado.loop x (rawBody input)) (At data Pi mi Q o base s mx w pre E R (data.size * 8 + 1) x)
      (Done data Pi mi Q o base s mx pre E R) :=
  loop_measure (rawBody input) (fun n x => At data Pi mi Q o base s mx w pre E R n x) (Done data Pi mi Q o base s mx pre E R) F
    (fun n x => (raw_step L R hc n x).mono (fun _ h => h) (fun r _ h => by cases r <;> exact h)) _ x
    (by have := L.hFd; omega)

end

/-- What `inflate_raw_ex` returns for the spec's run `R` of the blocks from
byte `start`: the bytes it read and the output where the spec ends, within
`max`, and a free block a table block fits in; or an error `ErrOk`
allows. Either way the output and the input stay in blocks of the heap. -/
def RawPost (data : ByteArray) (Pi mi : Nat) (o : Output) (base s mx start : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (R : Zlib.Result Unit) : RI × Output → Mem → Prop
  | (.Ok k, o'), mem => ∃ pos out bytes, R = .ok () ⟨pos, out⟩ ∧ pos ≤ data.size * 8 ∧ s + out.size ≤ mx ∧
      k = Int32.ofNat ((pos + 7) / 8 - start) ∧ o' = outWith o bytes (s + out.size) ∧
      OutG base s pre [(Pi, mi)] E (Holds Pi data 0 data.size) bytes out mem ∧ Spare 5800 mem
  | (.Err e, o'), mem => ErrOk R s mx e ∧ ∃ bytes out, o' = outWith o bytes (s + out.size) ∧
      OutG base s pre [(Pi, mi)] E (Holds Pi data 0 data.size) bytes out mem

theorem newState_seek (data : ByteArray) (start : Nat) (e : Int32) (Q : Nat) :
    TranslatedInflateNew.newState (Int32.ofNat start) e Q =
      seek (TranslatedInflateNew.newState (Int32.ofNat start) e Q) data (start * 8) 0 := by
  simp only [seek, TranslatedInflateNew.newState, lsb, show (start * 8 + 0) / 8 = start by omega]
  rfl

/-- `inflate_raw_ex` decodes the blocks from byte `start` as the spec's
`blocks` does, into an output in a block of the heap, its table block taking
`t` bytes past `base`. -/
theorem raw_runs (input : Input) (data : ByteArray) (Pi mi start : Nat) (o : Output) (bytes : Arr)
    (base t s mx Lc w F B0 : Nat) (pre : ByteArray) (hpi : input.block.ptr = Int32.ofNat Pi)
    (hil : input.len = Int32.ofNat data.size)
    (hdi : data.size ≤ mi) (hPi : Pi + data.size < 2 ^ 32) (hds : data.size < 2 ^ 31) (hst : start ≤ data.size)
    (hlen : o.len = Int32.ofNat s) (hbytes : o.bytes = bytes) (oq : Outq { o with start := o.len } pre s mx w)
    (hsmx : s ≤ mx) (hB0 : bytes.block.bytes = Int32.ofNat B0) (hroom : base + 2 * B0 + 1024 + wide 5800 < 2 ^ 32)
    (hmem : base + wide 5800 + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32) (hF : 2 ^ 27 + 33 < F)
    (hFd : data.size * 8 + 2 ^ 16 < F)
    (hc : CapOk (blocks (data.size * 8 + 1) ⟨data, w⟩ ⟨start * 8, .empty⟩) s Lc) :
<<<<<<< HEAD
    Reaches F («core:deflate/inflate_raw_ex» input (Int32.ofNat start) (Int32.ofNat (data.size - start)) o)
      (OutG base s pre [(Pi, mi)] (Holds Pi data 0 data.size) bytes .empty)
      (RawPost data Pi mi { o with start := o.len } (base + wide 5800) s mx start pre
||||||| 3ff3fb7d3
    Reaches F («core:zlib/inflate_raw_ex» input (Int32.ofNat start) (Int32.ofNat (data.size - start)) o)
      (OutG base s pre [(Pi, mi)] (Holds Pi data 0 data.size) bytes .empty)
      (RawPost data Pi mi { o with start := o.len } (base + wide 5800) s mx start pre
=======
    Reaches F («core:zlib/inflate_raw_ex» input (Int32.ofNat start) (Int32.ofNat (data.size - start)) o)
      (fun m => OutG base s pre [(Pi, mi)] E (Holds Pi data 0 data.size) bytes .empty m ∧ TabRoom t m)
      (RawPost data Pi mi { o with start := o.len } (base + t) s mx start pre E
>>>>>>> origin/main
        (blocks (data.size * 8 + 1) ⟨data, w⟩ ⟨start * 8, .empty⟩)) := by
  rw [raw_eq]
  intro mem ⟨hO, ht⟩
  have htw : t ≤ wide 5800 := by rcases ht with rfl | ⟨rfl, -⟩ <;> simp
  obtain ⟨mem1, Q, hnew, hne, hO1⟩ := OutG.new oq.hpre hO ht (holds_supported Pi mi data hdi) hB0 hroom F hF
    (Int32.ofNat start) (Int32.ofNat start + Int32.ofNat (data.size - start))
  have hN : Reaches F («core:deflate/core:deflate/InflateState::new» (Int32.ofNat start)
      (Int32.ofNat start + Int32.ofNat (data.size - start))) (fun m => m = mem)
      (fun st m => st = TranslatedInflateNew.newState (Int32.ofNat start)
        (Int32.ofNat start + Int32.ofNat (data.size - start)) Q ∧
        OutG (base + t) s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes .empty m) :=
    fun m hm => ⟨_, mem1, hm ▸ hnew, rfl, hO1⟩
  refine (?_ : Reaches F _ (fun m => m = mem) _) mem rfl
  dsimp only
  refine Reaches.bind hN ?_
  rintro st m ⟨rfl, hO2⟩
  have hPQ : Pi ≠ Q := hne (Pi, mi) (List.mem_singleton_self _)
  have L : Loop input data Pi mi Q { o with start := o.len } (base + t) s mx Lc w F pre :=
    ⟨hpi, hil, hdi, hPi, hPQ, oq, Nat.lt_of_le_of_lt (by omega) hmem, hF, hFd⟩
  refine (?_ : Reaches F _ (OutG (base + t) s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes .empty) _) m hO2
  have ho : ({ o with start := o.len } : Output) =
      outWith { o with start := o.len } bytes (s + ByteArray.empty.size) := by
    cases o
    simp only at hlen hbytes
    subst hbytes
    simp only [outWith, hlen, ByteArray.size_empty, Nat.add_zero]
  have hB : Base (TranslatedInflateNew.newState (Int32.ofNat start)
      (Int32.ofNat start + Int32.ofNat (data.size - start)) Q) data Q :=
    ⟨rfl, rfl, by simp only [TranslatedInflateNew.newState]; rw [i32_add, Nat.add_sub_cancel' hst],
      ⟨_, rfl, by simp⟩, ⟨_, rfl, by simp⟩⟩
  refine Reaches.bind ((loop_runs L _ hc _).mono (fun m h => ⟨_, start * 8, 0, .empty, bytes,
    by rw [← ho, ← newState_seek], hB, ⟨hds, by omega, by omega, by omega⟩, by omega,
    by simp only [ByteArray.size_empty]; omega, h, rfl, by omega⟩)
    (fun _ _ h => h)) ?_
  rintro ⟨e, o2, st2, ret⟩ m2 hD
  rcases e with _ | _ | e
  · obtain ⟨rfl, st, pos, b, out, bytes', hR, hs, hB', hf, hb, rfl, rfl, hO'⟩ := hD
    have hpos := (blocks_within (data.size * 8 + 1) ⟨data, w⟩ ⟨start * 8, .empty⟩
      (by unfold left; dsimp only; omega)).2.2 () ⟨pos, out⟩ hR
    dsimp only at hpos
    refine (?_ : Reaches F _ (OutG (base + t) s pre (blks Pi mi Q) E (Holds Pi data 0 data.size) bytes' out) _)
      m2 hO'
    simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte]
    refine Reaches.bind_yields (drop_to_byte_boundary_yields st data pos b F _ hf) (fun _ _ => trivial) ?_
    simp only [seek_moved, seek_codes, hB'.hm, hB'.hc, codesAt_moved, Bool.not_false,
      ↓reduceIte]
    intro m3 hO3
<<<<<<< HEAD
    obtain ⟨r, m4, hr, rfl, hO4⟩ := drop_reaches (base := base + wide 5800) (s := s)
      («core:prelude/option.wado/Result<i32,core:deflate/DeflateError>».Ok
||||||| 3ff3fb7d3
    obtain ⟨r, m4, hr, rfl, hO4⟩ := drop_reaches (base := base + wide 5800) (s := s)
      («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Ok
=======
    obtain ⟨r, m4, hr, rfl, hO4, hsp⟩ := drop_reaches (base := base + t) (s := s)
      («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Ok
>>>>>>> origin/main
        ((seek st data ((pos + 7) / 8 * 8) (b - b % 8)).next - Int32.ofNat start),
        outWith { o with start := o.len } bytes' (s + out.size)) oq.hpre (holds_supported Pi mi data hdi) hPQ m3 hO3
    refine ⟨_, m4, hr, pos, out, bytes', hR, by have := hf.2.2.1; omega, hs, ?_, rfl, hO4, hsp⟩
    simp only [seek, show (pos + 7) / 8 * 8 + (b - b % 8) = (pos + 7) / 8 * 8 by
      rw [Nat.mod_eq_of_lt hb]; omega]
    rw [show (pos + 7) / 8 * 8 / 8 = (pos + 7) / 8 by omega, i32_sub _ _ (by omega)]
  · obtain ⟨e', rfl, herr, bytes', out', rfl, hO'⟩ := hD
    exact ⟨_, m2, rfl, herr, bytes', out', rfl, hO'⟩
  · exact hD.elim

end TranslatedInflateBlocks
