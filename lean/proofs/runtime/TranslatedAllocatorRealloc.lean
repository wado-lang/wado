import TranslatedAllocatorFree

/-!
# `builtin::realloc` on the translated allocator keeps its heap

`Builtin.realloc` over the translated `freelist_realloc`, run on memory whose
records `Heap` states, hands out a block or takes one back, and leaves the
bytes and written flags of every other block handed out as they were.
-/

namespace TranslatedAllocator

open Wado Translated

/-- The words a block in use keeps hold its payload's bytes. -/
theorem Untouched.byte {bs : List Blk} {mem mem' : Mem} (hu : Untouched bs (wd mem) (wd mem')) {b : Blk}
    (hb : b ∈ bs) (hbu : b.used = true) (ha : b.addr % 16 = 8) (j : Nat) (h1 : b.addr + 8 ≤ j)
    (h2 : j + 8 < b.addr + b.size) : mem'.bytes[j]! = mem.bytes[j]! :=
  byte_of_wd j (hu b hb hbu _ (by omega) (by omega) (by omega))

/-- The records read no word inside a block in use, past its header and short
of its footer. -/
theorem Core.congr_used {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {xs : List Nat} {W W' : Nat → Nat}
    (h : Core bs bins fr xs W)
    (hW : ∀ c, c % 4 = 0 → (∀ b ∈ bs, b.used = true → c < b.addr + 8 ∨ b.addr + b.size - 8 ≤ c) → W' c = W c) :
    Core bs bins fr xs W' := by
  -- A tag or a link of the block `C` lies outside every other block in use.
  have outside : ∀ C ∈ bs, ∀ c, C.addr ≤ c → c + 8 ≤ C.addr + C.size →
      (C.used = false ∨ c < C.addr + 8 ∨ C.addr + C.size - 8 ≤ c) →
      ∀ b ∈ bs, b.used = true → c < b.addr + 8 ∨ b.addr + b.size - 8 ≤ c := by
    intro C hC c h1 h2 hu b hb hbu
    rcases h.tiles.apart hC hb with rfl | hap | hap
    · rcases hu with hu | hu
      · rw [hu] at hbu; cases hbu
      · exact hu
    · exact .inl (by omega)
    · exact .inr (by omega)
  refine ⟨h.tiles, h.hfr32, fun b hb => ?_, fun k hk => ?_, h.nobin, h.nodup, h.binned, h.free⟩
  · have := h.align hb
    rw [hW _ (by omega) (outside b hb _ (by omega) (by omega) (.inr (.inl (by omega)))),
      hW _ (by omega) (outside b hb _ (by omega) (by omega) (.inr (.inr (by omega))))]
    exact h.tags b hb
  · refine (h.linked k hk).frame (hW _ (by simp only [slot]; omega) fun b hb _ => by
      have := h.align hb; simp only [slot]; omega) fun i hi => ?_
    obtain ⟨C, hC, hCa, hCu, -⟩ := h.binned k _ (nth_mem hi)
    have := h.align hC
    rw [← hCa]
    exact ⟨hW _ (by omega) (outside C hC _ (by omega) (by omega) (.inl hCu)),
      hW _ (by omega) (outside C hC _ (by omega) (by omega) (.inl hCu))⟩

/-- A write within a block handed out keeps the heap's records. -/
theorem Heap.touched {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem mem' : Mem} (h : Heap bs bins fr mem)
    {a w p m : Nat} (ht : Touched a w mem mem') (hpm : (p, m) ∈ mem.blocks) (h1 : p ≤ a) (h2 : a + w ≤ p + m) :
    Heap bs bins fr mem' := by
  obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht
  obtain ⟨B, hB, hBu, hBa, hBr⟩ := (h.live p m).mp hpm
  have hBal := h.core.align hB
  have hreq := h.req B hB hBu
  refine ⟨h.core.congr_used fun c hc hout => ?_, t4 ▸ h.hoff, t1 ▸ h.hfr, t1 ▸ h.hsz, t1 ▸ h.hpage,
    by rw [t2, t1]; exact h.hwsz, h.req, t3 ▸ h.live⟩
  have hc := hout B hB hBu
  simp only [wd]
  exact digits_congr 8 _ _ 4 fun i hi => by rw [(tj (c + i) (by omega)).1]

/-- A write of no bytes keeps the heap's records. -/
theorem Heap.untouched {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem mem' : Mem} (h : Heap bs bins fr mem)
    {a : Nat} (ht : Touched a 0 mem mem') : Heap bs bins fr mem' := by
  obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht
  refine ⟨h.core.congr_used fun c _ _ => ?_, t4 ▸ h.hoff, t1 ▸ h.hfr, t1 ▸ h.hsz, t1 ▸ h.hpage,
    by rw [t2, t1]; exact h.hwsz, h.req, t3 ▸ h.live⟩
  simp only [wd]
  exact digits_congr 8 _ _ 4 fun i _ => by rw [(tj (c + i) (by omega)).1]

/-- The records number at most one for each 32 bytes below the frontier. -/
theorem Heap.length {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} (h : Heap bs bins fr mem) :
    bs.length < 2 ^ 27 := by
  have := h.core.tiles.length
  have := h.core.hfr32
  omega

/-- A block handed out is not empty, and lies within memory, past address 0. -/
theorem Heap.block {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} (h : Heap bs bins fr mem)
    {p m : Nat} (hpm : (p, m) ∈ mem.blocks) : 0 < p ∧ 0 < m ∧ p + m ≤ mem.bytes.size ∧ p + m < 2 ^ 32 := by
  obtain ⟨B, hB, hBu, hBa, hBr⟩ := (h.live p m).mp hpm
  have hBal := h.core.align hB
  have hreq := h.req B hB hBu
  have hfr := h.hfr
  have h32 := h.core.hfr32
  omega

/-- Two blocks handed out at different addresses do not overlap. -/
theorem Heap.apart {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} (h : Heap bs bins fr mem)
    {p m q k : Nat} (hpm : (p, m) ∈ mem.blocks) (hqk : (q, k) ∈ mem.blocks) (hpq : p ≠ q) :
    p + m ≤ q ∨ q + k ≤ p := by
  obtain ⟨B, hB, hBu, hBa, hBr⟩ := (h.live p m).mp hpm
  obtain ⟨C, hC, hCu, hCa, hCr⟩ := (h.live q k).mp hqk
  have hreqB := h.req B hB hBu
  have hreqC := h.req C hC hCu
  rcases h.core.tiles.apart hB hC with rfl | hap | hap <;> omega

/-- The frontier lies past the bins' heads, so `freelist_realloc` sets up
nothing. -/
theorem Heap.set_up {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} (h : Heap bs bins fr mem) :
    ¬ UInt32.ofNat fr < 152 := by
  have h152 := h.core.tiles.le
  rw [UInt32.lt_iff_toNat_lt, UInt32.toNat_ofNat', Nat.mod_eq_of_lt h.core.hfr32]
  simp only [UInt32.reduceToNat]
  omega

theorem freelist_realloc_alloc {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F n : Nat)
    (h : Heap bs bins fr mem) (os al : Int32) (hn0 : 0 < n) (hn : n < 2 ^ 31) :
    «core:allocator/freelist_realloc» 0 os al (Int32.ofNat n) mem F =
      «core:allocator/fl_allocate» (Int32.ofNat n) mem F := by
  have hz : (Int32.ofNat n == 0) = false := by
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, i32_beq _ _ hn (by decide)]; simp; omega
  simp only [«core:allocator/freelist_realloc», global_get, bind, StateT.bind, ReaderT.bind,
    Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, h.hoff,
    WInt.ofInt, u32_ofInt, hz, bne_self_eq_false, h.set_up, decide_false, Bool.false_eq_true, ↓reduceIte]
  exact congrFun (congrFun (bind_pure («core:allocator/fl_allocate» (Int32.ofNat n))) mem) F

theorem freelist_realloc_free {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F p : Nat)
    (h : Heap bs bins fr mem) (os al : Int32) (hp : Int32.ofNat p ≠ 0) :
    «core:allocator/freelist_realloc» (Int32.ofNat p) os al 0 mem F =
      («core:allocator/fl_free» (Int32.ofNat p) >>= fun _ => pure 0) mem F := by
  simp only [«core:allocator/freelist_realloc», global_get, bind, StateT.bind, ReaderT.bind,
    Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, h.hoff,
    WInt.ofInt, u32_ofInt, h.set_up, decide_false, Bool.false_eq_true, ↓reduceIte, show ((0 : Int32) == 0) = true from rfl,
    show (Int32.ofNat p != 0) = true by simpa using hp]

theorem Tiles.mid_apart {pre post : List Blk} {B b : Blk} {a e : Nat} (h : Tiles (pre ++ B :: post) a e)
    (hb : b ∈ pre ++ post) : b.addr ≠ B.addr := by
  obtain ⟨m, h1, h2, h4, -, h3⟩ := Tiles.append.mp h
  subst h2
  rcases List.mem_append.mp hb with hb | hb
  · have := h1.bounds b hb
    omega
  · have := h3.bounds b hb
    omega

theorem lookup_of_mem {l : List (Nat × Nat)} {p m : Nat} (h : (p, m) ∈ l) :
    ∃ m', l.lookup p = some m' ∧ (p, m') ∈ l := by
  induction l with
  | nil => nomatch h
  | cons x l ih =>
    obtain ⟨q, v⟩ := x
    by_cases hq : p = q
    · subst hq
      exact ⟨v, by simp, by simp⟩
    · have hl : (p, m) ∈ l := by
        rcases List.mem_cons.mp h with e | e
        · exact absurd (Prod.mk.inj e).1 hq
        · exact e
      obtain ⟨m', h1, h2⟩ := ih hl
      exact ⟨m', by simp only [List.lookup_cons, show (p == q) = false by simpa using hq, h1],
        List.mem_cons_of_mem _ h2⟩

/-- The memory a module starts with, once the first `realloc` has set the
frontier to the heap's first block. -/
def started : Mem := { (default : Mem) with globals := [("core:allocator/heap_offset", 152)] }

theorem started_wd (c : Nat) : wd started c = 0 := by
  have h0 : ∀ i : Nat, started.bytes[i]! = 0 := fun i => by
    rw [show started.bytes = ByteArray.empty ++ ByteArray.mk (Array.replicate pageSize 0) from
      ByteArray.empty_append.symm, append_zeros_get!, getElem!_neg ByteArray.empty i (by simp)]
    rfl
  unfold wd
  simp only [h0]
  rfl

theorem started_size : started.bytes.size = 65536 :=
  Array.size_replicate (n := pageSize) (v := (0 : UInt8))

theorem started_heap : Heap [] (fun _ => []) 152 started where
  core := {
    tiles := rfl
    hfr32 := by decide
    tags := fun _ h => nomatch h
    linked := fun _ _ => ⟨by rw [started_wd]; rfl, fun _ hi => nomatch hi⟩
    nobin := fun _ _ => rfl
    nodup := fun _ => List.nodup_nil
    binned := fun _ _ h => nomatch h
    free := fun _ h => nomatch h }
  hoff := rfl
  hfr := by rw [started_size]; decide
  hsz := by rw [started_size]; decide
  hpage := by rw [started_size]
  hwsz := rfl
  req := nofun
  live := fun _ _ => by simp [started, show (default : Mem).blocks = [] from rfl]

theorem freelist_realloc_first (F : Nat) (old os al ns : Int32) :
    «core:allocator/freelist_realloc» old os al ns default F =
      «core:allocator/freelist_realloc» old os al ns started F := by
  simp only [«core:allocator/freelist_realloc», global_get, global_set, Builtin.heap_base, bind, StateT.bind,
    ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure,
    Except.pure, modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, started,
    show (default : Mem).globals = [] from rfl, List.lookup, «core:allocator/heap_offset», WInt.ofInt,
    show (UInt32.ofInt 152 < 152) = False by decide, show ((8 : UInt32) < 152) = True by decide,
    show ((0 : Int32) &&& 15 != 0) = false by decide, decide_true, decide_false, ↓reduceIte, Bool.false_eq_true,
    List.filter_nil, beq_self_eq_true, show WInt.toInt (152 : UInt32) = 152 from rfl]

/-- `realloc` from `mem0` does what it does from `mem`: `mem0` is `mem`, or a
fresh instance (`default`) and `mem` the heap its first `realloc` starts from
(`started`). -/
def ReallocsAs (mem0 mem : Mem) (F : Nat) : Prop :=
  ∀ old os al ns, Builtin.realloc «core:allocator/freelist_realloc» old os al ns mem0 F =
    Builtin.realloc «core:allocator/freelist_realloc» old os al ns mem F

/-- The first `realloc` from the memory a module starts with runs as from
`started`, whose records `started_heap` states. -/
theorem realloc_first (F : Nat) : ReallocsAs default started F := fun old os al ns => by
  simp only [Builtin.realloc, bind, StateT.bind, ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get,
    StateT.get, pure, ReaderT.pure, Except.pure]
  rw [freelist_realloc_first]
  rfl

/-- `realloc` from nothing to nothing changes nothing. -/
theorem realloc_null_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (h : Heap bs bins fr mem) (os al : Int32) :
    Builtin.realloc «core:allocator/freelist_realloc» 0 os al 0 mem F = .ok (0, mem) := by
  have hf : «core:allocator/freelist_realloc» 0 os al 0 mem F = .ok (0, mem) := by
    simp only [«core:allocator/freelist_realloc», global_get, bind, StateT.bind, ReaderT.bind,
      Except.bind, get, getThe, MonadStateOf.get, StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, h.hoff,
      WInt.ofInt, u32_ofInt, h.set_up, decide_false, Bool.false_eq_true, ↓reduceIte,
      show ((0 : Int32) == 0) = true from rfl, show ((0 : Int32) != 0) = false from rfl]
  simp only [Builtin.realloc, bind, StateT.bind, ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get,
    StateT.get, pure, StateT.pure, ReaderT.pure, Except.pure, show ((0 : Int32) == 0) = true from rfl, ↓reduceIte, hf,
    show ((0 : Int32) != 0) = false from rfl, Bool.false_eq_true]

/-- Every block handed out in `mem`, other than at `p`, keeps in `mem'` its
bytes and written flags. -/
def KeepsOthers (mem mem' : Mem) (p : Nat) : Prop :=
  ∀ q m, (q, m) ∈ mem.blocks → q ≠ p → ∀ j, q ≤ j → j < q + m →
    mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!

/-- `realloc` from nothing hands out `n` unwritten bytes at `p`, within memory
and apart from every block handed out, and keeps the heap's records and every
other block's contents. -/
theorem realloc_alloc_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F n : Nat)
    (h : Heap bs bins fr mem) (os al : Int32) (hn0 : 0 < n) (hn : n < 2 ^ 31) (hF : bs.length + 33 < F)
    (hroom : fr + wide n < 2 ^ 32) :
    ∃ mem' p bs' bins' fr', Builtin.realloc «core:allocator/freelist_realloc» 0 os al (Int32.ofNat n) mem F =
        .ok (Wado.cast (UInt32.ofNat p), mem') ∧ Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide n ∧
      mem'.blocks = (p, n) :: mem.blocks ∧ p + n ≤ mem'.bytes.size ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ p ∨ p + n ≤ q) ∧ (∀ j, p ≤ j → j < p + n → mem'.written[j]! = 0) ∧
      mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      KeepsOthers mem mem' p ∧ ((∃ b ∈ bs, b.used = false ∧ wide n ≤ b.size) → fr' = fr) := by
  obtain ⟨m1, a, fr', ha, hfr', hfit, hk, bs', bins', s', hs, hc, hnew, hiff, hapart, hun⟩ :=
    allocate_ok mem F n h.core h.hoff h.hfr h.hsz h.hpage hn0 hn hF hroom
  have hal := hc.align hnew
  simp only at hal
  have hw : n + 16 ≤ wide n := by simp only [wide]; omega
  have hfr32 := hc.hfr32
  rw [← freelist_realloc_alloc mem F n h os al hn0 hn] at ha
  have hblk : address (Wado.cast (UInt32.ofNat (a + 8)) : Int32) = a + 8 := by
    rw [address_cast_u32, UInt32.toNat_ofNat', Nat.mod_eq_of_lt (by omega)]
  have hns : address (Int32.ofNat n) = n := address_ofNat (by omega)
  have hn0' := ofNat_ne_zero hn0 (show n < 2 ^ 32 by omega)
  have hwsz := hk.hwsz h.hwsz
  obtain ⟨m2, hr, hb, hws, hbl, hg, hce, hwr, hw0⟩ :=
    Builtin.realloc_fresh _ os al (Int32.ofNat n) _ mem m1 F hn0' ha (by rw [hblk, hwsz]; have := hk.hfr; omega)
  rw [hblk, hns] at hbl hwr hw0
  have hwd : wd m2 = wd m1 := by funext c; simp only [wd, hb]
  have hkfr := hk.hfr
  refine ⟨m2, a + 8, bs', bins', fr', hr, ⟨hwd ▸ hc, hg ▸ hk.hoff, hb ▸ hk.hfr, hb ▸ hk.hsz, hb ▸ hk.hpage,
    hb ▸ hws ▸ hwsz, fun b hb' hbu => ?_, fun p m => ?_⟩, hfr', hbl ▸ hk.blocks ▸ rfl, by rw [hb]; omega,
    by rw [hb]; exact hk.size, fun q m hq => ?_, fun j h1 h2 => hw0 j h1 h2 (by omega) (by omega), hce ▸ hk.cells,
    fun g hg' => hg ▸ hk.globals g hg', fun q m hq hqp j hj1 hj2 => ?_, hfit⟩
  · rcases (hiff b).mp ⟨hb', hbu⟩ with ⟨hbo, hbu'⟩ | rfl
    · exact h.req b hbo hbu'
    · exact ⟨hn0, by simp only; omega⟩
  · rw [hbl, hk.blocks, List.mem_cons, h.live]
    constructor
    · rintro (e | ⟨b, hbo, hbu, hba, hbr⟩)
      · obtain ⟨rfl, rfl⟩ := Prod.mk.inj e
        exact ⟨_, hnew, rfl, rfl, rfl⟩
      · exact ⟨b, ((hiff b).mpr (.inl ⟨hbo, hbu⟩)).1, hbu, hba, hbr⟩
    · rintro ⟨b, hbo, hbu, hba, hbr⟩
      rcases (hiff b).mp ⟨hbo, hbu⟩ with ⟨hbo', _⟩ | rfl
      · exact .inr ⟨b, hbo', hbu, hba, hbr⟩
      · exact .inl (by simp only at hba hbr; rw [← hba, ← hbr])
  · obtain ⟨b, hbo, hbu, rfl, rfl⟩ := (h.live q m).mp hq
    have hreq := h.req b hbo hbu
    have hap := hapart b hbo hbu
    omega
  · obtain ⟨b, hbo, hbu, rfl, rfl⟩ := (h.live q m).mp hq
    have hreq := h.req b hbo hbu
    have hbal := h.core.align hbo
    have hap := hapart b hbo hbu
    constructor
    · rw [hb]
      exact Untouched.byte hun hbo hbu hbal.1 j hj1 (by omega)
    · rw [hwr j (by omega), hk.written j (by rw [h.hwsz]; have := h.hfr; omega)]

/-- `realloc` to size 0 takes back the block handed out at `p`, leaving its
bytes unwritten, and keeps the heap's records and every other block's
contents. -/
theorem realloc_free_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F p m : Nat)
    (h : Heap bs bins fr mem) (hpm : (p, m) ∈ mem.blocks) (os al : Int32) :
    ∃ mem' bs' bins', Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat p) os al 0 mem F =
        .ok (0, mem') ∧ Heap bs' bins' fr mem' ∧
      mem'.blocks = mem.blocks.filter (·.1 != p) ∧ mem'.bytes.size = mem.bytes.size ∧ mem'.cells = mem.cells ∧
      mem'.globals = mem.globals ∧ (∀ j, p ≤ j → j < p + m → mem'.written[j]! = 0) ∧
      KeepsOthers mem mem' p ∧ ∃ b ∈ bs', b.used = false ∧ wide m ≤ b.size := by
  obtain ⟨B, hB, hBu, hBa, hBr⟩ := (h.live p m).mp hpm
  obtain ⟨pre, post, rfl⟩ := List.append_of_mem hB
  have hBal := h.core.align hB
  have h32 := h.core.hfr32
  have hfr := h.hfr
  have hsz := h.hsz
  have hp : address (Int32.ofNat p) = p := address_ofNat (by omega)
  have hp0 := ofNat_ne_zero (show 0 < p by omega) (show p < 2 ^ 32 by omega)
  -- Every record at `p` names `B`, so the one `lookup` finds holds `m`.
  obtain ⟨m', hl, hm'⟩ := lookup_of_mem hpm
  obtain ⟨B', hB', -, hB'a, hB'r⟩ := (h.live p m').mp hm'
  have hB'B := h.core.tiles.inj B' hB' B hB (by omega)
  rw [hB'B, hBr] at hB'r
  subst hB'r
  obtain ⟨m1, hf, hsame, bs', bins', hc, hiff, hun, M, hM, hMu, hMs⟩ := free_ok mem F h.core hBu h.hoff hfr hsz
  rw [hBa] at hf
  have hf' : «core:allocator/freelist_realloc» (Int32.ofNat p) os al 0 mem F = .ok (0, m1) := by
    rw [freelist_realloc_free mem F p h os al hp0]
    simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hf, pure, StateT.pure, ReaderT.pure, Except.pure]
  obtain ⟨s1, s2, s3, s4, s5⟩ := hsame
  obtain ⟨m2, hr, hb, hws, hbl, hg, hce, hwr, hw0⟩ :=
    Builtin.realloc_free _ (Int32.ofNat p) os al 0 mem m1 F m hp0 (by rw [hp]; exact hl) hf'
  rw [hp] at hwr hbl hw0
  have hreqB := h.req _ hB hBu
  have hwd : wd m2 = wd m1 := by funext c; simp only [wd, hb]
  have hother : ∀ b ∈ pre ++ B :: post, b.addr + 8 ≠ p → b ∈ pre ++ post := fun b hb hne => by
    rcases List.mem_append.mp hb with hb | hb
    · exact List.mem_append_left _ hb
    · rcases List.mem_cons.mp hb with rfl | hb
      · exact absurd hBa hne
      · exact List.mem_append_right _ hb
  refine ⟨m2, bs', bins', hr, ⟨hwd ▸ hc, hg ▸ s4 ▸ h.hoff, hb ▸ s1 ▸ hfr, hb ▸ s1 ▸ hsz, hb ▸ s1 ▸ h.hpage,
    by rw [hws, s2, hb, s1]; exact h.hwsz, fun b hb' hbu => ?_, fun q n => ?_⟩, hbl ▸ s3 ▸ rfl, hb ▸ s1,
    hce ▸ s5, hg ▸ s4, fun j h1 h2 => hw0 j h1 h2 (by omega) (by rw [s2, h.hwsz]; omega),
    fun q n hq hqp j hj1 hj2 => ?_, M, hM, hMu, by simp only [wide]; omega⟩
  · exact h.req b (List.mem_append.mpr (by
      rcases List.mem_append.mp ((hiff b).mp ⟨hb', hbu⟩).1 with e | e
      · exact .inl e
      · exact .inr (List.mem_cons_of_mem _ e))) hbu
  · rw [hbl, s3, List.mem_filter, h.live]
    constructor
    · rintro ⟨⟨b, hbo, hbu, hba, hbr⟩, hne⟩
      have hne' : b.addr + 8 ≠ p := by simp only [bne_iff_ne, ne_eq] at hne; omega
      exact ⟨b, ((hiff b).mpr ⟨hother b hbo hne', hbu⟩).1, hbu, hba, hbr⟩
    · rintro ⟨b, hbo, hbu, hba, hbr⟩
      have hbo' := ((hiff b).mp ⟨hbo, hbu⟩).1
      have hne := h.core.tiles.mid_apart hbo'
      refine ⟨⟨b, ?_, hbu, hba, hbr⟩, by simp only [bne_iff_ne, ne_eq]; omega⟩
      rcases List.mem_append.mp hbo' with e | e
      · exact List.mem_append_left _ e
      · exact List.mem_append_right _ (List.mem_cons_of_mem _ e)
  · obtain ⟨b, hbo, hbu, rfl, rfl⟩ := (h.live q n).mp hq
    have hreq := h.req b hbo hbu
    have hbal := h.core.align hbo
    have hbo' := hother b hbo hqp
    have hne := h.core.tiles.mid_apart hbo'
    have hap := (h.core.tiles.apart hbo hB).resolve_left (fun e => hne (e ▸ rfl))
    constructor
    · rw [hb]
      exact Untouched.byte hun hbo' hbu hbal.1 j hj1 (by omega)
    · rw [hwr j (by omega), s2]

/-- The heap's records read no cell. -/
theorem heap_recell {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} (h : Heap bs bins fr mem)
    (c : Array Int) : Heap bs bins fr { mem with cells := c } :=
  ⟨h.core, h.hoff, h.hfr, h.hsz, h.hpage, h.hwsz, h.req, h.live⟩

/-- The frontier is the one `heap_offset` holds. -/
theorem Heap.fr_eq {bs bs' : List Blk} {bins bins' : Nat → List Nat} {fr fr' : Nat} {mem : Mem}
    (h : Heap bs bins fr mem) (h' : Heap bs' bins' fr' mem) : fr = fr' := by
  have := Option.some.inj (h.hoff.symm.trans h'.hoff)
  omega

/-- The heap holds a free block of at least `wide n` bytes, so `realloc` of
`n` bytes leaves the frontier where it is. -/
def Spare (n : Nat) (mem : Mem) : Prop :=
  ∃ bs bins fr, Heap bs bins fr mem ∧ ∃ b ∈ bs, b.used = false ∧ wide n ≤ b.size

theorem Spare.recell {n : Nat} {mem : Mem} (h : Spare n mem) (c : Array Int) : Spare n { mem with cells := c } :=
  let ⟨bs, bins, fr, hh, hb⟩ := h
  ⟨bs, bins, fr, heap_recell hh c, hb⟩

end TranslatedAllocator
