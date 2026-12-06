import TranslatedInflateTable

/-!
# A copy of `inflate_table`'s translated loop body runs the model

Each pass of `passBody` takes its locals and the table in linear memory as
`TranslatedInflateTable.step` takes the model's.
-/

open Wado Translated TranslatedInflateTable

namespace TranslatedInflateTableRun

abbrev L16 := «core:prelude/list.wado/List<u16>»

/-! ## Lists of `u16` -/

theorem get_yields (r : Array UInt16) (n : Nat) (hr : r.size = n) (hn : n < 2 ^ 31) (i F : Nat)
    (hi : i < n) (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        { repr := r, used := Int32.ofNat n } (Int32.ofNat i))
      r[i]! H := by
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u16>::len», i32_lit, i32_lt, i32_le,
    Nat.zero_le, hi, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos r i (by omega), getElem!_pos r i (by omega)]
  exact Yields.pure _ _ _

theorem set_yields (r : Array UInt16) (n : Nat) (hr : r.size = n) (hn : n < 2 ^ 31) (i F : Nat)
    (hi : i < n) (v : UInt16) (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
        { repr := r, used := Int32.ofNat n } (Int32.ofNat i) v)
      ((), ({ repr := r.set! i v, used := Int32.ofNat n } : L16)) H := by
  simp (disch := omega) only [«core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    «core:prelude/array.wado/Array<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    i32_lit, i32_lt, i32_le, Nat.zero_le, hi, decide_true, Bool.and_true, Builtin.array_set,
    Int32.toInt_ofNat_of_lt, Int.toNat_natCast, hr, and_true, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte, pure_bind, show ∀ x : UInt16, Slot.write x = x from fun _ => rfl]
  exact Yields.pure _ _ _

/-! ## Entries -/

theorem cast_u32_i32 (n : Nat) (h : n < 2 ^ 31) : (Wado.cast (UInt32.ofNat n) : Int32) = Int32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.toNat_ofNat', Int32.ofInt_eq_ofNat]
  rw [Nat.mod_eq_of_lt (by omega)]

theorem i32_shl (n k : Nat) (hk : k < 32) :
    Int32.ofNat n <<< Int32.ofNat k = Int32.ofNat (n * 2 ^ k) := by
  apply Int32.toBitVec_inj.mp
  have hs : (Int32.ofNat k).toBitVec.smod 32 = BitVec.ofNat 32 k := by
    revert k; decide
  rw [Int32.toBitVec_shiftLeft, hs,
    show (Int32.ofNat n).toBitVec = BitVec.ofNat 32 n from rfl,
    show (Int32.ofNat (n * 2 ^ k)).toBitVec = BitVec.ofNat 32 (n * 2 ^ k) from rfl]
  apply BitVec.eq_of_toNat_eq
  rw [BitVec.shiftLeft_eq', BitVec.toNat_shiftLeft, BitVec.toNat_ofNat, BitVec.toNat_ofNat,
    Nat.shiftLeft_eq, Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega), Nat.mod_mul_mod, BitVec.toNat_ofNat]

theorem i32_or_add (a b j : Nat) (ha : a < 2 ^ j) :
    Int32.ofNat a ||| Int32.ofNat (b * 2 ^ j) = Int32.ofNat (a + b * 2 ^ j) := by
  apply Int32.toBitVec_inj.mp
  rw [Int32.toBitVec_or,
    show (Int32.ofNat a).toBitVec = BitVec.ofNat 32 a from rfl,
    show (Int32.ofNat (b * 2 ^ j)).toBitVec = BitVec.ofNat 32 (b * 2 ^ j) from rfl,
    show (Int32.ofNat (a + b * 2 ^ j)).toBitVec = BitVec.ofNat 32 (a + b * 2 ^ j) from rfl,
    ← BitVec.ofNat_or]
  · congr 1
    rw [Nat.mul_comm, Nat.add_comm, Nat.two_pow_add_eq_or_of_lt ha, Nat.or_comm]

theorem code_pack_yields (op bits val F : Nat) (ho : op < 256) (hb : bits < 256) (hv : val < 32768)
    (H : Mem → Prop) :
    Yields F («core:zlib/code_pack» (Int32.ofNat op) (Int32.ofNat bits) (Int32.ofNat val))
      (Int32.ofNat (pack op bits val)) H := by
  apply Yields.pure_of_eq
  rw [show (255 : Int32) = Int32.ofNat (2 ^ 8 - 1) from rfl, show (65535 : Int32) = Int32.ofNat (2 ^ 16 - 1) from rfl,
    show (8 : Int32) = Int32.ofNat 8 from rfl, show (16 : Int32) = Int32.ofNat 16 from rfl,
    i32_and_low _ _ (by decide), i32_and_low _ _ (by decide), i32_and_low _ _ (by decide),
    Nat.mod_eq_of_lt ho, Nat.mod_eq_of_lt hb, Nat.mod_eq_of_lt (show val < 2 ^ 16 by omega),
    i32_shl _ _ (by decide), i32_shl _ _ (by decide), i32_or_add _ _ _ (show op < 2 ^ 8 by omega),
    i32_or_add _ _ _ (show op + bits * 2 ^ 8 < 2 ^ 16 by omega)]
  rfl

/-! ## The table in linear memory -/

abbrev Table := «core:linear/LinearArray<i32>»

/-- The table of `N` words at `P` holds what `f` maps an index to, and the
memory past it holds what `Fr` says, which a store into the table keeps. -/
def Tbl (P N : Nat) (f : Nat → Option Nat) (Fr : Mem → Prop) (mem : Mem) : Prop :=
  P + 4 * N ≤ mem.bytes.size ∧ P + 4 * N ≤ mem.written.size ∧ P + 4 * N ≤ 2 ^ 32 ∧ Words P f mem ∧ Fr mem

/-- `Fr` survives a store into the table at `lo` or past it, so a table built
from `lo` keeps the entries below it. -/
def Framed (P lo N : Nat) (Fr : Mem → Prop) : Prop :=
  ∀ k v mem mem', lo ≤ k → k < N → Stored (P + 4 * k) 4 v mem mem' → Fr mem → Fr mem'

theorem table_set_runs (t : Table) (P lo N k v F : Nat) (f : Nat → Option Nat) (Fr : Mem → Prop)
    (hp : t.block.ptr = Int32.ofNat P) (hl : t.len = Int32.ofNat N) (hN : N < 2 ^ 31) (hlo : lo ≤ k) (hk : k < N)
    (hv : v < 2 ^ 31) (hFr : Framed P lo N Fr) :
    Runs F («core:linear/core:linear/LinearArray<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
        t (Int32.ofNat k) (Int32.ofNat v))
      ((), t) (Tbl P N f Fr) (Tbl P N (fun j => if j = k then some v else f j) Fr) := by
  simp (disch := omega) only [
    «core:linear/core:linear/LinearArray<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    «core:linear/core:linear/LinearArray<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign$unchecked»,
    «core:linear/core:linear/LinearArray<i32>::set», «core:linear/core:linear/LinearArray<i32>::set$unchecked»,
    «core:linear/core:linear/LinearArray<i32>::len», hl, hp, i32_lit, i32_lt, i32_le, Nat.zero_le, hk,
    decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, Builtin.size_of,
    show Bits.width Int32 = 4 from rfl, i32_mul]
  intro mem ⟨h1, h2, h3, hw, hf⟩
  have ha : address (Int32.ofNat P + Int32.ofNat (k * 4)) = P + 4 * k := by
    rw [address_add P (k * 4) (by omega)]; omega
  obtain ⟨mem', e, m0, rfl, hs⟩ := store_runs (Int32.ofNat P + Int32.ofNat (k * 4)) (Int32.ofNat v) F
    (fun m => m = mem) (fun m hm => by subst hm; rw [ha, show Bits.width Int32 = 4 from rfl]; exact ⟨by omega, by omega⟩) mem rfl
  rw [ha, show Bits.width Int32 = 4 from rfl,
    show Bits.toNat (Int32.ofNat v) = v from Nat.mod_eq_of_lt (by omega)] at hs
  refine ⟨mem', ?_, ?_⟩
  · simp only [bind_assoc, pure_bind]
    show (do let (a, s) ← Builtin.store _ (Int32.ofNat v) m0 F; (pure ((), t) : M _) s F :
      Except Trap _) = _
    rw [e]; rfl
  have ⟨s1, s2, _⟩ := hs
  exact ⟨by omega, by omega, h3, Words.stored hs (by omega) (by omega) hw, hFr k v m0 mem' hlo hk hs hf⟩

theorem Tbl.congr {P N : Nat} {f g : Nat → Option Nat} {Fr : Mem → Prop} (h : ∀ x, f x = g x) :
    Tbl P N f Fr = Tbl P N g Fr := by
  rw [funext h]

/-! ## The loop that fills a code's entries -/

/-- The table once the fill loop has taken `i` of its `n` passes: the entries
from the top, `2 ^ hb` apart, hold `here`. -/
def filled (tab : Nat → Option Nat) (next curr hb h here n i : Nat) : Nat → Option Nat := fun x =>
  if next ≤ x ∧ x - next < 2 ^ curr ∧ (x - next) % 2 ^ hb = h ∧ (n - i) * 2 ^ hb ≤ x - next then some here
  else tab x

theorem filled_zero (tab : Nat → Option Nat) (next curr hb h here : Nat) (hc : hb ≤ curr) (x : Nat) :
    filled tab next curr hb h here (2 ^ (curr - hb)) 0 x = tab x := by
  have : 2 ^ (curr - hb) * 2 ^ hb = 2 ^ curr := by rw [← Nat.pow_add]; congr 1; omega
  simp only [filled, Nat.sub_zero, this]
  split
  · omega
  · rfl

theorem filled_all (tab : Nat → Option Nat) (next curr hb h here n x : Nat) :
    filled tab next curr hb h here n n x = if Fills next curr hb h x then some here else tab x := by
  simp only [filled, Fills, Nat.sub_self, Nat.zero_mul, Nat.zero_le, and_true]

theorem filled_succ (tab : Nat → Option Nat) (next curr hb h here i : Nat) (hc : hb ≤ curr)
    (hh : h < 2 ^ hb) (hi : i < 2 ^ (curr - hb)) (x : Nat) :
    filled tab next curr hb h here (2 ^ (curr - hb)) (i + 1) x =
      if x = next + (h + (2 ^ (curr - hb) - i - 1) * 2 ^ hb) then some here
      else filled tab next curr hb h here (2 ^ (curr - hb)) i x := by
  have hn : 2 ^ (curr - hb) * 2 ^ hb = 2 ^ curr := by rw [← Nat.pow_add]; congr 1; omega
  simp only [filled]
  generalize 2 ^ (curr - hb) = n at hn hi ⊢
  generalize hB : 2 ^ hb = B at hn hh ⊢
  have hB0 : 0 < B := hB ▸ Nat.two_pow_pos hb
  generalize 2 ^ curr = C at hn ⊢
  obtain ⟨c, hc⟩ : ∃ c, n - i - 1 = c := ⟨_, rfl⟩
  have hci : n - (i + 1) = c := by omega
  have hni : n - i = c + 1 := by omega
  rw [hc, hci, hni]
  by_cases hx : x = next + (h + c * B)
  · subst hx
    have : (c + 1) * B ≤ n * B := Nat.mul_le_mul_right B (by omega)
    have hcond : next ≤ next + (h + c * B) ∧ next + (h + c * B) - next < C ∧
        (next + (h + c * B) - next) % B = h ∧ c * B ≤ next + (h + c * B) - next := by
      refine ⟨by omega, by rw [Nat.succ_mul] at this; omega, ?_, by omega⟩
      rw [show next + (h + c * B) - next = h + c * B by omega, Nat.add_mul_mod_self_right, Nat.mod_eq_of_lt hh]
    simp only [hcond, and_self, ↓reduceIte]
  · simp only [hx, ↓reduceIte]
    by_cases hy : next ≤ x ∧ x - next < C ∧ (x - next) % B = h ∧ c * B ≤ x - next
    · obtain ⟨y1, y2, y3, y4⟩ := hy
      have hd := Nat.div_add_mod (x - next) B
      have hq1 : c ≤ (x - next) / B := (Nat.le_div_iff_mul_le hB0).mpr y4
      by_cases hq : (x - next) / B = c
      · rw [hq, y3] at hd
        exact absurd (by rw [Nat.mul_comm] at hd; omega) hx
      · have hq2 : c + 1 ≤ (x - next) / B := by omega
        have := (Nat.le_div_iff_mul_le hB0).mp hq2
        simp only [y1, y2, y3, y4, this, and_self, ↓reduceIte]
    · have : ¬ (next ≤ x ∧ x - next < C ∧ (x - next) % B = h ∧ (c + 1) * B ≤ x - next) := by
        intro ⟨a, b, d, e⟩; exact hy ⟨a, b, d, Nat.le_trans (Nat.mul_le_mul_right B (by omega)) e⟩
      simp only [hy, this, ↓reduceIte]

/-! ## The main loop's body

`passBody` is a copy of the body of `inflate_table`'s main loop as `wado lean`
writes it, over the locals the loop reads but does not write.
`TranslatedInflateTableMain.inflate_table_runs` runs it as the translation's
loop, so a change to the translation breaks that proof. -/

abbrev Locals := Table × L16 × UInt32 × Int32 × Int32 × Int32 × Int32 × Int32 × UInt32 × Int32 × Bool

set_option linter.unusedVariables false in
def passBody (table_start : Int32) (work : L16) (match_val : Int32) (extra_table base_table : L16)
    (lens : L16) (lens_offset max_len root : Int32) (mask : UInt32) (enough : Int32) :
    Locals → M (Step Locals) :=
  fun (table, count, huff, «sym$30», len, next, curr, drop_val, low, used, done) => do
    let mut table := table
    let mut count := count
    let mut huff := huff
    let mut «sym$30» := «sym$30»
    let mut len := len
    let mut next := next
    let mut curr := curr
    let mut drop_val := drop_val
    let mut low := low
    let mut used := used
    let mut done := done
    if (!(!done)) then
      return .done 0 (table, count, huff, «sym$30», len, next, curr, drop_val, low, used, done)
    let here_bits : Int32 := (len - drop_val)
    let mut here_op : Int32 := (0 : Int32)
    let mut here_val : Int32 := (0 : Int32)
    let work_sym : Int32 := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» work «sym$30») : Int32)
    if (decide ((work_sym + (1 : Int32)) < match_val)) then
      here_op := (0 : Int32)
      here_val := work_sym
      pure ()
    else
      if (decide (work_sym ≥ match_val)) then
        here_op := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» extra_table (work_sym - match_val)) : Int32)
        here_val := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» base_table (work_sym - match_val)) : Int32)
        pure ()
      else
        here_op := ((32 : Int32) + (64 : Int32))
        here_val := (0 : Int32)
        pure ()
      pure ()
    let here : Int32 := (← «core:zlib/code_pack» here_op here_bits here_val)
    let incr_rep : UInt32 := ((1 : UInt32) <<< (Wado.cast (len - drop_val) : UInt32))
    let mut fill : UInt32 := ((1 : UInt32) <<< (Wado.cast curr : UInt32))
    let min_save : Int32 := (Wado.cast fill : Int32)
    let (_, «$state_24») ← Wado.loop (table, fill) fun (table, fill) => do
      let mut table := table
      let mut fill := fill
      fill := (fill - incr_rep)
      let idx : Int32 := (next + (Wado.cast ((huff >>> (Wado.cast drop_val : UInt32)) + fill) : Int32))
      let («$result_22», «$lent_23») ← «core:linear/core:linear/LinearArray<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» table idx here
      table := «$lent_23»
      if (fill == (0 : UInt32)) then
        return .done 0 (table, fill)
      return .next (table, fill)
    (table, fill) := «$state_24»
    let mut incr : UInt32 := ((1 : UInt32) <<< (Wado.cast (len - (1 : Int32)) : UInt32))
    let (_, «$state_25») ← Wado.loop (incr) fun (incr) => do
      let mut incr := incr
      if (!((huff &&& incr) != (0 : UInt32))) then
        return .done 0 (incr)
      incr := (incr >>> (1 : UInt32))
      return .next (incr)
    (incr) := «$state_25»
    if (incr != (0 : UInt32)) then
      huff := (huff &&& (incr - (1 : UInt32)))
      huff := (huff + incr)
      pure ()
    else
      huff := (0 : UInt32)
      pure ()
    «sym$30» := («sym$30» + (1 : Int32))
    let («$result_26», «$lent_27») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» count len ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» count len) - (1 : UInt16))
    count := «$lent_27»
    if ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» count len) == (0 : UInt16)) then
      if (len == max_len) then
        done := true
        pure ()
      else
        len := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» lens (lens_offset + (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» work «sym$30») : Int32))) : Int32)
        pure ()
      pure ()
    if (if (if (!done) then (decide (len > root)) else false) then ((huff &&& mask) != low) else false) then
      if (drop_val == (0 : Int32)) then
        drop_val := root
        pure ()
      next := (next + min_save)
      curr := (len - drop_val)
      let mut left_sub : Int32 := ((1 : Int32) <<< curr)
      let (_, «$state_28») ← Wado.loop (curr, left_sub) fun (curr, left_sub) => do
        let mut curr := curr
        let mut left_sub := left_sub
        if (!(decide ((curr + drop_val) < max_len))) then
          return .done 0 (curr, left_sub)
        left_sub := (left_sub - (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» count (curr + drop_val)) : Int32))
        if (decide (left_sub ≤ (0 : Int32))) then
          return .done 0 (curr, left_sub)
        curr := (curr + (1 : Int32))
        left_sub := (left_sub <<< (1 : Int32))
        return .next (curr, left_sub)
      (curr, left_sub) := «$state_28»
      used := (used + ((1 : Int32) <<< curr))
      let «$cond$52» : Bool := (decide (used ≤ enough))
      if (!«$cond$52») then
        throw .assertFailed
      low := (huff &&& mask)
      let («$result_29», «$lent_30») ← «core:linear/core:linear/LinearArray<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» table (table_start + (Wado.cast low : Int32)) (← «core:zlib/code_pack» curr root (next - table_start))
      table := «$lent_30»
      pure ()
    return .next (table, count, huff, «sym$30», len, next, curr, drop_val, low, used, done)

/-- Pass `i` of the fill loop writes the entry `2 ^ hb` below the last one. -/
theorem fill_pass_runs (t : Table) (P lo N F : Nat) (Fr : Mem → Prop) (tab : Nat → Option Nat)
    (huff len drop curr next here i : Nat) (hp : t.block.ptr = Int32.ofNat P) (hl : t.len = Int32.ofNat N)
    (hN : N < 2 ^ 31) (hlo : lo ≤ next) (hFr : Framed P lo N Fr) (hlen : len ≤ 15) (hdl : drop ≤ len) (hc : len - drop ≤ curr) (hc15 : curr ≤ 15)
    (hh : huff < 2 ^ len) (hnN : next + 2 ^ curr ≤ N) (hv : here < 2 ^ 31)
    (hi : i < 2 ^ (curr - (len - drop))) :
    Runs F (do
        let __x ← «core:linear/core:linear/LinearArray<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» t
          (Int32.ofNat next + (Wado.cast (UInt32.ofNat huff >>> (Wado.cast (Int32.ofNat drop) : UInt32) +
            (UInt32.ofNat ((2 ^ (curr - (len - drop)) - i) * 2 ^ (len - drop)) -
              (1 : UInt32) <<< (Wado.cast (Int32.ofNat len - Int32.ofNat drop) : UInt32))) : Int32))
          (Int32.ofNat here)
        if (UInt32.ofNat ((2 ^ (curr - (len - drop)) - i) * 2 ^ (len - drop)) -
              (1 : UInt32) <<< (Wado.cast (Int32.ofNat len - Int32.ofNat drop) : UInt32) == (0 : UInt32)) = true then
          pure (Step.done 0 (__x.snd, UInt32.ofNat ((2 ^ (curr - (len - drop)) - i) * 2 ^ (len - drop)) -
            (1 : UInt32) <<< (Wado.cast (Int32.ofNat len - Int32.ofNat drop) : UInt32)))
        else pure (Step.next (__x.snd, UInt32.ofNat ((2 ^ (curr - (len - drop)) - i) * 2 ^ (len - drop)) -
            (1 : UInt32) <<< (Wado.cast (Int32.ofNat len - Int32.ofNat drop) : UInt32))))
      (if i + 1 = 2 ^ (curr - (len - drop)) then .done 0 (t, UInt32.ofNat 0)
       else .next (t, UInt32.ofNat ((2 ^ (curr - (len - drop)) - (i + 1)) * 2 ^ (len - drop))))
      (Tbl P N (filled tab next curr (len - drop) (huff / 2 ^ drop) here (2 ^ (curr - (len - drop))) i) Fr)
      (Tbl P N (filled tab next curr (len - drop) (huff / 2 ^ drop) here (2 ^ (curr - (len - drop))) (i + 1)) Fr) := by
  have hcl : 2 ^ curr ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) hc15
  rw [i32_sub _ _ hdl, cast_i32_u32 _ (show drop < 2 ^ 31 by omega),
    cast_i32_u32 _ (show len - drop < 2 ^ 31 by omega), u32_lit,
    u32_shl 1 _ (show len - drop < 32 by omega), Nat.one_mul,
    u32_shr _ _ (Nat.lt_of_lt_of_le hh (Nat.pow_le_pow_right (by decide) (by omega))) (show drop < 32 by omega)]
  generalize hhb : len - drop = hb at *
  have hn : 2 ^ (curr - hb) * 2 ^ hb = 2 ^ curr := by rw [← Nat.pow_add]; congr 1; omega
  have hhd : huff / 2 ^ drop < 2 ^ hb := by
    rw [Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _), ← Nat.pow_add, show hb + drop = len by omega]
    exact hh
  rw [Tbl.congr (fun x => filled_succ tab next curr hb (huff / 2 ^ drop) here i (by omega) hhd hi x),
    Nat.sub_sub _ i 1]
  generalize hB : 2 ^ hb = B at *
  generalize hn' : 2 ^ (curr - hb) = n at *
  generalize hC : 2 ^ curr = C at *
  have hB0 : 0 < B := hB ▸ Nat.two_pow_pos hb
  have hle : B ≤ (n - i) * B := Nat.le_mul_of_pos_left B (by omega)
  have hlt : (n - i) * B ≤ n * B := Nat.mul_le_mul_right B (by omega)
  have hsub : (n - i) * B - B = (n - (i + 1)) * B := by
    rw [show n - (i + 1) = n - i - 1 by omega, Nat.sub_one_mul]
  have hsl : (n - (i + 1)) * B + B ≤ C := by rw [← hsub]; omega
  rw [u32_sub _ _ (by omega) hle, hsub, u32_add,
    cast_u32_i32 _ (show huff / 2 ^ drop + (n - (i + 1)) * B < 2 ^ 31 by omega), i32_add]
  refine Runs.bind (table_set_runs t P lo N _ here F _ Fr hp hl hN (Nat.le_trans hlo (Nat.le_add_right _ _))
    (by omega) hv hFr) ?_
  simp only [u32_lit, u32_beq ((n - (i + 1)) * B) 0 (by omega) (by decide)]
  by_cases e : i + 1 = n
  · simp only [e, Nat.sub_self, Nat.zero_mul, decide_true, ↓reduceIte]
    exact Runs.pure _ _ _
  · have : ¬ (n - (i + 1)) * B = 0 := Nat.mul_ne_zero (by omega) (by omega)
    simp only [e, this, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact Runs.pure _ _ _

/-! ## The backwards increment's loop -/

/-- Where the loop that finds `huff`'s highest clear bit below `k` stops: one
past that bit, or 0 where every bit is set. -/
def scan (h : Nat) : Nat → Nat
  | 0 => 0
  | k + 1 => if h / 2 ^ k % 2 = 0 then k + 1 else scan h k

theorem scan_le (h : Nat) : ∀ k, scan h k ≤ k
  | 0 => Nat.le_refl 0
  | k + 1 => by
    simp only [scan]; split
    · exact Nat.le_refl _
    · exact Nat.le_succ_of_le (scan_le h k)

theorem bit_mod (h n k : Nat) (hk : k < n) : h % 2 ^ n / 2 ^ k % 2 = h / 2 ^ k % 2 := by
  rw [show 2 ^ n = 2 ^ k * 2 ^ (n - k) by rw [← Nat.pow_add]; congr 1; omega, Nat.mod_mul,
    Nat.add_mul_div_left _ _ (Nat.two_pow_pos k), Nat.div_eq_of_lt (Nat.mod_lt _ (Nat.two_pow_pos k)),
    Nat.zero_add, Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow_iff_le_right'.mpr (by omega) : 2 ^ 1 ∣ 2 ^ (n - k))]

theorem scan_mod (h n : Nat) : ∀ k, k ≤ n → scan (h % 2 ^ n) k = scan h k
  | 0, _ => rfl
  | k + 1, hk => by simp only [scan, bit_mod h n k (by omega), scan_mod h n k (by omega)]

theorem bincr_scan : ∀ k h, bincr h k = if scan h k = 0 then 0 else h % 2 ^ (scan h k - 1) + 2 ^ (scan h k - 1)
  | 0, _ => rfl
  | k + 1, h => by
    simp only [bincr, scan]
    split
    · simp
    · rw [bincr_scan k, scan_mod h k k (Nat.le_refl k)]
      split
      · rfl
      · rw [Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 (by have := scan_le h k; omega))]

theorem and_two_pow (h j : Nat) : h &&& 2 ^ j = h / 2 ^ j % 2 * 2 ^ j := by
  apply Nat.eq_of_testBit_eq; intro i
  rw [Nat.testBit_and, Nat.testBit_two_pow]
  by_cases hij : j = i
  · subst hij
    rcases Nat.mod_two_eq_zero_or_one (h / 2 ^ j) with e | e <;>
      simp [e, Nat.testBit_eq_decide_div_mod_eq, Nat.div_self (Nat.two_pow_pos j)]
  · rcases Nat.mod_two_eq_zero_or_one (h / 2 ^ j) with e | e <;>
      simp [e, hij]

theorem u32_bit (h j : Nat) (hh : h < 2 ^ 32) (hj : j < 32) :
    (UInt32.ofNat h &&& UInt32.ofNat (2 ^ j) != 0) = decide (h / 2 ^ j % 2 = 1) := by
  have h2 : 2 ^ j < 2 ^ 32 := Nat.pow_lt_pow_right (by decide) hj
  have : (UInt32.ofNat h &&& UInt32.ofNat (2 ^ j)).toNat = h / 2 ^ j % 2 * 2 ^ j := by
    rw [UInt32.toNat_and, UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt hh,
      Nat.mod_eq_of_lt h2, and_two_pow]
  have hp := Nat.two_pow_pos j
  rcases Nat.mod_two_eq_zero_or_one (h / 2 ^ j) with e | e
  · have : UInt32.ofNat h &&& UInt32.ofNat (2 ^ j) = 0 := UInt32.toNat_inj.mp (by rw [this, e, Nat.zero_mul]; rfl)
    simp [this, e]
  · have : UInt32.ofNat h &&& UInt32.ofNat (2 ^ j) ≠ 0 := fun z => by
      rw [z, e] at this; simp at this; omega
    simp [this, e]

theorem u32_and_low (n k : Nat) (hn : n < 2 ^ 32) (hk : k ≤ 32) :
    UInt32.ofNat n &&& UInt32.ofNat (2 ^ k - 1) = UInt32.ofNat (n % 2 ^ k) := by
  have hk2 : 2 ^ k ≤ 2 ^ 32 := Nat.pow_le_pow_right (by decide) hk
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_and, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt hn,
    Nat.mod_eq_of_lt (show 2 ^ k - 1 < 2 ^ 32 by omega), Nat.and_two_pow_sub_one_eq_mod,
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Nat.mod_le _ _) hn)]

/-- The loop's `huff` update is the backwards increment. -/
theorem bincr_u32 (h k : Nat) (hh : h < 2 ^ k) (hk : k ≤ 31) :
    (if (UInt32.ofNat (2 ^ scan h k / 2) != UInt32.ofNat 0) = true then
      (UInt32.ofNat h &&& UInt32.ofNat (2 ^ scan h k / 2) - UInt32.ofNat 1) + UInt32.ofNat (2 ^ scan h k / 2)
     else 0) = UInt32.ofNat (bincr h k) := by
  have hs := scan_le h k
  have hk2 : 2 ^ k ≤ 2 ^ 31 := Nat.pow_le_pow_right (by decide) hk
  rw [bincr_scan]
  by_cases h0 : scan h k = 0
  · simp only [h0, Nat.pow_zero, show 1 / 2 = 0 from rfl, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte]
    rfl
  · obtain ⟨j, hj⟩ : ∃ j, scan h k = j + 1 := ⟨scan h k - 1, by omega⟩
    have hjk : 2 ^ j < 2 ^ 31 := Nat.lt_of_lt_of_le (Nat.pow_lt_pow_right (by decide) (by omega)) hk2
    simp only [hj, Nat.pow_succ, Nat.mul_div_cancel _ (by decide : 0 < 2), Nat.add_one_ne_zero, ↓reduceIte,
      Nat.add_sub_cancel, bne, u32_beq (2 ^ j) 0 (by omega) (by decide),
      show (2 ^ j = 0) = False from propext ⟨fun e => absurd e (Nat.ne_of_gt (Nat.two_pow_pos j)), False.elim⟩,
      decide_false, Bool.not_false, u32_sub (2 ^ j) 1 (by omega) (Nat.two_pow_pos j),
      u32_and_low h j (by omega) (by omega), u32_add]

/-- One pass of the loop that finds `huff`'s highest clear bit, with `incr` at
`2 ^ (k - 1)`, or 0 where `k` is 0. -/
theorem incr_body_yields (h k F : Nat) (H : Mem → Prop) (hh : h < 2 ^ 32) (hk : k ≤ 32) :
    Yields F (do
        let mut incr := UInt32.ofNat (2 ^ k / 2)
        if (!((UInt32.ofNat h &&& incr) != (0 : UInt32))) then
          return Step.done 0 (incr)
        incr := (incr >>> (1 : UInt32))
        return .next (incr))
      (if k ≠ 0 ∧ h / 2 ^ (k - 1) % 2 = 1 then .next (UInt32.ofNat (2 ^ (k - 1) / 2))
       else .done 0 (UInt32.ofNat (2 ^ k / 2))) H := by
  cases k with
  | zero =>
    simp only [Nat.pow_zero, show 1 / 2 = 0 from rfl, ne_eq, not_true_eq_false, false_and, ↓reduceIte]
    rw [show UInt32.ofNat 0 = 0 from rfl, UInt32.and_zero]
    exact Yields.pure _ _ _
  | succ j =>
    simp only [Nat.pow_succ, Nat.mul_div_cancel _ (by decide : 0 < 2), u32_bit h j hh (by omega),
      Nat.add_sub_cancel, ne_eq, Nat.add_one_ne_zero, not_false_eq_true, true_and]
    by_cases e : h / 2 ^ j % 2 = 1
    · simp only [e, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        show (1 : UInt32) = UInt32.ofNat 1 from rfl,
        u32_shr (2 ^ j) 1 (Nat.pow_lt_pow_right (by decide) (by omega)) (by decide), Nat.pow_one]
      exact Yields.pure _ _ _
    · simp only [e, decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _

/-- The loop runs from `incr = 2 ^ (k - 1)` down to `huff`'s highest clear bit. -/
theorem scan_loop_yields (h K F : Nat) (H : Mem → Prop) (body : UInt32 → M (Step UInt32)) (hK : K < F)
    (hb : ∀ k, k ≤ K → Yields F (body (UInt32.ofNat (2 ^ k / 2)))
      (if k ≠ 0 ∧ h / 2 ^ (k - 1) % 2 = 1 then .next (UInt32.ofNat (2 ^ (k - 1) / 2))
       else .done 0 (UInt32.ofNat (2 ^ k / 2))) H) :
    Yields F (Wado.loop (UInt32.ofNat (2 ^ K / 2)) body) (0, UInt32.ofNat (2 ^ scan h K / 2)) H := by
  have : ∀ k, k ≤ K → ∀ G, k < G →
      Yields F (loopN body G (UInt32.ofNat (2 ^ k / 2))) (0, UInt32.ofNat (2 ^ scan h k / 2)) H := by
    intro k
    induction k with
    | zero =>
      intro hk G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb 0 hk mem hm
      simp only [ne_eq, not_true_eq_false, false_and, ↓reduceIte] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, this]
      rfl
    | succ j ih =>
      intro hk G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb (j + 1) hk mem hm
      simp only [ne_eq, Nat.add_one_ne_zero, not_false_eq_true, true_and, Nat.add_sub_cancel] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, scan]
      by_cases e : h / 2 ^ j % 2 = 1
      · simp only [e, ↓reduceIte] at this
        rw [this]
        simp only [show ¬ (h / 2 ^ j % 2 = 0) by omega, ↓reduceIte]
        exact ih (by omega) G (by omega) mem hm
      · simp only [e, ↓reduceIte] at this
        rw [this]
        simp only [show h / 2 ^ j % 2 = 0 by omega, ↓reduceIte]
        rfl
  intro mem hm
  exact this K (Nat.le_refl K) F hK mem hm

theorem bincr_lt : ∀ k h, bincr h k < 2 ^ k
  | 0, _ => by simp [bincr]
  | k + 1, h => by
    simp only [bincr, Nat.pow_succ]
    have := Nat.mod_lt h (Nat.two_pow_pos k)
    have := bincr_lt k (h % 2 ^ k)
    split <;> omega

/-! ## The loop that sizes a sub-table -/

theorem subBits_le (cnt : Nat → Nat) (drop M : Nat) :
    ∀ n curr (left : Int), M - (curr + drop) = n → curr + drop ≤ M → subBits cnt drop M curr left + drop ≤ M := by
  intro n
  induction n with
  | zero => intro curr left hn h; rw [subBits]; simp only [show ¬ (curr + drop < M) by omega, ↓reduceIte]; omega
  | succ n ih =>
    intro curr left hn h
    rw [subBits]
    simp only [show curr + drop < M by omega, ↓reduceIte]
    split
    · omega
    · exact ih _ _ (by omega) (by omega)

/-- The loop runs `subBits`, with `left` positive and at most `2 ^ curr` on
each pass it takes. -/
theorem sub_loop_yields (cnt : Nat → Nat) (D M F : Nat) (H : Mem → Prop)
    (body : Int32 × Int32 → Wado.M (Step (Int32 × Int32)))
    (hb : ∀ c L, c + D ≤ M → 0 < L → L ≤ 2 ^ c → Yields F (body (Int32.ofNat c, Int32.ofNat L))
      (if c + D < M then
        (if L ≤ cnt (c + D) then .done 0 (Int32.ofNat c, Int32.ofNat L - Int32.ofNat (cnt (c + D)))
         else .next (Int32.ofNat (c + 1), Int32.ofNat ((L - cnt (c + D)) * 2)))
       else .done 0 (Int32.ofNat c, Int32.ofNat L)) H) :
    ∀ n c L G, M - (c + D) = n → c + D ≤ M → 0 < L → L ≤ 2 ^ c → n < G →
      ∃ z, Yields F (loopN body G (Int32.ofNat c, Int32.ofNat L))
        (0, (Int32.ofNat (subBits cnt D M c L), z)) H := by
  intro n
  induction n with
  | zero =>
    intro c L G hn hcM hL hLc hG
    obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
    refine ⟨Int32.ofNat L, fun mem hm => ?_⟩
    have := hb c L hcM hL hLc mem hm
    simp only [show ¬ (c + D < M) by omega, ↓reduceIte] at this
    simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, this]
    rw [subBits]
    simp only [show ¬ (c + D < M) by omega, ↓reduceIte]
    rfl
  | succ n ih =>
    intro c L G hn hcM hL hLc hG
    obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
    have hlt : c + D < M := by omega
    by_cases hc : L ≤ cnt (c + D)
    · refine ⟨Int32.ofNat L - Int32.ofNat (cnt (c + D)), fun mem hm => ?_⟩
      have := hb c L hcM hL hLc mem hm
      simp only [hlt, hc, ↓reduceIte] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, this]
      rw [subBits]
      simp only [hlt, show (L : Int) - (cnt (c + D) : Int) ≤ 0 by omega, ↓reduceIte]
      rfl
    · obtain ⟨z, hz⟩ := ih (c + 1) ((L - cnt (c + D)) * 2) G (by omega) (by omega) (by omega)
        (by rw [Nat.pow_succ]; omega) (by omega)
      refine ⟨z, fun mem hm => ?_⟩
      have := hb c L hcM hL hLc mem hm
      simp only [hlt, hc, ↓reduceIte] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, this]
      rw [subBits]
      simp only [hlt, show ¬ ((L : Int) - (cnt (c + D) : Int) ≤ 0) by omega, ↓reduceIte,
        show ((L : Int) - (cnt (c + D) : Int)) * 2 = (((L - cnt (c + D)) * 2 : Nat) : Int) by omega]
      exact hz mem hm

theorem sub_loop_runs {β : Type} (cnt : Nat → Nat) (D Mx F : Nat) (H : Mem → Prop)
    (body : Int32 × Int32 → Wado.M (Step (Int32 × Int32)))
    (hb : ∀ c L, c + D ≤ Mx → 0 < L → L ≤ 2 ^ c → Yields F (body (Int32.ofNat c, Int32.ofNat L))
      (if c + D < Mx then
        (if L ≤ cnt (c + D) then .done 0 (Int32.ofNat c, Int32.ofNat L - Int32.ofNat (cnt (c + D)))
         else .next (Int32.ofNat (c + 1), Int32.ofNat ((L - cnt (c + D)) * 2)))
       else .done 0 (Int32.ofNat c, Int32.ofNat L)) H)
    (c : Nat) (k : Nat × (Int32 × Int32) → Wado.M β) {b : β} {P Q : Mem → Prop}
    (hk : ∀ z, Runs F (k (0, (Int32.ofNat (subBits cnt D Mx c (2 ^ c)), z))) b P Q)
    (hP : ∀ mem, P mem → H mem) (hc : c + D ≤ Mx) (hF : Mx - (c + D) < F) :
    Runs F (Wado.loop (Int32.ofNat c, Int32.ofNat (2 ^ c)) body >>= k) b P Q := by
  obtain ⟨z, hz⟩ := sub_loop_yields cnt D Mx F H body hb _ c (2 ^ c) F rfl hc (Nat.two_pow_pos c)
    (Nat.le_refl _) hF
  have : Runs F (Wado.loop (Int32.ofNat c, Int32.ofNat (2 ^ c)) body)
      (0, (Int32.ofNat (subBits cnt D Mx c (2 ^ c)), z)) P P :=
    fun mem hm => ⟨mem, hz mem (hP mem hm), hm⟩
  exact Runs.bind this (hk z)

theorem i32_sub_nonpos (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) (h : a ≤ b) :
    decide (Int32.ofNat a - Int32.ofNat b ≤ Int32.ofNat 0) = true := by
  rw [decide_eq_true_iff, Int32.le_iff_toInt_le, Int32.toInt_sub, Int32.toInt_ofNat_of_lt ha,
    Int32.toInt_ofNat_of_lt hb, Int32.toInt_ofNat_of_lt (by decide)]
  simp [Int.bmod]
  omega

/-! ## One pass -/

/-- The counts of each length, as the list `count` holds them. -/
def cntList (cnt : Nat → Nat) : L16 :=
  { repr := Array.ofFn (n := 16) (fun k => UInt16.ofNat (cnt k.val)), used := Int32.ofNat 16 }

theorem cntList_get (cnt : Nat → Nat) (k F : Nat) (hk : k < 16) (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        (cntList cnt) (Int32.ofNat k))
      (UInt16.ofNat (cnt k)) H := by
  have := get_yields (Array.ofFn (n := 16) (fun k => UInt16.ofNat (cnt k.val))) 16 (by simp) (by decide) k F hk H
  rw [getElem!_pos _ k (by simp; omega), Array.getElem_ofFn] at this
  exact this

theorem cntList_set (cnt : Nat → Nat) (k v F : Nat) (hk : k < 16) (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
        (cntList cnt) (Int32.ofNat k) (UInt16.ofNat v))
      ((), cntList (fun j => if j = k then v else cnt j)) H := by
  have := set_yields (Array.ofFn (n := 16) (fun k => UInt16.ofNat (cnt k.val))) 16 (by simp) (by decide) k F hk
    (UInt16.ofNat v) H
  have heq : («core:prelude/list.wado/List<u16>».mk ((Array.ofFn (n := 16) (fun k => UInt16.ofNat (cnt k.val))).set! k (UInt16.ofNat v))
      (Int32.ofNat 16)) = cntList (fun j => if j = k then v else cnt j) := by
    simp only [cntList, «core:prelude/list.wado/List<u16>».mk.injEq, and_true]
    apply Array.ext
    · simp
    · intro j h1 h2
      by_cases hjk : j = k
      · subst hjk; simp
      · simp only [Array.set!]
        rw [Array.getElem_setIfInBounds_ne _ (Ne.symm hjk), Array.getElem_ofFn, Array.getElem_ofFn]
        · simp [hjk]
        · simpa using h2
  rw [heq] at this
  exact this

theorem u16_sub_one (c : Nat) (h1 : 1 ≤ c) (h : c < 2 ^ 16) :
    UInt16.ofNat c - 1 = UInt16.ofNat (c - 1) := by
  apply UInt16.toNat_inj.mp
  rw [UInt16.toNat_sub_of_le _ _ (by
    rw [UInt16.le_iff_toNat_le, UInt16.toNat_ofNat']; simp; omega)]
  simp only [UInt16.toNat_ofNat']
  simp
  omega

theorem u16_beq_zero (c : Nat) (h : c < 2 ^ 16) : (UInt16.ofNat c == 0) = decide (c = 0) := by
  by_cases h0 : c = 0
  · subst h0; rfl
  · have : UInt16.ofNat c ≠ 0 := fun e => by
      have := congrArg UInt16.toNat e; simp [Nat.mod_eq_of_lt h] at this; omega
    simp [h0, this]

/-- The model's locals, as the translation holds them. -/
def enc (t : Table) (s : St) : Locals :=
  (t, cntList s.cnt, UInt32.ofNat s.huff, Int32.ofNat s.sym, Int32.ofNat s.len, Int32.ofNat s.next,
    Int32.ofNat s.curr, Int32.ofNat s.drop, UInt32.ofNat s.low, Int32.ofNat s.used, s.done)

theorem cast_u16_i32 (x : UInt16) : (Wado.cast x : Int32) = Int32.ofNat x.toNat := by
  have := x.toNat_lt
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.ofInt_eq_ofNat]

/-- A code's operation and value: a literal below `mv - 1`, the end of block at
`mv - 1`, and past it a base and extra bits from the tables, as `inflate_table`
reads them for the `j`-th code. -/
def entOf (wa ea ba : Array UInt16) (mv j : Nat) : Nat × Nat :=
  let w := wa[j]!.toNat
  if w + 1 < mv then (0, w) else if mv ≤ w then (ea[w - mv]!.toNat, ba[w - mv]!.toNat) else (96, 0)

set_option maxHeartbeats 4000000 in
/-- One pass of `passBody` moves the locals as the model's `step`
moves its state, and the table as `step` moves `tab`. -/
theorem pass_runs (p : Params) (s : St) (t : Table) (ts : Nat) (wa : Array UInt16) (nw : Nat) (mv : Nat)
    (ea ba la : Array UInt16) (nl off E F : Nat)
    (P N : Nat) (Fr : Mem → Prop) (hdone : s.done = false)
    (hwa : wa.size = nw) (hnw : nw < 2 ^ 31) (hsym : s.sym < nw) (hmv : mv < 2 ^ 15)
    (hent : p.ent s.sym = entOf wa ea ba mv s.sym) (hw : wa[s.sym]!.toNat < 2 ^ 15)
    (heb : mv ≤ wa[s.sym]!.toNat → wa[s.sym]!.toNat - mv < ea.size ∧ wa[s.sym]!.toNat - mv < ba.size)
    (hea' : ea.size < 2 ^ 31) (hba' : ba.size < 2 ^ 31)
    (hl1 : 1 ≤ s.len) (hlM : s.len ≤ 15) (hM15 : p.M ≤ 15) (hR15 : p.R ≤ 15) (hlow32 : s.low < 2 ^ 32)
    (hlen'15 : s.len' p ≤ p.M) (hdropR : s.drop = 0 ∨ s.drop = p.R)
    (hts : p.ts = ts) (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N)
    (hE : (step p s).used ≤ E) (hE31 : E < 2 ^ 31) (hrootN : ts + 2 ^ p.R ≤ N)
    (hnext' : s.Opening p → ts ≤ s.next + 2 ^ s.curr ∧ s.next + 2 ^ s.curr - ts < 2 ^ 15) (hdl : s.drop ≤ s.len) (hcur : s.len - s.drop ≤ s.curr)
    (hc15 : s.curr ≤ 15) (hhuff : s.huff < 2 ^ s.len) (hnN : s.next + 2 ^ s.curr ≤ N) (hN : N < 2 ^ 31)
    (hop : (p.ent s.sym).1 < 256) (hval : (p.ent s.sym).2 < 2 ^ 15) (hF : 2 ^ 16 < F) (hnx : ts ≤ s.next)
    (hFr : Framed P ts N Fr)
    (hcnt16 : ∀ k, s.cnt k < 2 ^ 16) (hcnt1 : 1 ≤ s.cnt s.len)
    (hcnt16' : ∀ k, s.cnt' k < 2 ^ 16) (hla : la.size = nl) (hnl : nl < 2 ^ 31)
    (hnxt : s.cnt' s.len = 0 → s.len ≠ p.M → s.sym + 1 < nw ∧ off + wa[s.sym + 1]!.toNat < nl ∧
      p.l (s.sym + 1) = la[off + wa[s.sym + 1]!.toNat]!.toNat ∧ s.sym + 1 < 2 ^ 31) :
    Runs F (passBody (Int32.ofNat ts) { repr := wa, used := Int32.ofNat nw } (Int32.ofNat mv)
        { repr := ea, used := Int32.ofNat ea.size } { repr := ba, used := Int32.ofNat ba.size }
        { repr := la, used := Int32.ofNat nl } (Int32.ofNat off) (Int32.ofNat p.M) (Int32.ofNat p.R) (UInt32.ofNat (2 ^ p.R - 1)) (Int32.ofNat E) (enc t s))
      (.next (enc t (step p s))) (Tbl P N s.tab Fr) (Tbl P N (step p s).tab Fr) := by
  unfold passBody enc
  simp (config := { zeta := false }) only [hdone]
  extract_lets table count huff sym len next curr drop_val low used done here_bits incr_rep fill min_save incr
    sym' next' drop' done' huff0 jp1 op0 jp0 op96
  have key : Runs F (jp1 () (Int32.ofNat (p.ent s.sym).1) (Int32.ofNat (p.ent s.sym).2))
      (.next (t, cntList (step p s).cnt, UInt32.ofNat (step p s).huff, Int32.ofNat (step p s).sym,
        Int32.ofNat (step p s).len, Int32.ofNat (step p s).next, Int32.ofNat (step p s).curr,
        Int32.ofNat (step p s).drop, UInt32.ofNat (step p s).low, Int32.ofNat (step p s).used, (step p s).done))
      (Tbl P N s.tab Fr) (Tbl P N (step p s).tab Fr) := by
    simp (config := { zeta := false }) only [jp1, here_bits, len, drop_val, i32_sub _ _ hdl]
    refine Runs.bind ((code_pack_yields _ _ _ F hop (by omega) hval _).runs (fun _ h => h)) ?_
    -- The fill loop.
    obtain ⟨hb, hhb⟩ : ∃ hb, s.len - s.drop = hb := ⟨_, rfl⟩
    have hB := Nat.two_pow_pos hb
    have hn : 2 ^ (s.curr - hb) * 2 ^ hb = 2 ^ s.curr := by rw [← Nat.pow_add]; congr 1; omega
    have hnpos := Nat.two_pow_pos (s.curr - hb)
    have hn15 : 2 ^ (s.curr - hb) ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) (by omega)
    have hcl : 2 ^ s.curr ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) hc15
    have hh : s.huff / 2 ^ s.drop < 2 ^ hb := by
      rw [Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _), ← Nat.pow_add, show hb + s.drop = s.len by omega]
      exact hhuff
    rw [← Tbl.congr (filled_zero s.tab s.next s.curr hb (s.huff / 2 ^ s.drop)
      (pack (p.ent s.sym).1 hb (p.ent s.sym).2) (by omega))]
    refine Runs.bind (loop_runs _ _ (fun i => (t, UInt32.ofNat ((2 ^ (s.curr - hb) - i) * 2 ^ hb)))
      (fun i => Tbl P N (filled s.tab s.next s.curr hb (s.huff / 2 ^ s.drop)
        (pack (p.ent s.sym).1 hb (p.ent s.sym).2) (2 ^ (s.curr - hb)) i) Fr)
      (Tbl P N (filled s.tab s.next s.curr hb (s.huff / 2 ^ s.drop)
        (pack (p.ent s.sym).1 hb (p.ent s.sym).2) (2 ^ (s.curr - hb)) (2 ^ (s.curr - hb))) Fr)
      (2 ^ (s.curr - hb) - 1) F 0 (t, 0) ?_ (by omega) ?_ ?_) ?_
    · simp only [table, fill, curr, Nat.sub_zero, hn, cast_i32_u32 s.curr (by omega), u32_lit,
        u32_shl 1 s.curr (by omega), Nat.one_mul]
    · intro i hi
      have := fill_pass_runs t P ts N F Fr s.tab s.huff s.len s.drop s.curr s.next
        (pack (p.ent s.sym).1 hb (p.ent s.sym).2) i htp htl hN hnx hFr hlM hdl (by omega) hc15 hhuff hnN
        (by simp only [pack]; omega) (by rw [hhb]; omega)
      rw [hhb] at this
      simp only [show ¬ (i + 1 = 2 ^ (s.curr - hb)) by omega, ↓reduceIte] at this
      simp only [incr_rep, len, drop_val, huff, next, hhb]
      exact this
    · have := fill_pass_runs t P ts N F Fr s.tab s.huff s.len s.drop s.curr s.next
        (pack (p.ent s.sym).1 hb (p.ent s.sym).2) (2 ^ (s.curr - hb) - 1) htp htl hN hnx hFr hlM hdl (by omega)
        hc15 hhuff hnN (by simp only [pack]; omega) (by rw [hhb]; omega)
      rw [hhb] at this
      simp only [show 2 ^ (s.curr - hb) - 1 + 1 = 2 ^ (s.curr - hb) by omega, ↓reduceIte] at this
      simp only [incr_rep, len, drop_val, huff, next, hhb]
      exact this
    -- The backwards increment.
    have hh32 : s.huff < 2 ^ 32 := Nat.lt_of_lt_of_le hhuff (Nat.pow_le_pow_right (by decide) (by omega))
    have hhalf : 2 ^ (s.len - 1) = 2 ^ s.len / 2 := by
      rw [show s.len = s.len - 1 + 1 by omega, Nat.pow_succ, Nat.mul_div_cancel _ (by decide),
        Nat.add_sub_cancel]
    simp (config := { zeta := false }) only [incr, len, huff, i32_lit, i32_sub _ _ hl1,
      cast_i32_u32 (s.len - 1) (by omega), u32_lit, u32_shl 1 (s.len - 1) (by omega), Nat.one_mul, hhalf]
    refine Runs.bind ((scan_loop_yields s.huff s.len F _ _ (by omega)
      (fun k hk => incr_body_yields s.huff k F _ hh32 (by omega))).runs (fun _ h => h)) ?_
    extract_lets jp2
    have key2 : Runs F (jp2 () (UInt32.ofNat (bincr s.huff s.len)))
        (.next (t, cntList (step p s).cnt, UInt32.ofNat (step p s).huff, Int32.ofNat (step p s).sym,
          Int32.ofNat (step p s).len, Int32.ofNat (step p s).next, Int32.ofNat (step p s).curr,
          Int32.ofNat (step p s).drop, UInt32.ofNat (step p s).low, Int32.ofNat (step p s).used, (step p s).done))
        (Tbl P N (fun x => if Fills s.next s.curr hb (s.huff / 2 ^ s.drop) x then
          some (pack (p.ent s.sym).1 hb (p.ent s.sym).2) else s.tab x) Fr) (Tbl P N (step p s).tab Fr) := by
      have hc' : (fun j => if j = s.len then s.cnt s.len - 1 else s.cnt j) = s.cnt' := by
        funext j; simp only [St.cnt']; split <;> simp_all
      simp (config := { zeta := false }) only [jp2, count]
      refine Runs.bind ((cntList_get s.cnt s.len F (by omega) _).runs (fun _ h => h)) ?_
      rw [u16_sub_one _ hcnt1 (hcnt16 _)]
      refine Runs.bind ((cntList_set s.cnt s.len _ F (by omega) _).runs (fun _ h => h)) ?_
      rw [hc']
      refine Runs.bind ((cntList_get _ s.len F (by omega) _).runs (fun _ h => h)) ?_
      simp (config := { zeta := false }) only [u16_beq_zero _ (hcnt16' _)]
      extract_lets lowv jp3 jp3'
      have key3 : Runs F (jp3 () (Int32.ofNat (s.len' p)) (s.done' p))
          (.next (t, cntList (step p s).cnt, UInt32.ofNat (step p s).huff, Int32.ofNat (step p s).sym,
            Int32.ofNat (step p s).len, Int32.ofNat (step p s).next, Int32.ofNat (step p s).curr,
            Int32.ofNat (step p s).drop, UInt32.ofNat (step p s).low, Int32.ofNat (step p s).used, (step p s).done))
          (Tbl P N (fun x => if Fills s.next s.curr hb (s.huff / 2 ^ s.drop) x then
            some (pack (p.ent s.sym).1 hb (p.ent s.sym).2) else s.tab x) Fr) (Tbl P N (step p s).tab Fr) := by
        simp (config := { zeta := false }) only [jp3]
        extract_lets jpF jp4
        have hb32 : bincr s.huff s.len < 2 ^ 32 :=
          Nat.lt_of_lt_of_le (bincr_lt _ _) (Nat.pow_le_pow_right (by decide) (by omega))
        have hlen' : s.len' p < 2 ^ 31 := by omega
        have hcond : (if (if (!St.done' p s) = true then decide (Int32.ofNat (St.len' p s) > Int32.ofNat p.R)
            else false) = true then UInt32.ofNat (bincr s.huff s.len) &&& UInt32.ofNat (2 ^ p.R - 1) != low
            else false) = decide (s.Opening p) := by
          simp only [low, u32_and_low _ _ hb32 (show p.R ≤ 32 by omega), bne,
            u32_beq _ _ (Nat.lt_of_lt_of_le (Nat.mod_lt _ (Nat.two_pow_pos _)) (Nat.pow_le_pow_right (by decide)
              (show p.R ≤ 32 by omega))) hlow32, gt_iff_lt, i32_lt _ _ (show p.R < 2 ^ 31 by omega) hlen', St.Opening]
          by_cases h0 : St.done' p s = true <;> by_cases h1 : p.R < s.len' p <;>
            by_cases h2 : bincr s.huff s.len % 2 ^ p.R = s.low <;> simp [h0, h1, h2]
        rw [hcond]
        by_cases ho : s.Opening p
        · simp (config := { zeta := false }) only [ho, decide_true, ↓reduceIte]
          have hRl : p.R < s.len' p := ho.2.1
          have hD : (step p s).drop = p.R := by
            simp only [step, ho, true_and]; split <;> omega
          have key4 : Runs F (jp4 () (Int32.ofNat p.R))
              (.next (t, cntList (step p s).cnt, UInt32.ofNat (step p s).huff, Int32.ofNat (step p s).sym,
                Int32.ofNat (step p s).len, Int32.ofNat (step p s).next, Int32.ofNat (step p s).curr,
                Int32.ofNat (step p s).drop, UInt32.ofNat (step p s).low, Int32.ofNat (step p s).used,
                (step p s).done))
              (Tbl P N (fun x => if Fills s.next s.curr hb (s.huff / 2 ^ s.drop) x then
                some (pack (p.ent s.sym).1 hb (p.ent s.sym).2) else s.tab x) Fr) (Tbl P N (step p s).tab Fr) := by
            simp (config := { zeta := false }) only [jp4, i32_sub _ _ (Nat.le_of_lt hRl)]
            simp only [i32_shl 1 _ (show s.len' p - p.R < 32 by omega), Nat.one_mul]
            refine sub_loop_runs s.cnt' p.R p.M F (fun _ => True) _ ?_ (s.len' p - p.R) _ ?_ (fun _ _ => trivial)
              (by omega) (by omega)
            · intro c L h1 h2 h3
              have hL : L < 2 ^ 16 := Nat.lt_of_le_of_lt h3 (Nat.pow_lt_pow_right (by decide) (by omega))
              simp only [i32_add, i32_lt _ _ (show c + p.R < 2 ^ 31 by omega) (show p.M < 2 ^ 31 by omega)]
              by_cases hc : c + p.R < p.M
              · simp only [hc, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
                refine Yields.bind (cntList_get s.cnt' (c + p.R) F (by omega) _) ?_
                have hcn := hcnt16' (c + p.R)
                simp only [cast_u16_i32, UInt16.toNat_ofNat', Nat.mod_eq_of_lt hcn]
                by_cases hl : L ≤ s.cnt' (c + p.R)
                · simp only [hl, ↓reduceIte, i32_sub_nonpos L _ (by omega) (by omega) hl]
                  exact Yields.pure _ _ _
                · simp only [hl, ↓reduceIte, i32_sub _ _ (show s.cnt' (c + p.R) ≤ L by omega),
                    i32_le _ _ (show L - s.cnt' (c + p.R) < 2 ^ 31 by omega) (show 0 < 2 ^ 31 by decide),
                    show ¬ (L - s.cnt' (c + p.R) ≤ 0) by omega, decide_false, Bool.false_eq_true,
                    i32_shl _ 1 (by decide), Nat.pow_one]
                  exact Yields.pure _ _ _
              · simp only [hc, decide_false, Bool.not_false, ↓reduceIte]
                exact Yields.pure _ _ _
            · intro z
              have hsbM := subBits_le s.cnt' p.R p.M _ (s.len' p - p.R) (2 ^ (s.len' p - p.R)) rfl (by omega)
              have hstep : step p s = { (step p s) with
                  tab := fun j => if j = ts + bincr s.huff s.len % 2 ^ p.R then
                    some (pack (subBits s.cnt' p.R p.M (s.len' p - p.R) (2 ^ (s.len' p - p.R))) p.R
                      (s.next + 2 ^ s.curr - ts))
                    else if Fills s.next s.curr hb (s.huff / 2 ^ s.drop) j then
                      some (pack (p.ent s.sym).1 hb (p.ent s.sym).2) else s.tab j,
                  drop := p.R, next := s.next + 2 ^ s.curr,
                  curr := subBits s.cnt' p.R p.M (s.len' p - p.R) (2 ^ (s.len' p - p.R)),
                  low := bincr s.huff s.len % 2 ^ p.R,
                  used := s.used + 2 ^ subBits s.cnt' p.R p.M (s.len' p - p.R) (2 ^ (s.len' p - p.R)) } := by
                have hdd : (if s.drop = 0 then p.R else s.drop) = p.R := by split <;> omega
                simp only [step, ho, true_and, ↓reduceIte, hdd, hts, hhb]
              generalize subBits s.cnt' p.R p.M (s.len' p - p.R) (2 ^ (s.len' p - p.R)) = sb at hsbM hstep ⊢
              have hsb2 : 2 ^ sb ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) (by omega)
              have hused := hE
              rw [hstep] at hused
              simp only at hused
              have hlowR : bincr s.huff s.len % 2 ^ p.R < 2 ^ p.R := Nat.mod_lt _ (Nat.two_pow_pos _)
              have hR2 : 2 ^ p.R ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) hR15
              obtain ⟨hnx1, hnx2⟩ := hnext' ho
              simp only [used, i32_shl 1 sb (by omega), Nat.one_mul, i32_add,
                i32_le _ _ (show s.used + 2 ^ sb < 2 ^ 31 by omega) (show E < 2 ^ 31 by omega), hused,
                decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, next', next, min_save, fill, curr,
                cast_i32_u32 s.curr (by omega), u32_lit, u32_shl 1 s.curr (by omega),
                cast_u32_i32 (2 ^ s.curr) (by omega)]
              simp only [i32_sub _ _ (show ts ≤ s.next + 2 ^ s.curr by omega)]
              refine Runs.bind ((code_pack_yields sb p.R (s.next + 2 ^ s.curr - ts) F (by omega) (by omega)
                (by omega) _).runs (fun _ h => h)) ?_
              simp only [lowv, u32_and_low _ _ hb32 (show p.R ≤ 32 by omega),
                cast_u32_i32 _ (show bincr s.huff s.len % 2 ^ p.R < 2 ^ 31 by omega), i32_add]
              refine Runs.bind (table_set_runs t P ts N (ts + bincr s.huff s.len % 2 ^ p.R) _ F _ Fr htp htl hN
                (by omega) (by omega) (by simp only [pack]; omega) hFr) ?_
              simp only [jpF]
              rw [hstep]
              simp only [sym', sym, i32_lit, i32_add]
              exact Runs.pure _ _ _
          by_cases hd0 : s.drop = 0
          · simp only [show (Int32.ofNat s.drop == Int32.ofNat 0) = true by rw [hd0]; rfl, ↓reduceIte]
            exact key4
          · simp only [i32_beq _ _ (show s.drop < 2 ^ 31 by omega) (show 0 < 2 ^ 31 by decide),
              show decide (s.drop = 0) = false from decide_eq_false hd0, Bool.false_eq_true, ↓reduceIte]
            rw [show Int32.ofNat s.drop = Int32.ofNat p.R by rw [hdropR.resolve_left hd0]]
            exact key4
        · simp only [ho, decide_false, Bool.false_eq_true, ↓reduceIte, jpF]
          have htab : (step p s).tab = fun x => if Fills s.next s.curr hb (s.huff / 2 ^ s.drop) x then
              some (pack (p.ent s.sym).1 hb (p.ent s.sym).2) else s.tab x := by
            funext x; simp only [step, ho, false_and, ↓reduceIte, hhb]
          rw [htab]
          simp only [step, ho, false_and, ↓reduceIte, sym', sym, i32_lit, i32_add, next, curr, low, used]
          exact Runs.pure _ _ _
      by_cases hz : s.cnt' s.len = 0
      · by_cases hM : s.len = p.M
        · have e1 : s.len' p = s.len := by
            have : ¬ (s.cnt' s.len = 0 ∧ s.len ≠ p.M) := fun h => h.2 hM
            simp only [St.len', this, ↓reduceIte]
          have e2 : s.done' p = true := decide_eq_true ⟨hz, hM⟩
          rw [e1, e2] at key3
          have hb' : (Int32.ofNat s.len == Int32.ofNat p.M) = true := by rw [hM]; exact BEq.rfl
          simp only [hz, hb', decide_true, ↓reduceIte, jp3', done']
          exact key3
        · have e1 : s.len' p = p.l (s.sym + 1) := by simp [St.len', hz, hM]
          have e2 : s.done' p = false := by simp [St.done', hz, hM]
          rw [e1, e2] at key3
          obtain ⟨n1, n2, n3, n4⟩ := hnxt hz hM
          simp only [hz, decide_true, ↓reduceIte, i32_beq _ _ (show s.len < 2 ^ 31 by omega)
            (show p.M < 2 ^ 31 by omega), hM, decide_false, Bool.false_eq_true, sym', sym, i32_lit, i32_add]
          refine Runs.bind ((get_yields wa nw hwa hnw (s.sym + 1) F n1 _).runs (fun _ h => h)) ?_
          simp only [cast_u16_i32, i32_add]
          refine Runs.bind ((get_yields la nl hla hnl _ F n2 _).runs (fun _ h => h)) ?_
          simp only [jp3', ← n3, done]
          exact key3
      · have e1 : s.len' p = s.len := by simp [St.len', hz]
        have e2 : s.done' p = false := by simp [St.done', hz]
        rw [e1, e2] at key3
        simp only [hz, decide_false, Bool.false_eq_true, ↓reduceIte, done]
        exact key3
    rw [Tbl.congr (filled_all _ _ _ _ _ _ _)]
    rw [← bincr_u32 s.huff s.len hhuff (by omega)] at key2
    split
    · simp only [*] at key2 ⊢
      exact key2
    · simp only [*] at key2 ⊢
      exact key2
  simp only [done, Bool.not_false, sym]
  refine Runs.bind ((get_yields wa nw hwa hnw s.sym F hsym _).runs (fun _ h => h)) ?_
  rw [hent] at key
  simp only [entOf] at key
  generalize wa[s.sym]! = w at key hw heb
  simp (disch := omega) only [cast_u16_i32, i32_lit, i32_add, i32_lt, i32_le, ge_iff_le]
  by_cases h1 : w.toNat + 1 < mv
  · simp only [h1, decide_true, ↓reduceIte] at key ⊢
    exact key
  · by_cases h2 : mv ≤ w.toNat
    · simp only [h1, h2, decide_true, decide_false, Bool.false_eq_true, ↓reduceIte] at key ⊢
      obtain ⟨e1, e2⟩ := heb h2
      rw [i32_sub w.toNat mv h2]
      refine Runs.bind ((get_yields ea _ rfl hea' _ F e1 _).runs (fun _ h => h)) ?_
      refine Runs.bind ((get_yields ba _ rfl hba' _ F e2 _).runs (fun _ h => h)) ?_
      exact key
    · simp only [h1, h2, decide_false, Bool.false_eq_true, ↓reduceIte] at key ⊢
      simp only [jp0, op96, op0]
      exact key

/-- info: 'TranslatedInflateTableRun.pass_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms pass_runs

end TranslatedInflateTableRun
