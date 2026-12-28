import TranslatedBitWriter

/-!
# `Matcher`, as `wado lean` translates it, finds only genuine back-references
-/

open Wado Translated TranslatedStep TranslatedLinear

namespace TranslatedMatcher

/-! ## Loops that end by a measure -/

/-- A pass from `s` to `st`: on to a state `I` holds of and of lower measure,
or out with what `Q` holds of. -/
def Passes (I : σ → Prop) (μ : σ → Nat) (Q : Nat × σ → Prop) (s : σ) (st : Step σ) : Prop :=
  (∃ s', st = .next s' ∧ I s' ∧ μ s' < μ s) ∨ ∃ e z, st = .done e z ∧ Q (e, z)

/-- A loop whose passes each lower a measure below the fuel ends where `Q`
says. -/
theorem loop_returns_measure {H : Mem → Prop} (body : σ → M (Step σ)) (I : σ → Prop) (μ : σ → Nat)
    (Q : Nat × σ → Prop) (F : Nat)
    (hstep : ∀ s, I s → ∃ st, Passes I μ Q s st ∧ Returns F (body s) st H)
    (s : σ) (hs : I s) (hF : μ s < F) : ∃ r, Q r ∧ Returns F (Wado.loop s body) r H := by
  have : ∀ G s, I s → μ s < G → ∃ r, Q r ∧ Returns F (loopN body G s) r H := by
    intro G
    induction G with
    | zero => intro s _ h; omega
    | succ G ih =>
      intro s hi hG
      obtain ⟨st, hp, hy⟩ := hstep s hi
      rcases hp with ⟨s', rfl, hi', hμ⟩ | ⟨e, z, rfl, hq⟩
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

/-- `loop_returns_measure` followed by what runs after the loop. -/
theorem loop_bind_measure {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (f : Nat × σ → M β)
    (I : σ → Prop) (μ : σ → Nat) (Q : Nat × σ → Prop) (F : Nat)
    (hstep : ∀ s, I s → ∃ st, Passes I μ Q s st ∧ Returns F (body s) st H)
    (hs : I s) (hF : μ s < F) (R : β → Prop) (hk : ∀ r, Q r → ∃ b, R b ∧ Returns F (f r) b H) :
    ∃ b, R b ∧ Returns F (Wado.loop s body >>= f) b H := by
  obtain ⟨r, hr, hy⟩ := loop_returns_measure body I μ Q F hstep s hs hF
  obtain ⟨b, hb, hf⟩ := hk r hr
  exact ⟨b, hb, Returns.bind hy hf⟩

/-- A step whose value is known, then a continuation that returns what `R` holds of. -/
theorem bind_ex {H : Mem → Prop} {F : Nat} {m : M α} {f : α → M β} {a : α} {R : β → Prop}
    (h1 : Returns F m a H) (h2 : ∃ b, R b ∧ Returns F (f a) b H) : ∃ b, R b ∧ Returns F (m >>= f) b H := by
  obtain ⟨b, hb, hy⟩ := h2
  exact ⟨b, hb, Returns.bind h1 hy⟩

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

theorem toNat_ofNat (k : Nat) (hk : k < 2 ^ 32) : (Int32.ofNat k).toBitVec.toNat = k := by
  rw [show (Int32.ofNat k).toBitVec.toNat = k % 2 ^ 32 from rfl, Nat.mod_eq_of_lt hk]

/-- `i32_ctz` of a 16-bit pattern is its lowest set bit. -/
theorem ctz_digits (c : Nat → Nat) (hc : ∀ i, c i < 2) (o : Nat) (ho : o < 16) (h1 : c o = 1)
    (h0 : ∀ i, i < o → c i = 0) : Builtin.i32_ctz (Int32.ofNat (digits 1 c 16)) = pure (Int32.ofNat o) := by
  have h1' : ∀ i, c i < 2 ^ 1 := by simpa using hc
  have hl := digits_one_lt c hc 16
  have hb : ∀ k, k < 16 → digits 1 c 16 / 2 ^ k % 2 = c k := fun k hk => by
    simpa using digits_get 1 c h1' 16 k hk
  simp only [Builtin.i32_ctz, toNat_ofNat _ (by omega : digits 1 c 16 < 2 ^ 32)]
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

abbrev Matcher := «core:deflate/Matcher»

/-- `r` is the length of the common run of the bytes at `a` and at `b`,
capped at `len`. -/
def Run (data : ByteArray) (a b len r : Nat) : Prop :=
  r ≤ len ∧ (∀ i, i < r → data[a + i]! = data[b + i]!) ∧ (r < len → data[a + r]! ≠ data[b + r]!)

theorem match_len_ok (self : Matcher) (P : Nat) (data : ByteArray) (lo hi a b m F : Nat)
    (hp : self.bytes.block.ptr = Int32.ofNat P) (ha : lo ≤ a) (hb : lo ≤ b)
    (hah : a + m + 15 ≤ hi) (hbh : b + m + 15 ≤ hi) (hm : m + 16 ≤ 2 ^ 31) (hF : m < F) :
    ∃ r, Run data a b m r ∧
      Returns F («core:deflate/core:deflate/Matcher::match_len» self (Int32.ofNat a) (Int32.ofNat b) (Int32.ofNat m))
        (Int32.ofNat r) (Holds P data lo hi) := by
  simp only [«core:deflate/core:deflate/Matcher::match_len», «core:deflate/core:deflate/Matcher::match_len$loop_1».eq_unfold]
  let I : Int32 × Int32 → Prop := fun s => ∃ j, s.1 = Int32.ofNat (16 * j) ∧ 16 * j < m + 16 ∧
    ∀ i, i < 16 * j → i < m → data[a + i]! = data[b + i]!
  let μ : Int32 × Int32 → Nat := fun s => m - s.1.toBitVec.toNat
  let Q : Nat × (Int32 × Int32) → Prop := fun r =>
    (r.1 = 0 ∧ Run data a b m m) ∨ (r.1 = 1 ∧ ∃ k, r.2.2 = Int32.ofNat k ∧ Run data a b m k)
  suffices h : ∃ v, (∃ r, v = Int32.ofNat r ∧ Run data a b m r) ∧ Returns F _ v (Holds P data lo hi) by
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
      have hla := load_returns (α := V128) P (a + 16 * j) data lo hi F (by omega)
        (by show a + 16 * j + 16 ≤ hi; omega) (by decide)
      have hlb := load_returns (α := V128) P (b + 16 * j) data lo hi F (by omega)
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
      · refine ⟨_, Or.inl ⟨(Int32.ofNat (16 * (j + 1)), ret), rfl, ⟨j + 1, rfl, by omega, fun i hi him => ?_⟩, ?_⟩, ?_⟩
        · by_cases hij : i < 16 * j
          · exact heq i hij him
          · have := hall (i - 16 * j) (by omega)
            simp only [c] at this
            split at this
            · rename_i h; rwa [show a + 16 * j + (i - 16 * j) = a + i by omega,
                show b + 16 * j + (i - 16 * j) = b + i by omega] at h
            · omega
        · simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · refine Returns.bind hla (Returns.bind hlb ?_)
          rw [bitmask_eq_bind, hd]
          simp only [(digits_full c hc).mpr hall, bne, i32_lit, beq_self_eq_true,
            Bool.not_true, Bool.false_eq_true, ↓reduceIte]
          exact Returns.pure_of_eq (by rw [i32_add, Nat.mul_succ])
      · obtain ⟨o, ho, hco, hlt⟩ := exists_first (fun i => c i = 1) 16
          (Classical.byContradiction fun hn => hall fun i hi =>
            Classical.byContradiction fun h => hn ⟨i, hi, h⟩)
        have hco0 : c o = 0 := by have := hc o; omega
        have hne : digits 1 c 16 ≠ 65535 := fun h => hco ((digits_full c hc).mp h o ho)
        have hlt' : ∀ i, i < o → c i = 1 := hlt
        refine ⟨_, Or.inr ⟨1, (Int32.ofNat (16 * j), Int32.ofNat (min (16 * j + o) m)), rfl,
          Or.inr ⟨rfl, _, rfl, ?_⟩⟩, ?_⟩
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
        · refine Returns.bind hla (Returns.bind hlb ?_)
          rw [bitmask_eq_bind, hd]
          simp only [bne, i32_lit, i32_beq (digits 1 c 16) 65535 (by omega) (by decide), hne, decide_false,
            Bool.not_false, ↓reduceIte, i32_xor (digits 1 c 16) 65535 (by omega) (by decide), digits_xor c hc,
            ctz_digits (fun i => 1 - c i) (fun i => by omega) o ho (by show 1 - c o = 1; omega)
              (fun i hi => by have := hlt' i hi; show 1 - c i = 0; omega),
            pure_bind, i32_add, i32_min (16 * j + o) m (by omega) (by omega)]
          exact Returns.pure _ _ _
    · refine ⟨_, Or.inr ⟨0, (Int32.ofNat (16 * j), ret), rfl, Or.inl ⟨rfl, by
        unfold Run; exact ⟨Nat.le_refl _, fun i hi => heq i (by omega) hi, fun h => absurd h (by omega)⟩⟩⟩, ?_⟩
      simp only [i32_lt (16 * j) m h16 (by omega), hjm, decide_false, Bool.not_false, ↓reduceIte]
      exact Returns.pure _ _ _
  · rintro ⟨e, n, ret⟩ (⟨rfl, hr⟩ | ⟨rfl, k, rfl, hr⟩)
    · exact ⟨_, ⟨m, rfl, hr⟩, by simp only; exact Returns.pure _ _ _⟩
    · exact ⟨_, ⟨k, rfl, hr⟩, by simp only; exact Returns.pure _ _ _⟩

/-! ## `longest_match` -/

theorem i32_nonneg (x : Int32) (h : 0 ≤ x) : ∃ c, c < 2 ^ 31 ∧ x = Int32.ofNat c := by
  have h0 := (Int32.le_iff_toInt_le).mp h
  simp only [Int32.toInt_zero] at h0
  have := x.toInt_lt
  refine ⟨x.toInt.toNat, by omega, Int32.toInt_inj.mp ?_⟩
  rw [Int32.toInt_ofNat_of_lt (by omega)]
  omega

theorem i32_sub_le_zero (a c : Nat) (ha : a < 2 ^ 31) (hc : c < 2 ^ 31) (h : a ≤ c) :
    Int32.ofNat a - Int32.ofNat c ≤ Int32.ofNat 0 := by
  apply (Int32.le_iff_toInt_le).mpr
  rw [Int32.toInt_sub, Int32.toInt_ofNat_of_lt ha, Int32.toInt_ofNat_of_lt hc,
    Int32.toInt_ofNat_of_lt (show 0 < 2 ^ 31 by omega), Int.bmod_eq_of_le (by omega) (by omega)]
  omega

/-- The `n` bytes at `pos` repeat those `d` before them, `d` within the window. -/
def BackRef (data : ByteArray) (pos n d : Nat) : Prop :=
  0 < d ∧ d ≤ 32768 ∧ d ≤ pos ∧ ∀ i, i < n → data[pos - d + i]! = data[pos + i]!

/-- What a search that starts from `best` may return: `best` and no distance,
or a longer back-reference, of 3 bytes at least and `max_len` at most. -/
def Found (data : ByteArray) (pos best max_len n d : Nat) : Prop :=
  (n = best ∧ d = 0) ∨ (3 ≤ n ∧ best < n ∧ n ≤ max_len ∧ BackRef data pos n d)

/-- Memory holding a matcher's bytes and its two hash tables, whatever these hold. -/
def Tables (P Qh Qp : Nat) (data : ByteArray) (fh fp : Nat → Option Nat) (mem : Mem) : Prop :=
  Holds P data 0 data.size mem ∧ Words Qh fh mem ∧ Words Qp fp mem

/-- `m` searches its first `L` bytes with the largest window, over all that is
before a position. -/
structure Whole (m : Matcher) (L : Nat) : Prop where
  len : m.len = Int32.ofNat L
  window : m.window = Int32.ofNat 32768
  low : m.low = Int32.ofNat 0

/-- A hash is its own bucket in the largest window. -/
theorem bucket (h : Nat) (hh : h < 32768) : Int32.ofNat h &&& Int32.ofNat 32768 - Int32.ofNat 1 = Int32.ofNat h := by
  rw [i32_sub 32768 1 (by omega), show (32768 - 1 : Nat) = 2 ^ 15 - 1 from rfl, i32_and_low h 15 (by omega),
    Nat.mod_eq_of_lt hh]

theorem longest_match_ok (self : Matcher) (P Qh Qp : Nat) (data : ByteArray) (fh fp : Nat → Option Nat)
    (L pos h vh best mc nice F : Nat)
    (hp : self.bytes.block.ptr = Int32.ofNat P) (hph : self.head.block.ptr = Int32.ofNat Qh)
    (hpp : self.prev.block.ptr = Int32.ofNat Qp) (hw : Whole self L) (hsz : data.size = L + 16)
    (hL : L + 16 ≤ 2 ^ 31) (hpos : pos ≤ L) (hh : fh h = some vh) (hhw : h < 32768)
    (hprev : ∀ k, k < 32768 → ∃ v, fp k = some v) (hbest : best < 2 ^ 31) (hmc : mc < 2 ^ 31)
    (hnice : nice < 2 ^ 31) (hF : mc < F) (hF258 : 258 < F) :
    ∃ n d, Found data pos best (min (L - pos) 258) n d ∧
      Returns F («core:deflate/core:deflate/Matcher::longest_match» self (Int32.ofNat pos) (Int32.ofNat h)
        (Int32.ofNat best) (Int32.ofNat mc) (Int32.ofNat nice)) (Int32.ofNat n, Int32.ofNat d)
        (Tables P Qh Qp data fh fp) := by
  suffices hs : ∃ v, (∃ n d, v = (Int32.ofNat n, Int32.ofNat d) ∧ Found data pos best (min (L - pos) 258) n d) ∧
      Returns F _ v (Tables P Qh Qp data fh fp) by
    obtain ⟨_, ⟨n, d, rfl, hf⟩, hy⟩ := hs
    exact ⟨n, d, hf, hy⟩
  simp only [«core:deflate/core:deflate/Matcher::longest_match»,
    «core:deflate/core:deflate/Matcher::longest_match$loop_1».eq_unfold, «core:deflate/MAX_MATCH», hw.len, hw.window,
    hw.low, pure_bind, i32_lit, bucket h hhw]
  refine bind_ex ((at_returns self.head Qh h vh F fh hph hh).mono fun _ h => h.2.1) ?_
  wado_step
  generalize hml : min (L - pos) 258 = ml
  have hml1 : ml ≤ 258 ∧ pos + ml ≤ L := by omega
  let T := Tables P Qh Qp data fh fp
  let I : Int32 × Int32 × Int32 × Int32 → Prop := fun s => ∃ bL bD n, s.1 = Int32.ofNat bL ∧
    s.2.1 = Int32.ofNat bD ∧ s.2.2.2 = Int32.ofNat n ∧ n ≤ mc ∧ Found data pos best ml bL bD
  let μ : Int32 × Int32 × Int32 × Int32 → Nat := fun s => mc - s.2.2.2.toBitVec.toNat
  let Q : Nat × (Int32 × Int32 × Int32 × Int32) → Prop := fun r => ∃ bL bD,
    r.2.1 = Int32.ofNat bL ∧ r.2.2.1 = Int32.ofNat bD ∧ Found data pos best ml bL bD
  refine loop_bind_measure _ _ _ I μ Q F ?_ ⟨best, 0, 0, rfl, rfl, rfl, Nat.zero_le _, Or.inl ⟨rfl, rfl⟩⟩
    (Nat.lt_of_le_of_lt (Nat.sub_le _ _) hF) _ ?_
  · rintro ⟨b1, b2, x, b4⟩ ⟨bL, bD, n, h1, h2, h4, hn, hf⟩
    simp only at h1 h2 h4; subst h1 h2 h4
    have hbL : bL < 2 ^ 31 := by rcases hf with ⟨rfl, -⟩ | ⟨-, -, h, -⟩ <;> omega
    have hge : best ≤ bL := by rcases hf with ⟨rfl, -⟩ | ⟨-, h, -⟩ <;> omega
    have hdone : ∀ c, ∃ st, Passes I μ Q (Int32.ofNat bL, Int32.ofNat bD, c, Int32.ofNat n) st ∧
        Returns F (pure (Step.done 0 (Int32.ofNat bL, Int32.ofNat bD, c, Int32.ofNat n))) st T :=
      fun c => ⟨_, Or.inr ⟨0, _, rfl, bL, bD, rfl, rfl, hf⟩, Returns.pure _ _ _⟩
    have hnext : ∀ c bL' bD', c < 2 ^ 31 → n < mc → Found data pos best ml bL' bD' →
        ∃ st, Passes I μ Q (Int32.ofNat bL, Int32.ofNat bD, Int32.ofNat c, Int32.ofNat n) st ∧
          Returns F («core:linear/core:linear/LinearArray<i32>::at$unchecked» self.prev
            (Int32.ofNat c &&& Int32.ofNat (32768 - 1)) >>= fun v =>
              pure (Step.next (Int32.ofNat bL', Int32.ofNat bD', v, Int32.ofNat (n + 1)))) st T := by
      intro c bL' bD' hc hnm hf'
      obtain ⟨v, hv⟩ := hprev (c % 32768) (by omega)
      rw [show (32768 - 1 : Nat) = 2 ^ 15 - 1 from rfl, i32_and_low c 15 (by omega)]
      refine ⟨_, Or.inl ⟨_, rfl, ⟨bL', bD', n + 1, rfl, rfl, rfl, by omega, hf'⟩, ?_⟩,
        Returns.bind ((at_returns self.prev Qp _ v F fp hpp hv).mono
          fun _ h => h.2.2) (Returns.pure _ _ _)⟩
      simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
    simp only
    by_cases hx : Int32.ofNat 0 ≤ x
    · obtain ⟨c, hc, rfl⟩ := i32_nonneg x hx
      by_cases hnm : n < mc
      · by_cases hcp : c < pos ∧ pos - c ≤ 32768
        · have hmatch : ∃ st, Passes I μ Q (Int32.ofNat bL, Int32.ofNat bD, Int32.ofNat c, Int32.ofNat n) st ∧
              Returns F («core:deflate/core:deflate/Matcher::match_len» self (Int32.ofNat c) (Int32.ofNat pos)
                (Int32.ofNat ml) >>= fun r =>
                if (decide (Int32.ofNat 3 ≤ r) && decide (Int32.ofNat bL < r)) = true then
                  if decide (Int32.ofNat nice ≤ r) = true then
                    pure (Step.done 0 (r, Int32.ofNat (pos - c), Int32.ofNat c, Int32.ofNat n))
                  else
                    «core:linear/core:linear/LinearArray<i32>::at$unchecked» self.prev
                      (Int32.ofNat c &&& Int32.ofNat (32768 - 1)) >>= fun v =>
                    pure (Step.next (r, Int32.ofNat (pos - c), v, Int32.ofNat (n + 1)))
                else
                  «core:linear/core:linear/LinearArray<i32>::at$unchecked» self.prev
                    (Int32.ofNat c &&& Int32.ofNat (32768 - 1)) >>= fun v =>
                  pure (Step.next (Int32.ofNat bL, Int32.ofNat bD, v, Int32.ofNat (n + 1)))) st T := by
            obtain ⟨r, hr, hy⟩ := match_len_ok self P data 0 data.size c pos ml F hp (Nat.zero_le _)
              (Nat.zero_le _) (by omega) (by omega) (by omega) (by omega)
            have hrm : r ≤ ml := hr.1
            refine bind_ex (hy.mono fun _ h => h.1) ?_
            by_cases hgood : 3 ≤ r ∧ bL < r
            · have hf' : Found data pos best ml r (pos - c) := Or.inr ⟨hgood.1, by omega, hrm,
                by omega, hcp.2, by omega, fun i hi => by
                  rw [show pos - (pos - c) = c by omega]; exact hr.2.1 i hi⟩
              by_cases hnice : nice ≤ r
              · wado_step
                exact ⟨_, Or.inr ⟨0, _, rfl, r, pos - c, rfl, rfl, hf'⟩, Returns.pure _ _ _⟩
              · wado_step
                exact hnext c r (pos - c) hc hnm hf'
            · rcases (show r < 3 ∨ r ≤ bL by omega) with h | h <;> wado_step <;>
                exact hnext c bL bD hc hnm hf
          by_cases hcm : max bL 2 < ml
          · wado_step
            have hb : ∀ k, k < data.size → Returns F («core:deflate/core:deflate/Matcher::byte» self (Int32.ofNat k))
                data[k]! T := fun k hk => by
              simp only [«core:deflate/core:deflate/Matcher::byte»]
              exact (input_at_returns data self.bytes P k F hp hk).mono fun _ h => h.1
            refine bind_ex (hb _ (by omega)) (bind_ex (hb _ (by omega)) ?_)
            by_cases e1 : data[c + max bL 2]!.toNat = data[pos + max bL 2]!.toNat
            · wado_step
              refine bind_ex (hb _ (by omega)) (bind_ex (hb _ (by omega)) ?_)
              by_cases e2 : data[c + max bL 2 - 1]!.toNat = data[pos + max bL 2 - 1]!.toNat
              · wado_step
                exact hmatch
              · wado_step
                exact hnext c bL bD hc hnm hf
            · wado_step
              exact hnext c bL bD hc hnm hf
          · wado_step
            exact hmatch
        · rcases (show pos ≤ c ∨ (c < pos ∧ 32768 < pos - c) by omega) with hcp | hcp
          · wado_step [eq_true (i32_sub_le_zero pos c (by omega) hc hcp)]
            exact hdone _
          · wado_step
            exact hdone _
      · wado_step
        exact hdone _
    · simp only [hx, decide_false, Bool.false_and, Bool.not_false, ↓reduceIte]
      exact hdone x
  · rintro ⟨e, b1, b2, b3, b4⟩ ⟨bL, bD, h1, h2, hf⟩
    simp only at h1 h2; subst h1 h2
    exact ⟨_, ⟨bL, bD, rfl, hf⟩, by simp only; exact Returns.pure _ _ _⟩

end TranslatedMatcher
