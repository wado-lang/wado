import TranslatedAllocatorRealloc
import TranslatedInflateCopy
import TranslatedStep

/-!
# Byte lists and `core:linear`'s arrays

What a translated byte list holds, and what `core:linear`'s arrays do on the
heap: hand out a block filled with one word, read an element, view the array,
and give the block back.
-/

open Wado Translated TranslatedAllocator TranslatedInflateCopy

namespace TranslatedLinear

abbrev Bytes := «core:prelude/list.wado/List<u8>»
abbrev Lin := «core:linear/LinearArray<u8>»

/-- The linear array of `n` bytes at `p`. -/
abbrev linAt (p n : Nat) : Lin :=
  { block := { ptr := Int32.ofNat p, bytes := Int32.ofNat n }, len := Int32.ofNat n }

/-- A translated byte list or string, by its `repr` and `used`, holds the
bytes `d`. -/
structure HoldsBytes (repr : Array UInt8) (used : Int32) (d : ByteArray) : Prop where
  hu : used = Int32.ofNat d.size
  hsz : d.size ≤ repr.size
  hd : ∀ k < d.size, repr[k]! = d[k]!

/-- `input` holds `data`, fewer than `2^30` bytes. -/
structure Rep (input : Bytes) (data : ByteArray) : Prop extends HoldsBytes input.repr input.used data where
  h30 : data.size < 2 ^ 30

/-- The slice `as_byte_slice` makes of a list. -/
def byteSlice (input : Bytes) : «core:prelude/slice.wado/Slice<u8>» :=
  { repr := input.repr, start := 0, «end» := input.used }

theorem input_slice (input : Bytes) :
    «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»
      input = pure (byteSlice input) := rfl

theorem byteSlice_len {input : Bytes} {data : ByteArray} (hr : Rep input data) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len» (byteSlice input) =
      pure (Int32.ofNat data.size) := by
  rw [byteSlice, hr.hu]
  exact TranslatedStep.slice_len _ 0 _ (Nat.zero_le _) (by have := hr.h30; omega)

/-! ## Blocks -/

/-- An array's block: one handed out, or none, at address 0 with 0 bytes. -/
def Owns (mem : Mem) (P B : Nat) : Prop := (P, B) ∈ mem.blocks ∨ (P = 0 ∧ B = 0)

theorem Owns.bound {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} {P B : Nat}
    (h : Heap bs bins fr mem) (ho : Owns mem P B) : P + B ≤ mem.bytes.size ∧ P + B < 2 ^ 32 := by
  have := h.hsz
  rcases ho with ho | ⟨rfl, rfl⟩
  · have := h.block ho; omega
  · have := h.hfr; have := h.core.tiles.le; omega

/-- What a block holds survives where the block's bytes do. -/
theorem Holds.kept {Q n P B : Nat} {d : ByteArray} {mem mem' : Mem} (h : Holds Q d 0 n mem)
    (hsz : Q + n ≤ mem'.bytes.size) (hP : P ≤ Q) (hB : Q + n ≤ P + B) (hown : Owns mem P B)
    (hko : (P, B) ∈ mem.blocks → ∀ j, P ≤ j → j < P + B →
      mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!) : Holds Q d 0 n mem' := by
  obtain ⟨-, g2, g3⟩ := h
  refine ⟨hsz, g2, fun j hj1 hj2 => ?_⟩
  rcases hown with hPB | ⟨rfl, rfl⟩
  · have hj := hko hPB (Q + j) (by omega) (by omega)
    rw [hj.1, hj.2]
    exact g3 j hj1 hj2
  · omega

/-- Dropping a block the heap owns, or the null one, keeps `Heap` and every
other block. -/
theorem drop_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F P B : Nat)
    (h : Heap bs bins fr mem) (ho : Owns mem P B) :
    ∃ mem' bs' bins', «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P, bytes := Int32.ofNat B } mem F = .ok ((), mem') ∧ Heap bs' bins' fr mem' ∧
      (∀ x ∈ mem.blocks, x.1 ≠ P → x ∈ mem'.blocks) ∧ ∀ x ∈ mem'.blocks, x ∈ mem.blocks ∧ x.1 ≠ P := by
  simp only [«core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop», «core:linear/ALIGN», pure_bind]
  rcases ho with hb | ⟨rfl, rfl⟩
  · obtain ⟨mem', bs', bins', hr, hh, hbl, -⟩ := realloc_free_ok mem F P B h hb (Int32.ofNat B) 16
    refine ⟨mem', bs', bins', ?_, hh, fun x hx hxP => ?_, fun x hx => ?_⟩
    · simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hr, pure, StateT.pure, ReaderT.pure, Except.pure]
    · rw [hbl, List.mem_filter]
      exact ⟨hx, by simpa using hxP⟩
    · rw [hbl, List.mem_filter] at hx
      exact ⟨hx.1, by simpa using hx.2⟩
  · refine ⟨mem, bs, bins, ?_, h, fun x hx _ => hx, fun x hx => ⟨hx, Nat.pos_iff_ne_zero.mp (h.block hx).1⟩⟩
    simp only [bind, StateT.bind, ReaderT.bind, Except.bind, show Int32.ofNat 0 = 0 from rfl,
      realloc_null_ok mem F h, pure, StateT.pure, ReaderT.pure, Except.pure]

/-- Dropping the null block leaves memory as it was. -/
theorem drop_null {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (h : Heap bs bins fr mem) :
    «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
      { ptr := Int32.ofNat 0, bytes := Int32.ofNat 0 } mem F = .ok ((), mem) := by
  simp only [«core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop», «core:linear/ALIGN», bind,
    StateT.bind, ReaderT.bind, Except.bind, show Int32.ofNat 0 = 0 from rfl, realloc_null_ok mem F h, pure,
    StateT.pure, ReaderT.pure, Except.pure]

/-- What a drop as `drop_ok` runs it leaves of memory: its size, its cells and
every other block's bytes. -/
theorem drop_keeps {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem mem' : Mem} {F P B : Nat}
    (h : Heap bs bins fr mem) (ho : Owns mem P B)
    (hd : «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
      { ptr := Int32.ofNat P, bytes := Int32.ofNat B } mem F = .ok ((), mem')) :
    mem'.bytes.size = mem.bytes.size ∧ mem'.cells = mem.cells ∧ KeepsOthers mem mem' P := by
  simp only [«core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop», «core:linear/ALIGN», pure_bind]
    at hd
  rcases ho with hb | ⟨rfl, rfl⟩
  · obtain ⟨m1, -, -, hr, -, -, hsz, hc, -, -, hk, -⟩ := realloc_free_ok mem F P B h hb (Int32.ofNat B) 16
    simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hr, pure, StateT.pure, ReaderT.pure, Except.pure,
      Except.ok.injEq, Prod.mk.injEq, true_and] at hd
    subst hd
    exact ⟨hsz, hc, hk⟩
  · simp only [bind, StateT.bind, ReaderT.bind, Except.bind, show Int32.ofNat 0 = 0 from rfl,
      realloc_null_ok mem F h, pure, StateT.pure, ReaderT.pure, Except.pure, Except.ok.injEq, Prod.mk.injEq,
      true_and] at hd
    subst hd
    exact ⟨rfl, rfl, fun _ _ _ _ _ _ _ => ⟨rfl, rfl⟩⟩


/-! ## Reading an element -/

theorem input_at_returns (data : ByteArray) (input : Lin) (P k F : Nat)
    (hp : input.block.ptr = Int32.ofNat P) (hk : k < data.size) :
    Returns F («core:linear/core:linear/LinearArray<u8>::at$unchecked» input (Int32.ofNat k)) data[k]!
      (Holds P data 0 data.size) := by
  simp only [«core:linear/core:linear/LinearArray<u8>::at$unchecked», hp, Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, i32_mul, Nat.mul_one, pure_bind]
  exact load_u8_returns P k data 0 data.size F (Nat.zero_le _) hk

theorem at_ok (lowered : «core:linear/LinearArray<u8>») (P : Nat) (data : ByteArray) (k F : Nat)
    (hp : lowered.block.ptr = Int32.ofNat P) (hlen : lowered.len = Int32.ofNat data.size)
    (hs : data.size < 2 ^ 31) (hk : k < data.size) :
    Returns F («core:linear/core:linear/LinearArray<u8>::at» lowered (Int32.ofNat k)) data[k]!
      (Holds P data 0 data.size) := by
  simp only [«core:linear/core:linear/LinearArray<u8>::at», «core:linear/core:linear/LinearArray<u8>::len», hlen]
  wado_step
  exact input_at_returns data lowered P k F hp hk

theorem at_returns (t : «core:linear/LinearArray<i32>») (Q k v F : Nat) (f : Nat → Option Nat)
    (hp : t.block.ptr = Int32.ofNat Q) (hk : f k = some v) :
    Returns F («core:linear/core:linear/LinearArray<i32>::at$unchecked» t (Int32.ofNat k)) (Int32.ofNat v)
      (Words Q f) := by
  simp only [«core:linear/core:linear/LinearArray<i32>::at$unchecked», hp, Builtin.size_of,
    show Bits.width Int32 = 4 from rfl, i32_mul, i32_add, pure_bind, Nat.mul_comm k 4]
  exact load_word_returns Q k v F f hk

/-! ## Viewing an array -/

/-- The view of `a`, which borrows its block. -/
def viewOf (a : Lin) : «core:linear/ListView<u8>» := { ptr := a.block.ptr, len := a.len, owned_bytes := 0 }

/-- `lowered` lends the array's view, and leaves memory alone. -/
theorem lowered_eq (a : Lin) (mem : Mem) (F : Nat) :
    «core:linear/core:linear/LinearArray<u8>^core:linear/ListArg<u8>::lowered» a mem F =
      .ok (⟨viewOf a, viewOf a⟩, mem) := rfl

/-- What `lowered` leaves for the end of the lend frees nothing. -/
theorem finish_eq (a : Lin) (mem : Mem) (F : Nat) :
    «core:linear/core:linear/LinearArray<u8>^core:linear/ListArg<u8>::lowered$finish» ⟨viewOf a, viewOf a⟩ mem F =
      .ok ((), mem) := rfl

/-! ## `LinearArray<i32>::filled`

`filled` hands out a block of words, stores the first, and fills the rest by
copying the bytes it has written past themselves, doubling each pass. -/

set_option linter.unusedVariables false in
/-- A pass of `filled`'s loop: the bytes written so far copied past
themselves. -/
def fillBody (ptr total written : Int32) : M (Step Int32) := do
  let mut written := written
  if (!(decide (written < total))) then
    return .done 0 (written)
  let more : Int32 := (← «core:prelude/numeric.wado/i32::min» written (total - written))
  let _ := (← (Wado.Builtin.memory_copy (ptr + written) ptr more))
  written := (written + more)
  return .next (written)

theorem filled_eq (len value : Int32) :
    «core:linear/core:linear/LinearArray<i32>::filled$unchecked» len value = (do
      let array ← «core:linear/core:linear/LinearArray<i32>::unwritten$unchecked» len
      if len == 0 then return array
      let ((), array) ← «core:linear/core:linear/LinearArray<i32>::set$unchecked» array 0 value
      let written ← Builtin.size_of (α := Int32)
      let _ ← Wado.loop written (fillBody array.block.ptr array.block.bytes)
      return array) := by
  rfl

/-- The `x` bytes from `Q` hold the word `V` over and over, least significant
byte first, and are written. -/
def Repeats (Q x V : Nat) (mem : Mem) : Prop :=
  ∀ j, j < x → mem.bytes[Q + j]! = UInt8.ofNat (V / 256 ^ (j % 4)) ∧ mem.written[Q + j]! = 1

/-- `filled`'s loop over a block of `T` bytes at `Q`, whose first word is `V`,
writes only within it and leaves `V` in every word of it. -/
theorem fill_loop (Q T V : Nat) (m1 : Mem) (F : Nat) (hQ : Q + T ≤ m1.bytes.size)
    (hw : m1.written.size = m1.bytes.size) (hQ32 : Q + T < 2 ^ 32) (hT : T < 2 ^ 31) (h4 : 4 ≤ T)
    (hT4 : T % 4 = 0) (hF : T < F) (hr : Repeats Q 4 V m1) :
    Reaches F (Wado.loop (Int32.ofNat 4) (fillBody (Int32.ofNat Q) (Int32.ofNat T))) (fun m => m = m1)
      (fun _ m => Touched Q T m1 m ∧ Repeats Q T V m) := by
  refine (loop_measure _ (fun n w m => ∃ x, w = Int32.ofNat x ∧ 4 ≤ x ∧ x ≤ T ∧ x % 4 = 0 ∧ n = T - x ∧
      Touched Q T m1 m ∧ Repeats Q x V m)
    (fun _ m => Touched Q T m1 m ∧ Repeats Q T V m) F ?_ (T - 4) _ (by omega)).mono
    (fun m h => ⟨4, rfl, Nat.le_refl _, h4, rfl, rfl, h ▸ Touched.refl Q T m1, h ▸ hr⟩) (fun _ _ h => h)
  intro n w m ⟨x, hwx, hx4, hxT, hx0, hn, ht, hrx⟩
  subst hwx hn
  have hsz := ht.1
  have hwsz := ht.2.1
  by_cases hx : x < T
  · have hmin : («core:prelude/numeric.wado/i32::min» (Int32.ofNat x) (Int32.ofNat T - Int32.ofNat x) : M Int32) =
        pure (Int32.ofNat (min x (T - x))) := by
      simp only [«core:prelude/numeric.wado/i32::min», Builtin.select, i32_sub T x (by omega),
        i32_lt x (T - x) (by omega) (by omega)]
      by_cases h : x < T - x
      · simp only [h, decide_true, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h)]
      · simp only [h, decide_false, Bool.false_eq_true, ↓reduceIte, Nat.min_eq_right (Nat.le_of_not_lt h)]
    have hQx := address_ofNat (show Q + x < 2 ^ 32 by omega)
    have hQa := address_ofNat (show Q < 2 ^ 32 by omega)
    have hma := address_ofNat (show min x (T - x) < 2 ^ 32 by omega)
    obtain ⟨m2, hc, hb2, hw2, hbl2, hg2, hce2, hj⟩ := Builtin.memory_copy_ok (Int32.ofNat (Q + x)) (Int32.ofNat Q)
      (Int32.ofNat (min x (T - x))) m F (by rw [hQx, hma]; omega) (by rw [hQa, hma]; omega)
      (by rw [hQx, hma]; omega) (.inr (by rw [hQa, hma]; omega))
    rw [hQx, hQa, hma] at hj
    refine ⟨.next (Int32.ofNat (x + min x (T - x))), m2, ?_, T - (x + min x (T - x)), by omega,
      x + min x (T - x), rfl, by omega, by omega, by omega, rfl,
      Touched.trans ht ⟨hb2, hw2, hbl2, hg2, hce2, fun j hn => ?_⟩, fun j hj' => ?_⟩
    · simp only [fillBody, i32_lt x T (by omega) (by omega), hx, decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte, hmin, pure_bind, i32_add]
      rw [bind_ok _ _ _ _ _ _ hc]
      rfl
    · have := hj j
      simp only [show ¬ (Q + x ≤ j ∧ j < Q + x + min x (T - x)) by omega, ↓reduceIte] at this
      exact this
    · have := hj (Q + j)
      by_cases hjx : j < x
      · simp only [show ¬ (Q + x ≤ Q + j ∧ Q + j < Q + x + min x (T - x)) by omega, ↓reduceIte] at this
        rw [this.1, this.2]
        exact hrx j hjx
      · simp only [show Q + x ≤ Q + j ∧ Q + j < Q + x + min x (T - x) by omega, and_self, ↓reduceIte,
          show Q + (Q + j - (Q + x)) = Q + (j - x) by omega] at this
        rw [this.1, this.2, show j % 4 = (j - x) % 4 by omega]
        exact hrx (j - x) (by omega)
  · refine ⟨.done 0 (Int32.ofNat x), m, ?_, ht, show T = x by omega ▸ hrx⟩
    simp only [fillBody, i32_lt x T (by omega) (by omega), hx, decide_false, Bool.not_false, ↓reduceIte]
    rfl

/-- The block of `n` words `filled` hands out at `Q`. -/
abbrev filledAt (Q n : Nat) : «core:linear/LinearArray<i32>» :=
  { block := { ptr := Int32.ofNat Q, bytes := Int32.ofNat (n * 4) }, len := Int32.ofNat n }

/-- `filled` of `n` words of `v` hands out a block of `n * 4` bytes, apart from
every other block, holding `v` in every word, and keeps the heap's records and
every other block's contents. Where a free block fits it, the frontier stays. -/
theorem filled_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F n : Nat) (v : Int32)
    (h : Heap bs bins fr mem) (hn0 : 0 < n) (hn : n < 2 ^ 29) (hF : bs.length + 33 < F) (hF2 : n * 4 < F)
    (hroom : fr + wide (n * 4) < 2 ^ 32) :
    ∃ mem' Q bs' bins' fr', «core:linear/core:linear/LinearArray<i32>::filled» (Int32.ofNat n) v mem F =
        .ok (filledAt Q n, mem') ∧ Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide (n * 4) ∧
      mem'.blocks = (Q, n * 4) :: mem.blocks ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ Q ∨ Q + n * 4 ≤ q) ∧ mem'.cells = mem.cells ∧
      (∀ g, g ≠ "core:allocator/heap_offset" → mem'.globals.lookup g = mem.globals.lookup g) ∧
      KeepsOthers mem mem' Q ∧ Repeats Q (n * 4) (Bits.toNat v) mem' ∧
      ((∃ b ∈ bs, b.used = false ∧ wide (n * 4) ≤ b.size) → fr' = fr) := by
  obtain ⟨m1, Q, bs1, bins1, fr1, hr, h1, hfr1, hbl, hQ, hsz1, hap, -, hce, hgl, hko, hfit⟩ :=
    realloc_alloc_ok mem F (n * 4) h 0 16 (by omega) (by omega) hF hroom
  rw [cast_u32_i32] at hr
  have h1sz := h1.hsz
  have h1w := h1.hwsz
  have hQ32 : Q + n * 4 < 2 ^ 32 := (h1.block (hbl ▸ List.mem_cons_self ..)).2.2.2
  have hQa := address_ofNat (show Q < 2 ^ 32 by omega)
  have hun : («core:linear/core:linear/LinearArray<i32>::unwritten$unchecked» (Int32.ofNat n) : M _) mem F =
      .ok (filledAt Q n, m1) := by
    simp only [«core:linear/core:linear/LinearArray<i32>::unwritten$unchecked», Builtin.size_of, «core:linear/ALIGN»,
      pure_bind, i32_lit, show Bits.width Int32 = 4 from rfl, i32_mul, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    have hr' : Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0) (Int32.ofNat 16)
        (Int32.ofNat (n * 4)) mem F = .ok (Int32.ofNat Q, m1) := hr
    rw [bind_ok _ _ _ _ _ _ hr']
    rfl
  obtain ⟨m2, hs, s1, s2, s3, s4, s5, sj⟩ := Builtin.store_ok (Int32.ofNat Q + Int32.ofNat 0 * Int32.ofNat 4)
    v m1 F (by rw [i32_mul, i32_add, Nat.zero_mul, Nat.add_zero, hQa]; show Q + 4 ≤ _; omega)
    (by rw [i32_mul, i32_add, Nat.zero_mul, Nat.add_zero, hQa]; show Q + 4 ≤ _; omega)
  rw [i32_mul, i32_add, Nat.zero_mul, Nat.add_zero, hQa] at sj
  have ht2 : Touched Q (n * 4) m1 m2 := ⟨s1, s2, s3, s4, s5, fun j hn => by
    have := sj j
    simp only [show ¬ (Q ≤ j ∧ j < Q + Bits.width Int32) by show ¬ (Q ≤ j ∧ j < Q + 4); omega, ↓reduceIte] at this
    exact this⟩
  have hr2 : Repeats Q 4 (Bits.toNat v) m2 := fun j hj => by
    have := sj (Q + j)
    simp only [show Q ≤ Q + j ∧ Q + j < Q + Bits.width Int32 by show Q ≤ Q + j ∧ Q + j < Q + 4; omega, and_self,
      ↓reduceIte, Nat.add_sub_cancel_left] at this
    rw [Nat.mod_eq_of_lt hj]
    exact this
  obtain ⟨a, m3, hl, ht3, hr3⟩ := fill_loop Q (n * 4) (Bits.toNat v) m2 F (by omega) (by omega) hQ32 (by omega)
    (by omega) (by omega) hF2 hr2 m2 rfl
  have ht := Touched.trans ht2 ht3
  refine ⟨m3, Q, bs1, bins1, fr1, ?_, h1.touched ht (hbl ▸ List.mem_cons_self ..) (Nat.le_refl Q) (Nat.le_refl _),
    hfr1, ht.2.2.1 ▸ hbl, by have := ht.1; omega, hap, ht.2.2.2.2.1 ▸ hce, fun g hg => ht.2.2.2.1 ▸ hgl g hg,
    fun q m hq hqQ j hj1 hj2 => ?_, hr3, hfit⟩
  · have hdiv : (WDiv.div (Int32.ofNat 2147483647) (Int32.ofNat 4) : M Int32) = pure (Int32.ofNat 536870911) := rfl
    simp only [«core:linear/core:linear/LinearArray<i32>::filled», Builtin.size_of, show Bits.width Int32 = 4 from rfl,
      i32_lit, hdiv, pure_bind, i32_le 0 n (by decide) (by omega), i32_le n 536870911 (by omega) (by decide),
      Nat.zero_le, show n ≤ 536870911 by omega, decide_true,
      Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, filled_eq]
    rw [bind_ok _ _ _ _ _ _ hun]
    simp only [i32_beq n 0 (by omega) (by decide), show n ≠ 0 by omega, decide_false, Bool.false_eq_true,
      ↓reduceIte]
    have hs' : Builtin.store (Int32.ofNat Q + Int32.ofNat 0 * Int32.ofNat 4) v m1 F = .ok ((), m2) := hs
    rw [bind_ok _ _ _ _ _ _ (show «core:linear/core:linear/LinearArray<i32>::set$unchecked» (filledAt Q n)
      (Int32.ofNat 0) v m1 F = .ok (((), filledAt Q n), m2) by
        simp only [«core:linear/core:linear/LinearArray<i32>::set$unchecked», Builtin.size_of, filledAt, pure_bind,
          show Bits.width Int32 = 4 from rfl]
        rw [bind_ok _ _ _ _ _ _ hs']
        rfl)]
    simp only [filledAt]
    rw [bind_ok _ _ _ _ _ _ hl]
    rfl
  · have hq' := hap q m hq
    rw [(ht.2.2.2.2.2 j (by omega)).1, (ht.2.2.2.2.2 j (by omega)).2]
    exact hko q m hq hqQ j hj1 hj2


/-! ## Writes -/

/-- `write_bytes` of `len` bytes of a view from `start`, to `at` in an array
of `n` bytes at `P`, within both: the view's bytes copied to memory. -/
theorem write_bytes_eq (lin : Lin) (P n : Nat) (hp : lin.block.ptr = Int32.ofNat P) (hl : lin.len = Int32.ofNat n)
    (r : Array UInt8) (a b «at» start len : Nat) (hab : a ≤ b) (hb : b < 2 ^ 31) (hs : start + len ≤ b - a)
    (ha : «at» + len ≤ n) (hn : n < 2 ^ 31) :
    «core:linear/core:linear/LinearArray<u8>::write_bytes» lin (Int32.ofNat «at»)
        { repr := r, start := Int32.ofNat a, «end» := Int32.ofNat b } (Int32.ofNat start) (Int32.ofNat len) =
      («core:rt/gc_array_to_memory» r (Int32.ofNat (a + start)) (Int32.ofNat (P + «at»)) (Int32.ofNat len) >>=
        fun _ => pure ((), lin)) := by
  simp (disch := omega) only [«core:linear/core:linear/LinearArray<u8>::write_bytes»,
    «core:linear/core:linear/LinearArray<u8>::write_bytes$unchecked»,
    «core:linear/core:linear/LinearArray<u8>::len», TranslatedStep.slice_len,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start», hp, hl, i32_add, i32_sub,
    show (0 : Int32) = Int32.ofNat 0 from rfl, i32_le, Nat.zero_le, decide_true, Bool.true_and,
    Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, bind_assoc, show len ≤ b - a - start by omega,
    show «at» ≤ n - len by omega]

/-- `write_bytes` of a view's `d.size` bytes from `start`, which hold `d`, to
`at` in an array of `n` bytes at `P`: `d` copied there. -/
theorem write_bytes_runs (lin : Lin) (P n : Nat) (hp : lin.block.ptr = Int32.ofNat P)
    (hl : lin.len = Int32.ofNat n) (r : Array UInt8) (a b «at» start : Nat) (d : ByteArray) (F : Nat) (mem0 : Mem)
    (hd : ∀ k, k < d.size → r[a + start + k]! = d[k]!) (hab : a ≤ b) (hb : b < 2 ^ 30)
    (hs : start + d.size ≤ b - a) (hr : b ≤ r.size) (ha : «at» + d.size ≤ n) (hn : n < 2 ^ 31)
    (hP : P + «at» + d.size < 2 ^ 32) (hF : d.size < F) :
    Runs F («core:linear/core:linear/LinearArray<u8>::write_bytes» lin (Int32.ofNat «at»)
        { repr := r, start := Int32.ofNat a, «end» := Int32.ofNat b } (Int32.ofNat start) (Int32.ofNat d.size))
      ((), lin) (Copied (P + «at») d 0 d.size mem0) (Copied (P + «at») d d.size d.size mem0) := by
  rw [write_bytes_eq lin P n hp hl r a b «at» start d.size hab (by omega) hs ha hn]
  exact Runs.bind (to_memory_runs r d (a + start) (P + «at») F mem0 hd (by omega) (by omega) hP hF)
    (Runs.pure _ _ _)

/-- `unwritten` of `n` bytes hands out a block `realloc` allocates, as
`realloc_alloc_ok` says. -/
theorem unwritten_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F n : Nat)
    (h : Heap bs bins fr mem) (hn0 : 0 < n) (hn : n < 2 ^ 31) (hF : bs.length + 33 < F)
    (hroom : fr + wide n < 2 ^ 32) :
    ∃ mem' p bs' bins' fr', «core:linear/core:linear/LinearArray<u8>::unwritten» (Int32.ofNat n) mem F =
        .ok (linAt p n, mem') ∧ Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide n ∧
      mem'.blocks = (p, n) :: mem.blocks ∧ p + n ≤ mem'.bytes.size ∧ p + n < 2 ^ 32 ∧
      mem.bytes.size ≤ mem'.bytes.size ∧ (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ p ∨ p + n ≤ q) ∧
      mem'.cells = mem.cells ∧ KeepsOthers mem mem' p := by
  obtain ⟨mem', p, bs', bins', fr', hR, hH, hfr, hbl, hpb, hsz, hap, -, hc, -, hk, -⟩ :=
    realloc_alloc_ok mem F n h (Int32.ofNat 0) (Int32.ofNat 16) hn0 hn hF hroom
  have hb := hH.block (show (p, n) ∈ mem'.blocks by rw [hbl]; exact List.mem_cons_self)
  have hdiv : (WDiv.div (Int32.ofNat 2147483647) (Int32.ofNat 1) : M Int32) = pure (Int32.ofNat 2147483647) := rfl
  refine ⟨mem', p, bs', bins', fr', ?_, hH, hfr, hbl, hpb, hb.2.2.2, hsz, hap, hc, hk⟩
  simp (disch := omega) only [«core:linear/core:linear/LinearArray<u8>::unwritten», hdiv,
    «core:linear/core:linear/LinearArray<u8>::unwritten$unchecked», «core:linear/ALIGN», Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, i32_lit, i32_le, i32_mul, Nat.zero_le, Nat.mul_one, decide_true,
    Bool.true_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, show n ≤ 2147483647 by omega]
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl] at hR
  simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hR, cast_u32_i32, pure, StateT.pure, ReaderT.pure,
    Except.pure]

/-- An empty array holds no block, so making one leaves memory as it was. -/
theorem empty_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (h : Heap bs bins fr mem) :
    «core:linear/core:linear/LinearArray<u8>::filled» 0 0 mem F = .ok (linAt 0 0, mem) := by
  have hr := realloc_null_ok mem F h 0 16
  simp only [«core:linear/core:linear/LinearArray<u8>::filled», «core:linear/core:linear/LinearArray<u8>::filled$unchecked»,
    «core:linear/core:linear/LinearArray<u8>::unwritten$unchecked», «core:linear/ALIGN», Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, pure_bind]
  simp [bind, StateT.bind, ReaderT.bind, Except.bind, hr, pure, StateT.pure, ReaderT.pure, Except.pure, WDiv.div]

end TranslatedLinear
