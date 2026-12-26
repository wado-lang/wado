import Translated.Deflate
import Wado.Lemmas

/-!
# The translated freelist allocator keeps its heap

`core:allocator`'s `freelist_realloc`, as `wado lean` translates it, reads and
writes its own records in linear memory: a header and a footer tag on each
block, the heads of 33 size-class bins, and the links of the free blocks in
each bin. `Heap` states what those records hold.
-/

namespace TranslatedAllocator

open Wado Translated

/-! ## Words -/

/-- The 32-bit word at `a`, least significant byte first, as the allocator's
load reads it. -/
def wd (mem : Mem) (a : Nat) : Nat := digits 8 (fun k => mem.bytes[a + k]!.toNat) 4

theorem wd_lt (mem : Mem) (a : Nat) : wd mem a < 2 ^ 32 :=
  digits_lt 8 _ (fun k => (mem.bytes[a + k]!).toNat_lt) 4

theorem address_cast_u32 (x : UInt32) : address (Wado.cast x : Int32) = x.toNat := by
  simp only [address, Wado.cast, WInt.toInt, WInt.ofInt, Int32.toBitVec_ofInt, BitVec.toNat_ofInt]
  have := x.toNat_lt
  omega

theorem ofNat_ne_zero {p : Nat} (h0 : 0 < p) (h : p < 2 ^ 32) : Int32.ofNat p ≠ 0 := fun e => by
  have := congrArg address e
  rw [address_ofNat h] at this
  simp [address] at this
  omega

theorem cast_ofBits (n : Nat) : (Wado.cast (Bits.ofNat n : Int32) : UInt32) = UInt32.ofNat n := by
  apply UInt32.toBitVec_inj.mp
  have h : ((BitVec.ofNat 32 n).toInt % 4294967296).toNat = n % 4294967296 := by
    rw [BitVec.toInt_eq_toNat_bmod, show (4294967296 : Int) = ((2 ^ 32 : Nat) : Int) by rfl, Int.bmod_emod,
      BitVec.toNat_ofNat]
    omega
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Bits.ofNat, Int32.toInt_ofBitVec, UInt32.ofInt, Int.reducePow, h]
  apply BitVec.eq_of_toNat_eq
  simp

theorem toNat_cast_u32 (v : UInt32) : (Wado.cast v : Int32).toBitVec.toNat = v.toNat := by
  have := address_cast_u32 v
  exact this

/-- What the allocator's `load` reads. -/
theorem load_ok (a : UInt32) (mem : Mem) (F : Nat) (h : a.toNat + 4 ≤ mem.bytes.size) :
    «core:allocator/load» a mem F = .ok (UInt32.ofNat (wd mem a.toNat), mem) := by
  have hl := Allocator.i32_load_ok (Wado.cast a : Int32) mem F (by rw [address_cast_u32]; exact h)
  rw [address_cast_u32, foldr_digits, Nat.zero_mul, Nat.add_zero] at hl
  simp only [«core:allocator/load», bind, StateT.bind, ReaderT.bind, Except.bind, pure, StateT.pure,
    ReaderT.pure, Except.pure, hl, cast_ofBits]
  rfl

/-! ## The allocator's arithmetic -/

/-- Clearing the low `k` bits rounds down to a multiple of `2 ^ k`. -/
theorem and_high (w k x : Nat) (hk : k ≤ w) (hx : x < 2 ^ w) :
    x &&& (2 ^ k * (2 ^ (w - k) - 1)) = 2 ^ k * (x / 2 ^ k) := by
  apply Nat.eq_of_testBit_eq
  intro i
  rw [Nat.testBit_and, Nat.mul_comm (2 ^ k), Nat.mul_comm (2 ^ k), Nat.testBit_mul_two_pow,
    Nat.testBit_mul_two_pow, Nat.testBit_two_pow_sub_one, ← Nat.shiftRight_eq_div_pow, Nat.testBit_shiftRight]
  by_cases hi : k ≤ i
  · by_cases hw : i < w
    · simp [hi, show i - k < w - k by omega, show k + (i - k) = i by omega]
    · have : x.testBit i = false :=
        Nat.testBit_lt_two_pow (Nat.lt_of_lt_of_le hx (Nat.pow_le_pow_right (by decide) (by omega)))
      simp [hi, show ¬ i - k < w - k by omega, show k + (i - k) = i by omega, this]
  · simp [hi]

theorem u32_and_not7 (x : Nat) (hx : x < 2 ^ 32) :
    UInt32.ofNat x &&& ~~~(UInt32.ofNat 7) = UInt32.ofNat (8 * (x / 8)) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_and, UInt32.toNat_not, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt (show 8 * (x / 8) < 2 ^ 32 by omega),
    show UInt32.size - 1 - 7 % 2 ^ 32 = 2 ^ 3 * (2 ^ (32 - 3) - 1) from rfl, and_high 32 3 x (by decide) hx]

theorem u64_and_not15 (x : Nat) (hx : x < 2 ^ 64) :
    UInt64.ofNat x &&& ~~~(UInt64.ofNat 15) = UInt64.ofNat (16 * (x / 16)) := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_and, UInt64.toNat_not, UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat',
    Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt (show 16 * (x / 16) < 2 ^ 64 by omega),
    show UInt64.size - 1 - 15 % 2 ^ 64 = 2 ^ 4 * (2 ^ (64 - 4) - 1) from rfl, and_high 64 4 x (by decide) hx]

/-- The size a tag holds. -/
theorem fl_size_ok (t : Nat) (ht : t < 2 ^ 32) :
    «core:allocator/fl_size» (UInt32.ofNat t) = pure (UInt32.ofNat (8 * (t / 8))) := by
  simp only [«core:allocator/fl_size», u32_lit, u32_and_not7 t ht]

theorem fl_used_ok (t : Nat) : «core:allocator/fl_used» (UInt32.ofNat t) = pure (UInt32.ofNat (t % 2)) := by
  simp only [«core:allocator/fl_used», u32_lit, u32_and_one]

/-- The bin a free block of `size` bytes goes in. -/
def flBin (size : Nat) : Nat := min ((size - 32) / 16) 32

theorem fl_bin_ok (s : Nat) (h32 : 32 ≤ s) (hs : s < 2 ^ 32) :
    «core:allocator/fl_bin» (UInt32.ofNat s) = pure (UInt32.ofNat (flBin s)) := by
  simp only [«core:allocator/fl_bin», u32_lit, u32_sub s 32 hs h32, u32_shr (s - 32) 4 (by omega) (by decide)]
  have hk : (s - 32) / 2 ^ 4 < 2 ^ 32 := by omega
  by_cases h : (s - 32) / 2 ^ 4 < 32
  · simp only [UInt32.lt_iff_toNat_lt, UInt32.toNat_ofNat', Nat.mod_eq_of_lt hk, h, decide_true, ↓reduceIte,
      show (32 % 2 ^ 32 : Nat) = 32 from rfl]
    simp only [flBin]
    rw [Nat.min_eq_left (by omega)]
  · simp only [UInt32.lt_iff_toNat_lt, UInt32.toNat_ofNat', Nat.mod_eq_of_lt hk, h, decide_false,
      show (32 % 2 ^ 32 : Nat) = 32 from rfl, Bool.false_eq_true, ↓reduceIte]
    simp only [flBin]
    rw [Nat.min_eq_right (by omega)]

/-- Where the head of bin `k` lies. -/
def slot (k : Nat) : Nat := 8 + 4 * k

theorem heap_base_cast : (Wado.cast (0 : Int32) : UInt32) = 0 := rfl

theorem fl_bin_slot_ok (k : Nat) :
    «core:allocator/fl_bin_slot» (UInt32.ofNat k) = pure (UInt32.ofNat (slot k)) := by
  simp only [«core:allocator/fl_bin_slot», Builtin.heap_base, pure_bind, heap_base_cast, u32_lit, u32_add,
    u32_mul, slot]
  rw [show 0 + 8 + k * 4 = 8 + 4 * k by omega]

/-- `mem'` is `mem` with the word `v` at `a`, as the allocator's `store` leaves
it: nothing else changed, what is written included. -/
def Put (a v : Nat) (mem mem' : Mem) : Prop :=
  mem'.bytes.size = mem.bytes.size ∧ mem'.written = mem.written ∧ mem'.blocks = mem.blocks ∧
    mem'.globals = mem.globals ∧ mem'.cells = mem.cells ∧
    ∀ j, mem'.bytes[j]! = if a ≤ j ∧ j < a + 4 then UInt8.ofNat (v / 256 ^ (j - a)) else mem.bytes[j]!

/-- What the allocator's `store` leaves. -/
theorem store_ok (a v : UInt32) (mem : Mem) (F : Nat) (h : a.toNat + 4 ≤ mem.bytes.size) :
    ∃ mem', «core:allocator/store» a v mem F = .ok ((), mem') ∧ Put a.toNat v.toNat mem mem' := by
  obtain ⟨mem', e, h1, h2, h3, h4, h5, hj⟩ :=
    Allocator.i32_store_ok (Wado.cast a : Int32) (Wado.cast v : Int32) mem F (by rw [address_cast_u32]; exact h)
  rw [address_cast_u32, toNat_cast_u32] at hj
  refine ⟨mem', ?_, h1, h2, h3, h4, h5, hj⟩
  simp only [«core:allocator/store», bind, StateT.bind, ReaderT.bind, Except.bind, pure, StateT.pure,
    ReaderT.pure, Except.pure, e]

theorem Put.wd_self {a v : Nat} {mem mem' : Mem} (h : Put a v mem mem') (hv : v < 2 ^ 32) : wd mem' a = v := by
  obtain ⟨-, -, -, -, -, hj⟩ := h
  have e : wd mem' a = digits 8 (fun t => (UInt8.ofNat (v / 256 ^ t)).toNat) 4 :=
    digits_congr _ _ _ _ fun t ht => by
      simp only [hj, show a ≤ a + t ∧ a + t < a + 4 by omega, and_self, ↓reduceIte, show a + t - a = t by omega]
  rw [e, digits_bytes]
  exact Nat.mod_eq_of_lt hv

theorem Put.wd_other {a v c : Nat} {mem mem' : Mem} (h : Put a v mem mem') (hc : c + 4 ≤ a ∨ a + 4 ≤ c) :
    wd mem' c = wd mem c := by
  obtain ⟨-, -, -, -, -, hj⟩ := h
  exact digits_congr _ _ _ _ fun t ht => by
    simp only [hj, show ¬ (a ≤ c + t ∧ c + t < a + 4) by omega, ↓reduceIte]

theorem Put.byte_other {a v j : Nat} {mem mem' : Mem} (h : Put a v mem mem') (hj : j < a ∨ a + 4 ≤ j) :
    mem'.bytes[j]! = mem.bytes[j]! := by
  simp only [h.2.2.2.2.2, show ¬ (a ≤ j ∧ j < a + 4) by omega, ↓reduceIte]

theorem u32_eq_iff (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) : UInt32.ofNat a = UInt32.ofNat b ↔ a = b := by
  constructor
  · intro e
    have := congrArg UInt32.toNat e
    rwa [UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb] at this
  · rintro rfl; rfl

/-! ## Memory as words

Every record the allocator keeps is a word at an address that is a multiple
of 4, so what it writes is told by the words at those addresses. -/

/-- Nothing but the bytes changed. -/
def Same (mem mem' : Mem) : Prop :=
  mem'.bytes.size = mem.bytes.size ∧ mem'.written = mem.written ∧ mem'.blocks = mem.blocks ∧
    mem'.globals = mem.globals ∧ mem'.cells = mem.cells

theorem Same.refl (mem : Mem) : Same mem mem := ⟨rfl, rfl, rfl, rfl, rfl⟩

theorem Same.trans {a b c : Mem} (h1 : Same a b) (h2 : Same b c) : Same a c :=
  ⟨h2.1.trans h1.1, h2.2.1.trans h1.2.1, h2.2.2.1.trans h1.2.2.1, h2.2.2.2.1.trans h1.2.2.2.1,
    h2.2.2.2.2.trans h1.2.2.2.2⟩

theorem Put.same {a v : Nat} {mem mem' : Mem} (h : Put a v mem mem') : Same mem mem' :=
  ⟨h.1, h.2.1, h.2.2.1, h.2.2.2.1, h.2.2.2.2.1⟩

/-- After a store at an aligned `a`, the aligned words are `W`'s with the one
at `a` replaced. -/
theorem Put.words {a v : Nat} {mem mem' : Mem} {W : Nat → Nat} (h : Put a v mem mem') (ha : a % 4 = 0)
    (hv : v < 2 ^ 32) (hW : ∀ c, c % 4 = 0 → wd mem c = W c) : ∀ c, c % 4 = 0 → wd mem' c = upd W a v c := by
  intro c hc
  simp only [upd]
  split
  · subst c; exact h.wd_self hv
  · rw [h.wd_other (by omega), hW c hc]

/-- A byte is the word that holds it, taken apart. -/
theorem byte_of_wd {mem mem' : Mem} (j : Nat) (h : wd mem' (4 * (j / 4)) = wd mem (4 * (j / 4))) :
    mem'.bytes[j]! = mem.bytes[j]! := by
  have e : ∀ m : Mem, wd m (4 * (j / 4)) / 2 ^ (8 * (j % 4)) % 2 ^ 8 = m.bytes[j]!.toNat := fun m => by
    rw [wd, digits_get 8 _ (fun k => (m.bytes[4 * (j / 4) + k]!).toNat_lt) 4 (j % 4) (Nat.mod_lt _ (by decide)),
      show 4 * (j / 4) + j % 4 = j by omega]
  apply UInt8.toNat_inj.mp
  rw [← e mem', ← e mem, h]

theorem load_at (x : Nat) (mem : Mem) (F : Nat) (hx : x + 4 ≤ mem.bytes.size) (h32 : mem.bytes.size ≤ 2 ^ 32) :
    «core:allocator/load» (UInt32.ofNat x) mem F = .ok (UInt32.ofNat (wd mem x), mem) := by
  have := load_ok (UInt32.ofNat x) mem F (by rw [UInt32.toNat_ofNat', Nat.mod_eq_of_lt (by omega)]; exact hx)
  rwa [UInt32.toNat_ofNat', Nat.mod_eq_of_lt (by omega)] at this

theorem store_at (x v : Nat) (mem : Mem) (F : Nat) (hx : x + 4 ≤ mem.bytes.size) (h32 : mem.bytes.size ≤ 2 ^ 32)
    (hv : v < 2 ^ 32) :
    ∃ mem', «core:allocator/store» (UInt32.ofNat x) (UInt32.ofNat v) mem F = .ok ((), mem') ∧ Put x v mem mem' := by
  have := store_ok (UInt32.ofNat x) (UInt32.ofNat v) mem F
    (by rw [UInt32.toNat_ofNat', Nat.mod_eq_of_lt (by omega)]; exact hx)
  rwa [UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt (by omega), Nat.mod_eq_of_lt hv] at this

/-! ## The records' operations, word by word -/

/-- The monad's plumbing, for unfolding a step whose result is known. -/
theorem bind_ok {α β : Type} (m : M α) (f : α → M β) (mem mem' : Mem) (F : Nat) (a : α)
    (h : m mem F = .ok (a, mem')) : (m >>= f) mem F = f a mem' F := by
  simp only [bind, StateT.bind, ReaderT.bind, Except.bind, h]

theorem pure_ok {α : Type} (a : α) (mem : Mem) (F : Nat) : (pure a : M α) mem F = .ok (a, mem) := rfl

theorem fl_set_bin_head_ok (k v : Nat) (mem : Mem) (F : Nat) (hk : slot k + 4 ≤ mem.bytes.size)
    (h32 : mem.bytes.size ≤ 2 ^ 32) (hv : v < 2 ^ 32) :
    ∃ mem', «core:allocator/fl_set_bin_head» (UInt32.ofNat k) (UInt32.ofNat v) mem F = .ok ((), mem') ∧
      Put (slot k) v mem mem' := by
  obtain ⟨mem', e, hp⟩ := store_at (slot k) v mem F hk h32 hv
  refine ⟨mem', ?_, hp⟩
  simp only [«core:allocator/fl_set_bin_head», fl_bin_slot_ok, pure_bind, bind_ok _ _ _ _ _ _ e]
  rfl

theorem fl_bin_head_ok (k : Nat) (mem : Mem) (F : Nat) (hk : slot k + 4 ≤ mem.bytes.size)
    (h32 : mem.bytes.size ≤ 2 ^ 32) :
    «core:allocator/fl_bin_head» (UInt32.ofNat k) mem F = .ok (UInt32.ofNat (wd mem (slot k)), mem) := by
  simp only [«core:allocator/fl_bin_head», fl_bin_slot_ok, pure_bind]
  exact load_at _ mem F hk h32

/-- `fl_unlink`, given the links it reads: the bin's head, or the previous
block's next link, takes the next block, and the next block's previous link
takes the previous block. -/
theorem fl_unlink_ok (b : Nat) (mem : Mem) (F : Nat) (W : Nat → Nat) (hW : ∀ c, c % 4 = 0 → wd mem c = W c)
    (hb4 : b % 4 = 0) (hb152 : 152 ≤ b) (hb : b + 16 ≤ mem.bytes.size) (h32 : mem.bytes.size ≤ 2 ^ 32)
    (hn4 : W (b + 8) % 4 = 0) (hp4 : W (b + 12) % 4 = 0)
    (hn : W (b + 8) ≠ 0 → W (b + 8) + 16 ≤ mem.bytes.size)
    (hp : W (b + 12) ≠ 0 → W (b + 12) + 16 ≤ mem.bytes.size)
    (ht : W (b + 12) = 0 → 32 ≤ 8 * (W b / 8)) :
    ∃ mem', «core:allocator/fl_unlink» (UInt32.ofNat b) mem F = .ok ((), mem') ∧ Same mem mem' ∧
      ∀ c, c % 4 = 0 → wd mem' c =
        (let W1 := if W (b + 12) = 0 then upd W (slot (flBin (8 * (W b / 8)))) (W (b + 8))
          else upd W (W (b + 12) + 8) (W (b + 8))
        if W (b + 8) = 0 then W1 c else upd W1 (W (b + 8) + 12) (W (b + 12)) c) := by
  have hl : ∀ x, x % 4 = 0 → x + 4 ≤ mem.bytes.size → «core:allocator/load» (UInt32.ofNat x) mem F =
      .ok (UInt32.ofNat (W x), mem) := fun x hx h => by rw [load_at x mem F h h32, hW x hx]
  have wn := wd_lt mem (b + 8)
  have wp := wd_lt mem (b + 12)
  rw [hW _ (by omega)] at wn wp
  simp only [«core:allocator/fl_unlink», u32_lit, u32_add]
  rw [bind_ok _ _ _ _ _ _ (hl (b + 8) (by omega) (by omega)), bind_ok _ _ _ _ _ _ (hl (b + 12) (by omega) (by omega))]
  simp only [u32_beq _ 0 wp (by decide), u32_add]
  simp only [bne_iff_ne, ne_eq, u32_eq_iff _ 0 wn (by decide)]
  -- What follows the first store: the next block's previous link.
  have tail : ∀ m1 (W1 : Nat → Nat), Same mem m1 → (∀ c, c % 4 = 0 → wd m1 c = W1 c) →
      ∃ m2, (if ¬ W (b + 8) = 0 then (do
          let _ ← «core:allocator/store» (UInt32.ofNat (W (b + 8) + 12)) (UInt32.ofNat (W (b + 12))); pure ())
        else pure () : M Unit) m1 F = .ok ((), m2) ∧ Same mem m2 ∧
        ∀ c, c % 4 = 0 → wd m2 c = if W (b + 8) = 0 then W1 c else upd W1 (W (b + 8) + 12) (W (b + 12)) c := by
    intro m1 W1 hs1 hW1
    by_cases hn0 : W (b + 8) = 0
    · refine ⟨m1, ?_, hs1, fun c hc => by simp only [hn0, ↓reduceIte]; exact hW1 c hc⟩
      simp only [hn0, not_true_eq_false, ↓reduceIte]
      rfl
    · obtain ⟨m2, e2, hput⟩ := store_at (W (b + 8) + 12) (W (b + 12)) m1 F
        (by have := hn hn0; have := hs1.1; omega) (by rw [hs1.1]; exact h32) wp
      refine ⟨m2, ?_, hs1.trans hput.same, fun c hc => ?_⟩
      · simp only [hn0, not_false_eq_true, ↓reduceIte]
        rw [bind_ok _ _ _ _ _ _ e2]
        rfl
      · simp only [hn0, ↓reduceIte]
        exact hput.words (by omega) wp hW1 c hc
  by_cases h0 : W (b + 12) = 0
  · have wb := wd_lt mem b
    rw [hW b hb4] at wb
    have hs := ht h0
    have hk : flBin (8 * (W b / 8)) ≤ 32 := Nat.min_le_right _ _
    obtain ⟨m1, e, hput⟩ := fl_set_bin_head_ok (flBin (8 * (W b / 8))) (W (b + 8)) mem F
      (by simp only [slot]; omega) h32 wn
    obtain ⟨m2, e2, hs2, hW2⟩ := tail m1 _ hput.same (hput.words (by simp only [slot]; omega) wn hW)
    refine ⟨m2, ?_, hs2, fun c hc => by rw [hW2 c hc]; simp only [h0, ↓reduceIte]⟩
    simp only [show decide (W (b + 12) = 0) = true from decide_eq_true h0, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ (hl b hb4 (by omega)), fl_size_ok _ wb, pure_bind,
      fl_bin_ok _ hs (by omega), pure_bind, bind_ok _ _ _ _ _ _ e]
    exact e2
  · obtain ⟨m1, e, hput⟩ := store_at (W (b + 12) + 8) (W (b + 8)) mem F (by have := hp h0; omega) h32 wn
    obtain ⟨m2, e2, hs2, hW2⟩ := tail m1 _ hput.same (hput.words (by omega) wn hW)
    refine ⟨m2, ?_, hs2, fun c hc => by simp only [h0, ↓reduceIte]; exact hW2 c hc⟩
    simp only [show decide (W (b + 12) = 0) = false from decide_eq_false h0, Bool.false_eq_true, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ e]
    exact e2

/-- `fl_set_tags`: the tag `s + u` at both ends of the block. -/
theorem fl_set_tags_ok (b s u : Nat) (mem : Mem) (F : Nat) (W : Nat → Nat) (hW : ∀ c, c % 4 = 0 → wd mem c = W c)
    (hb4 : b % 4 = 0) (hs : s % 4 = 0) (h8 : 8 ≤ s) (hb : b + s ≤ mem.bytes.size) (h32 : mem.bytes.size ≤ 2 ^ 32)
    (hbs : b + s < 2 ^ 32) (hu : s + u < 2 ^ 32) :
    ∃ mem', «core:allocator/fl_set_tags» (UInt32.ofNat b) (UInt32.ofNat s) (UInt32.ofNat u) mem F = .ok ((), mem') ∧
      Same mem mem' ∧ ∀ c, c % 4 = 0 → wd mem' c = upd (upd W b (s + u)) (b + s - 8) (s + u) c := by
  obtain ⟨m1, e1, p1⟩ := store_at b (s + u) mem F (by omega) h32 hu
  obtain ⟨m2, e2, p2⟩ := store_at (b + s - 8) (s + u) m1 F (by rw [p1.1]; omega) (by rw [p1.1]; exact h32) hu
  refine ⟨m2, ?_, p1.same.trans p2.same, p2.words (by omega) hu (p1.words hb4 hu hW)⟩
  simp only [«core:allocator/fl_set_tags», u32_lit, u32_add]
  rw [u32_sub (b + s) 8 (by omega) (by omega), bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2]
  rfl

/-- `fl_push`: the block becomes the head of its bin, ahead of the old head. -/
theorem fl_push_ok (b s : Nat) (mem : Mem) (F : Nat) (W : Nat → Nat) (hW : ∀ c, c % 4 = 0 → wd mem c = W c)
    (hb4 : b % 4 = 0) (h32s : 32 ≤ s) (hb152 : 152 ≤ b) (hb : b + 16 ≤ mem.bytes.size)
    (h32 : mem.bytes.size ≤ 2 ^ 32) (hs : s < 2 ^ 32)
    (hh4 : W (slot (flBin s)) % 4 = 0) (hh : W (slot (flBin s)) ≠ 0 → W (slot (flBin s)) + 16 ≤ mem.bytes.size) :
    ∃ mem', «core:allocator/fl_push» (UInt32.ofNat b) (UInt32.ofNat s) mem F = .ok ((), mem') ∧ Same mem mem' ∧
      ∀ c, c % 4 = 0 → wd mem' c =
        (let head := W (slot (flBin s))
        let W2 := upd (upd W (b + 8) head) (b + 12) 0
        upd (if head = 0 then W2 else upd W2 (head + 12) b) (slot (flBin s)) b) c := by
  have hk : flBin s ≤ 32 := Nat.min_le_right _ _
  have hsl : slot (flBin s) + 4 ≤ mem.bytes.size := by simp only [slot]; omega
  have wh := wd_lt mem (slot (flBin s))
  rw [hW _ (by simp only [slot]; omega)] at wh
  have hbh := fl_bin_head_ok (flBin s) mem F hsl h32
  rw [hW _ (by simp only [slot]; omega)] at hbh
  obtain ⟨m1, e1, p1⟩ := store_at (b + 8) (W (slot (flBin s))) mem F (by omega) h32 wh
  obtain ⟨m2, e2, p2⟩ := store_at (b + 12) 0 m1 F (by rw [p1.1]; omega) (by rw [p1.1]; exact h32) (by decide)
  have hW2 := p2.words (by omega) (by decide) (p1.words (by omega) wh hW)
  have hs2 := p1.same.trans p2.same
  simp only [«core:allocator/fl_push», u32_lit, u32_add, fl_bin_ok s h32s hs, pure_bind]
  rw [bind_ok _ _ _ _ _ _ hbh, bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2]
  simp only [bne_iff_ne, ne_eq, u32_eq_iff _ 0 wh (by decide)]
  -- the last store, into the bin's head
  have last : ∀ m3 (W3 : Nat → Nat), Same mem m3 → (∀ c, c % 4 = 0 → wd m3 c = W3 c) →
      ∃ m4, «core:allocator/fl_set_bin_head» (UInt32.ofNat (flBin s)) (UInt32.ofNat b) m3 F = .ok ((), m4) ∧
        Same mem m4 ∧ ∀ c, c % 4 = 0 → wd m4 c = upd W3 (slot (flBin s)) b c := by
    intro m3 W3 hs3 hW3
    obtain ⟨m4, e4, p4⟩ := fl_set_bin_head_ok (flBin s) b m3 F (by rw [hs3.1]; exact hsl) (by rw [hs3.1]; exact h32)
      (by omega)
    exact ⟨m4, e4, hs3.trans p4.same, p4.words (by simp only [slot]; omega) (by omega) hW3⟩
  by_cases h0 : W (slot (flBin s)) = 0
  · obtain ⟨m4, e4, hs4, hW4⟩ := last m2 _ hs2 hW2
    refine ⟨m4, ?_, hs4, fun c hc => by rw [hW4 c hc]; simp only [h0, ↓reduceIte]⟩
    simp only [h0, not_true_eq_false, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ e4]
    rfl
  · obtain ⟨m3, e3, p3⟩ := store_at (W (slot (flBin s)) + 12) b m2 F
      (by rw [p2.1, p1.1]; have := hh h0; omega) (by rw [p2.1, p1.1]; exact h32) (by omega)
    obtain ⟨m4, e4, hs4, hW4⟩ := last m3 _ (hs2.trans p3.same) (p3.words (by omega) (by omega) hW2)
    refine ⟨m4, ?_, hs4, fun c hc => by rw [hW4 c hc]; simp only [h0, ↓reduceIte]⟩
    simp only [h0, not_false_eq_true, ↓reduceIte, u32_add]
    rw [bind_ok _ _ _ _ _ _ e3, bind_ok _ _ _ _ _ _ e4]
    rfl

/-! ## The heap -/

/-- A block of the heap: where its header starts, its size with both tags,
whether it is in use, and, in use, the bytes asked for. -/
structure Blk where
  addr : Nat
  size : Nat
  used : Bool
  req : Nat

/-- The word both tags of a block hold. -/
def Blk.tag (b : Blk) : Nat := b.size + if b.used then 1 else 0

/-- The blocks lie one after another from `a` to `e`. -/
def Tiles : List Blk → Nat → Nat → Prop
  | [], a, e => a = e
  | b :: bs, a, e => b.addr = a ∧ 32 ≤ b.size ∧ b.size % 16 = 0 ∧ Tiles bs (a + b.size) e

theorem Tiles.le : ∀ {bs : List Blk} {a e : Nat}, Tiles bs a e → a ≤ e
  | [], _, _, h => Nat.le_of_eq h
  | _ :: _, _, _, ⟨_, _, _, h⟩ => by have := Tiles.le h; omega

theorem Tiles.bounds : ∀ {bs : List Blk} {a e : Nat}, Tiles bs a e → ∀ b ∈ bs,
    a ≤ b.addr ∧ b.addr + b.size ≤ e ∧ 32 ≤ b.size ∧ b.size % 16 = 0 ∧ b.addr % 16 = a % 16
  | [], _, _, _, _, hb => nomatch hb
  | c :: _, _, _, ⟨h1, h2, h3, h⟩, b, hb => by
    rcases List.mem_cons.mp hb with rfl | hb
    · have := Tiles.le h; omega
    · have := Tiles.bounds h b hb; omega

theorem Tiles.sep : ∀ {bs : List Blk} {a e : Nat}, Tiles bs a e → ∀ b ∈ bs, ∀ c ∈ bs,
    b.addr < c.addr → b.addr + b.size ≤ c.addr
  | [], _, _, _, _, hb, _, _, _ => nomatch hb
  | d :: _, _, _, ⟨h1, h2, h3, h⟩, b, hb, c, hc, hlt => by
    rcases List.mem_cons.mp hb with rfl | hb' <;> rcases List.mem_cons.mp hc with rfl | hc'
    · omega
    · have := Tiles.bounds h c hc'; omega
    · have := Tiles.bounds h b hb'; omega
    · exact Tiles.sep h b hb' c hc' hlt

theorem Tiles.inj : ∀ {bs : List Blk} {a e : Nat}, Tiles bs a e → ∀ b ∈ bs, ∀ c ∈ bs, b.addr = c.addr → b = c
  | [], _, _, _, _, hb, _, _, _ => nomatch hb
  | d :: _, _, _, ⟨h1, h2, h3, h⟩, b, hb, c, hc, he => by
    rcases List.mem_cons.mp hb with rfl | hb' <;> rcases List.mem_cons.mp hc with rfl | hc'
    · rfl
    · have := Tiles.bounds h c hc'; omega
    · have := Tiles.bounds h b hb'; omega
    · exact Tiles.inj h b hb' c hc' he

/-- Two blocks of a tiling are one, or lie apart. -/
theorem Tiles.apart {bs : List Blk} {a e : Nat} (h : Tiles bs a e) {b c : Blk} (hb : b ∈ bs) (hc : c ∈ bs) :
    b = c ∨ b.addr + b.size ≤ c.addr ∨ c.addr + c.size ≤ b.addr := by
  rcases Nat.lt_trichotomy b.addr c.addr with hl | he | hl
  · exact .inr (.inl (h.sep b hb c hc hl))
  · exact .inl (h.inj b hb c hc he)
  · exact .inr (.inr (h.sep c hc b hb hl))

theorem Tiles.append : ∀ {xs ys : List Blk} {a e : Nat}, Tiles (xs ++ ys) a e ↔ ∃ m, Tiles xs a m ∧ Tiles ys m e
  | [], _, _, _ => ⟨fun h => ⟨_, rfl, h⟩, fun ⟨_, h1, h2⟩ => h1 ▸ h2⟩
  | x :: xs, ys, a, e => by
    show (x.addr = a ∧ 32 ≤ x.size ∧ x.size % 16 = 0 ∧ Tiles (xs ++ ys) (a + x.size) e) ↔ _
    rw [Tiles.append]
    exact ⟨fun ⟨h1, h2, h3, m, h4, h5⟩ => ⟨m, ⟨h1, h2, h3, h4⟩, h5⟩,
      fun ⟨m, ⟨h1, h2, h3, h4⟩, h5⟩ => ⟨h1, h2, h3, m, h4, h5⟩⟩

theorem Tiles.length : ∀ {bs : List Blk} {a e : Nat}, Tiles bs a e → 32 * bs.length ≤ e - a
  | [], _, _, _ => by simp
  | _ :: _, _, _, ⟨_, h2, _, h⟩ => by have := Tiles.length h; have := Tiles.le h; simp; omega

/-- The `n`th of `l`, 0 past its end, as a link past either end of a bin. -/
def nth (l : List Nat) (n : Nat) : Nat := l.getD n 0

theorem nth_ge {l : List Nat} {n : Nat} (h : l.length ≤ n) : nth l n = 0 := by
  simp [nth, List.getD_eq_getElem?_getD, List.getElem?_eq_none h]

theorem nth_eraseIdx (l : List Nat) (i n : Nat) :
    nth (l.eraseIdx i) n = if n < i then nth l n else nth l (n + 1) := by
  simp only [nth, List.getD_eq_getElem?_getD, List.getElem?_eraseIdx]
  split <;> rfl

theorem nth_cons_zero (a : Nat) (l : List Nat) : nth (a :: l) 0 = a := rfl

theorem nth_cons_succ (a : Nat) (l : List Nat) (n : Nat) : nth (a :: l) (n + 1) = nth l n := rfl

/-- The free blocks of bin `k`, `l`, are linked: the bin's head is the first,
and each block's next and previous links name its neighbours, 0 past either
end. -/
def Linked (W : Nat → Nat) (k : Nat) (l : List Nat) : Prop :=
  W (slot k) = nth l 0 ∧ ∀ i, i < l.length →
    W (nth l i + 8) = nth l (i + 1) ∧ W (nth l i + 12) = if i = 0 then 0 else nth l (i - 1)

/-- The blocks of a bin lie at least 16 bytes apart, past the bins' heads. -/
def Spread (l : List Nat) : Prop :=
  (∀ i, i < l.length → 152 ≤ nth l i) ∧
    ∀ i j, i < l.length → j < l.length → i ≠ j → nth l i + 16 ≤ nth l j ∨ nth l j + 16 ≤ nth l i

/-- Unlinking the `i`th block: the words `fl_unlink_ok` writes link the rest. -/
theorem Linked.erase {W : Nat → Nat} {k : Nat} {l : List Nat} (h : Linked W k l) (hs : Spread l) (hk : k ≤ 32)
    (i : Nat) (hi : i < l.length) :
    Linked (let next := nth l (i + 1)
      let prev := if i = 0 then 0 else nth l (i - 1)
      let W1 := if prev = 0 then upd W (slot k) next else upd W (prev + 8) next
      if next = 0 then W1 else upd W1 (next + 12) prev) k (l.eraseIdx i) := by
  obtain ⟨h152, hsep⟩ := hs
  have hlen : (l.eraseIdx i).length = l.length - 1 := List.length_eraseIdx_of_lt hi
  have hsl : slot k < 152 := by simp only [slot]; omega
  have hz : ∀ j, l.length ≤ j → nth l j = 0 := fun j hj => nth_ge hj
  have hgap : ∀ p q, p < l.length → q < l.length → nth l p + 8 ≠ nth l q + 12 := fun p q hp hq e => by
    by_cases hpq : p = q
    · subst hpq; omega
    · have := hsep p q hp hq hpq; omega
  have hinj : ∀ p q, p < l.length → q < l.length → nth l p + 8 = nth l q + 8 → p = q := fun p q hp hq e =>
    Decidable.byContradiction fun hne => by have := hsep p q hp hq hne; omega
  have hinj' : ∀ p q, p < l.length → q < l.length → nth l p + 12 = nth l q + 12 → p = q := fun p q hp hq e =>
    Decidable.byContradiction fun hne => by have := hsep p q hp hq hne; omega
  -- `next` is 0 only past the end, and `prev` only at the start
  have hnext : nth l (i + 1) = 0 ↔ l.length ≤ i + 1 :=
    ⟨fun e => Decidable.byContradiction fun hlt => by have := h152 (i + 1) (by omega); omega, hz (i + 1)⟩
  have hprev : (if i = 0 then 0 else nth l (i - 1)) = 0 ↔ i = 0 := by
    constructor
    · intro e
      refine Decidable.byContradiction fun h0 => ?_
      simp only [h0, ↓reduceIte] at e
      have := h152 (i - 1) (by omega)
      omega
    · intro e; simp only [e, ↓reduceIte]
  obtain ⟨hs0, hl⟩ := h
  generalize hW' : (let next := nth l (i + 1)
      let prev := if i = 0 then 0 else nth l (i - 1)
      let W1 := if prev = 0 then upd W (slot k) next else upd W (prev + 8) next
      if next = 0 then W1 else upd W1 (next + 12) prev) = W'
  -- What the updated words hold at the bin's head and at each remaining block's links.
  have hn' : nth l (i + 1) ≠ 0 → i + 1 < l.length := fun hn =>
    Decidable.byContradiction fun h => hn (hnext.2 (by omega))
  -- Every case of `W'`, by whether `i` has a previous and a next block.
  have cases : ∀ x, W' x =
      if i = 0 then
        (if nth l (i + 1) = 0 then upd W (slot k) 0 x
          else upd (upd W (slot k) (nth l (i + 1))) (nth l (i + 1) + 12) 0 x)
      else
        (if nth l (i + 1) = 0 then upd W (nth l (i - 1) + 8) 0 x
          else upd (upd W (nth l (i - 1) + 8) (nth l (i + 1))) (nth l (i + 1) + 12) (nth l (i - 1)) x) := by
    intro x
    subst hW'
    by_cases hi0 : i = 0
    · subst hi0
      by_cases hn : nth l (0 + 1) = 0
      · simp only [↓reduceIte, hn]
      · simp only [↓reduceIte, hn]
    · have hp := h152 (i - 1) (by omega)
      by_cases hn : nth l (i + 1) = 0
      · simp only [hi0, ↓reduceIte, hn, show ¬ nth l (i - 1) = 0 by omega]
      · simp only [hi0, ↓reduceIte, hn, show ¬ nth l (i - 1) = 0 by omega]
  have aslot : W' (slot k) = if i = 0 then nth l (i + 1) else W (slot k) := by
    rw [cases]
    by_cases hi0 : i = 0
    · subst hi0
      by_cases hn : nth l (0 + 1) = 0
      · simp only [hn, ↓reduceIte, upd]
      · have := h152 (0 + 1) (hn' hn)
        simp only [hn, ↓reduceIte, upd, show ¬ slot k = nth l (0 + 1) + 12 by omega]
    · have hp := h152 (i - 1) (by omega)
      by_cases hn : nth l (i + 1) = 0
      · simp only [hi0, hn, ↓reduceIte, upd, show ¬ slot k = nth l (i - 1) + 8 by omega]
      · have := h152 (i + 1) (hn' hn)
        simp only [hi0, hn, ↓reduceIte, upd, show ¬ slot k = nth l (i - 1) + 8 by omega,
          show ¬ slot k = nth l (i + 1) + 12 by omega]
  have a8 : ∀ p, p < l.length → p ≠ i →
      W' (nth l p + 8) = if p + 1 = i then nth l (i + 1) else W (nth l p + 8) := by
    intro p hp hpi
    have h1 := h152 p hp
    have hs8 : ¬ nth l p + 8 = slot k := by omega
    have hg : nth l (i + 1) ≠ 0 → ¬ nth l p + 8 = nth l (i + 1) + 12 := fun hn => hgap p (i + 1) hp (hn' hn)
    rw [cases]
    by_cases hi0 : i = 0
    · subst hi0
      by_cases hn : nth l (0 + 1) = 0
      · simp only [hn, ↓reduceIte, upd, hs8, show ¬ p + 1 = 0 by omega]
      · simp only [hn, ↓reduceIte, upd, hs8, hg hn, show ¬ p + 1 = 0 by omega]
    · have he : nth l p + 8 = nth l (i - 1) + 8 ↔ p + 1 = i :=
        ⟨fun e => by have := hinj p (i - 1) hp (by omega) e; omega, fun e => by rw [show p = i - 1 by omega]⟩
      by_cases e : p + 1 = i
      · by_cases hn : nth l (i + 1) = 0
        · simp only [hi0, hn, ↓reduceIte, upd, he.2 e, e]
        · simp only [hi0, hn, ↓reduceIte, upd, he.2 e, e, hgap (i - 1) (i + 1) (by omega) (hn' hn)]
      · have ne : ¬ nth l p + 8 = nth l (i - 1) + 8 := fun h => e (he.1 h)
        by_cases hn : nth l (i + 1) = 0
        · simp only [hi0, hn, ↓reduceIte, upd, ne, e]
        · simp only [hi0, hn, ↓reduceIte, upd, hg hn, ne, e]
  have a12 : ∀ p, p < l.length → p ≠ i →
      W' (nth l p + 12) = if p = i + 1 then (if i = 0 then 0 else nth l (i - 1)) else W (nth l p + 12) := by
    intro p hp hpi
    have h1 := h152 p hp
    have hs12 : ¬ nth l p + 12 = slot k := by omega
    have hg : i ≠ 0 → ¬ nth l p + 12 = nth l (i - 1) + 8 := fun hi0 e => hgap (i - 1) p (by omega) hp e.symm
    have he : nth l (i + 1) ≠ 0 → (nth l p + 12 = nth l (i + 1) + 12 ↔ p = i + 1) := fun hn =>
      ⟨fun e => hinj' p (i + 1) hp (hn' hn) e, fun e => by rw [e]⟩
    rw [cases]
    by_cases hi0 : i = 0
    · subst hi0
      by_cases hn : nth l (0 + 1) = 0
      · have : ¬ p = 0 + 1 := fun e => by rw [e] at h1; omega
        simp only [hn, ↓reduceIte, upd, hs12, this]
      · by_cases e : p = 0 + 1
        · simp only [hn, ↓reduceIte, upd, e]
        · simp only [hn, ↓reduceIte, upd, hs12, show ¬ nth l p + 12 = nth l (0 + 1) + 12 from
            fun h => e ((he hn).1 h), e]
    · by_cases hn : nth l (i + 1) = 0
      · have : ¬ p = i + 1 := fun e => by rw [e] at h1; omega
        simp only [hi0, hn, ↓reduceIte, upd, hg hi0, this]
      · by_cases e : p = i + 1
        · simp only [hi0, hn, ↓reduceIte, upd, e]
        · simp only [hi0, hn, ↓reduceIte, upd, hg hi0, show ¬ nth l p + 12 = nth l (i + 1) + 12 from
            fun h => e ((he hn).1 h), e]
  refine ⟨?_, fun j hj => ?_⟩
  · rw [aslot, nth_eraseIdx]
    by_cases hi0 : i = 0
    · subst hi0; simp only [↓reduceIte, Nat.lt_irrefl, Nat.zero_add]
    · simp only [hi0, ↓reduceIte, show 0 < i by omega, hs0]
  · rw [hlen] at hj
    by_cases hji : j < i
    · have hq := hl j (by omega)
      rw [nth_eraseIdx]
      simp only [hji, ↓reduceIte]
      rw [a8 j (by omega) (by omega), a12 j (by omega) (by omega), nth_eraseIdx, hq.1, hq.2]
      refine ⟨?_, ?_⟩
      · by_cases e : j + 1 = i
        · simp only [e, ↓reduceIte, Nat.lt_irrefl, show i + 1 = j + 1 + 1 by omega]
        · simp only [e, ↓reduceIte, show j + 1 < i by omega]
      · simp only [show ¬ j = i + 1 by omega, ↓reduceIte]
        by_cases j0 : j = 0
        · simp only [j0, ↓reduceIte]
        · simp only [j0, ↓reduceIte, nth_eraseIdx, show j - 1 < i by omega]
    · have hq := hl (j + 1) (by omega)
      rw [nth_eraseIdx]
      simp only [hji, ↓reduceIte]
      rw [a8 (j + 1) (by omega) (by omega), a12 (j + 1) (by omega) (by omega), nth_eraseIdx, hq.1, hq.2]
      refine ⟨?_, ?_⟩
      · simp only [show ¬ j + 1 + 1 = i by omega, show ¬ j + 1 < i by omega, ↓reduceIte]
      · by_cases e : j = i
        · subst e
          by_cases j0 : j = 0
          · simp only [j0, ↓reduceIte]
          · simp only [j0, ↓reduceIte, nth_eraseIdx, show j - 1 < j by omega]
        · simp only [show ¬ j + 1 = i + 1 by omega, show ¬ j + 1 = 0 by omega, show ¬ j = 0 by omega,
            ↓reduceIte, nth_eraseIdx, show ¬ j - 1 < i by omega, show j - 1 + 1 = j + 1 - 1 by omega]

/-- A bin's links stay where the words they read stay. -/
theorem Linked.frame {W W' : Nat → Nat} {k : Nat} {l : List Nat} (h : Linked W k l)
    (hs : W' (slot k) = W (slot k))
    (hl : ∀ i, i < l.length → W' (nth l i + 8) = W (nth l i + 8) ∧ W' (nth l i + 12) = W (nth l i + 12)) :
    Linked W' k l :=
  ⟨hs.trans h.1, fun i hi => ⟨(hl i hi).1.trans (h.2 i hi).1, (hl i hi).2.trans (h.2 i hi).2⟩⟩

/-- Pushing `b`: the words `fl_push_ok` writes link it ahead of the rest. -/
theorem Linked.push {W : Nat → Nat} {k b : Nat} {l : List Nat} (h : Linked W k l) (hs : Spread (b :: l))
    (hk : k ≤ 32) :
    Linked (let head := W (slot k)
      let W2 := upd (upd W (b + 8) head) (b + 12) 0
      upd (if head = 0 then W2 else upd W2 (head + 12) b) (slot k) b) k (b :: l) := by
  obtain ⟨h152, hsep⟩ := hs
  obtain ⟨hs0, hl⟩ := h
  have hsl : slot k < 152 := by simp only [slot]; omega
  have hb := h152 0 (by simp)
  rw [nth_cons_zero] at hb
  -- the blocks of `l`, against `b` and each other
  have hl152 : ∀ j, j < l.length → 152 ≤ nth l j := fun j hj => by
    have := h152 (j + 1) (by simp; omega); rwa [nth_cons_succ] at this
  have hbj : ∀ j, j < l.length → b + 16 ≤ nth l j ∨ nth l j + 16 ≤ b := fun j hj => by
    have := hsep 0 (j + 1) (by simp) (by simp; omega) (by omega); rwa [nth_cons_zero, nth_cons_succ] at this
  have hjj : ∀ p q, p < l.length → q < l.length → p ≠ q → nth l p + 16 ≤ nth l q ∨ nth l q + 16 ≤ nth l p :=
    fun p q hp hq hpq => by
      have := hsep (p + 1) (q + 1) (by simp; omega) (by simp; omega) (by omega)
      rwa [nth_cons_succ, nth_cons_succ] at this
  rw [hs0]
  have hhead : nth l 0 ≠ 0 → 0 < l.length := fun hn =>
    Decidable.byContradiction fun h0 => hn (nth_ge (by omega))
  refine ⟨?_, fun i hi => ?_⟩
  · simp only [upd, ↓reduceIte, nth_cons_zero]
  · simp only [List.length_cons] at hi
    rcases i with _ | j
    · rw [nth_cons_zero, nth_cons_succ]
      simp only [↓reduceIte]
      by_cases h0 : nth l 0 = 0
      · simp only [h0, ↓reduceIte, upd, show ¬ b + 8 = slot k by omega, show ¬ b + 12 = slot k by omega,
          show ¬ b + 8 = b + 12 by omega, and_self]
      · have := hbj 0 (hhead h0)
        simp only [h0, ↓reduceIte, upd, show ¬ b + 8 = slot k by omega, show ¬ b + 12 = slot k by omega,
          show ¬ b + 8 = b + 12 by omega, show ¬ b + 8 = nth l 0 + 12 by omega,
          show ¬ b + 12 = nth l 0 + 12 by omega, and_self]
    · have hj : j < l.length := by omega
      have h1 := hl152 j hj
      have h2 := hbj j hj
      rw [nth_cons_succ, nth_cons_succ, show j + 1 - 1 = j from rfl]
      have ne8 : ¬ nth l j + 8 = slot k := by omega
      have ne12 : ¬ nth l j + 12 = slot k := by omega
      have nb : ¬ nth l j + 8 = b + 8 ∧ ¬ nth l j + 8 = b + 12 ∧ ¬ nth l j + 12 = b + 8 ∧ ¬ nth l j + 12 = b + 12 :=
        by omega
      obtain ⟨n1, n2, n3, n4⟩ := nb
      have hq := hl j hj
      by_cases h0 : nth l 0 = 0
      · exact absurd h0 (by have := hl152 0 (by omega); omega)
      · have h88 : ¬ nth l j + 8 = nth l 0 + 12 := by
          by_cases e : j = 0
          · subst e; omega
          · have := hjj j 0 hj (by omega) e; omega
        simp only [h0, ↓reduceIte, upd, ne8, ne12, n1, n2, n3, n4, h88, show ¬ j + 1 = 0 by omega]
        refine ⟨hq.1, ?_⟩
        by_cases e : j = 0
        · subst e
          simp only [↓reduceIte, nth_cons_zero]
        · have : ¬ nth l j + 12 = nth l 0 + 12 := by have := hjj j 0 hj (by omega) e; omega
          rcases j with _ | j
          · exact absurd rfl e
          · simp only [this, ↓reduceIte, hq.2, nth_cons_succ, show j + 1 - 1 = j from rfl, Nat.add_one_ne_zero]

/-- What the allocator's records hold, by the blocks `bs` from the heap's
start to the frontier `fr` and the free blocks `bins k` of each bin. -/
structure Core (bs : List Blk) (bins : Nat → List Nat) (fr : Nat) (xs : List Nat) (W : Nat → Nat) : Prop where
  tiles : Tiles bs 152 fr
  hfr32 : fr < 2 ^ 32
  tags : ∀ b ∈ bs, W b.addr = b.tag ∧ W (b.addr + b.size - 8) = b.tag
  linked : ∀ k, k < 33 → Linked W k (bins k)
  nobin : ∀ k, 33 ≤ k → bins k = []
  nodup : ∀ k, (bins k).Nodup
  binned : ∀ k a, a ∈ bins k → ∃ b ∈ bs, b.addr = a ∧ b.used = false ∧ flBin b.size = k
  /-- Every free block is in its bin, but those at `xs`, which the allocator
  has just taken out. -/
  free : ∀ b ∈ bs, b.used = false → b.addr ∉ xs → b.addr ∈ bins (flBin b.size)

/-- What the allocator's records hold, by the blocks `bs` from the heap's
start to the frontier `fr` and the free blocks `bins k` of each bin, and the
blocks `realloc` has handed out, which are the blocks in use. -/
structure Heap (bs : List Blk) (bins : Nat → List Nat) (fr : Nat) (mem : Mem) : Prop where
  core : Core bs bins fr [] (wd mem)
  hoff : mem.globals.lookup "core:allocator/heap_offset" = some (fr : Int)
  hfr : fr ≤ mem.bytes.size
  hsz : mem.bytes.size ≤ 2 ^ 32
  hpage : mem.bytes.size % 65536 = 0
  hwsz : mem.written.size = mem.bytes.size
  req : ∀ b ∈ bs, b.used → 0 < b.req ∧ b.req + 16 ≤ b.size
  live : ∀ p n, (p, n) ∈ mem.blocks ↔ ∃ b ∈ bs, b.used = true ∧ b.addr + 8 = p ∧ b.req = n

/-- A heap with no block records has handed out no block. -/
theorem Heap.nil_blocks {bins : Nat → List Nat} {fr : Nat} {mem : Mem} (h : Heap [] bins fr mem) :
    mem.blocks = [] :=
  List.eq_nil_iff_forall_not_mem.mpr fun x hx => by
    obtain ⟨b, hb, -⟩ := (h.live x.1 x.2).mp hx
    exact absurd hb List.not_mem_nil

theorem nil_of_within {l : List (Nat × Nat)} (h : ∀ x ∈ l, x ∈ ([] : List (Nat × Nat))) : l = [] :=
  List.eq_nil_iff_forall_not_mem.mpr fun x hx => List.not_mem_nil (h x hx)

/-- A block other than the one at `P` that a heap handed out after `l`'s is one
of `l`'s. -/
theorem mem_of_cons_ne {x : Nat × Nat} {P n : Nat} {l : List (Nat × Nat)} (h : x ∈ (P, n) :: l)
    (hx : x.1 ≠ P) : x ∈ l :=
  (List.mem_cons.mp h).resolve_left fun e => hx (by rw [e])

theorem nth_lt {l : List Nat} {n : Nat} (h : n < l.length) : nth l n = l[n] := by
  simp [nth, List.getD_eq_getElem?_getD, List.getElem?_eq_getElem h]

theorem nth_mem {l : List Nat} {n : Nat} (h : n < l.length) : nth l n ∈ l := by
  rw [nth_lt h]; exact List.getElem_mem h

theorem nth_index {l : List Nat} {x : Nat} (hx : x ∈ l) : ∃ i, i < l.length ∧ nth l i = x := by
  obtain ⟨i, hi, he⟩ := List.getElem_of_mem hx
  exact ⟨i, hi, by rw [nth_lt hi, he]⟩

/-- A block's header lies 8 past a multiple of 16, and its size is a multiple
of 16. -/
theorem Core.align {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {xs : List Nat} {W : Nat → Nat}
    (h : Core bs bins fr xs W)
    {b : Blk} (hb : b ∈ bs) : b.addr % 16 = 8 ∧ b.size % 16 = 0 ∧ 32 ≤ b.size ∧ 152 ≤ b.addr ∧
      b.addr + b.size ≤ fr := by
  have := h.tiles.bounds b hb
  omega

theorem Core.spread {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {xs : List Nat} {W : Nat → Nat}
    (h : Core bs bins fr xs W) (k : Nat) : Spread (bins k) := by
  have blk : ∀ i, i < (bins k).length → ∃ b ∈ bs, b.addr = nth (bins k) i := fun i hi => by
    obtain ⟨b, hb, he, -⟩ := h.binned k _ (nth_mem hi)
    exact ⟨b, hb, he⟩
  refine ⟨fun i hi => ?_, fun i j hi hj hij => ?_⟩
  · obtain ⟨b, hb, he⟩ := blk i hi
    have := h.align hb; omega
  · obtain ⟨b, hb, he⟩ := blk i hi
    obtain ⟨c, hc, hce⟩ := blk j hj
    have hne : nth (bins k) i ≠ nth (bins k) j := by
      rw [nth_lt hi, nth_lt hj]
      exact fun e => hij ((h.nodup k).eq_of_getElem_eq hi hj e)
    have h1 := h.align hb
    have h2 := h.align hc
    rcases h.tiles.apart hb hc with e | e | e
    · subst e; omega
    · omega
    · omega

/-- The records are words at multiples of 4, so `Core` reads nothing else. -/
theorem Core.congr {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {xs : List Nat} {W W' : Nat → Nat}
    (h : Core bs bins fr xs W) (hW : ∀ c, c % 4 = 0 → W' c = W c) : Core bs bins fr xs W' := by
  refine ⟨h.tiles, h.hfr32, fun b hb => ?_, fun k hk => ?_, h.nobin, h.nodup, h.binned, h.free⟩
  · have := h.align hb
    rw [hW _ (by omega), hW _ (by omega)]
    exact h.tags b hb
  · have hs := (h.spread k).1
    have ha : ∀ i, i < (bins k).length → nth (bins k) i % 4 = 0 := fun i hi => by
      obtain ⟨b, hb, he, -⟩ := h.binned k _ (nth_mem hi)
      have := h.align hb; omega
    refine (h.linked k hk).frame (hW _ (by simp only [slot]; omega)) fun i hi => ?_
    have := ha i hi
    exact ⟨hW _ (by omega), hW _ (by omega)⟩

end TranslatedAllocator
