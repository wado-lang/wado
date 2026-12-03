import TranslatedChecksums

/-!
# `core:zlib`'s `adler32`, as `wado lean` translates it, equals `Zlib.adler32`

`adler32_eq` holds on every input a `List<u8>` can hold. The translation sums
up to 5552 bytes without reducing, 16 at a time and then one at a time, before
it takes both sums modulo 65521; `adler32_yields` proves that this equals
reducing after every byte, as `Zlib.adler32` does, and that no sum wraps.
-/

open Wado Translated

namespace TranslatedAdler32

/-! ## Folds over a byte range -/

/-- `n` steps of `f` over `data` from index `q`. -/
def go {β} (f : β → UInt8 → β) (data : ByteArray) : Nat → Nat → β → β
  | 0, _, s => s
  | n + 1, q, s => go f data n (q + 1) (f s data[q]!)

theorem go_add {β} (f : β → UInt8 → β) (data : ByteArray) (m n q s) :
    go f data (m + n) q s = go f data n (q + m) (go f data m q s) := by
  induction m generalizing q s with
  | zero => simp only [Nat.zero_add, Nat.add_zero, go]
  | succ m ih => rw [Nat.add_right_comm, go, ih, go, Nat.add_assoc, Nat.add_comm 1 m]

theorem go_succ {β} (f : β → UInt8 → β) (data : ByteArray) (n q s) :
    go f data (n + 1) q s = f (go f data n q s) data[q + n]! := by
  rw [go_add]; rfl

theorem foldl_go {β} (data : ByteArray) (f : β → UInt8 → β) (s : β) :
    data.foldl f s = go f data data.size 0 s := by
  suffices ∀ i j s, j + i = data.size →
      ByteArray.foldlM.loop (m := Id) (fun b a => pure (f b a)) data data.size (Nat.le_refl _) i j s
        = go f data i j s by
    simp only [ByteArray.foldl, ByteArray.foldlM, Nat.le_refl, ↓reduceDIte, Nat.sub_zero, Id.run]
    exact this _ _ _ (Nat.zero_add _)
  intro i
  induction i with
  | zero => intro j s _; rw [ByteArray.foldlM.loop]; split <;> rfl
  | succ i ih =>
    intro j s hij
    rw [ByteArray.foldlM.loop, dite_eq_left_of_eq_true (eq_true (by omega)), go]
    simp only [bind]
    rw [ih (j + 1) _ (by omega), getElem!_pos data j (by omega)]
    rfl

/-- A byte of Adler-32 as `Zlib.adler32` takes it. -/
def modStep (s : Nat × Nat) (b : UInt8) : Nat × Nat :=
  ((s.1 + b.toNat) % 65521, (s.2 + (s.1 + b.toNat) % 65521) % 65521)

/-- A byte of Adler-32 as the translation takes it, unreduced. -/
def rawStep (s : Nat × Nat) (b : UInt8) : Nat × Nat := (s.1 + b.toNat, s.2 + (s.1 + b.toNat))

theorem go_mod (data : ByteArray) (n q a b : Nat) :
    go modStep data n q (a % 65521, b % 65521)
      = ((go rawStep data n q (a, b)).1 % 65521, (go rawStep data n q (a, b)).2 % 65521) := by
  induction n generalizing q a b with
  | zero => rfl
  | succ n ih =>
    rw [go, go, ← ih]
    simp only [modStep, rawStep, Nat.mod_add_mod, Nat.add_mod_mod]

theorem go_mod_lt (data : ByteArray) (n q a b : Nat) (ha : a < 65521) (hb : b < 65521) :
    (go modStep data n q (a, b)).1 < 65521 ∧ (go modStep data n q (a, b)).2 < 65521 := by
  induction n generalizing q a b with
  | zero => exact ⟨ha, hb⟩
  | succ n ih => exact ih _ _ _ (Nat.mod_lt _ (by decide)) (Nat.mod_lt _ (by decide))

theorem go_raw_bound (data : ByteArray) (n q a b : Nat) :
    (go rawStep data n q (a, b)).1 ≤ a + 255 * n ∧
      2 * (go rawStep data n q (a, b)).2 ≤ 2 * b + 2 * n * a + 255 * n * (n + 1) := by
  induction n with
  | zero => simp [go]
  | succ n ih =>
    rw [go_succ]
    have hx := (data[q + n]!).toNat_lt
    simp only [rawStep]
    simp only [Nat.mul_add, Nat.add_mul, Nat.mul_one] at *
    omega

/-! ## Running a translation -/

/-- `m` returns `a` under fuel `F` and leaves memory as it found it. -/
def Yields (F : Nat) (m : M α) (a : α) : Prop := ∀ mem, m mem F = .ok (a, mem)

theorem Yields.pure (F : Nat) (a : α) : Yields F (Pure.pure a : M α) a := fun _ => rfl

theorem Yields.pure_of_eq {F : Nat} {a b : α} (h : a = b) : Yields F (Pure.pure a : M α) b :=
  h ▸ Yields.pure F a

theorem Yields.bind {F : Nat} {m : M α} {f : α → M β} {a : α} {b : β}
    (h1 : Yields F m a) (h2 : Yields F (f a) b) : Yields F (m >>= f) b := by
  intro mem
  show (do let (a, s) ← m mem F; f a s F : Except Trap (β × Mem)) = _
  rw [h1 mem]
  exact h2 mem

/-- A loop whose `i`-th pass takes its locals from `R i` to `R (i + 1)`, and
whose pass `k` leaves it, ends with `R k`, given fuel for `k + 1` passes. -/
theorem loop_yields (s : σ) (body : σ → M (Step σ)) (R : Nat → σ) (k F : Nat) (h0 : s = R 0)
    (hF : k < F)
    (hnext : ∀ i, i < k → Yields F (body (R i)) (.next (R (i + 1))))
    (hdone : Yields F (body (R k)) (.done 0 (R k))) :
    Yields F (Wado.loop s body) (0, R k) := by
  have : ∀ G j, k - j < G → j ≤ k → Yields F (loopN body G (R j)) (0, R k) := by
    intro G
    induction G with
    | zero => intro j h; omega
    | succ G ih =>
      intro j hG hj mem
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
      by_cases hjk : j = k
      · subst hjk; rw [hdone mem]; rfl
      · rw [hnext j (by omega) mem]
        exact ih (j + 1) (by omega) (by omega) mem
  intro mem
  exact h0 ▸ this F 0 (by omega) (Nat.zero_le _) mem

/-! ## The operations `adler32` performs -/

theorem idx_ofNat (bytes : ByteArray) (u : Int32) (n : Nat) (h : n < bytes.size)
    (hn : n < 2 ^ 31) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»
      ⟨bytes.data, u⟩ (Int32.ofNat n) = pure bytes[n]! := by
  have hi : (Int32.ofNat n).toInt = n := Int32.toInt_ofNat_of_lt hn
  have hneg : ¬ Int32.ofNat n < 0 := by
    rw [Int32.lt_iff_toInt_lt, hi]; simp
  simp [«core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    Builtin.array_get_value, hi, hneg, getElem!_pos, h]
  rfl

theorem cast_u8 (x : UInt8) : (Wado.cast x : UInt32) = UInt32.ofNat x.toNat := by
  have := x.toNat_lt
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.ofInt]
  congr 1
  omega

theorem i32_lit (k : Nat) : (no_index (OfNat.ofNat k) : Int32) = Int32.ofNat k := rfl
theorem u32_lit (k : Nat) : (no_index (OfNat.ofNat k) : UInt32) = UInt32.ofNat k := rfl

theorem i32_add (a b : Nat) : Int32.ofNat a + Int32.ofNat b = Int32.ofNat (a + b) :=
  (Int32.ofNat_add a b).symm

theorem i32_sub (a b : Nat) (h : b ≤ a) : Int32.ofNat a - Int32.ofNat b = Int32.ofNat (a - b) :=
  (Int32.ofNat_sub a b h).symm

theorem u32_add (a b : Nat) : UInt32.ofNat a + UInt32.ofNat b = UInt32.ofNat (a + b) :=
  (UInt32.ofNat_add a b).symm

theorem i32_lt (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    (Int32.ofNat a < Int32.ofNat b) = (a < b) := propext (Int32.ofNat_lt_iff_lt ha hb)

theorem i32_le (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    (Int32.ofNat a ≤ Int32.ofNat b) = (a ≤ b) := propext (Int32.ofNat_le_iff_le ha hb)

theorem i32_beq (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    (Int32.ofNat a == Int32.ofNat b) = decide (a = b) := by
  by_cases h : a = b
  · subst h; simp
  · have : Int32.ofNat a ≠ Int32.ofNat b := by
      intro e; have := congrArg Int32.toInt e
      rw [Int32.toInt_ofNat_of_lt ha, Int32.toInt_ofNat_of_lt hb] at this; omega
    simp [h, this]

theorem i32_min (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    «core:prelude/numeric.wado/i32::min» (Int32.ofNat a) (Int32.ofNat b)
      = pure (Int32.ofNat (min a b)) := by
  simp only [«core:prelude/numeric.wado/i32::min», Builtin.select, Int32.ofNat_lt_iff_lt ha hb]
  by_cases h : a < b
  · simp [h, Nat.min_eq_left (Nat.le_of_lt h)]
  · simp [h, Nat.min_eq_right (Nat.le_of_not_lt h)]

theorem u32_rem (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) (h0 : b ≠ 0) :
    WDiv.rem (UInt32.ofNat a) (UInt32.ofNat b) = (pure (UInt32.ofNat (a % b)) : M UInt32) := by
  have : (UInt32.ofNat b == 0) = false := by
    simp; intro e; have := congrArg UInt32.toNat e; simp [Nat.mod_eq_of_lt hb] at this; omega
  simp only [WDiv.rem, this, Bool.false_eq_true, ↓reduceIte, UInt32.ofNat_mod ha hb]

theorem low_half (a b : Nat) (ha : a < 65536) :
    UInt32.ofNat (b * 65536 + a) &&& 65535 = UInt32.ofNat a := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_and, UInt32.toNat_ofNat', UInt32.toNat_ofNat']
  rw [show (65535 : UInt32).toNat = 2 ^ 16 - 1 from rfl, Nat.and_two_pow_sub_one_eq_mod]
  omega

theorem high_half (a b : Nat) (ha : a < 65536) (hb : b < 65536) :
    UInt32.ofNat (b * 65536 + a) >>> 16 &&& 65535 = UInt32.ofNat b := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_and, UInt32.toNat_shiftRight, UInt32.toNat_ofNat', UInt32.toNat_ofNat']
  rw [show (65535 : UInt32).toNat = 2 ^ 16 - 1 from rfl, Nat.and_two_pow_sub_one_eq_mod,
    show (16 : UInt32).toNat = 16 from rfl, Nat.shiftRight_eq_div_pow]
  simp only [Nat.reduceMod, Nat.reducePow]
  omega

theorem halves (a b : Nat) (ha : a < 65536) (hb : b < 65536) :
    UInt32.ofNat a ||| UInt32.ofNat b <<< 16 = UInt32.ofNat (b * 65536 + a) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_or, UInt32.toNat_shiftLeft, UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    UInt32.toNat_ofNat', show (16 : UInt32).toNat = 16 from rfl, Nat.shiftLeft_eq]
  simp only [Nat.reduceMod, Nat.reducePow]
  rw [Nat.mod_eq_of_lt (a := a) (by omega), Nat.mod_eq_of_lt (a := b) (by omega),
    Nat.mod_eq_of_lt (a := b * 65536 + a) (by omega), Nat.mod_eq_of_lt (a := b * 65536) (by omega),
    Nat.or_comm, Nat.mul_comm, show (65536 : Nat) = 2 ^ 16 from rfl,
    ← Nat.two_pow_add_eq_or_of_lt (i := 16) (by omega), Nat.add_comm]

/-! ## The loops' locals -/

section
variable (bytes : ByteArray)

/-- The sums after `c` bytes from `q`, starting from `(a, b)`. -/
def G (a b q c : Nat) : Nat × Nat := go modStep bytes c q (a, b)

/-- The outer loop's locals after `i` blocks of 5552 bytes. -/
def Rout (a b q len i : Nat) : UInt32 × UInt32 × Int32 × Int32 :=
  (UInt32.ofNat (G bytes a b q (min len (5552 * i))).1,
    UInt32.ofNat (G bytes a b q (min len (5552 * i))).2,
    Int32.ofNat (q + min len (5552 * i)), Int32.ofNat (len - min len (5552 * i)))

/-- The inner loops' locals after `j` bytes of a block of `kk` from `p`. -/
def Rin (A B p kk j : Nat) : UInt32 × UInt32 × Int32 × Int32 :=
  (UInt32.ofNat (go rawStep bytes j p (A, B)).1, UInt32.ofNat (go rawStep bytes j p (A, B)).2,
    Int32.ofNat (p + j), Int32.ofNat (kk - j))

end

/-! ## The proof -/

/-- `adler32` continues the sums `(a, b)` over `len` bytes from `q`. -/
theorem adler32_yields (bytes : ByteArray) (u : Int32) (a b q len F : Nat)
    (ha : a < 65521) (hb : b < 65521) (hq : q + len ≤ bytes.size) (hs : bytes.size < 2 ^ 31)
    (hF : len / 16 + 17 ≤ F) :
    Yields F (adler32 (UInt32.ofNat (b * 65536 + a)) ⟨bytes.data, u⟩ (Int32.ofNat q) (Int32.ofNat len))
      (UInt32.ofNat ((G bytes a b q len).2 * 65536 + (G bytes a b q len).1)) := by
  simp only [adler32, low_half a b (by omega), high_half a b (by omega) (by omega), i32_lit,
    i32_beq len 0 (by omega) (by omega)]
  by_cases h0 : len = 0
  · subst h0
    simp only [decide_true, ↓reduceIte, halves a b (by omega) (by omega)]
    exact Yields.pure _ _
  simp only [h0, decide_false, Bool.false_eq_true, ↓reduceIte]
  refine Yields.bind (loop_yields _ _ (Rout bytes a b q len) ((len + 5551) / 5552) F
    (by simp [Rout, G, go]) (by omega) ?_ ?_) ?_
  · intro i hi
    have hc : min len (5552 * i) = 5552 * i := by omega
    have hc1 : min len (5552 * (i + 1)) = 5552 * i + min (len - 5552 * i) 5552 := by omega
    simp only [Rout, hc, hc1]
    generalize hk : min (len - 5552 * i) 5552 = kk at *
    have hkk : 0 < kk ∧ kk ≤ 5552 ∧ 5552 * i + kk ≤ len := by omega
    simp (disch := omega) only [GT.gt, i32_lt, i32_min, hk, pure_bind]
    simp only [show 0 < len - 5552 * i from by omega, decide_true, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte]
    have hp : q + 5552 * i + kk ≤ bytes.size := by omega
    generalize hpq : q + 5552 * i = p at *
    generalize hA : (G bytes a b q (5552 * i)).fst = A
    generalize hB : (G bytes a b q (5552 * i)).snd = B
    have hAB : A < 65521 ∧ B < 65521 := hA ▸ hB ▸ go_mod_lt bytes _ _ _ _ ha hb
    -- 16 bytes a pass
    refine Yields.bind (loop_yields _ _ (fun j => Rin bytes A B p kk (16 * j)) (kk / 16) F
      (by simp [Rin, go]) (by omega) ?_ ?_) ?_
    · intro j hj
      have h16 : 16 ≤ kk - 16 * j := by omega
      simp (disch := omega) only [Rin, GE.ge, i32_le, h16, decide_true, Bool.not_true,
        Bool.false_eq_true, ↓reduceIte, i32_add, i32_sub, idx_ofNat, pure_bind, cast_u8, u32_add]
      refine Yields.pure_of_eq ?_
      simp only [Nat.mul_succ, go_add, go, rawStep, Nat.add_assoc, Nat.reduceAdd, Nat.sub_sub]
    · have hlt : ¬ 16 ≤ kk - 16 * (kk / 16) := by omega
      simp (disch := omega) only [Rin, GE.ge, i32_le, hlt, decide_false, Bool.not_false,
        ↓reduceIte]
      exact Yields.pure _ _
    -- the rest of the block, a byte a pass
    refine Yields.bind (loop_yields _ _ (fun j => Rin bytes A B p kk (16 * (kk / 16) + j)) (kk % 16) F
      (by simp [Rin]) (by omega) ?_ ?_) ?_
    · intro j hj
      rw [show 16 * (kk / 16) + (j + 1) = 16 * (kk / 16) + j + 1 from rfl]
      have h0 : 0 < kk - (16 * (kk / 16) + j) := by omega
      simp (disch := omega) only [Rin, i32_lt, h0, decide_true, Bool.not_true,
        Bool.false_eq_true, ↓reduceIte, i32_add, i32_sub, idx_ofNat, pure_bind, cast_u8, u32_add]
      refine Yields.pure_of_eq ?_
      simp only [go_succ, rawStep]
      simp only [Nat.add_assoc, Nat.sub_sub]
    · rw [Nat.div_add_mod]
      simp (disch := omega) only [Rin, i32_lt, Nat.sub_self, Nat.lt_irrefl,
        decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _
    -- the reduction: neither sum wrapped, so reducing once equals reducing each byte
    · rw [Nat.div_add_mod]
      have h1 := go_raw_bound bytes kk p A B
      have h2 : 2 * kk * A ≤ 2 * 5552 * 65521 := Nat.mul_le_mul (by omega) (by omega)
      have h3 : 255 * kk * (kk + 1) ≤ 255 * 5552 * 5553 := Nat.mul_le_mul (by omega) (by omega)
      have hs1 : (go rawStep bytes kk p (A, B)).1 < 2 ^ 32 := by omega
      have hs2 : (go rawStep bytes kk p (A, B)).2 < 2 ^ 32 := by omega
      have hG : G bytes a b q (5552 * i + kk)
          = ((go rawStep bytes kk p (A, B)).1 % 65521, (go rawStep bytes kk p (A, B)).2 % 65521) := by
        have : go modStep bytes (5552 * i) q (a, b) = (A % 65521, B % 65521) := by
          rw [Nat.mod_eq_of_lt hAB.1, Nat.mod_eq_of_lt hAB.2, ← hA, ← hB]; rfl
        rw [G, go_add, hpq, this, go_mod]
      simp (disch := omega) only [Rin, u32_lit, u32_rem, pure_bind, i32_sub]
      refine Yields.pure_of_eq ?_
      simp only [hG, Nat.sub_sub, ← hpq, Nat.add_assoc]
  · have hc : min len (5552 * ((len + 5551) / 5552)) = len := by omega
    simp (disch := omega) only [Rout, hc, GT.gt, i32_lt, Nat.sub_self, Nat.lt_irrefl,
      decide_false, Bool.not_false, ↓reduceIte]
    exact Yields.pure _ _
  · have hc : min len (5552 * ((len + 5551) / 5552)) = len := by omega
    have hlt := go_mod_lt bytes len q a b ha hb
    simp only [Rout, hc]
    rw [halves _ _ (by simp only [G]; omega) (by simp only [G]; omega)]
    exact Yields.pure _ _

theorem spec_eq_G (bytes : ByteArray) :
    Zlib.adler32 bytes
      = UInt32.ofNat ((G bytes 1 0 0 bytes.size).2 * 65536 + (G bytes 1 0 0 bytes.size).1) := by
  have : (fun (s : Nat × Nat) (b : UInt8) =>
      match s with
      | (s1, s2) =>
        ((s1 + b.toNat) % Zlib.adlerBase, (s2 + (s1 + b.toNat) % Zlib.adlerBase) % Zlib.adlerBase))
      = modStep := by
    funext s b; rfl
  simp only [Zlib.adler32, this, foldl_go, G]

/-- The translated `adler32` of every byte a `List<u8>` can hold is
`Zlib.adler32`'s, from whatever memory `init` leaves, which it leaves as it
found it. The fuel is one pass more than the longest loop takes. -/
theorem adler32_eq (bytes : ByteArray) (hs : bytes.size < 2 ^ 31) (F : Nat)
    (hF : bytes.size / 16 + 17 ≤ F) (mem : Mem) :
    adler32 1 (TranslatedChecksums.list bytes) 0 (Int32.ofNat bytes.size) mem F
      = .ok (Zlib.adler32 bytes, mem) := by
  rw [spec_eq_G]
  exact adler32_yields bytes _ 1 0 0 bytes.size F (by decide) (by decide) (by omega) hs hF mem

/-- info: 'TranslatedAdler32.adler32_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adler32_eq

end TranslatedAdler32
