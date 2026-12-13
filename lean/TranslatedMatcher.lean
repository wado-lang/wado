import TranslatedBitWriter

/-!
# `Matcher`, as `wado lean` translates it, finds only genuine back-references
-/

open Wado Translated TranslatedStep

namespace TranslatedMatcher

/-! ## Loops that end by a measure -/

/-- A loop whose passes each lower a measure below the fuel ends where `Q`
says: each pass from a state `I` holds of either continues to one of lower
measure, or leaves with what `Q` holds of. -/
theorem loop_yields_measure {H : Mem → Prop} (body : σ → M (Step σ)) (I : σ → Prop) (μ : σ → Nat)
    (Q : Nat × σ → Prop) (F : Nat)
    (hstep : ∀ s, I s → (∃ s', I s' ∧ μ s' < μ s ∧ Yields F (body s) (.next s') H) ∨
      ∃ e z, Q (e, z) ∧ Yields F (body s) (.done e z) H)
    (s : σ) (hs : I s) (hF : μ s < F) : ∃ r, Q r ∧ Yields F (Wado.loop s body) r H := by
  have : ∀ G s, I s → μ s < G → ∃ r, Q r ∧ Yields F (loopN body G s) r H := by
    intro G
    induction G with
    | zero => intro s _ h; omega
    | succ G ih =>
      intro s hi hG
      rcases hstep s hi with ⟨s', hi', hμ, hy⟩ | ⟨e, z, hq, hy⟩
      · obtain ⟨r, hr, hl⟩ := ih s' hi' (by omega)
        refine ⟨r, hr, fun mem hm => ?_⟩
        simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
        rw [hy mem hm]
        exact hl mem hm
      · refine ⟨(e, z), hq, fun mem hm => ?_⟩
        simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
        rw [hy mem hm]; rfl
  obtain ⟨r, hr, hl⟩ := this F s hs hF
  exact ⟨r, hr, fun mem hm => hl mem hm⟩

/-- `loop_yields_measure` followed by what runs after the loop. -/
theorem loop_bind_measure {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (f : Nat × σ → M β)
    (I : σ → Prop) (μ : σ → Nat) (Q : Nat × σ → Prop) (F : Nat)
    (hstep : ∀ s, I s → (∃ s', I s' ∧ μ s' < μ s ∧ Yields F (body s) (.next s') H) ∨
      ∃ e z, Q (e, z) ∧ Yields F (body s) (.done e z) H)
    (hs : I s) (hF : μ s < F) (R : β → Prop) (hk : ∀ r, Q r → ∃ b, R b ∧ Yields F (f r) b H) :
    ∃ b, R b ∧ Yields F (Wado.loop s body >>= f) b H := by
  obtain ⟨r, hr, hy⟩ := loop_yields_measure body I μ Q F hstep s hs hF
  obtain ⟨b, hb, hf⟩ := hk r hr
  exact ⟨b, hb, Yields.bind hy hf⟩

/-! ## Lanes -/

/-- Lane `i` of a vector loaded from memory holding `data` is byte `q + i`. -/
theorem load_lane (data : ByteArray) (q i : Nat) (hi : i < 16) :
    (Bits.ofNat (digits 8 (fun k => data[q + k]!.toNat) (Bits.width V128)) : V128).lane 8 i = data[q + i]!.toNat := by
  have hc : ∀ k, data[q + k]!.toNat < 2 ^ 8 := fun k => (data[q + k]!).toNat_lt
  show (Bits.ofNat (digits 8 (fun k => data[q + k]!.toNat) 16) : V128).lane 8 i = _
  show (BitVec.ofNat 128 _).toNat >>> (8 * i) % 2 ^ 8 = _
  rw [BitVec.toNat_ofNat, Nat.mod_eq_of_lt (digits_lt 8 _ hc 16), Nat.shiftRight_eq_div_pow,
    digits_get 8 _ hc 16 i hi]

/-- `i8x16_bitmask` of `i8x16_eq`: bit `i` says whether lane `i` agrees. -/
theorem bitmask_eq (x y : V128) :
    (Builtin.i8x16_eq x y >>= Builtin.i8x16_bitmask) =
      pure (Int32.ofNat (digits 1 (fun i => if x.lane 8 i = y.lane 8 i then 1 else 0) 16)) := by
  simp only [Builtin.i8x16_eq, Builtin.i8x16_bitmask, pure_bind]
  congr 2
  rw [show (List.range 16).foldl _ 0 = digits 1 (fun i => (V128.ofLanes 8 fun i =>
      if (x.lane 8 i == y.lane 8 i) = true then (0xFF : Int) else 0).lane 8 i / 128) 16 by
    simp only [digits, Nat.one_mul]]
  apply digits_congr
  intro i hi
  rw [lane_ofLanes 8 _ (by decide) i (by omega)]
  by_cases h : x.lane 8 i = y.lane 8 i <;> simp [h]

theorem bits_65535 : ∀ i, i < 16 → 65535 / 2 ^ i % 2 = 1 := by decide

theorem digits_one_lt (c : Nat → Nat) (hc : ∀ i, c i < 2) (n : Nat) : digits 1 c n < 2 ^ n := by
  have := digits_lt 1 c (by simpa using hc) n
  simpa using this

/-- All 16 bits set: every lane agrees. -/
theorem digits_full (c : Nat → Nat) (hc : ∀ i, c i < 2) :
    digits 1 c 16 = 65535 ↔ ∀ i, i < 16 → c i = 1 := by
  constructor
  · intro h i hi
    have := digits_get 1 c (by simpa using hc) 16 i hi
    rw [h, Nat.one_mul, Nat.pow_one, bits_65535 i hi] at this
    exact this.symm
  · intro h
    rw [digits_congr 1 c (fun _ => 1) 16 h]
    rfl

/-- A bit pattern's complement within 16 bits. -/
theorem digits_xor (c : Nat → Nat) (hc : ∀ i, c i < 2) :
    digits 1 c 16 ^^^ 65535 = digits 1 (fun i => 1 - c i) 16 := by
  have hc' : ∀ i, 1 - c i < 2 := fun i => by omega
  have h1 : ∀ i, c i < 2 ^ 1 := by simpa using hc
  have h1' : ∀ i, 1 - c i < 2 ^ 1 := by simpa using hc'
  apply Nat.eq_of_testBit_eq
  intro k
  rw [Nat.testBit_xor]
  simp only [Nat.testBit_eq_decide_div_mod_eq]
  by_cases hk : k < 16
  · have a := digits_get 1 c h1 16 k hk
    have b := digits_get 1 (fun i => 1 - c i) h1' 16 k hk
    simp only [Nat.one_mul, Nat.pow_one] at a b
    rw [a, b, bits_65535 k hk]
    rcases (show c k = 0 ∨ c k = 1 by have := hc k; omega) with e | e <;> simp [e]
  · have p : 2 ^ 16 ≤ 2 ^ k := Nat.pow_le_pow_right (by omega) (by omega)
    have a := digits_one_lt c hc 16
    have b := digits_one_lt _ hc' 16
    rw [Nat.div_eq_of_lt (by omega : digits 1 c 16 < 2 ^ k), Nat.div_eq_of_lt (by omega : digits 1 _ 16 < 2 ^ k),
      Nat.div_eq_of_lt (by omega : 65535 < 2 ^ k)]
    simp

/-- `i32_ctz` of a 16-bit pattern is its lowest set bit. -/
theorem ctz_digits (c : Nat → Nat) (hc : ∀ i, c i < 2) (o : Nat) (ho : o < 16) (h1 : c o = 1)
    (h0 : ∀ i, i < o → c i = 0) : Builtin.i32_ctz (Int32.ofNat (digits 1 c 16)) = pure (Int32.ofNat o) := by
  have h1' : ∀ i, c i < 2 ^ 1 := by simpa using hc
  have hl := digits_one_lt c hc 16
  have hb : ∀ k, k < 16 → digits 1 c 16 / 2 ^ k % 2 = c k := fun k hk => by
    simpa using digits_get 1 c h1' 16 k hk
  have hn : (Int32.ofNat (digits 1 c 16)).toBitVec.toNat = digits 1 c 16 := by
    show (BitVec.ofNat 32 _).toNat = _
    rw [BitVec.toNat_ofNat, Nat.mod_eq_of_lt (by omega)]
  simp only [Builtin.i32_ctz, hn]
  congr 2
  rw [Option.getD_eq_iff.mpr (Or.inl (List.find?_range_eq_some.mpr ⟨?_, ?_, ?_⟩))]
  · simp [hb o ho, h1]
  · simp; omega
  · intro j hj
    simp [hb j (by omega), h0 j hj]

theorem bitmask_eq_bind (x y : V128) (k : Int32 → M β) :
    (Builtin.i8x16_eq x y >>= fun e => Builtin.i8x16_bitmask e >>= k) =
      k (Int32.ofNat (digits 1 (fun i => if x.lane 8 i = y.lane 8 i then 1 else 0) 16)) := by
  rw [← bind_assoc, show (Builtin.i8x16_eq x y >>= fun e => Builtin.i8x16_bitmask e) =
    (Builtin.i8x16_eq x y >>= Builtin.i8x16_bitmask) from rfl, bitmask_eq, pure_bind]

/-- The first index below `n` where `p` fails, given one fails. -/
theorem exists_first (p : Nat → Prop) [DecidablePred p] (n : Nat) (h : ∃ i, i < n ∧ ¬ p i) :
    ∃ o, o < n ∧ ¬ p o ∧ ∀ i, i < o → p i := by
  induction n with
  | zero => obtain ⟨i, hi, _⟩ := h; omega
  | succ n ih =>
    by_cases hn : ∃ i, i < n ∧ ¬ p i
    · obtain ⟨o, ho, hpo, hb⟩ := ih hn
      exact ⟨o, by omega, hpo, hb⟩
    · obtain ⟨i, hi, hpi⟩ := h
      have hin : i = n := by
        by_cases e : i = n
        · exact e
        · exact absurd ⟨i, by omega, hpi⟩ hn
      subst hin
      exact ⟨i, by omega, hpi, fun j hj => by
        by_cases q : p j
        · exact q
        · exact absurd ⟨j, hj, q⟩ hn⟩

/-! ## `match_len` -/

abbrev Matcher := «core:zlib/Matcher»

/-- `r` is the length of the common run of the bytes at `a` and at `b`,
capped at `len`. -/
def Run (data : ByteArray) (a b len r : Nat) : Prop :=
  r ≤ len ∧ (∀ i, i < r → data[a + i]! = data[b + i]!) ∧ (r < len → data[a + r]! ≠ data[b + r]!)

theorem match_len_ok (self : Matcher) (P : Nat) (data : ByteArray) (lo hi a b m F : Nat)
    (hp : self.bytes.block.ptr = Int32.ofNat P) (ha : lo ≤ a) (hb : lo ≤ b)
    (hah : a + m + 15 ≤ hi) (hbh : b + m + 15 ≤ hi) (hm : m + 16 ≤ 2 ^ 31) (hF : m < F) :
    ∃ r, Run data a b m r ∧
      Yields F («core:zlib/core:zlib/Matcher::match_len» self (Int32.ofNat a) (Int32.ofNat b) (Int32.ofNat m))
        (Int32.ofNat r) (Holds P data lo hi) := by
  simp only [«core:zlib/core:zlib/Matcher::match_len»]
  let I : Int32 × Int32 → Prop := fun s => ∃ j, s.1 = Int32.ofNat (16 * j) ∧ 16 * j < m + 16 ∧
    ∀ i, i < 16 * j → i < m → data[a + i]! = data[b + i]!
  let μ : Int32 × Int32 → Nat := fun s => m - s.1.toBitVec.toNat % 2 ^ 32
  let Q : Nat × (Int32 × Int32) → Prop := fun r =>
    (r.1 = 0 ∧ Run data a b m m) ∨ (r.1 = 1 ∧ ∃ k, r.2.2 = Int32.ofNat k ∧ Run data a b m k)
  have hμ : ∀ k, k < 2 ^ 32 → (Int32.ofNat k).toBitVec.toNat % 2 ^ 32 = k := fun k hk => by
    rw [show (Int32.ofNat k).toBitVec.toNat = k % 2 ^ 32 from rfl, Nat.mod_mod, Nat.mod_eq_of_lt hk]
  suffices h : ∃ v, (∃ r, v = Int32.ofNat r ∧ Run data a b m r) ∧ Yields F _ v (Holds P data lo hi) by
    obtain ⟨_, ⟨r, rfl, hr⟩, hy⟩ := h
    exact ⟨r, hr, hy⟩
  refine loop_bind_measure _ _ _ I μ Q F ?_ ⟨0, rfl, by omega, fun i h _ => by omega⟩
    (Nat.lt_of_le_of_lt (Nat.sub_le _ _) hF) _ ?_
  · rintro ⟨n, ret⟩ ⟨j, hn, hj, heq⟩
    simp only at hn; subst hn
    have h16 : 16 * j < 2 ^ 31 := by omega
    by_cases hjm : 16 * j < m
    · simp only [i32_lt (16 * j) m h16 (by omega), hjm, decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte, «core:linear/core:linear/LinearArray<u8>::load_at$unchecked<v128>», hp,
        i32_add a (16 * j), i32_add b (16 * j)]
      have hla := load_yields (α := V128) P (a + 16 * j) data lo hi F (by omega)
        (by show a + 16 * j + 16 ≤ hi; omega) (by decide)
      have hlb := load_yields (α := V128) P (b + 16 * j) data lo hi F (by omega)
        (by show b + 16 * j + 16 ≤ hi; omega) (by decide)
      let c : Nat → Nat := fun i => if data[a + 16 * j + i]! = data[b + 16 * j + i]! then 1 else 0
      have hc : ∀ i, c i < 2 := fun i => by simp only [c]; split <;> omega
      have hd : digits 1 (fun i => if (Bits.ofNat (digits 8 (fun k => data[a + 16 * j + k]!.toNat) (Bits.width V128)) : V128).lane 8 i =
          (Bits.ofNat (digits 8 (fun k => data[b + 16 * j + k]!.toNat) (Bits.width V128)) : V128).lane 8 i then 1 else 0) 16 =
          digits 1 c 16 := by
        apply digits_congr; intro i hi
        rw [load_lane data _ i hi, load_lane data _ i hi]
        simp only [c, UInt8.toNat_inj]
      have hD : digits 1 c 16 < 2 ^ 16 := digits_one_lt c hc 16
      by_cases hall : ∀ i, i < 16 → c i = 1
      · left
        refine ⟨(Int32.ofNat (16 * (j + 1)), ret), ⟨j + 1, rfl, by omega, fun i hi him => ?_⟩, ?_, ?_⟩
        · by_cases hij : i < 16 * j
          · exact heq i hij him
          · have := hall (i - 16 * j) (by omega)
            simp only [c] at this
            split at this
            · rename_i h; rwa [show a + 16 * j + (i - 16 * j) = a + i by omega,
                show b + 16 * j + (i - 16 * j) = b + i by omega] at h
            · omega
        · simp only [μ]; rw [hμ _ (by omega), hμ _ (by omega)]; omega
        · refine Yields.bind hla (Yields.bind hlb ?_)
          rw [bitmask_eq_bind, hd]
          simp only [(digits_full c hc).mpr hall, bne, i32_lit, beq_self_eq_true,
            Bool.not_true, Bool.false_eq_true, ↓reduceIte]
          exact Yields.pure_of_eq (by rw [i32_add, Nat.mul_succ])
      · right
        obtain ⟨o, ho, hco, hlt⟩ := exists_first (fun i => c i = 1) 16
          (Classical.byContradiction fun hn => hall fun i hi =>
            Classical.byContradiction fun h => hn ⟨i, hi, h⟩)
        have hco0 : c o = 0 := by have := hc o; omega
        have hne : digits 1 c 16 ≠ 65535 := fun h => hco ((digits_full c hc).mp h o ho)
        have hlt' : ∀ i, i < o → c i = 1 := hlt
        refine ⟨1, (Int32.ofNat (16 * j), Int32.ofNat (min (16 * j + o) m)), Or.inr ⟨rfl, _, rfl, ?_⟩, ?_⟩
        · unfold Run
          refine ⟨Nat.min_le_right _ _, fun i hi => ?_, fun hr => ?_⟩
          · by_cases hij : i < 16 * j
            · exact heq i hij (by omega)
            · have := hlt' (i - 16 * j) (by omega)
              simp only [c] at this
              split at this
              · rename_i h; rwa [show a + 16 * j + (i - 16 * j) = a + i by omega,
                  show b + 16 * j + (i - 16 * j) = b + i by omega] at h
              · omega
          · rw [show min (16 * j + o) m = 16 * j + o by omega]
            simp only [c] at hco0
            split at hco0
            · omega
            · rename_i h; rw [← Nat.add_assoc, ← Nat.add_assoc]; exact h
        · refine Yields.bind hla (Yields.bind hlb ?_)
          rw [bitmask_eq_bind, hd]
          simp only [bne, i32_lit, i32_beq (digits 1 c 16) 65535 (by omega) (by decide), hne, decide_false,
            Bool.not_false, ↓reduceIte, i32_xor (digits 1 c 16) 65535 (by omega) (by decide), digits_xor c hc,
            ctz_digits (fun i => 1 - c i) (fun i => by omega) o ho (by show 1 - c o = 1; omega)
              (fun i hi => by have := hlt' i hi; show 1 - c i = 0; omega),
            pure_bind, i32_add, i32_min (16 * j + o) m (by omega) (by omega)]
          exact Yields.pure _ _ _
    · right
      refine ⟨0, (Int32.ofNat (16 * j), ret), Or.inl ⟨rfl, by
        unfold Run; exact ⟨Nat.le_refl _, fun i hi => heq i (by omega) hi, fun h => absurd h (by omega)⟩⟩, ?_⟩
      simp only [i32_lt (16 * j) m h16 (by omega), hjm, decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _
  · rintro ⟨e, n, ret⟩ (⟨rfl, hr⟩ | ⟨rfl, k, rfl, hr⟩)
    · exact ⟨_, ⟨m, rfl, hr⟩, by simp only; exact Yields.pure _ _ _⟩
    · exact ⟨_, ⟨k, rfl, hr⟩, by simp only; exact Yields.pure _ _ _⟩

/-- info: 'TranslatedMatcher.match_len_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms match_len_ok

end TranslatedMatcher
