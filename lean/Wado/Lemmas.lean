import Wado.Prelude

/-!
# Lemmas for proofs about translations

What a proof needs to run a translation step by step: `Yields` and the loop
rule, folds over a range of bytes, the integer operations on values that do not
wrap, loads from linear memory that holds known bytes, and the SIMD operations
on vectors whose lanes do not wrap.
-/

namespace Wado

/-! ## Running a translation -/

/-- `m` returns `a` under fuel `F` from every memory `H` holds of, and leaves
that memory as it found it. -/
def Yields (F : Nat) (m : M α) (a : α) (H : Mem → Prop := fun _ => True) : Prop :=
  ∀ mem, H mem → m mem F = .ok (a, mem)

theorem Yields.pure (F : Nat) (a : α) (H : Mem → Prop) : Yields F (Pure.pure a : M α) a H :=
  fun _ _ => rfl

theorem Yields.pure_of_eq {F : Nat} {a b : α} {H : Mem → Prop} (h : a = b) :
    Yields F (Pure.pure a : M α) b H :=
  h ▸ Yields.pure F a H

theorem Yields.bind {F : Nat} {m : M α} {f : α → M β} {a : α} {b : β} {H : Mem → Prop}
    (h1 : Yields F m a H) (h2 : Yields F (f a) b H) : Yields F (m >>= f) b H := by
  intro mem hm
  show (do let (a, s) ← m mem F; f a s F : Except Trap (β × Mem)) = _
  rw [h1 mem hm]
  exact h2 mem hm

theorem Yields.mono {F : Nat} {m : M α} {a : α} {H H' : Mem → Prop} (h : Yields F m a H)
    (hH : ∀ mem, H' mem → H mem) : Yields F m a H' :=
  fun mem hm => h mem (hH mem hm)

/-! ## Cells -/

/-- Reading a cell every memory `H` holds of keeps `false` in, as a live
`ListView`'s `released` does. -/
theorem shared_get_false {F : Nat} {H : Mem → Prop} (c : Shared Bool)
    (h : ∀ mem, H mem → mem.cells[c.id]? = some 0) : Yields F (shared_get c) false H := by
  intro mem hm
  simp only [shared_get, h mem hm, bind, StateT.bind, ReaderT.bind, Except.bind, get, getThe,
    MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, CellValue.ofInt]
  rfl

/-- A loop whose `i`-th pass takes its locals from `R i` to `R (i + 1)`, and
whose pass `k` leaves it, ends with `R k`, given fuel for `k + 1` passes. -/
theorem loop_yields {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (R : Nat → σ) (k F : Nat)
    (h0 : s = R 0) (hF : k < F)
    (hnext : ∀ i, i < k → Yields F (body (R i)) (.next (R (i + 1))) H)
    (hdone : Yields F (body (R k)) (.done 0 (R k)) H) :
    Yields F (Wado.loop s body) (0, R k) H := by
  have : ∀ G j, k - j < G → j ≤ k → Yields F (loopN body G (R j)) (0, R k) H := by
    intro G
    induction G with
    | zero => intro j h; omega
    | succ G ih =>
      intro j hG hj mem hm
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
      by_cases hjk : j = k
      · subst hjk; rw [hdone mem hm]; rfl
      · rw [hnext j (by omega) mem hm]
        exact ih (j + 1) (by omega) (by omega) mem hm
  intro mem hm
  exact h0 ▸ this F 0 (by omega) (Nat.zero_le _) mem hm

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

theorem go_congr {β} (f : β → UInt8 → β) (d e : ByteArray) (n q r : Nat) (s : β)
    (h : ∀ i < n, d[q + i]! = e[r + i]!) : go f d n q s = go f e n r s := by
  induction n generalizing q r s with
  | zero => rfl
  | succ n ih =>
    have h0 := h 0 (by omega)
    rw [Nat.add_zero, Nat.add_zero] at h0
    rw [go, go, h0, ih (q + 1) (r + 1) _ fun i hi => by
      rw [Nat.add_assoc, Nat.add_assoc, Nat.add_comm 1 i]; exact h (i + 1) (by omega)]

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

/-! ## Integers that do not wrap -/

theorem i32_lit (k : Nat) : (no_index (OfNat.ofNat k) : Int32) = Int32.ofNat k := rfl
theorem u32_lit (k : Nat) : (no_index (OfNat.ofNat k) : UInt32) = UInt32.ofNat k := rfl
theorem u64_lit (k : Nat) : (no_index (OfNat.ofNat k) : UInt64) = UInt64.ofNat k := rfl

theorem i32_add (a b : Nat) : Int32.ofNat a + Int32.ofNat b = Int32.ofNat (a + b) :=
  (Int32.ofNat_add a b).symm

theorem i32_sub (a b : Nat) (h : b ≤ a) : Int32.ofNat a - Int32.ofNat b = Int32.ofNat (a - b) :=
  (Int32.ofNat_sub a b h).symm

theorem i32_mul (a b : Nat) : Int32.ofNat a * Int32.ofNat b = Int32.ofNat (a * b) :=
  (Int32.ofNat_mul a b).symm

theorem u64_add (a b : Nat) : UInt64.ofNat a + UInt64.ofNat b = UInt64.ofNat (a + b) :=
  (UInt64.ofNat_add a b).symm

theorem u64_mul (a b : Nat) : UInt64.ofNat a * UInt64.ofNat b = UInt64.ofNat (a * b) :=
  (UInt64.ofNat_mul a b).symm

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

theorem i32_shr4 (n : Nat) (h : n < 2 ^ 31) :
    Int32.ofNat n >>> Int32.ofNat 4 = Int32.ofNat (n / 16) := by
  apply Int32.toBitVec_inj.mp
  rw [Int32.toBitVec_shiftRight, show (Int32.ofNat 4).toBitVec.smod 32 = 4#32 by decide,
    show (Int32.ofNat n).toBitVec = BitVec.ofNat 32 n from rfl,
    show (Int32.ofNat (n / 16)).toBitVec = BitVec.ofNat 32 (n / 16) from rfl]
  apply BitVec.eq_of_toNat_eq
  have hm : (BitVec.ofNat 32 n).msb = false := by
    rw [BitVec.msb_eq_decide]; simp; omega
  rw [BitVec.sshiftRight', BitVec.toNat_sshiftRight_of_msb_false hm]
  simp [Nat.shiftRight_eq_div_pow]
  omega

theorem u32_add (a b : Nat) : UInt32.ofNat a + UInt32.ofNat b = UInt32.ofNat (a + b) :=
  (UInt32.ofNat_add a b).symm

theorem u32_mul (a b : Nat) : UInt32.ofNat a * UInt32.ofNat b = UInt32.ofNat (a * b) :=
  (UInt32.ofNat_mul a b).symm

theorem u32_sub (a b : Nat) (ha : a < 2 ^ 32) (h : b ≤ a) :
    UInt32.ofNat a - UInt32.ofNat b = UInt32.ofNat (a - b) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_sub_of_le _ _ (by
    rw [UInt32.le_iff_toNat_le, UInt32.toNat_ofNat', UInt32.toNat_ofNat']; omega)]
  simp only [UInt32.toNat_ofNat']
  omega

theorem u32_le (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    (UInt32.ofNat a ≤ UInt32.ofNat b) = (a ≤ b) := by
  rw [UInt32.le_iff_toNat_le, UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt ha,
    Nat.mod_eq_of_lt hb]

theorem u32_rem (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) (h0 : b ≠ 0) :
    WDiv.rem (UInt32.ofNat a) (UInt32.ofNat b) = (pure (UInt32.ofNat (a % b)) : M UInt32) := by
  have : (UInt32.ofNat b == 0) = false := by
    simp; intro e; have := congrArg UInt32.toNat e; simp [Nat.mod_eq_of_lt hb] at this; omega
  simp only [WDiv.rem, this, Bool.false_eq_true, ↓reduceIte, UInt32.ofNat_mod ha hb]

theorem i32_rem (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) (h1 : 1 < b) :
    WDiv.rem (Int32.ofNat a) (Int32.ofNat b) = (pure (Int32.ofNat (a % b)) : M Int32) := by
  have hz : (Int32.ofNat b == 0) = false := by
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, i32_beq _ _ hb (by decide)]; simp; omega
  have hm : (Int32.ofNat b == -1) = false := by
    simp only [beq_eq_false_iff_ne, ne_eq]
    intro e; have := congrArg Int32.toInt e
    rw [Int32.toInt_ofNat_of_lt hb] at this; simp at this
  simp only [WDiv.rem, hz, hm, Bool.false_eq_true, ↓reduceIte]
  congr 1
  apply Int32.toInt_inj.mp
  rw [Int32.toInt_mod, Int32.toInt_ofNat_of_lt ha, Int32.toInt_ofNat_of_lt hb,
    Int32.toInt_ofNat_of_lt (by have := Nat.mod_lt a (by omega : b > 0); omega)]
  simp [Int.tmod_eq_emod_of_nonneg]

theorem u64_rem (a b : Nat) (ha : a < 2 ^ 64) (hb : b < 2 ^ 64) (h0 : b ≠ 0) :
    WDiv.rem (UInt64.ofNat a) (UInt64.ofNat b) = (pure (UInt64.ofNat (a % b)) : M UInt64) := by
  have : (UInt64.ofNat b == 0) = false := by
    simp; intro e; have := congrArg UInt64.toNat e; simp [Nat.mod_eq_of_lt hb] at this; omega
  simp only [WDiv.rem, this, Bool.false_eq_true, ↓reduceIte, UInt64.ofNat_mod ha hb]

theorem cast_u8_u64 (x : UInt8) : (Wado.cast x : UInt64) = UInt64.ofNat x.toNat := by
  have := x.toNat_lt
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt]
  congr 1
  omega

theorem cast_u8_u32 (x : UInt8) : (Wado.cast x : UInt32) = x.toUInt32 := by
  have := x.toNat_lt
  apply UInt32.toNat_inj.mp
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.ofInt, UInt8.toNat_toUInt32]
  simp
  omega

theorem cast_i32_u64 (n : Nat) (h : n < 2 ^ 31) :
    (Wado.cast (Int32.ofNat n) : UInt64) = UInt64.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h, UInt64.ofInt]
  congr 1; omega

theorem cast_i32_u32 (n : Nat) (h : n < 2 ^ 31) :
    (Wado.cast (Int32.ofNat n) : UInt32) = UInt32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h, UInt32.ofInt]
  congr 1; omega

theorem cast_u32_u64 (n : Nat) (h : n < 2 ^ 32) :
    (Wado.cast (UInt32.ofNat n) : UInt64) = UInt64.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt, UInt32.toNat_ofNat']
  congr 1; omega

theorem cast_u64_u32 (n : Nat) : (Wado.cast (UInt64.ofNat n) : UInt32) = UInt32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.ofInt, UInt64.toNat_ofNat']
  apply UInt32.toNat_inj.mp
  simp
  omega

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

theorem or_mul65536 (a b : Nat) (ha : a < 65536) : a ||| b * 65536 = b * 65536 + a := by
  rw [Nat.or_comm, Nat.mul_comm, show (65536 : Nat) = 2 ^ 16 from rfl,
    ← Nat.two_pow_add_eq_or_of_lt (i := 16) (by omega)]

theorem halves32 (a b : Nat) (ha : a < 65536) (hb : b < 65536) :
    UInt32.ofNat a ||| UInt32.ofNat b <<< 16 = UInt32.ofNat (b * 65536 + a) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_or, UInt32.toNat_shiftLeft, UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    UInt32.toNat_ofNat', show (16 : UInt32).toNat = 16 from rfl, Nat.shiftLeft_eq]
  simp only [Nat.reduceMod, Nat.reducePow]
  rw [Nat.mod_eq_of_lt (a := a) (by omega), Nat.mod_eq_of_lt (a := b) (by omega),
    Nat.mod_eq_of_lt (a := b * 65536 + a) (by omega), Nat.mod_eq_of_lt (a := b * 65536) (by omega),
    or_mul65536 a b ha]

theorem halves64 (a b : Nat) (ha : a < 65536) (hb : b < 65536) :
    UInt64.ofNat a ||| UInt64.ofNat b <<< 16 = UInt64.ofNat (b * 65536 + a) := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_or, UInt64.toNat_shiftLeft, UInt64.toNat_ofNat', UInt64.toNat_ofNat',
    UInt64.toNat_ofNat', show (16 : UInt64).toNat = 16 from rfl, Nat.shiftLeft_eq]
  simp only [Nat.reduceMod, Nat.reducePow]
  rw [Nat.mod_eq_of_lt (a := a) (by omega), Nat.mod_eq_of_lt (a := b) (by omega),
    Nat.mod_eq_of_lt (a := b * 65536 + a) (by omega), Nat.mod_eq_of_lt (a := b * 65536) (by omega),
    or_mul65536 a b ha]

/-! ## Digits -/

/-- `c 0 + c 1 * B + … + c (n-1) * B^(n-1)` with `B = 2 ^ w`. -/
def digits (w : Nat) (c : Nat → Nat) (n : Nat) : Nat :=
  (List.range n).foldl (fun acc i => acc + c i * 2 ^ (w * i)) 0

theorem digits_succ (w : Nat) (c : Nat → Nat) (n : Nat) :
    digits w c (n + 1) = digits w c n + c n * 2 ^ (w * n) := by
  simp [digits, List.range_succ, List.foldl_append]

theorem digits_congr (w : Nat) (c c' : Nat → Nat) (n : Nat) (h : ∀ i, i < n → c i = c' i) :
    digits w c n = digits w c' n := by
  induction n with
  | zero => rfl
  | succ n ih => rw [digits_succ, digits_succ, ih (fun i hi => h i (by omega)), h n (by omega)]

theorem digits_lt (w : Nat) (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ w) (n : Nat) :
    digits w c n < 2 ^ (w * n) := by
  induction n with
  | zero => simp [digits]
  | succ n ih =>
    rw [digits_succ, Nat.mul_succ, Nat.pow_add]
    have := hc n
    have h1 : c n * 2 ^ (w * n) + 2 ^ (w * n) ≤ 2 ^ w * 2 ^ (w * n) := by
      rw [← Nat.succ_mul]; exact Nat.mul_le_mul_right _ this
    rw [Nat.mul_comm (2 ^ (w * n))]
    omega

theorem digits_get (w : Nat) (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ w) (n i : Nat) (hi : i < n) :
    digits w c n / 2 ^ (w * i) % 2 ^ w = c i := by
  induction n with
  | zero => omega
  | succ n ih =>
    rw [digits_succ]
    by_cases h : i < n
    · have ih := ih h
      obtain ⟨d, rfl⟩ : ∃ d, n = i + (1 + d) := ⟨n - i - 1, by omega⟩
      have e : 2 ^ (w * (i + (1 + d))) = 2 ^ (w * i) * (2 ^ w * 2 ^ (w * d)) := by
        rw [Nat.mul_add, Nat.mul_add, Nat.mul_one, Nat.pow_add, Nat.pow_add]
      rw [e, ← Nat.mul_assoc, Nat.mul_comm (c _) (2 ^ (w * i)), Nat.mul_assoc,
        Nat.add_mul_div_left _ _ (Nat.two_pow_pos _), ← Nat.mul_assoc, Nat.mul_comm _ (2 ^ w),
        Nat.mul_assoc, Nat.add_mul_mod_self_left, ih]
    · have : i = n := by omega
      subst this
      rw [Nat.add_mul_div_right _ _ (Nat.two_pow_pos _),
        Nat.div_eq_of_lt (digits_lt w c hc i), Nat.zero_add, Nat.mod_eq_of_lt (hc i)]

/-- Little-endian bytes, as `peek` reads them. -/
theorem foldr_digits (b : Nat → Nat) (n init : Nat) :
    (List.range n).foldr (fun k acc => acc * 256 + b k) init = digits 8 b n + init * 2 ^ (8 * n) := by
  induction n generalizing init with
  | zero => simp [digits]
  | succ n ih =>
    rw [List.range_succ, List.foldr_append, List.foldr_cons, List.foldr_nil, ih, digits_succ,
      show 8 * (n + 1) = 8 * n + 8 by omega, Nat.pow_add]
    generalize 2 ^ (8 * n) = X
    rw [show (2 : Nat) ^ 8 = 256 from rfl, Nat.add_mul, Nat.mul_assoc init 256 X,
      Nat.mul_comm 256 X]
    omega

/-! ## Linear memory that holds known bytes -/

/-- Linear memory holds `data[k]` at `P + k`, written, for `k` in `[lo, hi)`. -/
def Holds (P : Nat) (data : ByteArray) (lo hi : Nat) (mem : Mem) : Prop :=
  P + hi ≤ mem.bytes.size ∧ P + hi ≤ 2 ^ 32 ∧
    ∀ k, lo ≤ k → k < hi → mem.bytes[P + k]! = data[k]! ∧ mem.written[P + k]! = 1

/-- `Holds`, read through a live `ListView` whose `released` is the cell `c`. -/
def Viewed (P : Nat) (data : ByteArray) (lo hi : Nat) (c : Shared Bool) (mem : Mem) : Prop :=
  Holds P data lo hi mem ∧ mem.cells[c.id]? = some 0

theorem address_add (P q : Nat) (h : P + q < 2 ^ 32) :
    address (Int32.ofNat P + Int32.ofNat q) = P + q := by
  simp only [address, Int32.toBitVec_add, BitVec.toNat_add]
  rw [show (Int32.ofNat P).toBitVec.toNat = P % 2 ^ 32 from rfl,
    show (Int32.ofNat q).toBitVec.toNat = q % 2 ^ 32 from rfl]
  omega

/-- A load of `data[q .. q + width)` from memory that holds it. -/
theorem load_yields [Bits α] (P q : Nat) (data : ByteArray) (lo hi F : Nat)
    (hq : lo ≤ q) (hw : q + Bits.width α ≤ hi) (hw1 : 0 < Bits.width α) :
    Yields F (Builtin.load (α := α) (Int32.ofNat P + Int32.ofNat q))
      (Bits.ofNat (digits 8 (fun k => data[q + k]!.toNat) (Bits.width α))) (Holds P data lo hi) := by
  intro mem ⟨hsz, h32, hb⟩
  have ha := address_add P q (by omega)
  have hd : (List.range (Bits.width α)).foldr (fun k acc => acc * 256 + mem.bytes[P + q + k]!.toNat) 0
      = digits 8 (fun k => data[q + k]!.toNat) (Bits.width α) := by
    rw [foldr_digits, Nat.zero_mul, Nat.add_zero]
    apply digits_congr; intro k hk; rw [Nat.add_assoc, (hb (q + k) (by omega) (by omega)).1]
  rw [Builtin.load_ok _ _ _ (by rw [ha]; omega)
    (fun k hk => by rw [ha, Nat.add_assoc]; exact (hb (q + k) (by omega) (by omega)).2), ha, hd]

theorem load_u8_yields (P q : Nat) (data : ByteArray) (lo hi F : Nat) (hq : lo ≤ q) (hw : q < hi) :
    Yields F (Builtin.load (α := UInt8) (Int32.ofNat P + Int32.ofNat q)) data[q]! (Holds P data lo hi) := by
  have h := load_yields (α := UInt8) P q data lo hi F hq hw (by decide)
  simpa [show Bits.width UInt8 = 1 from rfl, digits, Bits.ofNat] using h

/-! ## SIMD lanes that do not wrap -/

theorem toNat_emod (x : Int) (w : Nat) : (((x % 2 ^ w).toNat : Nat) : Int) = x % 2 ^ w := by
  have hp : (0 : Int) < 2 ^ w := by exact_mod_cast Nat.two_pow_pos w
  exact Int.toNat_of_nonneg (Int.emod_nonneg _ (Int.ne_of_gt hp))

theorem lane_ofLanes (w : Nat) (f : Nat → Int) (hw : w * (128 / w) = 128) (i : Nat)
    (hi : i < 128 / w) : (V128.ofLanes w f).lane w i = (f i % 2 ^ w).toNat := by
  have hc : ∀ i, (f i % 2 ^ w).toNat < 2 ^ w := by
    intro i
    have hp : (0 : Int) < 2 ^ w := by exact_mod_cast Nat.two_pow_pos w
    have := Int.emod_lt_of_pos (f i) hp
    have := Int.emod_nonneg (f i) (Int.ne_of_gt hp)
    have e : ((2 : Int) ^ w) = ((2 ^ w : Nat) : Int) := by push_cast; rfl
    omega
  have hlt := digits_lt w (fun i => (f i % 2 ^ w).toNat) hc (128 / w)
  rw [hw] at hlt
  simp only [V128.lane, V128.ofLanes, BitVec.toNat_ofNat, Nat.shiftRight_eq_div_pow]
  rw [show (List.range (128 / w)).foldl (fun acc i => acc + (f i % 2 ^ w).toNat * 2 ^ (w * i)) 0
      = digits w (fun i => (f i % 2 ^ w).toNat) (128 / w) from rfl,
    Nat.mod_eq_of_lt hlt]
  exact digits_get w _ hc _ i hi

theorem ofLanes_congr (w : Nat) (f g : Nat → Int) (h : ∀ i, i < 128 / w → f i % 2 ^ w = g i % 2 ^ w) :
    V128.ofLanes w f = V128.ofLanes w g := by
  simp only [V128.ofLanes]
  congr 2
  show digits w _ _ = digits w _ _
  exact digits_congr w _ _ _ fun i hi => by rw [h i hi]

theorem ofLanes_digits (w : Nat) (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ w) :
    V128.ofLanes w (fun i => (c i : Int)) = ⟨BitVec.ofNat 128 (digits w c (128 / w))⟩ := by
  simp only [V128.ofLanes]
  congr 2
  show digits w _ _ = digits w _ _
  exact digits_congr w _ _ _ fun i _ => by
    rw [Int.emod_eq_of_lt (Int.natCast_nonneg _) (by exact_mod_cast hc i), Int.toNat_natCast]

theorem lane_nat (w : Nat) (x : Nat → Nat) (hw : w * (128 / w) = 128) (i : Nat) (hi : i < 128 / w)
    (hx : x i < 2 ^ w) : (V128.ofLanes w fun i => (x i : Int)).lane w i = x i := by
  rw [lane_ofLanes w _ hw i hi]
  have : ((x i : Int) % 2 ^ w) = x i := Int.emod_eq_of_lt (Int.natCast_nonneg _) (by exact_mod_cast hx)
  rw [this, Int.toNat_natCast]

theorem slane_nat (w : Nat) (x : Nat → Nat) (hw : w * (128 / w) = 128) (hw1 : 1 ≤ w) (i : Nat)
    (hi : i < 128 / w) (hx : x i < 2 ^ (w - 1)) :
    (V128.ofLanes w fun i => (x i : Int)).slane w i = x i := by
  have h2 : 2 ^ (w - 1) < 2 ^ w := Nat.pow_lt_pow_right (by decide) (by omega)
  simp only [V128.slane, lane_nat w x hw i hi (by omega), hx, ↓reduceIte]

theorem splat32_zero : Builtin.i32x4_splat (Int32.ofNat 0) = pure (V128.ofLanes 32 fun _ => ((0 : Nat) : Int)) :=
  rfl

theorem i32x4_add_lanes (x y : Nat → Nat) (hx : ∀ i, x i < 2 ^ 32) (hy : ∀ i, y i < 2 ^ 32) :
    Builtin.i32x4_add (V128.ofLanes 32 fun i => (x i : Int)) (V128.ofLanes 32 fun i => (y i : Int))
      = pure (V128.ofLanes 32 fun i => ((x i + y i : Nat) : Int)) := by
  simp only [Builtin.i32x4_add]
  congr 1; apply ofLanes_congr; intro i hi
  rw [lane_nat 32 x rfl i hi (hx i), lane_nat 32 y rfl i hi (hy i)]; rfl

theorem i16x8_replace_lane_lanes (k : Nat) (hk : k < 8) (g : Nat → Int) (x : Int32) :
    Builtin.i16x8_replace_lane (Int32.ofNat k) (V128.ofLanes 16 g) x
      = pure (V128.ofLanes 16 fun i => if i = k then x.toInt else g i) := by
  simp only [Builtin.i16x8_replace_lane, address, show (Int32.ofNat k).toBitVec.toNat = k % 2 ^ 32 from rfl,
    Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega)]
  congr 1
  apply ofLanes_congr
  intro i hi
  by_cases h : i = k
  · simp [h]
  · simp only [beq_iff_eq, h, ↓reduceIte, lane_ofLanes 16 g rfl i hi, toNat_emod,
      Int.emod_emod_of_dvd _ (Int.dvd_refl _)]

theorem i16x8_extadd_pairwise_lanes (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ 8) :
    Builtin.i16x8_extadd_pairwise_i8x16_u (V128.ofLanes 8 fun i => (c i : Int))
      = pure (V128.ofLanes 16 fun i => ((c (2 * i) + c (2 * i + 1) : Nat) : Int)) := by
  simp only [Builtin.i16x8_extadd_pairwise_i8x16_u]
  congr 1; apply ofLanes_congr; intro i hi
  have hi' : i < 8 := hi
  rw [lane_nat 8 c rfl _ (by omega) (hc _), lane_nat 8 c rfl _ (by omega) (hc _)]; rfl

theorem i32x4_extadd_pairwise_lanes (d : Nat → Nat) (hd : ∀ i, d i < 2 ^ 16) :
    Builtin.i32x4_extadd_pairwise_i16x8_u (V128.ofLanes 16 fun i => (d i : Int))
      = pure (V128.ofLanes 32 fun i => ((d (2 * i) + d (2 * i + 1) : Nat) : Int)) := by
  simp only [Builtin.i32x4_extadd_pairwise_i16x8_u]
  congr 1; apply ofLanes_congr; intro i hi
  have hi' : i < 4 := hi
  rw [lane_nat 16 d rfl _ (by omega) (hd _), lane_nat 16 d rfl _ (by omega) (hd _)]; rfl

theorem i16x8_extend_low_lanes (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ 8) :
    Builtin.i16x8_extend_low_i8x16_u (V128.ofLanes 8 fun i => (c i : Int))
      = pure (V128.ofLanes 16 fun i => (c i : Int)) := by
  simp only [Builtin.i16x8_extend_low_i8x16_u]
  congr 1; apply ofLanes_congr; intro i hi
  have hi' : i < 8 := hi
  rw [lane_nat 8 c rfl _ (by omega) (hc _)]

theorem i16x8_extend_high_lanes (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ 8) :
    Builtin.i16x8_extend_high_i8x16_u (V128.ofLanes 8 fun i => (c i : Int))
      = pure (V128.ofLanes 16 fun i => (c (i + 8) : Int)) := by
  simp only [Builtin.i16x8_extend_high_i8x16_u]
  congr 1; apply ofLanes_congr; intro i hi
  have hi' : i < 8 := hi
  rw [lane_nat 8 c rfl _ (by omega) (hc _)]

theorem i32x4_dot_lanes (a b : Nat → Nat) (ha : ∀ i, a i < 2 ^ 15) (hb : ∀ i, b i < 2 ^ 15) :
    Builtin.i32x4_dot_i16x8_s (V128.ofLanes 16 fun i => (a i : Int)) (V128.ofLanes 16 fun i => (b i : Int))
      = pure (V128.ofLanes 32 fun i => ((a (2 * i) * b (2 * i) + a (2 * i + 1) * b (2 * i + 1) : Nat) : Int)) := by
  simp only [Builtin.i32x4_dot_i16x8_s]
  congr 1; apply ofLanes_congr; intro i hi
  have hi' : i < 4 := hi
  rw [slane_nat 16 a rfl (by decide) _ (by omega) (ha _), slane_nat 16 b rfl (by decide) _ (by omega) (hb _),
    slane_nat 16 a rfl (by decide) _ (by omega) (ha _), slane_nat 16 b rfl (by decide) _ (by omega) (hb _)]
  push_cast; rfl

theorem i32x4_extract_lanes (x : Nat → Nat) (k : Nat) (hk : k < 4) (hx : x k < 2 ^ 31) :
    Builtin.i32x4_extract_lane (Int32.ofNat k) (V128.ofLanes 32 fun i => (x i : Int))
      = pure (Int32.ofNat (x k)) := by
  simp only [Builtin.i32x4_extract_lane, address, show (Int32.ofNat k).toBitVec.toNat = k % 2 ^ 32 from rfl,
    Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega), slane_nat 32 x rfl (by decide) k hk hx,
    Int32.ofInt_eq_ofNat]

end Wado
