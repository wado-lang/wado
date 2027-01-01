import TranslatedAllocatorRun

/-!
# The translated allocator hands out a block

`fl_allocate`, run on a heap the records hold, hands out a block at least as
big as asked for, apart from every block in use, growing memory where the
block passes its end.
-/

namespace TranslatedAllocator

open Wado Translated

/-! ## Growing memory -/

theorem u64_sub (a b : Nat) (ha : a < 2 ^ 64) (h : b ≤ a) :
    UInt64.ofNat a - UInt64.ofNat b = UInt64.ofNat (a - b) := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_sub_of_le _ _ (by
    rw [UInt64.le_iff_toNat_le, UInt64.toNat_ofNat', UInt64.toNat_ofNat']; omega)]
  simp only [UInt64.toNat_ofNat']
  omega

theorem u64_lt (a b : Nat) (ha : a < 2 ^ 64) (hb : b < 2 ^ 64) :
    (UInt64.ofNat a < UInt64.ofNat b) = (a < b) := by
  rw [UInt64.lt_iff_toNat_lt, UInt64.toNat_ofNat', UInt64.toNat_ofNat', Nat.mod_eq_of_lt ha,
    Nat.mod_eq_of_lt hb]

theorem u64_div (a b : Nat) (ha : a < 2 ^ 64) (hb : b < 2 ^ 64) (h0 : b ≠ 0) :
    WDiv.div (UInt64.ofNat a) (UInt64.ofNat b) = (pure (UInt64.ofNat (a / b)) : M UInt64) := by
  have : (UInt64.ofNat b == 0) = false := by
    simp; intro e; have := congrArg UInt64.toNat e; simp [Nat.mod_eq_of_lt hb] at this; omega
  simp only [WDiv.div, this, Bool.false_eq_true, ↓reduceIte, UInt64.ofNat_div ha hb]

/-- Where `i64_clz` finds the first set bit, the value lies below the next
power of two and, past the first bit, reaches the one below it. -/
theorem clz_find (x : Nat) : ∀ n a, a + n = 64 → x < 2 ^ (64 - a) →
    let r := ((List.range' a n).find? fun k => x / 2 ^ (63 - k) % 2 == 1).getD 64
    a ≤ r ∧ r ≤ 64 ∧ x < 2 ^ (64 - r) ∧ (r < 64 → 2 ^ (63 - r) ≤ x) := by
  intro n
  induction n with
  | zero =>
    intro a ha hx
    obtain rfl : a = 64 := by omega
    simp only [List.range'_zero, List.find?_nil, Option.getD_none]
    exact ⟨Nat.le_refl _, Nat.le_refl _, hx, fun h => absurd h (Nat.lt_irrefl _)⟩
  | succ n ih =>
    intro a ha hx
    simp only [List.range'_succ, List.find?_cons]
    have hP : 2 ^ (64 - a) = 2 * 2 ^ (63 - a) := by
      rw [show 64 - a = 63 - a + 1 by omega, Nat.pow_succ, Nat.mul_comm]
    have hlt : x / 2 ^ (63 - a) < 2 := (Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _)).mpr (by omega)
    by_cases hb : x / 2 ^ (63 - a) % 2 = 1
    · simp only [hb, beq_self_eq_true, Option.getD_some]
      refine ⟨Nat.le_refl _, by omega, hx, fun _ => ?_⟩
      have h1 : 1 ≤ x / 2 ^ (63 - a) := Nat.pos_of_ne_zero fun h => by rw [h] at hb; simp at hb
      have : 1 * 2 ^ (63 - a) ≤ x := (Nat.le_div_iff_mul_le (Nat.two_pow_pos _)).mp h1
      omega
    · simp only [show (x / 2 ^ (63 - a) % 2 == 1) = false by simpa using hb]
      have hx' : x < 2 ^ (64 - (a + 1)) := by
        rw [show 64 - (a + 1) = 63 - a by omega]
        have h0 : x / 2 ^ (63 - a) < 1 := by omega
        have := (Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _)).mp h0
        omega
      have := ih (a + 1) (by omega) hx'
      exact ⟨by omega, this.2.1, this.2.2.1, this.2.2.2⟩

/-- `1 <<< (64 - clz(x))`, the power of two above `x`, for `x` below `2 ^ 32`. -/
theorem pow_above (x : Nat) (hx : x < 2 ^ 32) : ∃ L, L ≤ 32 ∧ x < 2 ^ L ∧
    (Builtin.i64_clz (Wado.cast (UInt64.ofNat x) : Int64) >>= fun c =>
      pure (UInt64.ofNat 1 <<< (Wado.cast ((64 : Int64) - c) : UInt64)) : M UInt64) =
      pure (UInt64.ofNat (2 ^ L)) := by
  have hc := clz_find x 64 0 rfl (by omega)
  simp only [List.range'_eq_map_range, Nat.zero_add, List.map_id_fun', id] at hc
  generalize hr : ((List.range 64).find? fun k => x / 2 ^ (63 - k) % 2 == 1).getD 64 = r at hc
  obtain ⟨-, hr64, hxr, hrx⟩ := hc
  have hL : 64 - r ≤ 32 := by
    by_cases h : r < 64
    · have := hrx h
      have : 2 ^ (63 - r) < 2 ^ 32 := by omega
      have := (Nat.pow_lt_pow_iff_right (by decide : 1 < 2)).mp this
      omega
    · omega
  refine ⟨64 - r, hL, hxr, ?_⟩
  have hb : (Wado.cast (UInt64.ofNat x) : Int64).toBitVec.toNat = x := by
    simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.toNat_ofNat']
    rw [Nat.mod_eq_of_lt (by omega)]
    simp only [Int64.toBitVec_ofInt, BitVec.toNat_ofInt]
    omega
  simp only [Builtin.i64_clz, hb, hr, pure_bind]
  have key : ∀ r, r < 65 → 32 ≤ r →
      UInt64.ofNat 1 <<<(Wado.cast ((64 : Int64) - Int64.ofNat r) : UInt64) = UInt64.ofNat (2 ^ (64 - r)) := by
    decide +kernel
  rw [key r (by omega) (by omega)]

/-- `mem` with `k` pages of zeros appended, as `memory_grow` leaves it. -/
def withPages (mem : Mem) (k : Nat) : Mem := { mem with
  bytes := mem.bytes ++ ByteArray.mk (Array.replicate (k * pageSize) 0)
  written := mem.written ++ ByteArray.mk (Array.replicate (k * pageSize) 0) }

theorem memory_bytes_ok (mem : Mem) (F : Nat) (h32 : mem.bytes.size ≤ 2 ^ 32) (hp : mem.bytes.size % 65536 = 0) :
    «core:allocator/memory_bytes» mem F = .ok (UInt64.ofNat mem.bytes.size, mem) := by
  simp only [«core:allocator/memory_bytes», «core:allocator/PAGE_SIZE», Builtin.memory_size, bind, StateT.bind,
    ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure,
    Except.pure, pageSize, cast_i32_u64 _ (show mem.bytes.size / 65536 < 2 ^ 31 by omega), u64_lit, u64_mul]
  rw [Nat.div_mul_cancel (Nat.dvd_of_mod_eq_zero hp)]

theorem pages_ok (b : Nat) (hb : b ≤ 2 ^ 33) :
    «core:allocator/pages» (UInt64.ofNat b) = pure (Int32.ofNat ((b + 65535) / 65536)) := by
  simp only [«core:allocator/pages», «core:allocator/PAGE_SIZE», pure_bind, u64_lit, u64_add,
    u64_sub (b + 65536) 1 (by omega) (by omega), u64_div (b + 65536 - 1) 65536 (by omega) (by decide) (by decide),
    cast_u64_i32 _ (show (b + 65536 - 1) / 65536 < 2 ^ 31 by omega)]
  rfl

theorem memory_grow_ok (mem : Mem) (F p : Nat) (hp : p < 2 ^ 31) :
    Builtin.memory_grow (Int32.ofNat p) mem F =
      if mem.bytes.size / 65536 + p > 65536 then .ok (-1, mem)
      else .ok (Int32.ofNat (mem.bytes.size / 65536), withPages mem p) := by
  have ha : address (Int32.ofNat p) = p := address_ofNat (by omega)
  simp only [Builtin.memory_grow, bind, StateT.bind, ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get,
    StateT.get, pure, ReaderT.pure, Except.pure, ha, pageSize, maxPages, set, MonadStateOf.set, withPages]
  split <;> rfl

/-- `grow_memory` to an end past memory's appends whole pages up to at least
that end, never past 4 GiB. -/
theorem grow_memory_ok (mem : Mem) (F e : Nat) (hs : mem.bytes.size < e) (he : e < 2 ^ 32)
    (hp : mem.bytes.size % 65536 = 0) :
    ∃ k, e ≤ mem.bytes.size + k * 65536 ∧ mem.bytes.size + k * 65536 ≤ 2 ^ 32 ∧
      «core:allocator/grow_memory» (UInt64.ofNat e) mem F = .ok ((), withPages mem k) := by
  have h32 : mem.bytes.size ≤ 2 ^ 32 := by omega
  obtain ⟨L, hL, hxL, hpow⟩ := pow_above (e - mem.bytes.size - 1) (by omega)
  have h2L : 2 ^ L ≤ 2 ^ 32 := Nat.pow_le_pow_right (by decide) hL
  have hneg : decide ((-1 : Int32) < 0) = true := by decide
  have hpos : ∀ q, q ≤ 65536 → decide (Int32.ofNat q < 0) = false := fun q hq => by
    rw [decide_eq_false_iff_not, i32_lit 0, i32_lt q 0 (by omega) (by decide)]; omega
  -- Asked for `gb` bytes and, failing that, for the deficit.
  have tail : ∀ gb, e - mem.bytes.size ≤ gb → gb ≤ 2 ^ 32 → ∃ k, e ≤ mem.bytes.size + k * 65536 ∧
      mem.bytes.size + k * 65536 ≤ 2 ^ 32 ∧
      («core:allocator/pages» (UInt64.ofNat gb) >>= fun p => do
        let r ← Builtin.memory_grow p
        if decide (r < 0) = true then do
          let failed ← do
            let p ← «core:allocator/pages» (UInt64.ofNat (e - mem.bytes.size))
            let r ← Builtin.memory_grow p
            pure (decide (r < 0))
          if failed = true then do
            throw Trap.unreachable
            pure ()
          else pure ()
        else pure () : M Unit) mem F = .ok ((), withPages mem k) := by
    intro gb hd hg
    simp only [pages_ok gb (by omega), pure_bind]
    have h1 := memory_grow_ok mem F ((gb + 65535) / 65536) (by omega)
    have h2 := memory_grow_ok mem F ((e - mem.bytes.size + 65535) / 65536) (by omega)
    simp only [show ¬ mem.bytes.size / 65536 + (e - mem.bytes.size + 65535) / 65536 > 65536 by omega,
      ↓reduceIte] at h2
    by_cases hfit : mem.bytes.size / 65536 + (gb + 65535) / 65536 > 65536
    · simp only [hfit, ↓reduceIte] at h1
      refine ⟨(e - mem.bytes.size + 65535) / 65536, by omega, by omega, ?_⟩
      rw [bind_ok _ _ _ _ _ _ h1]
      simp only [hneg, ↓reduceIte, pages_ok _ (show e - mem.bytes.size ≤ 2 ^ 33 by omega), pure_bind]
      rw [bind_ok _ _ _ _ _ _ h2]
      simp only [hpos _ (show mem.bytes.size / 65536 ≤ 65536 by omega), Bool.false_eq_true, ↓reduceIte]
      rfl
    · simp only [hfit, ↓reduceIte] at h1
      refine ⟨(gb + 65535) / 65536, by omega, by omega, ?_⟩
      rw [bind_ok _ _ _ _ _ _ h1]
      simp only [hpos _ (show mem.bytes.size / 65536 ≤ 65536 by omega), Bool.false_eq_true, ↓reduceIte]
      rfl
  simp only [«core:allocator/grow_memory», bind_ok _ _ _ _ _ _ (memory_bytes_ok mem F h32 hp), pure_bind,
    u64_lit, u64_mul, u64_sub e _ (by omega) (Nat.le_of_lt hs), u64_sub (e - mem.bytes.size) 1 (by omega) (by omega)]
  by_cases h16 : mem.bytes.size < 16 * 1024 * 1024
  · simp only [u64_lt _ _ (show mem.bytes.size < 2 ^ 64 by omega) (show 16 * 1024 * 1024 < 2 ^ 64 by decide), h16,
      decide_true, ↓reduceIte, GT.gt, u64_lt _ _ (show mem.bytes.size < 2 ^ 64 by omega)
        (show e - mem.bytes.size < 2 ^ 64 by omega)]
    by_cases hd : mem.bytes.size < e - mem.bytes.size
    · simp only [hd, decide_true, ↓reduceIte, bind_assoc, hpow, pure_bind]
      have := tail (2 ^ L) (by omega) h2L
      simp only [pure_bind] at this ⊢; exact this
    · simp only [hd, decide_false, Bool.false_eq_true, ↓reduceIte]
      have := tail mem.bytes.size (by omega) h32
      simp only [bind_assoc, pure_bind] at this ⊢; exact this
  · simp only [u64_lt _ _ (show mem.bytes.size < 2 ^ 64 by omega) (show 16 * 1024 * 1024 < 2 ^ 64 by decide), h16,
      decide_false, Bool.false_eq_true, ↓reduceIte, GT.gt, u64_lt _ _ (show 16 * 1024 * 1024 < 2 ^ 64 by decide)
        (show e - mem.bytes.size < 2 ^ 64 by omega)]
    by_cases hd : 16 * 1024 * 1024 < e - mem.bytes.size
    · simp only [hd, decide_true, ↓reduceIte, bind_assoc, hpow, pure_bind]
      have := tail (2 ^ L) (by omega) h2L
      simp only [pure_bind] at this ⊢; exact this
    · simp only [hd, decide_false, Bool.false_eq_true, ↓reduceIte]
      have := tail (16 * 1024 * 1024) (by omega) (by omega)
      simp only [bind_assoc, pure_bind] at this ⊢; exact this

/-- Zeros appended read as the zeros past the end. -/
theorem append_zeros_get! (a : ByteArray) (n i : Nat) : (a ++ ByteArray.mk (Array.replicate n 0))[i]! = a[i]! := by
  generalize hz : ByteArray.mk (Array.replicate n 0) = z
  have hz0 : ∀ j (h : j < z.size), z[j] = 0 := fun j h => by
    subst hz; exact Array.getElem_replicate (n := n) ..
  by_cases hi : i < a.size
  · rw [getElem!_pos (a ++ z) i (by rw [ByteArray.size_append]; omega), getElem!_pos a i hi,
      ByteArray.getElem_append_left hi]
  · rw [getElem!_neg a i hi]
    by_cases hj : i < (a ++ z).size
    · rw [getElem!_pos (a ++ z) i hj, ByteArray.getElem_append_right (by omega), hz0]
      rfl
    · rw [getElem!_neg (a ++ z) i hj]

theorem withPages_wd (mem : Mem) (k c : Nat) : wd (withPages mem k) c = wd mem c := by
  simp only [wd, withPages, append_zeros_get!]

theorem withPages_size (mem : Mem) (k : Nat) : (withPages mem k).bytes.size = mem.bytes.size + k * 65536 := by
  simp only [withPages, ByteArray.size_append, pageSize]
  congr 1
  exact Array.size_replicate ..

/-- What the allocator leaves of memory besides its words: memory no smaller
and within 4 GiB, whole pages, the frontier at `fr` within it, and the written
flags, blocks, cells and other globals as they were. -/
structure Kept (mem mem' : Mem) (fr : Nat) : Prop where
  size : mem.bytes.size ≤ mem'.bytes.size
  hfr : fr ≤ mem'.bytes.size
  hsz : mem'.bytes.size ≤ 2 ^ 32
  hpage : mem'.bytes.size % 65536 = 0
  hwsz : mem.written.size = mem.bytes.size → mem'.written.size = mem'.bytes.size
  written : ∀ i, i < mem.written.size → mem'.written[i]! = mem.written[i]!
  blocks : mem'.blocks = mem.blocks
  cells : mem'.cells = mem.cells
  hoff : mem'.globals.lookup "core:allocator/heap_offset" = some (fr : Int)
  globals : ∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g

theorem Kept.same {mem mem' mem'' : Mem} {fr : Nat} (h : Kept mem mem' fr) (hs : Same mem' mem'') :
    Kept mem mem'' fr := by
  obtain ⟨h1, h2, h3, h4, h5⟩ := hs
  exact ⟨h1 ▸ h.size, h1 ▸ h.hfr, h1 ▸ h.hsz, h1 ▸ h.hpage, fun e => h2 ▸ h1 ▸ h.hwsz e, h2 ▸ h.written,
    h3 ▸ h.blocks, h5 ▸ h.cells, h4 ▸ h.hoff, h4 ▸ h.globals⟩

theorem u32_ofInt (n : Nat) : UInt32.ofInt (n : Int) = UInt32.ofNat n := by
  simp only [UInt32.ofInt, Int.reducePow]
  apply UInt32.toNat_inj.mp
  simp only [UInt32.toNat_ofNat']
  omega

theorem frontier_ok (mem : Mem) (F fr : Nat)
    (hoff : mem.globals.lookup "core:allocator/heap_offset" = some (fr : Int)) :
    «core:allocator/frontier» mem F = .ok (UInt32.ofNat fr, mem) := by
  simp only [«core:allocator/frontier», Builtin.heap_base, global_get, bind, StateT.bind, ReaderT.bind,
    Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, hoff,
    heap_base_cast, WInt.ofInt, u32_ofInt, UInt32.zero_add]

theorem lookup_filter (l : List (String × Int)) (g n : String) (h : g ≠ n) :
    (l.filter (·.1 != n)).lookup g = l.lookup g := by
  induction l with
  | nil => rfl
  | cons p l ih =>
    obtain ⟨a, v⟩ := p
    by_cases ha : a = n
    · subst ha
      simp only [List.filter_cons, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, ih, List.lookup_cons,
        show (g == a) = false by simpa using h]
    · simp only [List.filter_cons, show (a != n) = true by simpa using ha, ↓reduceIte, List.lookup_cons, ih]

theorem u64_and_not0 (x : Nat) (hx : x < 2 ^ 64) : UInt64.ofNat x &&& ~~~(UInt64.ofNat 0) = UInt64.ofNat x := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_and, UInt64.toNat_not, UInt64.toNat_ofNat', UInt64.toNat_ofNat', Nat.mod_eq_of_lt hx,
    show UInt64.size - 1 - 0 % 2 ^ 64 = 2 ^ 0 * (2 ^ (64 - 0) - 1) from rfl, and_high 64 0 x (by decide) hx]
  simp

/-- `bump` at alignment 1: the block at the frontier, memory grown to hold it,
and the frontier past it. -/
theorem bump_ok (mem : Mem) (F fr s : Nat)
    (hoff : mem.globals.lookup "core:allocator/heap_offset" = some (fr : Int))
    (hp : mem.bytes.size % 65536 = 0) (h32 : fr + s < 2 ^ 32) (hsz : mem.bytes.size ≤ 2 ^ 32) :
    ∃ mem', «core:allocator/bump» (UInt32.ofNat 1) (UInt64.ofNat s) mem F = .ok (UInt32.ofNat fr, mem') ∧
      Kept mem mem' (fr + s) ∧ ∀ c, wd mem' c = wd mem c := by
  -- What `set_frontier` leaves of the memory `m`.
  let moved (m : Mem) : Mem := { m with
    globals := ("core:allocator/heap_offset", ((fr + s : Nat) : Int)) ::
      m.globals.filter (·.1 != "core:allocator/heap_offset") }
  have hset : ∀ m : Mem, «core:allocator/set_frontier» (UInt32.ofNat (fr + s)) m F = .ok ((), moved m) := fun m => by
    simp only [«core:allocator/set_frontier», Builtin.heap_base, global_set, bind, StateT.bind, ReaderT.bind,
      Except.bind, pure, StateT.pure, ReaderT.pure, Except.pure, heap_base_cast, UInt32.sub_zero, modify,
      modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, WInt.toInt, UInt32.toNat_ofNat',
      Nat.mod_eq_of_lt (show fr + s < 2 ^ 32 from h32), moved]
  have kept : ∀ m : Mem, mem.bytes.size ≤ m.bytes.size → fr + s ≤ m.bytes.size → m.bytes.size ≤ 2 ^ 32 →
      m.bytes.size % 65536 = 0 → (mem.written.size = mem.bytes.size → m.written.size = m.bytes.size) →
      (∀ i, i < mem.written.size → m.written[i]! = mem.written[i]!) → m.blocks = mem.blocks →
      m.cells = mem.cells → m.globals = mem.globals → Kept mem (moved m) (fr + s) := by
    intro m h1 h2 h3 h4 h5 h6 h7 h8 h9
    refine ⟨h1, h2, h3, h4, h5, h6, h7, h8, ?_, fun g hg => ?_⟩
    · simp only [moved, List.lookup_cons, beq_self_eq_true]
    · simp only [moved, List.lookup_cons, show (g == "core:allocator/heap_offset") = false by simpa using hg,
        lookup_filter _ _ _ hg, h9]
  simp only [«core:allocator/bump», cast_u32_u64 1 (by decide), u64_lit, u64_sub 1 1 (by decide) (Nat.le_refl _),
    bind_ok _ _ _ _ _ _ (frontier_ok mem F fr hoff), pure_bind, cast_u32_u64 fr (by omega), u64_add,
    u64_and_not0 (fr + 0) (by omega), GT.gt, «core:allocator/MAX_ADDRESS», cast_u64_u32, Nat.add_zero]
  simp only [u64_lt _ _ (show 4294967295 < 2 ^ 64 by decide) (show fr + s < 2 ^ 64 by omega),
    show ¬ 4294967295 < fr + s by omega, decide_false, Bool.false_eq_true, ↓reduceIte,
    bind_ok _ _ _ _ _ _ (memory_bytes_ok mem F hsz hp),
    u64_lt _ _ (show mem.bytes.size < 2 ^ 64 by omega) (show fr + s < 2 ^ 64 by omega)]
  by_cases hg : mem.bytes.size < fr + s
  · obtain ⟨k, hk1, hk2, e⟩ := grow_memory_ok mem F (fr + s) hg h32 hp
    simp only [hg, decide_true, ↓reduceIte, bind_ok _ _ _ _ _ _ e, bind_ok _ _ _ _ _ _ (hset _)]
    have hs := withPages_size mem k
    refine ⟨_, rfl, kept _ (by omega) (by omega) (by omega) (by omega) (fun e => ?_)
      (fun i _ => append_zeros_get! _ _ _) rfl rfl rfl, fun c => withPages_wd mem k c⟩
    simp only [withPages, ByteArray.size_append, e]
  · simp only [hg, decide_false, Bool.false_eq_true, ↓reduceIte, bind_ok _ _ _ _ _ _ (hset _)]
    exact ⟨_, rfl, kept mem (Nat.le_refl _) (by omega) hsz hp id (fun _ _ => rfl) rfl rfl rfl, fun _ => rfl⟩

/-! ## Handing out a block -/

/-- The block size `fl_allocate` takes for `n` bytes: whole 16-byte units, and
16 more for the tags. -/
def wide (n : Nat) : Nat := 16 * ((n + 15) / 16) + 16

theorem wide_le (n : Nat) : wide n ≤ n + 31 := by unfold wide; omega

theorem wide_mono {m n : Nat} (h : m ≤ n) : wide m ≤ wide n := by unfold wide; omega

theorem Kept.of_same {mem mem' : Mem} {fr : Nat} (hoff : mem.globals.lookup "core:allocator/heap_offset" = some (fr : Int))
    (hfr : fr ≤ mem.bytes.size) (hsz : mem.bytes.size ≤ 2 ^ 32) (hp : mem.bytes.size % 65536 = 0)
    (hs : Same mem mem') : Kept mem mem' fr :=
  Kept.same ⟨Nat.le_refl _, hfr, hsz, hp, id, fun _ _ => rfl, rfl, rfl, hoff, fun _ _ => rfl⟩ hs

/-- A bin holds no more entries than there are blocks. -/
theorem Core.bin_length {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {xs : List Nat} {W : Nat → Nat}
    (h : Core bs bins fr xs W) (k : Nat) : (bins k).length ≤ bs.length := by
  have hs : bins k ⊆ bs.map (·.addr) := fun a ha => by
    obtain ⟨b, hb, hba, -⟩ := h.binned k a ha
    exact List.mem_map.mpr ⟨b, hb, hba⟩
  have := (h.nodup k).length_le_of_subset hs
  rwa [List.length_map] at this

theorem u32_lt (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    (UInt32.ofNat a < UInt32.ofNat b) = (a < b) := by
  rw [UInt32.lt_iff_toNat_lt, UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt ha,
    Nat.mod_eq_of_lt hb]

/-- What `loopN_scan` says of a `loop` run with the fuel `F`, for any property
`Q` of how the code after it ends. -/
theorem loop_scan {α σ β : Type} (body : α × σ → M (Step (α × σ))) (pos : Nat → α) (L : Nat) (P : Nat → Prop)
    [DecidablePred P] (mem : Mem) (F : Nat) (ret : σ) (k : Nat × (α × σ) → M β) (Q : Except Trap (β × Mem) → Prop)
    (i : Nat) (hi : i ≤ L) (hF : L - i < F)
    (hskip : ∀ i, i < L → ¬ P i → body (pos i, ret) mem F = .ok (.next (pos (i + 1), ret), mem))
    (hend : body (pos L, ret) mem F = .ok (.done 0 (pos L, ret), mem))
    (hnone : (∀ i', i ≤ i' → i' < L → ¬ P i') → Q (k (0, (pos L, ret)) mem F))
    (hhit : ∀ i' m, i ≤ i' → i' < L → P i' → Q ((loopN body (m + 1) (pos i', ret) >>= k) mem F)) :
    Q ((loop (pos i, ret) body >>= k) mem F) := by
  have e : (loop (pos i, ret) body >>= k) mem F = (loopN body F (pos i, ret) >>= k) mem F := rfl
  rw [e]
  rcases loopN_scan body pos L P mem F ret hskip hend _ i F rfl hi hF with ⟨hn, h'⟩ | ⟨i', h1, h2, h3, h4, h5⟩
  · have : (loopN body F (pos i, ret) >>= k) mem F = k (0, (pos L, ret)) mem F := bind_ok _ _ _ _ _ _ h'
    rw [this]
    exact hnone hn
  · have : (loopN body F (pos i, ret) >>= k) mem F = (loopN body (F - (i' - i)) (pos i', ret) >>= k) mem F := by
      simp only [bind, StateT.bind, ReaderT.bind, h5]
    rw [this, show F - (i' - i) = (F - (i' - i) - 1) + 1 by omega]
    exact hhit i' _ h1 h2 h3

theorem allocate_ok{bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F n : Nat)
    (h : Core bs bins fr [] (wd mem)) (hoff : mem.globals.lookup "core:allocator/heap_offset" = some (fr : Int))
    (hfr : fr ≤ mem.bytes.size) (hsz : mem.bytes.size ≤ 2 ^ 32) (hp : mem.bytes.size % 65536 = 0)
    (hn0 : 0 < n) (hn : n < 2 ^ 31) (hF : bs.length + 33 < F) (hroom : fr + wide n < 2 ^ 32) :
    ∃ mem' a fr', «core:allocator/fl_allocate» (Int32.ofNat n) mem F =
        .ok (Wado.cast (UInt32.ofNat (a + 8)) , mem') ∧ fr' ≤ fr + wide n ∧
      ((∃ b ∈ bs, b.used = false ∧ wide n ≤ b.size) → fr' = fr) ∧
      Kept mem mem' fr' ∧ Gave bs (wd mem) fr' mem' (wide n) n a := by
  have hw16 : wide n % 16 = 0 := by simp only [wide]; omega
  have hw32 : 32 ≤ wide n := by simp only [wide]; omega
  have hwn : n + 16 ≤ wide n := by simp only [wide]; omega
  simp only [«core:allocator/fl_allocate», «core:allocator/fl_allocate$loop_1».eq_unfold,
    «core:allocator/fl_allocate$loop_2».eq_unfold,cast_i32_u32 n hn, cast_u32_u64 n (by omega), u64_lit, u64_add,
    u64_and_not15 (n + 15) (by omega), GT.gt, «core:allocator/MAX_ADDRESS», cast_u64_u32, show 16 * ((n + 15) / 16) + 16 = wide n from rfl, fl_bin_ok (wide n) hw32 (by omega), pure_bind]
  simp only [u64_lt _ _ (show 4294967295 < 2 ^ 64 by decide) (show wide n < 2 ^ 64 by omega),
    show ¬ 4294967295 < wide n by omega, decide_false, Bool.false_eq_true, ↓reduceIte]
  have hj0 : flBin (wide n) ≤ 32 := Nat.min_le_right _ _
  have h152 : 152 ≤ fr := h.tiles.le
  refine loop_scan _ (fun j => UInt32.ofNat j) 32 (fun j => bins j ≠ []) mem F default _
    (fun r => ∃ mem' a fr', r = .ok (Wado.cast (UInt32.ofNat (a + 8)), mem') ∧ fr' ≤ fr + wide n ∧
      ((∃ b ∈ bs, b.used = false ∧ wide n ≤ b.size) → fr' = fr) ∧
      Kept mem mem' fr' ∧ Gave bs (wd mem) fr' mem' (wide n) n a) (flBin (wide n)) hj0 (by omega) ?skip ?stop ?none ?hit
  case skip =>
    intro i hi hP
    have hP' : bins i = [] := Decidable.byContradiction hP
    have hhead : wd mem (slot i) = 0 := by rw [(h.linked i (by omega)).1, hP']; rfl
    simp only [u32_lt i 32 (by omega) (by decide), show i < 32 from hi, decide_true, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte, bind_ok _ _ _ _ _ _ (fl_bin_head_ok i mem F (by simp only [slot]; omega) hsz),
      hhead, u32_lit, u32_add]
    rfl
  case stop => rfl
  case none =>
    intro hn0
    have hhead : wd mem (slot 32) = nth (bins 32) 0 := (h.linked 32 (by omega)).1
    simp only [u32_lit, show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte,
      bind_ok _ _ _ _ _ _ (fl_bin_head_ok 32 mem F (by simp only [slot]; omega) hsz), hhead]
    -- First fit over bin 32.
    have hL := h.bin_length 32
    have hpos : ∀ i, i < (bins 32).length → ∃ B ∈ bs, B.addr = nth (bins 32) i ∧ B.used = false ∧
        flBin B.size = 32 ∧ wd mem B.addr = B.size := fun i hi => by
      obtain ⟨B, hB, hBa, hBu, hBk⟩ := h.member hi
      have := (h.tags B hB).1
      simp only [Blk.tag, hBu, Bool.false_eq_true, ↓reduceIte, Nat.add_zero] at this
      exact ⟨B, hB, hBa, hBu, hBk, this⟩
    refine loop_scan _ (fun i => UInt32.ofNat (nth (bins 32) i)) (bins 32).length
      (fun i => wide n ≤ 8 * (wd mem (nth (bins 32) i) / 8)) mem F default _
      (fun r => ∃ mem' a fr', r = .ok (Wado.cast (UInt32.ofNat (a + 8)), mem') ∧ fr' ≤ fr + wide n ∧
        ((∃ b ∈ bs, b.used = false ∧ wide n ≤ b.size) → fr' = fr) ∧
        Kept mem mem' fr' ∧ Gave bs (wd mem) fr' mem' (wide n) n a) 0 (Nat.zero_le _) (by omega)
      ?skip2 ?stop2 ?none2 ?hit2
    case skip2 =>
      intro i hi hP
      obtain ⟨B, hB, hBa, -, -, ht⟩ := hpos i hi
      have hal := h.align hB
      rw [← hBa, ht, show 8 * (B.size / 8) = B.size by omega] at hP
      have hl := ((h.linked 32 (by omega)).2 i hi).1
      rw [← hBa] at hl
      have hne : (UInt32.ofNat B.addr != UInt32.ofNat 0) = true := by
        rw [bne, u32_beq _ _ (by omega) (by decide)]; simp; omega
      simp only [← hBa, hne, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        bind_ok _ _ _ _ _ _ (load_at B.addr mem F (by omega) hsz), ht, fl_size_ok B.size (by omega), pure_bind,
        show 8 * (B.size / 8) = B.size by omega, GE.ge, u32_le (wide n) B.size (by omega) (by omega), hP,
        decide_false, u32_add, bind_ok _ _ _ _ _ _ (load_at (B.addr + 8) mem F (by omega) hsz), hl]
      rfl
    case stop2 =>
      simp only [nth_ge (Nat.le_refl _)]
      rfl
    case none2 =>
      intro hn2
      -- A free block that fits is in a bin the scans above found empty.
      have hfit : ¬ ∃ b ∈ bs, b.used = false ∧ wide n ≤ b.size := fun ⟨b, hb, hbu, hbs⟩ => by
        have hin := h.free b hb hbu List.not_mem_nil
        have hal := h.align hb
        have ht := (h.tags b hb).1
        simp only [Blk.tag, hbu, Bool.false_eq_true, ↓reduceIte, Nat.add_zero] at ht
        have hk := Nat.min_le_right ((b.size - 32) / 16) 32
        by_cases hk32 : flBin b.size < 32
        · exact hn0 (flBin b.size) (by simp only [flBin] at hk32 ⊢; omega) hk32 (List.ne_nil_of_mem hin)
        · rw [show flBin b.size = 32 by simp only [flBin] at hk32 ⊢; omega] at hin
          obtain ⟨i, hi, hia⟩ := nth_index hin
          exact hn2 i (Nat.zero_le _) hi (by show wide n ≤ 8 * (wd mem (nth (bins 32) i) / 8); rw [hia, ht]; omega)
      obtain ⟨m1, e1, hk1, hw1⟩ := bump_ok mem F fr (wide n) hoff hp hroom hsz
      have hf8 := h.fr_mod
      obtain ⟨m2, e2, hs2, hw2⟩ := fl_set_tags_ok fr (wide n) 1 m1 F (wd mem) (fun c _ => hw1 c) (by omega)
        (by omega) (by omega) hk1.hfr hk1.hsz hroom (by omega)
      simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte, bind_ok _ _ _ _ _ _ e1,
        bind_ok _ _ _ _ _ _ e2, u32_add]
      refine ⟨m2, fr, fr + wide n, rfl, Nat.le_refl _, fun e => absurd e hfit, hk1.same hs2,
        bs ++ [⟨fr, wide n, true, n⟩], bins, wide n, Nat.le_refl _, (h.bump (wide n) n hw16 hw32 hroom).congr hw2,
        by simp, fun b => ?_, fun b hb _ => .inl (h.align hb).2.2.2.2, fun b hb hu c hc h8 he => ?_⟩
      · simp only [List.mem_append, List.mem_singleton]
        constructor
        · rintro ⟨hb | rfl, hu⟩
          · exact .inl ⟨hb, hu⟩
          · exact .inr rfl
        · rintro (⟨hb, hu⟩ | rfl)
          · exact ⟨.inl hb, hu⟩
          · exact ⟨.inr rfl, rfl⟩
      · have := h.align hb
        rw [hw2 c hc]
        simp only [upd, show ¬ c = fr + wide n - 8 by omega, show ¬ c = fr by omega, ↓reduceIte]
    case hit2 =>
      intro i' m _ hi' hP
      obtain ⟨B, hB, hBa, hBu, -, ht⟩ := hpos i' hi'
      have hal := h.align hB
      rw [← hBa, ht, show 8 * (B.size / 8) = B.size by omega] at hP
      obtain ⟨m1, m2, e1, e2, hs, hg⟩ := use_ok mem F (wd mem) (fun _ _ => rfl) h hfr hsz 32 i' (by omega) hi'
        (wide n) n hw16 hw32 hB hBa hP
      have hne : (UInt32.ofNat B.addr != UInt32.ofNat 0) = true := by
        rw [bne, u32_beq _ _ (by omega) (by decide)]; simp; omega
      simp only [loopN, bind_assoc, ← hBa, hne, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        bind_ok _ _ _ _ _ _ (load_at B.addr mem F (by omega) hsz), ht, fl_size_ok B.size (by omega), pure_bind,
        show 8 * (B.size / 8) = B.size by omega, GE.ge, u32_le (wide n) B.size (by omega) (by omega), hP,
        decide_true, bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2, u32_add]
      exact ⟨m2, B.addr, fr, rfl, Nat.le_add_right _ _, fun _ => rfl, Kept.of_same hoff hfr hsz hp hs, hg⟩
  case hit =>
    intro i' m hi' hi'32 hP
    have hlen : 0 < (bins i').length := List.length_pos_iff.mpr hP
    obtain ⟨B, hB, hBa, hBu, hBk⟩ := h.member hlen
    have hal := h.align hB
    have hsB : wide n ≤ B.size := by
      simp only [flBin] at hBk hi'
      have := Nat.min_le_left ((wide n - 32) / 16) 32
      omega
    obtain ⟨m1, m2, e1, e2, hs, hg⟩ := use_ok mem F (wd mem) (fun _ _ => rfl) h hfr hsz i' 0 (by omega) hlen
      (wide n) n hw16 hw32 hB hBa hsB
    have hhead : wd mem (slot i') = B.addr := by rw [(h.linked i' (by omega)).1, hBa]
    have ht : wd mem B.addr = B.size := by
      have := (h.tags B hB).1
      simp only [Blk.tag, hBu, Bool.false_eq_true, ↓reduceIte, Nat.add_zero] at this
      exact this
    have hne : (UInt32.ofNat B.addr != UInt32.ofNat 0) = true := by
      rw [bne, u32_beq _ _ (by omega) (by decide)]; simp; omega
    simp only [loopN, bind_assoc, u32_lit, u32_lt i' 32 (by omega) (by decide), hi'32, decide_true, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte, bind_ok _ _ _ _ _ _ (fl_bin_head_ok i' mem F (by simp only [slot]; omega) hsz),
      hhead, hne, bind_ok _ _ _ _ _ _ (load_at B.addr mem F (by omega) hsz), ht, fl_size_ok B.size (by omega),
      pure_bind, show 8 * (B.size / 8) = B.size by omega, bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2, u32_add]
    exact ⟨m2, B.addr, fr, rfl, Nat.le_add_right _ _, fun _ => rfl, Kept.of_same hoff hfr hsz hp hs, hg⟩

end TranslatedAllocator
