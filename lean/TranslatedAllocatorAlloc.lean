import TranslatedAllocatorRun

/-!
# The translated allocator hands out a block

`fl_allocate`, run on a heap the records hold, hands out a block at least as
big as asked for: from a bin, or from the frontier, growing memory where the
frontier passes its end.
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
  have ha : address (Int32.ofNat p) = p := Nat.mod_eq_of_lt (by omega)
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

end TranslatedAllocator
