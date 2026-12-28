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
then LEN bytes from byte `p / 8 + 4`. A failure keeps the output, and past a
good NLEN the input's bytes of the block. -/
theorem stored_spec (data : ByteArray) (w pos : Nat) (out : ByteArray) (hpos : pos ≤ data.size * 8) :
    Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ =
      if data.size * 8 < (pos + 7) / 8 * 8 + 32 then .error .truncated ⟨data.size * 8 + 1, out⟩
      else if lsb data ((pos + 7) / 8 * 8 + 16) 16 ≠ lsb data ((pos + 7) / 8 * 8) 16 ^^^ 0xFFFF then
        .error .storedLengthMismatch ⟨(pos + 7) / 8 * 8 + 32, out⟩
      else if data.size < (pos + 7) / 8 + 4 + lsb data ((pos + 7) / 8 * 8) 16 then
        .error .truncated ⟨data.size * 8, out ++ data.extract ((pos + 7) / 8 + 4) data.size⟩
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

/-- `stored_length` on a piece of the input from byte `a`, from `pos`, reads
LEN from the next byte boundary, where the input has it and NLEN, and NLEN is
its complement. -/
theorem length_in_returns {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi a : Nat}
    (hpi : input.block.ptr = Int32.ofNat Pi) (he : st.«end» = Int32.ofNat (data.size - a)) (pos b F : Nat)
    (hlo : 8 * a ≤ pos + b) (hf : FitsIn data a pos b) (hb : b < 40) (hF : 8 < F) :
    Returns F («core:deflate/stored_length» (seekIn st data a pos b) input)
      (if data.size * 8 < (pos + 7) / 8 * 8 + 32 then
        (.Err .TruncatedDeflateData, seekIn st data a ((pos + 7) / 8 * 8) (data.size * 8 - (pos + 7) / 8 * 8))
      else if lsb data ((pos + 7) / 8 * 8 + 16) 16 ≠ lsb data ((pos + 7) / 8 * 8) 16 ^^^ 65535 then
        (.Err .InvalidDeflateData, seekIn st data a ((pos + 7) / 8 * 8 + 32) 0)
      else (.Ok (Int32.ofNat (lsb data ((pos + 7) / 8 * 8) 16)), seekIn st data a ((pos + 7) / 8 * 8 + 32) 0))
      (Holds Pi (data.extract a data.size) 0 (data.extract a data.size).size) := by
  obtain ⟨hs31, ha, hw, hb64⟩ := hf
  simp only [«core:deflate/stored_length»]
  refine Returns.bind (drop_to_byte_boundary_in_returns st data a pos b F _ ⟨hs31, ha, hw, hb64⟩) ?_
  obtain ⟨p, hp⟩ : ∃ p, p = (pos + 7) / 8 * 8 := ⟨_, rfl⟩
  rw [← hp]
  refine Returns.bind (need_bits_checked_in_returns st data input Pi a data.size p _ 32 F hpi (Nat.le_refl _) hs31
    (by omega) (by omega) (by omega) (by omega) he (by decide) hF) ?_
  by_cases h1 : data.size * 8 < p + 32
  · simp only [show ¬ p + 32 ≤ data.size * 8 by omega, h1, ↓reduceIte]
    exact Returns.pure _ _ _
  simp only [show p + 32 ≤ data.size * 8 by omega, h1, ↓reduceIte,
    show b - b % 8 + 8 * ((32 - (b - b % 8) + 7) / 8) = 32 by omega, i32_lit]
  refine Returns.bind (take_bits_in_returns st data a p 32 16 F _ ⟨hs31, by omega, by omega, by omega⟩ (by omega)
    (by omega)) ?_
  refine Returns.bind (take_bits_in_returns st data a (p + 16) 16 16 F _
    ⟨hs31, by omega, by omega, by omega⟩ (by omega) (by omega)) ?_
  simp (disch := omega) only [seekIn_bits, i32_beq, show 16 - 16 = 0 from rfl, decide_true, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte, nlen_ne _ _ (lsb_lt data p 16) (lsb_lt data (p + 16) 16),
    show p + 16 + 16 = p + 32 by omega]
  by_cases h2 : lsb data (p + 16) 16 ≠ lsb data p 16 ^^^ 65535
  · simp only [h2, ne_eq, not_false_eq_true, decide_true, ↓reduceIte]
    exact Returns.pure _ _ _
  · simp only [h2, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact Returns.pure _ _ _

theorem length_returns {st : TranslatedInflateBits.State} {input : Input} {data : ByteArray} {Pi : Nat}
    (hpi : input.block.ptr = Int32.ofNat Pi) (he : st.«end» = Int32.ofNat data.size) (pos b F : Nat)
    (hf : Fits data pos b) (hb : b < 40) (hF : 8 < F) :
    Returns F («core:deflate/stored_length» (seek st data pos b) input)
      (if data.size * 8 < (pos + 7) / 8 * 8 + 32 then
        (.Err .TruncatedDeflateData, seek st data ((pos + 7) / 8 * 8) (data.size * 8 - (pos + 7) / 8 * 8))
      else if lsb data ((pos + 7) / 8 * 8 + 16) 16 ≠ lsb data ((pos + 7) / 8 * 8) 16 ^^^ 65535 then
        (.Err .InvalidDeflateData, seek st data ((pos + 7) / 8 * 8 + 32) 0)
      else (.Ok (Int32.ofNat (lsb data ((pos + 7) / 8 * 8) 16)), seek st data ((pos + 7) / 8 * 8 + 32) 0))
      (Holds Pi data 0 data.size) := by
  have h := length_in_returns (a := 0) hpi (by rw [he, Nat.sub_zero]) pos b F (by omega) hf hb hF
  simp only [seekIn_zero, ByteArray.extract_zero_size] at h
  exact h

/-- `inflate_stored` on a piece of the input from byte `a`, the input `c`
frames, appends the `L` input bytes from a byte boundary `p`, where the input
has them and they fit in `max`. -/
theorem stored_in_reaches {st : TranslatedInflateBits.State} {input : Input} {o : «core:deflate/Output»}
    {data : ByteArray} {Pi a base s mx M F : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop}
    (c : Ctx st input o (data.extract a data.size) Pi mx Fr) (rm : Room base M F S Fr) (hpre : pre.size ≤ s)
    (p L : Nat) (bytes : Arr) (out : ByteArray) (hs31 : data.size - a < 2 ^ 31) (hp : p % 8 = 0) (hlo : 8 * a ≤ p)
    (hL : p / 8 + L ≤ data.size) (hmx : s + out.size + L ≤ mx) (hM : s + out.size + L ≤ M) :
    Reaches F («core:deflate/inflate_stored» (seekIn st data a p 0) input (outWith o bytes (s + out.size))
        (Int32.ofNat L))
      (OutG base s pre S E Fr bytes out)
      (fun r mem => ∃ bytes', r = (.Ok, seekIn st data a (p + L * 8) 0,
          outWith o bytes' (s + (out ++ data.extract (p / 8) (p / 8 + L)).size)) ∧
        OutG base s pre S E Fr bytes' (out ++ data.extract (p / 8) (p / 8 + L)) mem) := by
  have hF := rm.hF
  have hmx31 := c.hmx
  have hpc : (data.extract a data.size).size = data.size - a := by simp
  have hpiece : (data.extract a data.size).extract (p / 8 - a) (p / 8 - a + L) = data.extract (p / 8) (p / 8 + L) := by
    rw [ByteArray.extract_extract]; congr 1 <;> omega
  have hsz : (data.extract (p / 8) (p / 8 + L)).size = L := by
    rw [ByteArray.size_extract]; omega
  rw [ByteArray.size_append, hsz]
  have hm : (outWith o bytes (s + out.size)).max = Int32.ofNat mx := c.hm
  have hl : (outWith o bytes (s + out.size)).len = Int32.ofNat (s + out.size) := rfl
  simp (disch := omega) only [«core:deflate/inflate_stored», hm, hl, i32_sub, gt_iff_lt, i32_lt,
    show ¬ mx - (s + out.size) < L by omega, decide_false, Bool.false_eq_true, ↓reduceIte, seekIn_next, Nat.add_zero]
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
    Bool.true_and, hc, i32_sub, show s + out.size ≤ cap - L by omega,
    show p / 8 - a ≤ (data.extract a data.size).size - L by omega, pure_bind,
    «core:linear/core:linear/LinearArray<u8>::copy_from$unchecked», hb', c.hpi, i32_add, bind_assoc,
    Bool.false_eq_true, ↓reduceIte]
  refine Reaches.bind_runs (copy_runs (P + (s + out.size)) Pi (p / 8 - a) L F (data.extract a data.size)
    (Outs P cap s out (Around base S E Fr pre P B))
    (fun mem h => ⟨c.hFi mem h.1.2.2.2.1, by have := h.1.1; omega, by have := h.1.2.1; omega⟩)
    (by omega) c.hPi (by omega)) ?_
  rw [hpiece]
  refine Reaches.of_runs (Runs.pure _ _ _) fun mem ⟨mem0, hm0, ht, hx⟩ => ⟨bytes', ?_, P, B, cap, hb', hc,
    by rw [ByteArray.size_append]; omega, hcB, hB31, by rw [ByteArray.size_append, hsz]; omega, hmv,
    Outs.append (BlkFramed.mono (Around.framed rm.hFr hcB) hpre) hm0 (by rw [hsz]; exact ht) (by omega)
      (by rw [hsz]; exact hx)⟩
  simp only [seekIn, seek, lsb, Nat.add_assoc, Nat.add_zero, show (p + L * 8) / 8 - a = p / 8 - a + L by omega]

theorem stored_reaches {st : TranslatedInflateBits.State} {input : Input} {o : «core:deflate/Output»}
    {data : ByteArray} {Pi base s mx M F : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop}
    (c : Ctx st input o data Pi mx Fr) (rm : Room base M F S Fr) (hpre : pre.size ≤ s) (p L : Nat) (bytes : Arr)
    (out : ByteArray) (hs31 : data.size < 2 ^ 31) (hp : p % 8 = 0) (hL : p / 8 + L ≤ data.size)
    (hmx : s + out.size + L ≤ mx) (hM : s + out.size + L ≤ M) :
    Reaches F («core:deflate/inflate_stored» (seek st data p 0) input (outWith o bytes (s + out.size)) (Int32.ofNat L))
      (OutG base s pre S E Fr bytes out)
      (fun r mem => ∃ bytes', r = (.Ok, seek st data (p + L * 8) 0,
          outWith o bytes' (s + (out ++ data.extract (p / 8) (p / 8 + L)).size)) ∧
        OutG base s pre S E Fr bytes' (out ++ data.extract (p / 8) (p / 8 + L)) mem) := by
  have c' : Ctx st input o (data.extract 0 data.size) Pi mx Fr := by rw [ByteArray.extract_zero_size]; exact c
  simpa only [seekIn_zero] using stored_in_reaches c' rm hpre p L bytes out hs31 hp (by omega) hL hmx hM

/-- `inflate_stored` writes nothing where its bytes would pass `max`. -/
theorem stored_full (st : TranslatedInflateBits.State) (input : Input) (o : «core:deflate/Output») (n mx L F : Nat)
    (H : Mem → Prop) (hl : o.len = Int32.ofNat n) (hm : o.max = Int32.ofNat mx) (hn : n ≤ mx) (hmx : mx < 2 ^ 31)
    (hL : L < 2 ^ 31) (hfull : mx < n + L) :
    Returns F («core:deflate/inflate_stored» st input o (Int32.ofNat L)) (.Err .OutputExceedsMax, st, o) H := by
  simp (disch := omega) only [«core:deflate/inflate_stored», hm, hl, i32_sub, gt_iff_lt, i32_lt,
    show mx - n < L by omega, decide_true, ↓reduceIte]
  exact Returns.pure _ _ _

end TranslatedInflateStored
