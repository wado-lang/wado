import TranslatedInflateGrow
import TranslatedStep

/-!
# `inflate_stored`, as `wado lean` translates it, is the spec's `stored`

From a bit buffer of under 40 bits, with the output in a block of the heap that
`reserve` may move.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateOutput TranslatedInflateReserve TranslatedInflateGrow
  TranslatedStep

namespace TranslatedInflateStored

/-! ## The spec -/

/-- A stored block from `pos`: LEN and NLEN from the next byte boundary `p`,
then LEN bytes from byte `p / 8 + 4`. A failure keeps the output. -/
theorem stored_spec (data : ByteArray) (w pos : Nat) (out : ByteArray) (hpos : pos ≤ data.size * 8) :
    Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ =
      if data.size * 8 < (pos + 7) / 8 * 8 + 32 then .error .truncated ⟨data.size * 8 + 1, out⟩
      else if lsb data ((pos + 7) / 8 * 8 + 16) 16 ≠ lsb data ((pos + 7) / 8 * 8) 16 ^^^ 0xFFFF then
        .error .storedLengthMismatch ⟨(pos + 7) / 8 * 8 + 32, out⟩
      else if data.size < (pos + 7) / 8 + 4 + lsb data ((pos + 7) / 8 * 8) 16 then
        .error .truncated ⟨(pos + 7) / 8 * 8 + 32, out⟩
      else .ok () ⟨(pos + 7) / 8 * 8 + 32 + lsb data ((pos + 7) / 8 * 8) 16 * 8,
        out ++ data.extract ((pos + 7) / 8 + 4) ((pos + 7) / 8 + 4 + lsb data ((pos + 7) / 8 * 8) 16)⟩ := by
  unfold Zlib.stored
  simp only [Dec.bind_run, Dec.modify_run]
  by_cases h1 : data.size * 8 < (pos + 7) / 8 * 8 + 16
  · rw [bits_trunc data w 16 _ (by dsimp only; omega) (by dsimp only; omega)]
    simp only [show data.size * 8 < (pos + 7) / 8 * 8 + 32 by omega, ↓reduceIte]
  · rw [bits_run data w 16 _ (by dsimp only; omega)]
    dsimp only
    by_cases h2 : data.size * 8 < (pos + 7) / 8 * 8 + 16 + 16
    · rw [bits_trunc data w 16 _ (by dsimp only; omega) (by dsimp only; omega)]
      simp only [show data.size * 8 < (pos + 7) / 8 * 8 + 32 by omega, ↓reduceIte]
    · rw [bits_run data w 16 _ (by dsimp only; omega)]
      simp only [show ¬ data.size * 8 < (pos + 7) / 8 * 8 + 32 by omega, ↓reduceIte]
      have e1 : ((pos + 7) / 8 * 8 + 16 + 16) / 8 = (pos + 7) / 8 + 4 := by omega
      have e2 : (pos + 7) / 8 * 8 + 16 + 16 = (pos + 7) / 8 * 8 + 32 := by omega
      by_cases h3 : lsb data ((pos + 7) / 8 * 8 + 16) 16 ≠ lsb data ((pos + 7) / 8 * 8) 16 ^^^ 65535
      · simp [h3, e2]
      · by_cases h4 : data.size < (pos + 7) / 8 + 4 + lsb data ((pos + 7) / 8 * 8) 16
        · simp [h3, h4, e1, e2]
        · simp [h3, h4, e1, e2]

/-! ## The translation -/

/-- LEN against NLEN, both 16 bits, as the translation compares them. -/
theorem nlen_ne (a b : Nat) (ha : a < 2 ^ 16) (hb : b < 2 ^ 16) :
    (Int32.ofNat a != (Int32.ofNat b ^^^ Int32.ofNat 65535)) = decide (b ≠ a ^^^ 65535) := by
  have hx : b ^^^ 65535 < 2 ^ 16 := Nat.xor_lt_two_pow hb (by decide)
  rw [i32_xor b 65535 (by omega) (by decide), bne, i32_beq a _ (by omega) (by omega)]
  have : a = b ^^^ 65535 ↔ b = a ^^^ 65535 := by
    constructor <;> intro h <;> subst h <;> rw [Nat.xor_assoc, Nat.xor_self, Nat.xor_zero]
  by_cases h : b = a ^^^ 65535 <;> simp [h, this, Nat.xor_assoc]

theorem append_get! (a b : ByteArray) (k : Nat) (hk : k < a.size + b.size) :
    (a ++ b)[k]! = if k < a.size then a[k]! else b[k - a.size]! := by
  rw [getElem!_pos _ k (by rw [ByteArray.size_append]; exact hk)]
  split
  · rename_i h; rw [ByteArray.getElem_append_left h, getElem!_pos a k h]
  · rename_i h; rw [ByteArray.getElem_append_right (by omega), getElem!_pos b _ (by omega)]

/-- Bytes written past the output extend it. -/
theorem Outs.append {P cap s : Nat} {out ext : ByteArray} {Fr : Mem → Prop} {mem mem' : Mem}
    (hFr : BlkFramed P s cap Fr) (h : Outs P cap s out Fr mem)
    (ht : Touched (P + (s + out.size)) ext.size mem mem') (hroom : s + out.size + ext.size ≤ cap)
    (hx : Holds (P + (s + out.size)) ext 0 ext.size mem') : Outs P cap s (out ++ ext) Fr mem' := by
  obtain ⟨⟨b1, b2, b3, hf⟩, h1, h2, h3⟩ := h
  obtain ⟨t1, t2, -, -, -, tj⟩ := id ht
  obtain ⟨x1, x2, x3⟩ := hx
  refine ⟨⟨by omega, by omega, b3, hFr _ _ _ _ (by omega) (by omega) ht hf⟩, ?_, ?_, fun k _ hk => ?_⟩
  · rw [ByteArray.size_append]; omega
  · rw [ByteArray.size_append]; omega
  · rw [ByteArray.size_append] at hk
    rw [append_get! out ext k hk]
    split
    · rename_i hlt
      rw [(tj (P + s + k) (by omega)).1, (tj (P + s + k) (by omega)).2]
      exact h3 k (Nat.zero_le _) hlt
    · have := x3 (k - out.size) (Nat.zero_le _) (by omega)
      rw [show P + (s + out.size) + (k - out.size) = P + s + k by omega] at this
      exact this

/-- Where the input is in memory, what frames it, and the output's `max`. -/
structure Ctx (st : TranslatedInflateBits.State) (input : Input) (o : «core:deflate/Output»)
    (data : ByteArray) (Pi mx : Nat) (Fr : Mem → Prop) : Prop where
  hpi : input.block.ptr = Int32.ofNat Pi
  hil : input.len = Int32.ofNat data.size
  he : st.«end» = Int32.ofNat data.size
  hm : o.max = Int32.ofNat mx
  hmx : mx < 2 ^ 31
  hFi : ∀ mem, Fr mem → Holds Pi data 0 data.size mem
  hPi : Pi + data.size < 2 ^ 32

<<<<<<< HEAD
/-- `stored_length` from `pos` reads LEN from the next byte boundary, where the
input has it and NLEN, and NLEN is its complement. -/
theorem length_yields {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi : Nat}
    (hpi : input.block.ptr = Int32.ofNat Pi) (he : st.«end» = Int32.ofNat data.size) (pos b F : Nat)
    (hf : Fits data pos b) (hb : b < 40) (hF : 8 < F) :
    Yields F («core:deflate/stored_length» (seek st data pos b) input)
      (if data.size * 8 < (pos + 7) / 8 * 8 + 32 then
        (.Err .TruncatedDeflateData, seek st data ((pos + 7) / 8 * 8) (data.size * 8 - (pos + 7) / 8 * 8))
      else if lsb data ((pos + 7) / 8 * 8 + 16) 16 ≠ lsb data ((pos + 7) / 8 * 8) 16 ^^^ 65535 then
        (.Err .InvalidDeflateData, seek st data ((pos + 7) / 8 * 8 + 32) 0)
      else (.Ok (Int32.ofNat (lsb data ((pos + 7) / 8 * 8) 16)), seek st data ((pos + 7) / 8 * 8 + 32) 0))
      (Holds Pi data 0 data.size) := by
||||||| 3ff3fb7d3
theorem stored_ok {st : TranslatedInflateBits.State} {input : Input} {o : «core:zlib/Output»} {data : ByteArray}
    {Pi base s mx M F : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop}
    (c : Ctx st input o data Pi mx Fr) (rm : Room base M F S Fr) (hpre : pre.size ≤ s) (w pos b : Nat) (bytes : Arr) (out out' : ByteArray) (pos' : Nat)
    (hf : Fits data pos b) (hb : b < 40)
    (hok : Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos', out'⟩) (hmx : s + out'.size ≤ mx)
    (hM : s + out'.size ≤ M) :
    Reaches F («core:zlib/inflate_stored» (seek st data pos b) input (outWith o bytes (s + out.size)))
      (OutG base s pre S Fr bytes out)
      (fun r mem => ∃ bytes', r = (.Ok, seek st data pos' 0, outWith o bytes' (s + out'.size)) ∧
        OutG base s pre S Fr bytes' out' mem) := by
  have hF := rm.hF
=======
theorem stored_ok {st : TranslatedInflateBits.State} {input : Input} {o : «core:zlib/Output»} {data : ByteArray}
    {Pi base s mx M F : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop}
    (c : Ctx st input o data Pi mx Fr) (rm : Room base M F S Fr) (hpre : pre.size ≤ s) (w pos b : Nat) (bytes : Arr) (out out' : ByteArray) (pos' : Nat)
    (hf : Fits data pos b) (hb : b < 40)
    (hok : Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos', out'⟩) (hmx : s + out'.size ≤ mx)
    (hM : s + out'.size ≤ M) :
    Reaches F («core:zlib/inflate_stored» (seek st data pos b) input (outWith o bytes (s + out.size)))
      (OutG base s pre S E Fr bytes out)
      (fun r mem => ∃ bytes', r = (.Ok, seek st data pos' 0, outWith o bytes' (s + out'.size)) ∧
        OutG base s pre S E Fr bytes' out' mem) := by
  have hF := rm.hF
>>>>>>> origin/main
  obtain ⟨hs31, ha, hw, hb64⟩ := hf
  simp only [«core:deflate/stored_length»]
  refine Yields.bind (drop_to_byte_boundary_yields st data pos b F _ ⟨hs31, ha, hw, hb64⟩) ?_
  obtain ⟨p, hp⟩ : ∃ p, p = (pos + 7) / 8 * 8 := ⟨_, rfl⟩
<<<<<<< HEAD
||||||| 3ff3fb7d3
  obtain ⟨L, hL⟩ : ∃ L, L = lsb data p 16 := ⟨_, rfl⟩
  rw [← hp, ← hL, show (pos + 7) / 8 = p / 8 by omega] at hok
  split at hok
  · cases hok
  split at hok
  · cases hok
  split at hok
  · cases hok
  rename_i h1 h2 h3
  simp only [EStateM.Result.ok.injEq, Zlib.State.mk.injEq, true_and] at hok
  obtain ⟨rfl, rfl⟩ := hok
  have hL16 : L < 2 ^ 16 := hL ▸ lsb_lt data p 16
  have hsz : (data.extract (p / 8 + 4) (p / 8 + 4 + L)).size = L := by
    rw [ByteArray.size_extract]; omega
  rw [ByteArray.size_append, hsz] at hmx hM ⊢
  have hfit : Fits data p (b - b % 8) := ⟨hs31, by omega, by omega, by omega⟩
  have hH : ∀ mem, OutG base s pre S Fr bytes out mem → Holds Pi data 0 data.size mem :=
    fun mem ⟨_, _, _, _, _, _, _, _, _, h, _⟩ => c.hFi mem h.2.2.2.1
  simp only [«core:zlib/inflate_stored»]
  refine Reaches.bind_yields (drop_to_byte_boundary_yields st data pos b F _ ⟨hs31, ha, hw, hb64⟩) hH ?_
=======
  obtain ⟨L, hL⟩ : ∃ L, L = lsb data p 16 := ⟨_, rfl⟩
  rw [← hp, ← hL, show (pos + 7) / 8 = p / 8 by omega] at hok
  split at hok
  · cases hok
  split at hok
  · cases hok
  split at hok
  · cases hok
  rename_i h1 h2 h3
  simp only [EStateM.Result.ok.injEq, Zlib.State.mk.injEq, true_and] at hok
  obtain ⟨rfl, rfl⟩ := hok
  have hL16 : L < 2 ^ 16 := hL ▸ lsb_lt data p 16
  have hsz : (data.extract (p / 8 + 4) (p / 8 + 4 + L)).size = L := by
    rw [ByteArray.size_extract]; omega
  rw [ByteArray.size_append, hsz] at hmx hM ⊢
  have hfit : Fits data p (b - b % 8) := ⟨hs31, by omega, by omega, by omega⟩
  have hH : ∀ mem, OutG base s pre S E Fr bytes out mem → Holds Pi data 0 data.size mem :=
    fun mem ⟨_, _, _, _, _, _, _, _, _, _, h, _⟩ => c.hFi mem h.2.2.2.1
  simp only [«core:zlib/inflate_stored»]
  refine Reaches.bind_yields (drop_to_byte_boundary_yields st data pos b F _ ⟨hs31, ha, hw, hb64⟩) hH ?_
>>>>>>> origin/main
  rw [← hp]
  have hfit : Fits data p (b - b % 8) := ⟨hs31, by omega, by omega, by omega⟩
  refine Yields.bind (need_bits_checked_yields st data input Pi p _ 32 F hpi hfit he (by decide) hF) ?_
  by_cases h1 : data.size * 8 < p + 32
  · simp only [show ¬ p + 32 ≤ data.size * 8 by omega, h1, ↓reduceIte]
    exact Yields.pure _ _ _
  simp only [show p + 32 ≤ data.size * 8 by omega, h1, ↓reduceIte,
    show b - b % 8 + 8 * ((32 - (b - b % 8) + 7) / 8) = 32 by omega, i32_lit]
  refine Yields.bind (take_bits_yields st data p 32 16 F _ ⟨hs31, by omega, by omega, by omega⟩ (by omega)
    (by omega)) ?_
  refine Yields.bind (take_bits_yields st data (p + 16) 16 16 F _
    ⟨hs31, by omega, by omega, by omega⟩ (by omega) (by omega)) ?_
  simp (disch := omega) only [seek_bits, i32_beq, show 16 - 16 = 0 from rfl, decide_true, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte, nlen_ne _ _ (lsb_lt data p 16) (lsb_lt data (p + 16) 16),
    show p + 16 + 16 = p + 32 by omega]
  by_cases h2 : lsb data (p + 16) 16 ≠ lsb data p 16 ^^^ 65535
  · simp only [h2, ne_eq, not_false_eq_true, decide_true, ↓reduceIte]
    exact Yields.pure _ _ _
  · simp only [h2, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact Yields.pure _ _ _

/-- `inflate_stored` appends the `L` input bytes from a byte boundary `p`,
where the input has them and they fit in `max`. -/
theorem stored_reaches {st : TranslatedInflateBits.State} {input : Input} {o : «core:deflate/Output»}
    {data : ByteArray} {Pi base s mx M F : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop}
    (c : Ctx st input o data Pi mx Fr) (rm : Room base M F S Fr) (hpre : pre.size ≤ s) (p L : Nat) (bytes : Arr)
    (out : ByteArray) (hs31 : data.size < 2 ^ 31) (hp : p % 8 = 0) (hL : p / 8 + L ≤ data.size)
    (hmx : s + out.size + L ≤ mx) (hM : s + out.size + L ≤ M) :
    Reaches F («core:deflate/inflate_stored» (seek st data p 0) input (outWith o bytes (s + out.size)) (Int32.ofNat L))
      (OutG base s pre S Fr bytes out)
      (fun r mem => ∃ bytes', r = (.Ok, seek st data (p + L * 8) 0,
          outWith o bytes' (s + (out ++ data.extract (p / 8) (p / 8 + L)).size)) ∧
        OutG base s pre S Fr bytes' (out ++ data.extract (p / 8) (p / 8 + L)) mem) := by
  have hF := rm.hF
  have hmx31 := c.hmx
  have hsz : (data.extract (p / 8) (p / 8 + L)).size = L := by
    rw [ByteArray.size_extract]; omega
  rw [ByteArray.size_append, hsz]
  have hm : (outWith o bytes (s + out.size)).max = Int32.ofNat mx := c.hm
  have hl : (outWith o bytes (s + out.size)).len = Int32.ofNat (s + out.size) := rfl
  simp (disch := omega) only [«core:deflate/inflate_stored», hm, hl, i32_sub, gt_iff_lt, i32_lt,
    show ¬ mx - (s + out.size) < L by omega, decide_false, Bool.false_eq_true, ↓reduceIte, seek_next, Nat.add_zero]
  have hm0 : base + 8 * (M + 273) + 1024 < 2 ^ 32 := rm.hmem
  refine Reaches.bind (reserve_reaches o bytes base s L F pre S Fr out rm.hFr hpre (by omega) hF) ?_
  rintro r mem ⟨bytes', P, B, cap, rfl, hb', hc, hroom, hcB, hB31, hB4, hmv, hO⟩
  have hP : P + B < 2 ^ 32 := by
    obtain ⟨⟨-, -, -, -, -, hown, -, -, bs, bins, fr, k, hh, -⟩, -⟩ := hO
    exact (hown.bound hh).2
  revert mem
  show Reaches F _ (Outs P cap s out (Around base S E Fr pre P B)) _
  simp (disch := omega) only [outWith, «core:linear/core:linear/LinearArray<u8>::copy_from»,
    «core:linear/core:linear/LinearArray<u8>::len», c.hil, i32_le, i32_lit, Nat.zero_le, decide_true, Bool.not_true,
    Bool.true_and, hc, i32_sub, show s + out.size ≤ cap - L by omega, show p / 8 ≤ data.size - L by omega, pure_bind,
    «core:linear/core:linear/LinearArray<u8>::copy_from$unchecked», hb', c.hpi, i32_add, bind_assoc,
    Bool.false_eq_true, ↓reduceIte]
<<<<<<< HEAD
  refine Reaches.bind_runs (copy_runs (P + (s + out.size)) Pi (p / 8) L F data
    (Outs P cap s out (Around base S Fr pre P B))
||||||| 3ff3fb7d3
  refine Reaches.bind_runs (copy_runs (P + (s + out.size)) Pi (p / 8 + 4) L F data
    (Outs P cap s out (Around base S Fr pre P B))
=======
  refine Reaches.bind_runs (copy_runs (P + (s + out.size)) Pi (p / 8 + 4) L F data
    (Outs P cap s out (Around base S E Fr pre P B))
>>>>>>> origin/main
    (fun mem h => ⟨c.hFi mem h.1.2.2.2.1, by have := h.1.1; omega, by have := h.1.2.1; omega⟩)
    (by omega) c.hPi (by omega)) ?_
  refine Reaches.of_runs (Runs.pure _ _ _) fun mem ⟨mem0, hm0, ht, hx⟩ => ⟨bytes', ?_, P, B, cap, hb', hc,
<<<<<<< HEAD
    by rw [ByteArray.size_append]; omega, hcB, hB31, by rw [ByteArray.size_append, hsz]; omega,
    Outs.append (BlkFramed.mono (Around.framed rm.hFr hcB) hpre) hm0 (by rw [hsz]; exact ht) (by omega)
      (by rw [hsz]; exact hx)⟩
  simp only [seek, lsb, Nat.add_assoc, Nat.add_zero, show (p + L * 8) / 8 = p / 8 + L by omega]
||||||| 3ff3fb7d3
    by rw [ByteArray.size_append]; omega,
    hcB, hB31, by rw [ByteArray.size_append, hsz]; omega, Outs.append (BlkFramed.mono (Around.framed rm.hFr hcB) hpre) hm0 (by rw [hsz]; exact ht) (by omega) (by rw [hsz]; exact hx)⟩
  simp only [seek, lsb, c.he, c.hm, Nat.add_assoc, Nat.add_zero, show (p + (32 + L * 8)) / 8 = p / 8 + (4 + L) by omega]
=======
    by rw [ByteArray.size_append]; omega,
    hcB, hB31, by rw [ByteArray.size_append, hsz]; omega, hmv, Outs.append (BlkFramed.mono (Around.framed rm.hFr hcB) hpre) hm0 (by rw [hsz]; exact ht) (by omega) (by rw [hsz]; exact hx)⟩
  simp only [seek, lsb, c.he, c.hm, Nat.add_assoc, Nat.add_zero, show (p + (32 + L * 8)) / 8 = p / 8 + (4 + L) by omega]
>>>>>>> origin/main

/-- `inflate_stored` writes nothing where its bytes would pass `max`. -/
theorem stored_full (st : TranslatedInflateBits.State) (input : Input) (o : «core:deflate/Output») (n mx L F : Nat)
    (H : Mem → Prop) (hl : o.len = Int32.ofNat n) (hm : o.max = Int32.ofNat mx) (hn : n ≤ mx) (hmx : mx < 2 ^ 31)
    (hL : L < 2 ^ 31) (hfull : mx < n + L) :
    Yields F («core:deflate/inflate_stored» st input o (Int32.ofNat L)) (.Err .OutputExceedsMax, st, o) H := by
  simp (disch := omega) only [«core:deflate/inflate_stored», hm, hl, i32_sub, gt_iff_lt, i32_lt,
    show mx - n < L by omega, decide_true, ↓reduceIte]
  exact Yields.pure _ _ _

end TranslatedInflateStored
