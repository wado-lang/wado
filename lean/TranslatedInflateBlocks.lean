import TranslatedInflateFixed
import TranslatedInflateCodesRun
import TranslatedInflateStored
import TranslatedInflateNew
import Zlib.Fuel

/-!
# `inflate_raw_ex` runs the spec's `blocks`

Each pass of `inflate_raw_ex`'s loop reads a block's header and the block, as a
pass of the spec's `blocks` does. On every error the loop frees the table
block before it leaves.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes

namespace TranslatedInflateBlocks

abbrev RI := «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>»
abbrev St := TranslatedInflateBits.State

set_option linter.unusedVariables false in
/-- A pass of `inflate_raw_ex`'s loop: one block. -/
def rawBody (input : Input) : Output × St × RI → Wado.M (Step (Output × St × RI))
  | (output, state, «$returned») => do
    let mut output := output
    let mut state := state
    let mut «$returned» := «$returned»
    let («$result_1», «$lent_2») ← «core:zlib/core:zlib/InflateState::need_bits» state input (3 : Int32)
    state := «$lent_2»
    match «$result_1» with
    | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok =>
      let «$qm_v$5» : Unit := ()
      let _ := «$qm_v$5»
    | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err («$qm_e$6») =>
      let «$drop_spill_15» : RI := («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err «$qm_e$6»)
      if (!state.«$moved») then
        if (!state.codes.«$moved») then
          if (!state.codes.block.«$moved») then
            let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» state.codes.block)
            pure ()
          state := { state with codes := { state.codes with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») } }
          pure ()
        state := { state with codes := ({ (default : «core:linear/LinearArray<i32>») with «$moved» := true } : «core:linear/LinearArray<i32>») }
        pure ()
      «$returned» := «$drop_spill_15»
      return .done 1 (output, state, «$returned»)
    let («$result_3», «$lent_4») ← «core:zlib/core:zlib/InflateState::take_bits» state (1 : Int32)
    state := «$lent_4»
    let last_block : Bool := («$result_3» != (0 : Int32))
    let («$result_5», «$lent_6») ← «core:zlib/core:zlib/InflateState::take_bits» state (2 : Int32)
    state := «$lent_6»
    let block_type : Int32 := «$result_5»
    if (block_type == (0 : Int32)) then
      let («$result_7», «$lent_8», «$lent_9») ← «core:zlib/inflate_stored» state input output
      state := «$lent_8»
      output := «$lent_9»
      match «$result_7» with
      | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok =>
        let «$qm_v$9» : Unit := ()
        let _ := «$qm_v$9»
      | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err («$qm_e$10») =>
        let «$drop_spill_16» : RI := («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err «$qm_e$10»)
        if (!state.«$moved») then
          if (!state.codes.«$moved») then
            if (!state.codes.block.«$moved») then
              let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» state.codes.block)
              pure ()
            state := { state with codes := { state.codes with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») } }
            pure ()
          state := { state with codes := ({ (default : «core:linear/LinearArray<i32>») with «$moved» := true } : «core:linear/LinearArray<i32>») }
          pure ()
        «$returned» := «$drop_spill_16»
        return .done 1 (output, state, «$returned»)
      pure ()
    else
      if (block_type == (1 : Int32)) then
        let («$result_10», «$lent_11») ← «core:zlib/core:zlib/InflateState::load_fixed_tables» state
        state := «$lent_11»
        pure ()
      else
        if (block_type == (2 : Int32)) then
          let («$result_12», «$lent_13») ← «core:zlib/read_dynamic_tables» state input
          state := «$lent_13»
          match «$result_12» with
          | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok =>
            let «$qm_v$11» : Unit := ()
            let _ := «$qm_v$11»
          | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err («$qm_e$12») =>
            let «$drop_spill_17» : RI := («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err «$qm_e$12»)
            if (!state.«$moved») then
              if (!state.codes.«$moved») then
                if (!state.codes.block.«$moved») then
                  let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» state.codes.block)
                  pure ()
                state := { state with codes := { state.codes with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») } }
                pure ()
              state := { state with codes := ({ (default : «core:linear/LinearArray<i32>») with «$moved» := true } : «core:linear/LinearArray<i32>») }
              pure ()
            «$returned» := «$drop_spill_17»
            return .done 1 (output, state, «$returned»)
          pure ()
        else
          let «$drop_spill_18» : RI := («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err «core:zlib/ZlibError».InvalidDeflateData)
          if (!state.«$moved») then
            if (!state.codes.«$moved») then
              if (!state.codes.block.«$moved») then
                let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» state.codes.block)
                pure ()
              state := { state with codes := { state.codes with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») } }
              pure ()
            state := { state with codes := ({ (default : «core:linear/LinearArray<i32>») with «$moved» := true } : «core:linear/LinearArray<i32>») }
            pure ()
          «$returned» := «$drop_spill_18»
          return .done 1 (output, state, «$returned»)
        pure ()
      let («$result_14», «$lent_15», «$lent_16») ← «core:zlib/inflate_codes» state input output
      state := «$lent_15»
      output := «$lent_16»
      match «$result_14» with
      | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok =>
        let «$qm_v$13» : Unit := ()
        let _ := «$qm_v$13»
      | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err («$qm_e$14») =>
        let «$drop_spill_19» : RI := («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err «$qm_e$14»)
        if (!state.«$moved») then
          if (!state.codes.«$moved») then
            if (!state.codes.block.«$moved») then
              let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» state.codes.block)
              pure ()
            state := { state with codes := { state.codes with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») } }
            pure ()
          state := { state with codes := ({ (default : «core:linear/LinearArray<i32>») with «$moved» := true } : «core:linear/LinearArray<i32>») }
          pure ()
        «$returned» := «$drop_spill_19»
        return .done 1 (output, state, «$returned»)
      pure ()
    if last_block then
      return .done 0 (output, state, «$returned»)
    return .next (output, state, «$returned»)

set_option linter.unusedVariables false in
theorem raw_eq (input : Input) (input_offset input_length : Int32) (output : Output) :
    «core:zlib/inflate_raw_ex» input input_offset input_length output = (do
      let mut output := output
      let mut «$returned» : RI := default
      let mut state : St :=(← «core:zlib/core:zlib/InflateState::new» input_offset (input_offset + input_length))
      output := { output with start := output.len }
      let («$exit_17», «$state_18») ← Wado.loop (output, state, «$returned») (rawBody input)
      (output, state, «$returned») := «$state_18»
      if «$exit_17» == 1 then
        return («$returned», output)
      let («$result_19», «$lent_20») ← «core:zlib/core:zlib/InflateState::drop_to_byte_boundary» state
      state := «$lent_20»
      let «$drop_spill_20» : RI := («core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Ok (state.next - input_offset))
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
  TranslatedInflateOutput TranslatedInflateTableRun TranslatedAllocator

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
  rw [blocks_eq, dec_bind, bit_run data _ (by dsimp only; omega)]
  dsimp only
  rw [dec_bind, bits_run data w 2 _ (by dsimp only; omega)]
  simp [lsb]

theorem blocks_short (data : ByteArray) (w pos f : Nat) (out : ByteArray) (h : data.size * 8 < pos + 3) :
    ∃ e, blocks (f + 1) ⟨data, w⟩ ⟨pos, out⟩ = .error e := by
  rw [blocks_eq, dec_bind]
  by_cases hb : pos / 8 < data.size
  · rw [bit_run data _ hb]
    dsimp only
    rw [dec_bind, bits_trunc data w 2 _ (by dsimp only; omega) (by dsimp only; omega)]
    exact ⟨_, rfl⟩
  · rw [bit_trunc data _ hb]
    exact ⟨_, rfl⟩

theorem codes_left (lit dist : Huffman) : Safe (bitsLeft >>= fun x => codes lit dist (x + 1)) := by
  intro e s
  have : bitsLeft e s = .ok (left e s, s) := by simp only [bitsLeft, bind_run, read_run, get_run]; rfl
  rw [SafeAt, bind_run, this]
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

theorem OutG.imp {base s : Nat} {S : List (Nat × Nat)} {Fr Fr' : Mem → Prop} {bytes : Arr} {out : ByteArray}
    {mem : Mem} (h : OutG base s S Fr bytes out mem) (hF : Fr mem → Fr' mem) : OutG base s S Fr' bytes out mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, ⟨b1, b2, b3, hF0, hA⟩, hH⟩ := h
  exact ⟨P, B, cap, e1, e2, e3, e4, e5, ⟨b1, b2, b3, hF hF0, hA⟩, hH⟩

/-- A write within another block of `S` keeps the output. -/
theorem OutG.touched {base s : Nat} {S : List (Nat × Nat)} {Fr Fr' : Mem → Prop} {bytes : Arr} {out : ByteArray}
    {mem mem' : Mem} {a w q m : Nat} (h : OutG base s S Fr bytes out mem) (ht : Touched a w mem mem')
    (hq : (q, m) ∈ S) (h1 : q ≤ a) (h2 : a + w ≤ q + m) (hF : Fr mem → Fr' mem') :
    OutG base s S Fr' bytes out mem' := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, ⟨b1, b2, b3, hF0, hown, hS, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  have ht' := ht
  obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht'
  obtain ⟨hqm, hqP⟩ := hS _ hq
  have hd : a + w ≤ P + s + 0 ∨ P + s + out.size ≤ a := by
    rcases hown with hPB | ⟨rfl, rfl⟩
    · have := hh.apart hqm hPB hqP; omega
    · omega
  refine ⟨P, B, cap, e1, e2, e3, e4, e5, ⟨by omega, by omega, b3, hF hF0, ?_, fun x hx => t3 ▸ hS x hx, bs, bins,
    fr, k, hh.touched ht hqm h1 h2, hfr, hk⟩, Holds.touched ht hd hH⟩
  unfold Owns; rw [t3]; exact hown

/-- Freeing a block of `S` other than the output's keeps the output. -/
theorem OutG.free {base s : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr} {out : ByteArray}
    {mem : Mem} {q m : Nat} (h : OutG base s ((q, m) :: S) Fr bytes out mem) (hFr : Supported Fr S)
    (hqS : ∀ x ∈ S, x.1 ≠ q) (F : Nat) (os al : Int32) :
    ∃ mem', Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat q) os al 0 mem F = .ok (0, mem') ∧
      OutG base s S Fr bytes out mem' := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, ⟨b1, b2, b3, hF0, hown, hS, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  obtain ⟨hqm, hqP⟩ := hS _ (List.mem_cons_self ..)
  obtain ⟨mem', bs', bins', hr, hh', hbl, hsz, -, -, -, hko⟩ := realloc_free_ok mem F q m hh hqm os al
  have hw := hh.hwsz
  have hw' := hh'.hwsz
  have hin : ∀ x ∈ mem.blocks, x.1 ≠ q → x ∈ mem'.blocks := fun x hx hne => by
    rw [hbl, List.mem_filter]; exact ⟨hx, by simpa using hne⟩
  refine ⟨mem', hr, P, B, cap, e1, e2, e3, e4, e5, ⟨by omega, by omega, b3, hFr mem mem' hF0 (by omega)
    fun x hx j hj1 hj2 => hko x.1 x.2 (hS x (List.mem_cons_of_mem _ hx)).1 (hqS x hx) j hj1 hj2, ?_,
    fun x hx => ⟨hin x (hS x (List.mem_cons_of_mem _ hx)).1 (hqS x hx), (hS x (List.mem_cons_of_mem _ hx)).2⟩,
    bs', bins', fr, k, hh', hfr, hk⟩, ?_⟩
  · rcases hown with hPB | hPB
    · exact .inl (hin _ hPB (Ne.symm hqP))
    · exact .inr hPB
  · obtain ⟨g1, g2, g3⟩ := hH
    refine ⟨by omega, g2, fun j hj1 hj2 => ?_⟩
    rcases hown with hPB | ⟨rfl, rfl⟩
    · have hj := hko P B hPB (Ne.symm hqP) (P + s + j) (by omega) (by omega)
      rw [hj.1, hj.2]
      exact g3 j hj1 hj2
    · omega

end TranslatedInflateBlocks
