import TranslatedInflateGrow

/-!
# `inflate_stored`, as `wado lean` translates it, is the spec's `stored`

From a bit buffer of under 40 bits, with the output in a block of the heap that
`reserve` may move.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateOutput TranslatedInflateReserve TranslatedInflateGrow

namespace TranslatedInflateStored

/-! ## The spec -/

/-- A stored block from `pos`: LEN and NLEN from the next byte boundary `p`,
then LEN bytes from byte `p / 8 + 4`. -/
theorem stored_spec (data : ByteArray) (w pos : Nat) (out : ByteArray) (hpos : pos ≤ data.size * 8) :
    Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ =
      if data.size * 8 < (pos + 7) / 8 * 8 + 32 then .error .truncated
      else if lsb data ((pos + 7) / 8 * 8 + 16) 16 ≠ lsb data ((pos + 7) / 8 * 8) 16 ^^^ 0xFFFF then
        .error .storedLengthMismatch
      else if data.size < (pos + 7) / 8 + 4 + lsb data ((pos + 7) / 8 * 8) 16 then .error .truncated
      else .ok ((), ⟨(pos + 7) / 8 * 8 + 32 + lsb data ((pos + 7) / 8 * 8) 16 * 8,
        out ++ data.extract ((pos + 7) / 8 + 4) ((pos + 7) / 8 + 4 + lsb data ((pos + 7) / 8 * 8) 16)⟩) := by
  have hm : ∀ (s : Zlib.State), (modify (fun s : Zlib.State => { s with pos := (s.pos + 7) / 8 * 8 }) : Dec Unit)
      ⟨data, w⟩ s = .ok ((), { s with pos := (s.pos + 7) / 8 * 8 }) := fun s => rfl
  unfold Zlib.stored
  simp only [bind, ReaderT.bind, StateT.bind, Except.bind, hm]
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
      · simp [h3, ReaderT.bind, throw, throwThe, MonadExceptOf.throw, StateT.bind, Except.bind, StateT.lift,
          liftM, monadLift, MonadLift.monadLift, bind, Except.bind]
      · by_cases h4 : data.size < (pos + 7) / 8 + 4 + lsb data ((pos + 7) / 8 * 8) 16
        · simp [h3, h4, ReaderT.bind, read, readThe, MonadReaderOf.read, ReaderT.read, get, getThe,
            MonadStateOf.get, StateT.get, StateT.bind, StateT.pure, e1, throw, throwThe, MonadExceptOf.throw,
            StateT.lift, liftM, monadLift, MonadLift.monadLift, bind, Except.bind, pure, Except.pure]
        · simp [h3, h4, ReaderT.bind, read, readThe, MonadReaderOf.read, ReaderT.read, get, getThe,
            MonadStateOf.get, StateT.get, StateT.bind, StateT.pure, e1, e2, set, MonadStateOf.set, StateT.set, bind,
            Except.bind, pure, Except.pure, liftM, monadLift, MonadLift.monadLift]

/-! ## The translation -/

theorem i32_min (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    «core:prelude/numeric.wado/i32::min» (Int32.ofNat a) (Int32.ofNat b) = pure (Int32.ofNat (min a b)) := by
  simp only [«core:prelude/numeric.wado/i32::min», Builtin.select, i32_lt a b ha hb]
  by_cases h : a < b
  · simp only [h, decide_true, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h)]
  · simp only [h, decide_false, Bool.false_eq_true, ↓reduceIte, Nat.min_eq_right (Nat.le_of_not_lt h)]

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
    (hFr : BlkFramed P cap Fr) (h : Outs P cap s out Fr mem)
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
structure Ctx (st : TranslatedInflateBits.State) (input : Input) (o : «core:zlib/Output»)
    (data : ByteArray) (Pi mx : Nat) (Fr : Mem → Prop) : Prop where
  hpi : input.block.ptr = Int32.ofNat Pi
  hil : input.len = Int32.ofNat data.size
  he : st.«end» = Int32.ofNat data.size
  hm : o.max = Int32.ofNat mx
  hmx : mx < 2 ^ 31
  hFi : ∀ mem, Fr mem → Holds Pi data 0 data.size mem
  hPi : Pi + data.size < 2 ^ 32

theorem stored_ok {st : TranslatedInflateBits.State} {input : Input} {o : «core:zlib/Output»} {data : ByteArray}
    {Pi base s mx F : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop} (c : Ctx st input o data Pi mx Fr)
    (rm : Room base mx F S Fr) (w pos b : Nat) (bytes : Arr) (out out' : ByteArray) (pos' : Nat)
    (hf : Fits data pos b) (hb : b < 40)
    (hok : Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos', out'⟩)) (hmx : s + out'.size ≤ mx) :
    Reaches F («core:zlib/inflate_stored» (seek st data pos b) input (outWith o bytes (s + out.size)))
      (OutG base s S Fr bytes out)
      (fun r mem => ∃ bytes', r = (.Ok, seek st data pos' 0, outWith o bytes' (s + out'.size)) ∧
        OutG base s S Fr bytes' out' mem) := by
  have hF := rm.hF
  obtain ⟨hs31, ha, hw, hb64⟩ := hf
  rw [stored_spec data w pos out (by omega)] at hok
  obtain ⟨p, hp⟩ : ∃ p, p = (pos + 7) / 8 * 8 := ⟨_, rfl⟩
  obtain ⟨L, hL⟩ : ∃ L, L = lsb data p 16 := ⟨_, rfl⟩
  rw [← hp, ← hL, show (pos + 7) / 8 = p / 8 by omega] at hok
  split at hok
  · cases hok
  split at hok
  · cases hok
  split at hok
  · cases hok
  rename_i h1 h2 h3
  simp only [Except.ok.injEq, Prod.mk.injEq, Zlib.State.mk.injEq, true_and] at hok
  obtain ⟨rfl, rfl⟩ := hok
  have hL16 : L < 2 ^ 16 := hL ▸ lsb_lt data p 16
  have hsz : (data.extract (p / 8 + 4) (p / 8 + 4 + L)).size = L := by
    rw [ByteArray.size_extract]; omega
  rw [ByteArray.size_append, hsz] at hmx ⊢
  have hfit : Fits data p (b - b % 8) := ⟨hs31, by omega, by omega, by omega⟩
  have hH : ∀ mem, OutG base s S Fr bytes out mem → Holds Pi data 0 data.size mem :=
    fun mem ⟨_, _, _, _, _, _, _, _, h, _⟩ => c.hFi mem h.2.2.2.1
  simp only [«core:zlib/inflate_stored»]
  refine Reaches.bind_yields (drop_to_byte_boundary_yields st data pos b F _ ⟨hs31, ha, hw, hb64⟩) hH ?_
  rw [← hp]
  refine Reaches.bind_yields (need_bits_checked_yields st data input Pi p _ 32 F c.hpi hfit c.he
    (by decide) (by omega)) hH ?_
  simp only [show p + 32 ≤ data.size * 8 by omega, ↓reduceIte,
    show b - b % 8 + 8 * ((32 - (b - b % 8) + 7) / 8) = 32 by omega, i32_lit]
  have hf32 : Fits data p 32 := ⟨hs31, by omega, by omega, by omega⟩
  refine Reaches.bind_yields (take_bits_yields st data p 32 16 F _ hf32 (by omega) (by omega)) hH ?_
  refine Reaches.bind_yields (take_bits_yields st data (p + 16) 16 16 F _
    ⟨hs31, by omega, by omega, by omega⟩ (by omega) (by omega)) hH ?_
  have hN16 := lsb_lt data (p + 16) 16
  have hm : (outWith o bytes (s + out.size)).max = Int32.ofNat mx := c.hm
  have hl : (outWith o bytes (s + out.size)).len = Int32.ofNat (s + out.size) := rfl
  simp (disch := omega) only [seek_bits, seek_end, seek_next, c.he, i32_beq, show 16 - 16 = 0 from rfl,
    decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, ← hL, nlen_ne L _ hL16 hN16, h2, decide_false,
    i32_sub, show p + 16 + 16 = p + 32 by omega, i32_min L (data.size - (p + 32 + 0) / 8) (by omega) (by omega),
    pure_bind, Nat.min_eq_left (show L ≤ data.size - (p + 32 + 0) / 8 by omega), hm, hl, i32_lt,
    show ¬ L < L from Nat.lt_irrefl L, gt_iff_lt]
  have hmx31 := c.hmx
  simp (disch := omega) only [i32_lt, show ¬ mx - (s + out.size) < L by omega, decide_false, Bool.false_eq_true,
    ↓reduceIte]
  have hm0 : base + 8 * (mx + 273) + 1024 < 2 ^ 32 := rm.hmem
  refine Reaches.bind (reserve_reaches o bytes base s L F S Fr out rm.hFr (by omega) hF) ?_
  rintro r mem ⟨bytes', P, B, cap, rfl, hb', hc, hroom, hcB, hB31, hO⟩
  have hP : P + B < 2 ^ 32 := by
    obtain ⟨⟨-, -, -, -, hown, -, bs, bins, fr, k, hh, -⟩, -⟩ := hO
    exact (hown.bound hh).2
  revert mem
  show Reaches F _ (Outs P cap s out (Around base S Fr P B)) _
  simp (disch := omega) only [outWith, «core:linear/core:linear/LinearArray<u8>::copy_from»,
    «core:linear/core:linear/LinearArray<u8>::len», c.hil, i32_le, i32_lit,
    show (p + 32) / 8 = p / 8 + 4 by omega, Nat.zero_le, decide_true, Bool.not_true, Bool.true_and, hc,
    i32_sub, show s + out.size ≤ cap - L by omega, show p / 8 + 4 ≤ data.size - L by omega, pure_bind,
    «core:linear/core:linear/LinearArray<u8>::copy_from$unchecked», hb', c.hpi, i32_add, bind_assoc,
    Bool.false_eq_true, ↓reduceIte]
  refine Reaches.bind_runs (copy_runs (P + (s + out.size)) Pi (p / 8 + 4) L F data
    (Outs P cap s out (Around base S Fr P B))
    (fun mem h => ⟨c.hFi mem h.1.2.2.2.1, by have := h.1.1; omega, by have := h.1.2.1; omega⟩)
    (by omega) c.hPi (by omega)) ?_
  refine Reaches.of_runs (Runs.pure _ _ _) fun mem ⟨mem0, hm0, ht, hx⟩ => ⟨bytes', ?_, P, B, cap, hb', hc,
    by rw [ByteArray.size_append]; omega,
    hcB, hB31, Outs.append (Around.framed rm.hFr hcB) hm0 (by rw [hsz]; exact ht) (by omega) (by rw [hsz]; exact hx)⟩
  simp only [seek, lsb, c.he, c.hm, Nat.add_assoc, Nat.add_zero, show (p + (32 + L * 8)) / 8 = p / 8 + (4 + L) by omega]

/-- Where the spec fails, or its output passes `max`, the translation fails
before it writes. -/
theorem stored_err {st : TranslatedInflateBits.State} {input : Input} {o : «core:zlib/Output»} {data : ByteArray}
    {Pi s mx : Nat} {Fr : Mem → Prop} (c : Ctx st input o data Pi mx Fr)
    (w pos b F : Nat) (out : ByteArray)
    (hf : Fits data pos b) (hb : b < 40) (hl : o.len = Int32.ofNat (s + out.size)) (hs : s + out.size ≤ mx)
    (hF : 8 < F)
    (hbad : ∀ pos' out', Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos', out'⟩) → mx < s + out'.size) :
    ∃ e st', Yields F («core:zlib/inflate_stored» (seek st data pos b) input o) (.Err e, st', o)
        (Holds Pi data 0 data.size) ∧
      (e = .OutputExceedsMax ∨ ∃ e', Zlib.stored ⟨data, w⟩ ⟨pos, out⟩ = .error e') := by
  obtain ⟨hs31, ha, hw, hb64⟩ := hf
  have hspec := stored_spec data w pos out (by omega)
  obtain ⟨p, hp⟩ : ∃ p, p = (pos + 7) / 8 * 8 := ⟨_, rfl⟩
  obtain ⟨L, hL⟩ : ∃ L, L = lsb data p 16 := ⟨_, rfl⟩
  rw [← hp, ← hL, show (pos + 7) / 8 = p / 8 by omega] at hspec
  have hL16 : L < 2 ^ 16 := hL ▸ lsb_lt data p 16
  have hN16 := lsb_lt data (p + 16) 16
  have hmx31 := c.hmx
  have hfit : Fits data p (b - b % 8) := ⟨hs31, by omega, by omega, by omega⟩
  have hfull : ¬ data.size * 8 < p + 32 → ¬ lsb data (p + 16) 16 ≠ L ^^^ 65535 →
      p / 8 + 4 + L ≤ data.size → mx < s + out.size + L := fun h1 h2 h4 => by
    have := hbad (p + 32 + L * 8) (out ++ data.extract (p / 8 + 4) (p / 8 + 4 + L))
      (by rw [hspec]; simp only [h1, h2, show ¬ data.size < p / 8 + 4 + L by omega, ↓reduceIte])
    rw [ByteArray.size_append, ByteArray.size_extract] at this
    omega
  let r : «core:zlib/ZlibError» × TranslatedInflateBits.State :=
    if data.size * 8 < p + 32 then (.InvalidDeflateData, seek st data p (data.size * 8 - p))
    else if lsb data (p + 16) 16 ≠ L ^^^ 65535 then (.InvalidDeflateData, seek st data (p + 32) 0)
    else if mx - (s + out.size) < min L (data.size - (p + 32 + 0) / 8) then
      (.OutputExceedsMax, seek st data (p + 32) 0)
    else (.InvalidDeflateData, seek st data (p + 32) 0)
  refine ⟨r.1, r.2, ?_, ?_⟩
  · simp only [«core:zlib/inflate_stored»]
    refine Yields.bind (drop_to_byte_boundary_yields st data pos b F _ ⟨hs31, ha, hw, hb64⟩) ?_
    rw [← hp]
    refine Yields.bind (need_bits_checked_yields st data input Pi p _ 32 F c.hpi hfit c.he (by decide) hF) ?_
    by_cases h1 : data.size * 8 < p + 32
    · simp only [show ¬ p + 32 ≤ data.size * 8 by omega, ↓reduceIte]
      exact Yields.pure_of_eq (by simp only [r, h1, ↓reduceIte])
    · simp only [show p + 32 ≤ data.size * 8 by omega, ↓reduceIte,
        show b - b % 8 + 8 * ((32 - (b - b % 8) + 7) / 8) = 32 by omega, i32_lit]
      have hf32 : Fits data p 32 := ⟨hs31, by omega, by omega, by omega⟩
      refine Yields.bind (take_bits_yields st data p 32 16 F _ hf32 (by omega) (by omega)) ?_
      refine Yields.bind (take_bits_yields st data (p + 16) 16 16 F _
        ⟨hs31, by omega, by omega, by omega⟩ (by omega) (by omega)) ?_
      simp (disch := omega) only [seek_bits, seek_end, seek_next, c.he, i32_beq, show 16 - 16 = 0 from rfl,
        decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, ← hL, nlen_ne L _ hL16 hN16,
        show p + 16 + 16 = p + 32 by omega]
      by_cases h2 : lsb data (p + 16) 16 ≠ L ^^^ 65535
      · simp only [h2, ne_eq, not_false_eq_true, decide_true, ↓reduceIte]
        exact Yields.pure_of_eq (by simp only [r, h1, h2, ne_eq, not_false_eq_true, ↓reduceIte])
      · simp (disch := omega) only [h2, decide_false, Bool.false_eq_true, ↓reduceIte, i32_sub,
          i32_min L (data.size - (p + 32 + 0) / 8) (by omega) (by omega), pure_bind, c.hm, hl, i32_lt, gt_iff_lt]
        by_cases h3 : mx - (s + out.size) < min L (data.size - (p + 32 + 0) / 8)
        · simp only [h3, decide_true, ↓reduceIte]
          exact Yields.pure_of_eq (by simp only [r, h1, h2, h3, ↓reduceIte])
        · simp only [h3, decide_false, Bool.false_eq_true, ↓reduceIte]
          have h4 : min L (data.size - (p + 32 + 0) / 8) < L := Nat.lt_of_not_le fun h => by
            have := hfull h1 h2 (by omega); omega
          simp only [h4, decide_true, ↓reduceIte]
          exact Yields.pure_of_eq (by simp only [r, h1, h2, h3, ↓reduceIte])
  · rw [hspec]
    by_cases h1 : data.size * 8 < p + 32
    · exact .inr ⟨.truncated, by simp only [h1, ↓reduceIte]⟩
    by_cases h2 : lsb data (p + 16) 16 ≠ L ^^^ 65535
    · exact .inr ⟨.storedLengthMismatch, by simp only [h1, h2, ne_eq, not_false_eq_true, ↓reduceIte]⟩
    by_cases h3 : mx - (s + out.size) < min L (data.size - (p + 32 + 0) / 8)
    · exact .inl (by simp only [r, h1, h2, h3, ↓reduceIte])
    · have h4 : data.size < p / 8 + 4 + L := Nat.lt_of_not_le fun h => by
        have := hfull h1 h2 h; omega
      exact .inr ⟨.truncated, by simp only [h1, h2, h4, ↓reduceIte]⟩

/-- info: 'TranslatedInflateStored.stored_spec' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms stored_spec
/-- info: 'TranslatedInflateStored.stored_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms stored_ok
/-- info: 'TranslatedInflateStored.stored_err' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms stored_err

end TranslatedInflateStored
