import Wado.Prelude

/-!
# Lemmas for proofs about translations

What a proof needs to run a translation step by step: `Returns` and the loop
rule, folds over a range of bytes, the integer operations on values that do not
wrap, loads from linear memory that holds known bytes, and the SIMD operations
on vectors whose lanes do not wrap.
-/

namespace Wado

/-- `f` with `x` mapped to `v`. -/
def upd {α : Type} (f : Nat → α) (x : Nat) (v : α) : Nat → α := fun y => if y = x then v else f y

theorem upd_eq {α : Type} (f : Nat → α) (x : Nat) (v : α) : upd f x v x = v := by simp [upd]

theorem upd_ne {α : Type} (f : Nat → α) (x : Nat) (v : α) (y : Nat) (h : y ≠ x) : upd f x v y = f y := by
  simp [upd, h]

/-! ## Running a translation -/

/-- `m` returns `a` under fuel `F` from every memory `H` holds of, and leaves
that memory as it found it. -/
def Returns (F : Nat) (m : M α) (a : α) (H : Mem → Prop := fun _ => True) : Prop :=
  ∀ mem, H mem → m mem F = .ok (a, mem)

theorem Returns.pure (F : Nat) (a : α) (H : Mem → Prop) : Returns F (Pure.pure a : M α) a H :=
  fun _ _ => rfl

theorem Returns.pure_of_eq {F : Nat} {a b : α} {H : Mem → Prop} (h : a = b) :
    Returns F (Pure.pure a : M α) b H :=
  h ▸ Returns.pure F a H

theorem Returns.bind {F : Nat} {m : M α} {f : α → M β} {a : α} {b : β} {H : Mem → Prop}
    (h1 : Returns F m a H) (h2 : Returns F (f a) b H) : Returns F (m >>= f) b H := by
  intro mem hm
  show (do let (a, s) ← m mem F; f a s F : Except Trap (β × Mem)) = _
  rw [h1 mem hm]
  exact h2 mem hm

theorem Returns.mono {F : Nat} {m : M α} {a : α} {H H' : Mem → Prop} (h : Returns F m a H)
    (hH : ∀ mem, H' mem → H mem) : Returns F m a H' :=
  fun mem hm => h mem (hH mem hm)

/-- A loop whose `i`-th pass takes its locals from `R i` to `R (i + 1)`, and
whose pass `k` leaves it by exit `e` with `z`, ends so, given fuel for `k + 1`
passes. -/
theorem loop_leaves {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (R : Nat → σ) (k F e : Nat)
    (z : σ) (h0 : s = R 0) (hF : k < F)
    (hnext : ∀ i, i < k → Returns F (body (R i)) (.next (R (i + 1))) H)
    (hdone : Returns F (body (R k)) (.done e z) H) :
    Returns F (Wado.loop s body) (e, z) H := by
  have : ∀ G j, k - j < G → j ≤ k → Returns F (loopN body G (R j)) (e, z) H := by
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

/-- `loop_leaves` by exit 0, the loop's own end rather than a `return` from
inside it. -/
theorem loop_exits {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (R : Nat → σ) (k F : Nat)
    (z : σ) (h0 : s = R 0) (hF : k < F)
    (hnext : ∀ i, i < k → Returns F (body (R i)) (.next (R (i + 1))) H)
    (hdone : Returns F (body (R k)) (.done 0 z) H) :
    Returns F (Wado.loop s body) (0, z) H :=
  loop_leaves s body R k F 0 z h0 hF hnext hdone

/-- `loop_exits` for a loop whose last pass leaves its locals as it found them. -/
theorem loop_returns {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (R : Nat → σ) (k F : Nat)
    (h0 : s = R 0) (hF : k < F)
    (hnext : ∀ i, i < k → Returns F (body (R i)) (.next (R (i + 1))) H)
    (hdone : Returns F (body (R k)) (.done 0 (R k)) H) :
    Returns F (Wado.loop s body) (0, R k) H :=
  loop_exits s body R k F (R k) h0 hF hnext hdone

/-- `loop_returns` for locals a pass leaves only described: pass `i` takes
locals `I i` holds of to some `I (i + 1)` holds of. -/
theorem loop_returns_ex {H : Mem → Prop} (body : σ → M (Step σ)) (I : Nat → σ → Prop) (k F : Nat) (hF : k < F)
    (hnext : ∀ i s, i < k → I i s → ∃ s', I (i + 1) s' ∧ Returns F (body s) (.next s') H)
    (hdone : ∀ s, I k s → Returns F (body s) (.done 0 s) H) (s : σ) (hs : I 0 s) :
    ∃ z, I k z ∧ Returns F (Wado.loop s body) (0, z) H := by
  have : ∀ G j s, k - j < G → j ≤ k → I j s → ∃ z, I k z ∧ Returns F (loopN body G s) (0, z) H := by
    intro G
    induction G with
    | zero => intro j s h; omega
    | succ G ih =>
      intro j s hG hj hi
      by_cases hjk : j = k
      · subst hjk
        refine ⟨s, hi, fun mem hm => ?_⟩
        simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
        rw [hdone s hi mem hm]; rfl
      · obtain ⟨s', hi', hy⟩ := hnext j s (by omega) hi
        obtain ⟨z, hz, hl⟩ := ih (j + 1) s' (by omega) (by omega) hi'
        refine ⟨z, hz, fun mem hm => ?_⟩
        simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
        rw [hy mem hm]
        exact hl mem hm
  obtain ⟨z, hz, hl⟩ := this F 0 s (by omega) (Nat.zero_le _) hs
  exact ⟨z, hz, fun mem hm => hl mem hm⟩

/-- `loop_returns_ex` with what runs after the loop, so that `refine` takes the
loop body from the goal. -/
theorem loop_bind_ex {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (f : Nat × σ → M β) (I : Nat → σ → Prop)
    (k F : Nat) (hF : k < F)
    (hnext : ∀ i s, i < k → I i s → ∃ s', I (i + 1) s' ∧ Returns F (body s) (.next s') H)
    (hdone : ∀ s, I k s → Returns F (body s) (.done 0 s) H) (hs : I 0 s) (P : β → Prop)
    (hk : ∀ z, I k z → ∃ b, P b ∧ Returns F (f (0, z)) b H) :
    ∃ b, P b ∧ Returns F (Wado.loop s body >>= f) b H := by
  obtain ⟨z, hz, hy⟩ := loop_returns_ex body I k F hF hnext hdone s hs
  obtain ⟨b, hb, hf⟩ := hk z hz
  exact ⟨b, hb, Returns.bind hy hf⟩

/-! ## Running a translation that writes memory -/

/-- `m` returns `a` under fuel `F` from every memory `P` holds of, and leaves
one `Q` holds of. -/
def Runs (F : Nat) (m : M α) (a : α) (P Q : Mem → Prop) : Prop :=
  ∀ mem, P mem → ∃ mem', m mem F = .ok (a, mem') ∧ Q mem'

theorem Runs.pure (F : Nat) (a : α) (P : Mem → Prop) : Runs F (Pure.pure a : M α) a P P :=
  fun mem h => ⟨mem, rfl, h⟩

theorem Runs.bind {F : Nat} {m : M α} {f : α → M β} {a : α} {b : β} {P Q S : Mem → Prop}
    (h1 : Runs F m a P Q) (h2 : Runs F (f a) b Q S) : Runs F (m >>= f) b P S := by
  intro mem hm
  obtain ⟨mem1, e1, h1⟩ := h1 mem hm
  obtain ⟨mem2, e2, h2⟩ := h2 mem1 h1
  refine ⟨mem2, ?_, h2⟩
  show (do let (a, s) ← m mem F; f a s F : Except Trap (β × Mem)) = _
  rw [e1]
  exact e2

theorem Runs.mono {F : Nat} {m : M α} {a : α} {P P' Q Q' : Mem → Prop} (h : Runs F m a P Q)
    (hP : ∀ mem, P' mem → P mem) (hQ : ∀ mem, Q mem → Q' mem) : Runs F m a P' Q' := by
  intro mem hm
  obtain ⟨mem', e, hq⟩ := h mem (hP mem hm)
  exact ⟨mem', e, hQ mem' hq⟩

theorem Returns.runs {F : Nat} {m : M α} {a : α} {H P : Mem → Prop} (h : Returns F m a H)
    (hP : ∀ mem, P mem → H mem) : Runs F m a P P :=
  fun mem hm => ⟨mem, h mem (hP mem hm), hm⟩

/-- `loop_leaves` for a loop whose passes write memory: pass `i` takes memory
`I i` holds of to memory `I (i + 1)` holds of. -/
theorem loop_runs (s : σ) (body : σ → M (Step σ)) (R : Nat → σ) (I : Nat → Mem → Prop) (Q : Mem → Prop)
    (k F e : Nat) (z : σ) (h0 : s = R 0) (hF : k < F)
    (hnext : ∀ i, i < k → Runs F (body (R i)) (.next (R (i + 1))) (I i) (I (i + 1)))
    (hdone : Runs F (body (R k)) (.done e z) (I k) Q) :
    Runs F (Wado.loop s body) (e, z) (I 0) Q := by
  have : ∀ G j, k - j < G → j ≤ k → Runs F (loopN body G (R j)) (e, z) (I j) Q := by
    intro G
    induction G with
    | zero => intro j h; omega
    | succ G ih =>
      intro j hG hj mem hm
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
      by_cases hjk : j = k
      · subst hjk
        obtain ⟨mem', e', hq⟩ := hdone mem hm
        exact ⟨mem', by rw [e']; rfl, hq⟩
      · obtain ⟨mem', e', hi⟩ := hnext j (by omega) mem hm
        rw [e']
        exact ih (j + 1) (by omega) (by omega) mem' hi
  intro mem hm
  exact h0 ▸ this F 0 (by omega) (Nat.zero_le _) mem hm

/-- `m` returns some value under fuel `F` from every memory `P` holds of, and
`Q` holds of the value and the memory it leaves. -/
def Reaches (F : Nat) (m : M α) (P : Mem → Prop) (Q : α → Mem → Prop) : Prop :=
  ∀ mem, P mem → ∃ a mem', m mem F = .ok (a, mem') ∧ Q a mem'

theorem Reaches.bind {F : Nat} {m : M α} {f : α → M β} {P : Mem → Prop} {Q : α → Mem → Prop}
    {S : β → Mem → Prop} (h1 : Reaches F m P Q) (h2 : ∀ a, Reaches F (f a) (Q a) S) :
    Reaches F (m >>= f) P S := by
  intro mem hm
  obtain ⟨a, mem1, e1, h1⟩ := h1 mem hm
  obtain ⟨b, mem2, e2, h2⟩ := h2 a mem1 h1
  refine ⟨b, mem2, ?_, h2⟩
  show (do let (a, s) ← m mem F; f a s F : Except Trap (β × Mem)) = _
  rw [e1]
  exact e2

theorem Reaches.mono {F : Nat} {m : M α} {P P' : Mem → Prop} {Q Q' : α → Mem → Prop} (h : Reaches F m P Q)
    (hP : ∀ mem, P' mem → P mem) (hQ : ∀ a mem, Q a mem → Q' a mem) : Reaches F m P' Q' := by
  intro mem hm
  obtain ⟨a, mem', e, hq⟩ := h mem (hP mem hm)
  exact ⟨a, mem', e, hQ a mem' hq⟩

theorem Runs.reaches {F : Nat} {m : M α} {a : α} {P Q : Mem → Prop} (h : Runs F m a P Q) :
    Reaches F m P (fun b mem => b = a ∧ Q mem) := by
  intro mem hm
  obtain ⟨mem', e, hq⟩ := h mem hm
  exact ⟨a, mem', e, rfl, hq⟩

theorem Reaches.bind_runs {F : Nat} {m : M α} {f : α → M β} {a : α} {P Q : Mem → Prop} {S : β → Mem → Prop}
    (h1 : Runs F m a P Q) (h2 : Reaches F (f a) Q S) : Reaches F (m >>= f) P S :=
  Reaches.bind h1.reaches fun _ mem h => by obtain ⟨rfl, hq⟩ := h; exact h2 mem hq

theorem Reaches.bind_returns {F : Nat} {m : M α} {f : α → M β} {a : α} {H P : Mem → Prop} {S : β → Mem → Prop}
    (h1 : Returns F m a H) (hH : ∀ mem, P mem → H mem) (h2 : Reaches F (f a) P S) : Reaches F (m >>= f) P S :=
  Reaches.bind_runs (h1.runs hH) h2

theorem Reaches.of_returns {F : Nat} {m : M α} {a : α} {H P : Mem → Prop} {S : α → Mem → Prop}
    (h : Returns F m a H) (hH : ∀ mem, P mem → H mem) (hS : ∀ mem, P mem → S a mem) : Reaches F m P S :=
  fun mem hm => ⟨a, mem, h mem (hH mem hm), hS mem hm⟩

theorem Reaches.of_runs {F : Nat} {m : M α} {a : α} {P Q : Mem → Prop} {S : α → Mem → Prop}
    (h : Runs F m a P Q) (hS : ∀ mem, Q mem → S a mem) : Reaches F m P S :=
  fun mem hm => by obtain ⟨mem', e, hq⟩ := h mem hm; exact ⟨a, mem', e, hS mem' hq⟩

/-- `loop_measure` on the passes a loop has left, with fuel `G` above the measure. -/
theorem loopN_measure (body : σ → M (Step σ)) (I : Nat → σ → Mem → Prop) (Q : Nat × σ → Mem → Prop) (F : Nat)
    (hstep : ∀ n s, Reaches F (body s) (I n s) (fun r mem => match r with
      | .next s' => ∃ n', n' < n ∧ I n' s' mem
      | .done e z => Q (e, z) mem)) :
    ∀ G n s, n < G → Reaches F (loopN body G s) (I n s) Q := by
  intro G
  induction G with
  | zero => intro n s h; omega
  | succ G ih =>
    intro n s hG mem hm
    obtain ⟨r, mem1, e1, h1⟩ := hstep n s mem hm
    simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, e1]
    cases r with
    | next s' =>
      obtain ⟨n', hn', hi⟩ := h1
      exact ih n' s' (by omega) mem1 hi
    | done e z => exact ⟨(e, z), mem1, rfl, h1⟩

/-- A loop whose passes each lower a measure below the fuel ends where its
invariant `I` says: each pass from a state `I` holds of either continues to
one of lower measure, or leaves with what `Q` holds of. -/
theorem loop_measure (body : σ → M (Step σ)) (I : Nat → σ → Mem → Prop) (Q : Nat × σ → Mem → Prop) (F : Nat)
    (hstep : ∀ n s, Reaches F (body s) (I n s) (fun r mem => match r with
      | .next s' => ∃ n', n' < n ∧ I n' s' mem
      | .done e z => Q (e, z) mem))
    (n : Nat) (s : σ) (hn : n < F) : Reaches F (Wado.loop s body) (I n s) Q :=
  fun mem hm => loopN_measure body I Q F hstep F n s hn mem hm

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

theorem go_append {β} (f : β → UInt8 → β) (x y : ByteArray) (s : β) :
    go f (x ++ y) (x ++ y).size 0 s = go f y y.size 0 (go f x x.size 0 s) := by
  have get_left : ∀ i < x.size, (x ++ y)[0 + i]! = x[0 + i]! := fun i hi => by
    rw [getElem!_pos (x ++ y) _ (by simp; omega), getElem!_pos x _ (by omega)]
    simp only [Nat.zero_add]; exact ByteArray.getElem_append_left hi
  have get_right : ∀ i < y.size, (x ++ y)[0 + x.size + i]! = y[0 + i]! := fun i hi => by
    rw [getElem!_pos (x ++ y) _ (by simp; omega), getElem!_pos y _ (by omega)]
    rw [ByteArray.getElem_append_right (by omega)]; simp
  rw [ByteArray.size_append, go_add, go_congr _ _ x _ 0 0 _ get_left, go_congr _ _ y _ _ 0 _ get_right]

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

theorem toNat_ofNat (k : Nat) (hk : k < 2 ^ 32) : (Int32.ofNat k).toBitVec.toNat = k := by
  rw [show (Int32.ofNat k).toBitVec.toNat = k % 2 ^ 32 from rfl, Nat.mod_eq_of_lt hk]
theorem u32_lit (k : Nat) : (no_index (OfNat.ofNat k) : UInt32) = UInt32.ofNat k := rfl
theorem u64_lit (k : Nat) : (no_index (OfNat.ofNat k) : UInt64) = UInt64.ofNat k := rfl
theorem i64_lit (k : Nat) : (no_index (OfNat.ofNat k) : Int64) = Int64.ofNat k := rfl

theorem i32_add (a b : Nat) : Int32.ofNat a + Int32.ofNat b = Int32.ofNat (a + b) :=
  (Int32.ofNat_add a b).symm

theorem i32_sub (a b : Nat) (h : b ≤ a) : Int32.ofNat a - Int32.ofNat b = Int32.ofNat (a - b) :=
  (Int32.ofNat_sub a b h).symm

theorem i32_mul (a b : Nat) : Int32.ofNat a * Int32.ofNat b = Int32.ofNat (a * b) :=
  (Int32.ofNat_mul a b).symm

theorem i32_ofNat_inj {a b : Nat} (h : Int32.ofNat a = Int32.ofNat b) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    a = b := by
  have := congrArg (fun x : Int32 => x.toUInt32.toNat) h
  simp only [Int32.toUInt32_ofNat', UInt32.toNat_ofNat', Nat.reducePow] at this
  omega

theorem u64_add (a b : Nat) : UInt64.ofNat a + UInt64.ofNat b = UInt64.ofNat (a + b) :=
  (UInt64.ofNat_add a b).symm

theorem u64_mul (a b : Nat) : UInt64.ofNat a * UInt64.ofNat b = UInt64.ofNat (a * b) :=
  (UInt64.ofNat_mul a b).symm

theorem i32_lt (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    (Int32.ofNat a < Int32.ofNat b) = (a < b) := propext (Int32.ofNat_lt_iff_lt ha hb)

theorem i32_le (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    (Int32.ofNat a ≤ Int32.ofNat b) = (a ≤ b) := propext (Int32.ofNat_le_iff_le ha hb)

theorem i64_mul (a b : Nat) : Int64.ofNat a * Int64.ofNat b = Int64.ofNat (a * b) :=
  (Int64.ofNat_mul a b).symm

theorem i64_lt (a b : Nat) (ha : a < 2 ^ 63) (hb : b < 2 ^ 63) :
    (Int64.ofNat a < Int64.ofNat b) = (a < b) := propext (Int64.ofNat_lt_iff_lt ha hb)

theorem i64_le (a b : Nat) (ha : a < 2 ^ 63) (hb : b < 2 ^ 63) :
    (Int64.ofNat a ≤ Int64.ofNat b) = (a ≤ b) := propext (Int64.ofNat_le_iff_le ha hb)

theorem cast_i32_i64 (n : Nat) (h : n < 2 ^ 31) : (Wado.cast (Int32.ofNat n) : Int64) = Int64.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h, Int64.ofInt_eq_ofNat]

theorem cast_i64_i32 (n : Nat) (h : n < 2 ^ 31) : (Wado.cast (Int64.ofNat n) : Int32) = Int32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int64.toInt_ofNat_of_lt (by omega : n < 2 ^ 63),
    Int32.ofInt_eq_ofNat]

theorem i32_beq (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    (Int32.ofNat a == Int32.ofNat b) = decide (a = b) := by
  by_cases h : a = b
  · subst h; simp
  · have : Int32.ofNat a ≠ Int32.ofNat b := by
      intro e; have := congrArg Int32.toInt e
      rw [Int32.toInt_ofNat_of_lt ha, Int32.toInt_ofNat_of_lt hb] at this; omega
    simp [h, this]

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

theorem i32_shr (n k : Nat) (h : n < 2 ^ 31) (hk : k < 32) :
    Int32.ofNat n >>> Int32.ofNat k = Int32.ofNat (n / 2 ^ k) := by
  apply Int32.toBitVec_inj.mp
  have hs : (Int32.ofNat k).toBitVec.smod 32 = BitVec.ofNat 32 k := by
    revert k; decide
  rw [Int32.toBitVec_shiftRight, hs,
    show (Int32.ofNat n).toBitVec = BitVec.ofNat 32 n from rfl,
    show (Int32.ofNat (n / 2 ^ k)).toBitVec = BitVec.ofNat 32 (n / 2 ^ k) from rfl]
  apply BitVec.eq_of_toNat_eq
  have hm : (BitVec.ofNat 32 n).msb = false := by
    rw [BitVec.msb_eq_decide]; simp; omega
  have hp : 0 < 2 ^ k := Nat.two_pow_pos k
  rw [BitVec.sshiftRight', BitVec.toNat_sshiftRight_of_msb_false hm]
  simp [Nat.shiftRight_eq_div_pow, Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega),
    Nat.mod_eq_of_lt (show n < 2 ^ 32 by omega)]
  exact (Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Nat.div_le_self n _) (by omega))).symm

theorem i32_and_low (n k : Nat) (hk : k ≤ 31) :
    Int32.ofNat n &&& Int32.ofNat (2 ^ k - 1) = Int32.ofNat (n % 2 ^ k) := by
  have hk2 : 2 ^ k ≤ 2 ^ 31 := Nat.pow_le_pow_right (by decide) hk
  apply Int32.toBitVec_inj.mp
  rw [Int32.toBitVec_and,
    show (Int32.ofNat n).toBitVec = BitVec.ofNat 32 n from rfl,
    show (Int32.ofNat (2 ^ k - 1)).toBitVec = BitVec.ofNat 32 (2 ^ k - 1) from rfl,
    show (Int32.ofNat (n % 2 ^ k)).toBitVec = BitVec.ofNat 32 (n % 2 ^ k) from rfl]
  apply BitVec.eq_of_toNat_eq
  simp only [BitVec.toNat_and, BitVec.toNat_ofNat, Nat.mod_eq_of_lt (show 2 ^ k - 1 < 2 ^ 32 by omega),
    Nat.and_two_pow_sub_one_eq_mod]
  rw [Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 (by omega : k ≤ 32)),
    Nat.mod_eq_of_lt (Nat.lt_of_lt_of_le (Nat.mod_lt _ (Nat.two_pow_pos k)) (by omega))]

theorem i32_and_one (n : Nat) :
    Int32.ofNat n &&& Int32.ofNat 1 = Int32.ofNat (n % 2) :=
  i32_and_low n 1 (by decide)

theorem i32_xor (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    Int32.ofNat a ^^^ Int32.ofNat b = Int32.ofNat (a ^^^ b) := by
  apply Int32.toBitVec_inj.mp
  rw [Int32.toBitVec_xor,
    show (Int32.ofNat a).toBitVec = BitVec.ofNat 32 a from rfl,
    show (Int32.ofNat b).toBitVec = BitVec.ofNat 32 b from rfl,
    show (Int32.ofNat (a ^^^ b)).toBitVec = BitVec.ofNat 32 (a ^^^ b) from rfl]
  apply BitVec.eq_of_toNat_eq
  simp only [BitVec.toNat_xor, BitVec.toNat_ofNat, Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb,
    Nat.mod_eq_of_lt (Nat.xor_lt_two_pow ha hb)]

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

theorem u32_beq (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    (UInt32.ofNat a == UInt32.ofNat b) = decide (a = b) := by
  by_cases h : a = b
  · subst h; simp
  · have : UInt32.ofNat a ≠ UInt32.ofNat b := by
      intro e; have := congrArg UInt32.toNat e
      rw [UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb] at this
      omega
    simp [h, this]

theorem u32_and_one (n : Nat) : UInt32.ofNat n &&& UInt32.ofNat 1 = UInt32.ofNat (n % 2) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_and, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    Nat.and_one_is_mod]
  omega

theorem u32_shr (n k : Nat) (h : n < 2 ^ 32) (hk : k < 32) :
    UInt32.ofNat n >>> UInt32.ofNat k = UInt32.ofNat (n / 2 ^ k) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_shiftRight, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    Nat.mod_eq_of_lt h, Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega), Nat.mod_eq_of_lt hk,
    Nat.shiftRight_eq_div_pow,
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Nat.div_le_self n _) h)]

theorem u32_shl (n k : Nat) (hk : k < 32) :
    UInt32.ofNat n <<< UInt32.ofNat k = UInt32.ofNat (n * 2 ^ k) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_shiftLeft, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega), Nat.mod_eq_of_lt hk, Nat.shiftLeft_eq,
    Nat.mod_mul_mod]

theorem u32_or_bit (r b : Nat) (hb : b < 2) (hr : 2 * r + b < 2 ^ 32) :
    UInt32.ofNat (2 * r) ||| UInt32.ofNat b = UInt32.ofNat (2 * r + b) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_or, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    Nat.mod_eq_of_lt (by omega : 2 * r < 2 ^ 32), Nat.mod_eq_of_lt (by omega : b < 2 ^ 32), Nat.mod_eq_of_lt hr]
  have := Nat.two_pow_add_eq_or_of_lt (show b < 2 ^ 1 by omega) r
  simp only [Nat.pow_one] at this
  omega

theorem u64_shr (n k : Nat) (h : n < 2 ^ 64) (hk : k < 64) :
    UInt64.ofNat n >>> UInt64.ofNat k = UInt64.ofNat (n / 2 ^ k) := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_shiftRight, UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat',
    Nat.mod_eq_of_lt h, Nat.mod_eq_of_lt (show k < 2 ^ 64 by omega), Nat.mod_eq_of_lt hk,
    Nat.shiftRight_eq_div_pow,
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Nat.div_le_self n _) h)]

theorem u64_shl (n k : Nat) (hk : k < 64) :
    UInt64.ofNat n <<< UInt64.ofNat k = UInt64.ofNat (n * 2 ^ k) := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_shiftLeft, UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat',
    Nat.mod_eq_of_lt (show k < 2 ^ 64 by omega), Nat.mod_eq_of_lt hk, Nat.shiftLeft_eq,
    Nat.mod_mul_mod]

/-- `a ||| c * 2 ^ k` adds where the two share no bit. -/
theorem u64_or_shl (a c k : Nat) (ha : a < 2 ^ k) (hk : k < 64) (hc : c * 2 ^ k < 2 ^ 64) :
    UInt64.ofNat a ||| UInt64.ofNat c <<< UInt64.ofNat k = UInt64.ofNat (c * 2 ^ k + a) := by
  rw [u64_shl c k hk]
  apply UInt64.toNat_inj.mp
  have hk2 : 2 ^ k ≤ 2 ^ 64 := Nat.pow_le_pow_right (by decide) (by omega)
  have hsplit : 2 ^ 64 = 2 ^ (64 - k) * 2 ^ k := by rw [← Nat.pow_add]; congr 1; omega
  have hroom : c * 2 ^ k + 2 ^ k ≤ 2 ^ 64 := by
    have h1 : c < 2 ^ (64 - k) := Nat.lt_of_mul_lt_mul_right (hsplit ▸ hc)
    rw [hsplit, ← Nat.succ_mul]; exact Nat.mul_le_mul_right _ h1
  have := Nat.mul_comm c (2 ^ k)
  rw [UInt64.toNat_or, UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat',
    Nat.mod_eq_of_lt (by omega : a < 2 ^ 64), Nat.mod_eq_of_lt hc, Nat.mul_comm c,
    Nat.or_comm, ← Nat.two_pow_add_eq_or_of_lt ha, Nat.mod_eq_of_lt (by omega)]

/-- Masking to the low `k` bits, as `low_bits` does. -/
theorem u64_low (n k : Nat) (h : n < 2 ^ 64) (hk : k < 64) :
    UInt64.ofNat n &&& (UInt64.ofNat 1 <<< UInt64.ofNat k - UInt64.ofNat 1) = UInt64.ofNat (n % 2 ^ k) := by
  rw [u64_shl 1 k hk, Nat.one_mul]
  have hk2 : 2 ^ k < 2 ^ 64 := Nat.pow_lt_pow_right (by decide) hk
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_and, UInt64.toNat_sub_of_le _ _ (by
      rw [UInt64.le_iff_toNat_le, UInt64.toNat_ofNat', UInt64.toNat_ofNat']
      rw [Nat.mod_eq_of_lt (by decide : 1 < 2 ^ 64), Nat.mod_eq_of_lt hk2]; exact Nat.two_pow_pos k),
    UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat', Nat.mod_eq_of_lt h,
    Nat.mod_eq_of_lt hk2, Nat.mod_eq_of_lt (by decide : 1 < 2 ^ 64), Nat.and_two_pow_sub_one_eq_mod,
    UInt64.toNat_ofNat', Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Nat.mod_le _ _) h)]

theorem u64_and_255 (x : Nat) (h : x < 2 ^ 64) : UInt64.ofNat x &&& UInt64.ofNat 255 = UInt64.ofNat (x % 256) := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_and, UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat', Nat.mod_eq_of_lt h,
    show 255 % 2 ^ 64 = 2 ^ 8 - 1 by decide, Nat.and_two_pow_sub_one_eq_mod]
  omega

theorem cast_u64_i32 (n : Nat) (h : n < 2 ^ 31) : (Wado.cast (UInt64.ofNat n) : Int32) = Int32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.toNat_ofNat', Int32.ofInt_eq_ofNat]
  rw [Nat.mod_eq_of_lt (by omega)]

theorem add_two_pow (a i : Nat) (h : a < 2 ^ i) : a + 2 ^ i = a ^^^ 2 ^ i := by
  apply Nat.eq_of_testBit_eq
  intro j
  rw [Nat.testBit_xor, Nat.testBit_two_pow, Nat.add_comm, ← Nat.mul_one (2 ^ i),
    Nat.testBit_two_pow_mul_add 1 h]
  by_cases hj : j < i
  · simp [hj, show i ≠ j by omega]
  · have : a < 2 ^ j := Nat.lt_of_lt_of_le h (Nat.pow_le_pow_right (by decide) (by omega))
    simp only [hj, ↓reduceIte, Nat.testBit_lt_two_pow this, Bool.false_xor]
    by_cases e : i = j
    · subst e; simp
    · obtain ⟨k, hk⟩ : ∃ k, j - i = k + 1 := ⟨j - i - 1, by omega⟩
      simp [e, hk, Nat.testBit_add_one]

theorem u32_add_two_pow (a i : Nat) (h : a < 2 ^ i) (hi : i < 32) :
    UInt32.ofNat (a + 2 ^ i) = UInt32.ofNat a ^^^ UInt32.ofNat (2 ^ i) := by
  have h2 : 2 ^ i < 2 ^ 32 := Nat.pow_lt_pow_right (by decide) hi
  have h3 : 2 ^ i * 2 ≤ 2 ^ 32 := Nat.pow_succ 2 i ▸ Nat.pow_le_pow_right (by decide) hi
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_xor, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    Nat.mod_eq_of_lt (by omega), Nat.mod_eq_of_lt (by omega), Nat.mod_eq_of_lt h2,
    add_two_pow a i h]

theorem u32_rem (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) (h0 : b ≠ 0) :
    WDiv.rem (UInt32.ofNat a) (UInt32.ofNat b) = (pure (UInt32.ofNat (a % b)) : M UInt32) := by
  have : (UInt32.ofNat b == 0) = false := by
    simp; intro e; have := congrArg UInt32.toNat e; simp [Nat.mod_eq_of_lt hb] at this; omega
  simp only [WDiv.rem, this, Bool.false_eq_true, ↓reduceIte, UInt32.ofNat_mod ha hb]

theorem i32_rem (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) (h1 : 0 < b) :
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

theorem i32_div (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) (hb0 : 0 < b) :
    (WDiv.div (Int32.ofNat a) (Int32.ofNat b) : M Int32) = pure (Int32.ofNat (a / b)) := by
  have hne : Int32.ofNat b ≠ 0 := by
    intro e; have := congrArg Int32.toInt e
    rw [Int32.toInt_ofNat_of_lt hb] at this; simp at this; omega
  have hmin : Int32.ofNat a ≠ Int32.minValue := by
    intro e; have := congrArg Int32.toInt e
    rw [Int32.toInt_ofNat_of_lt ha] at this; simp at this
  have hmin' : (Int32.ofNat a == Int32.minValue) = false := by simp [hmin]
  simp only [WDiv.div, beq_iff_eq, hne, ↓reduceIte, hmin', Bool.false_and, Bool.false_eq_true]
  congr 1
  apply Int32.toInt_inj.mp
  rw [Int32.toInt_div, Int32.toInt_ofNat_of_lt ha, Int32.toInt_ofNat_of_lt hb,
    Int32.toInt_ofNat_of_lt (Nat.lt_of_le_of_lt (Nat.div_le_self a b) ha)]
  simp only [Int.tdiv]
  have hq : a / b < 2 ^ 31 := Nat.lt_of_le_of_lt (Nat.div_le_self a b) ha
  generalize a / b = q at hq ⊢
  simp only [Int.bmod, Int.ofNat_eq_natCast]
  split <;> omega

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

/-- Four bytes, most significant first. -/
theorem be32 (a b c d : UInt8) :
    ((Wado.cast a : UInt32) <<< 24 ||| (Wado.cast b : UInt32) <<< 16 ||| (Wado.cast c : UInt32) <<< 8 |||
      (Wado.cast d : UInt32)) = UInt32.ofNat (((a.toNat * 256 + b.toNat) * 256 + c.toNat) * 256 + d.toNat) := by
  have ha := UInt8.toNat_lt a
  have hb := UInt8.toNat_lt b
  have hc := UInt8.toNat_lt c
  have hd := UInt8.toNat_lt d
  apply UInt32.toNat_inj.mp
  simp only [cast_u8_u32, UInt32.toNat_or, UInt32.toNat_shiftLeft, UInt8.toNat_toUInt32, UInt32.toNat_ofNat',
    show UInt32.toNat 24 % 32 = 24 from rfl, show UInt32.toNat 16 % 32 = 16 from rfl,
    show UInt32.toNat 8 % 32 = 8 from rfl, Nat.shiftLeft_eq]
  rw [Nat.mod_eq_of_lt (show a.toNat * 2 ^ 24 < 2 ^ 32 by omega),
    Nat.mod_eq_of_lt (show b.toNat * 2 ^ 16 < 2 ^ 32 by omega), Nat.mod_eq_of_lt (show c.toNat * 2 ^ 8 < 2 ^ 32 by omega),
    Nat.mul_comm a.toNat, ← Nat.two_pow_add_eq_or_of_lt (show b.toNat * 2 ^ 16 < 2 ^ 24 by omega),
    show 2 ^ 24 * a.toNat + b.toNat * 2 ^ 16 = 2 ^ 16 * (a.toNat * 2 ^ 8 + b.toNat) by omega,
    ← Nat.two_pow_add_eq_or_of_lt (show c.toNat * 2 ^ 8 < 2 ^ 16 by omega),
    show 2 ^ 16 * (a.toNat * 2 ^ 8 + b.toNat) + c.toNat * 2 ^ 8
      = 2 ^ 8 * ((a.toNat * 2 ^ 8 + b.toNat) * 2 ^ 8 + c.toNat) by omega,
    ← Nat.two_pow_add_eq_or_of_lt hd]
  omega

theorem cast_i32_u64 (n : Nat) (h : n < 2 ^ 31) :
    (Wado.cast (Int32.ofNat n) : UInt64) = UInt64.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h, UInt64.ofInt]
  congr 1; omega

theorem cast_i32_u32 (n : Nat) (h : n < 2 ^ 31) :
    (Wado.cast (Int32.ofNat n) : UInt32) = UInt32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h, UInt32.ofInt]
  congr 1; omega

theorem cast_i32_u8 (n : Nat) (h : n < 2 ^ 8) : (Wado.cast (Int32.ofNat n) : UInt8) = UInt8.ofNat n := by
  have h31 : n < 2 ^ 31 := by omega
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h31, UInt8.ofInt]
  congr 1; omega

theorem cast_i32_u16 (n : Nat) (h : n < 2 ^ 16) :
    (Wado.cast (Int32.ofNat n) : UInt16) = UInt16.ofNat n := by
  have h31 : n < 2 ^ 31 := by omega
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h31, UInt16.ofInt]
  congr 1; omega

theorem cast_u32_u64 (n : Nat) (h : n < 2 ^ 32) :
    (Wado.cast (UInt32.ofNat n) : UInt64) = UInt64.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt, UInt32.toNat_ofNat']
  congr 1; omega

theorem cast_u32_i32 (n : Nat) : (Wado.cast (UInt32.ofNat n) : Int32) = Int32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.toNat_ofNat', Int32.ofInt_eq_ofNat]
  apply Int32.toBitVec_inj.mp
  apply BitVec.eq_of_toNat_eq
  simp [BitVec.toNat_ofNat]

theorem cast_u64_u32 (n : Nat) : (Wado.cast (UInt64.ofNat n) : UInt32) = UInt32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.ofInt, UInt64.toNat_ofNat']
  apply UInt32.toNat_inj.mp
  simp
  omega

theorem cast_u64_u8 (n : Nat) : (Wado.cast (UInt64.ofNat n) : UInt8) = UInt8.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt8.ofInt, UInt64.toNat_ofNat']
  apply UInt8.toNat_inj.mp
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

theorem Holds.sub {P lo hi lo' hi' : Nat} {data : ByteArray} {mem : Mem} (h : Holds P data lo hi mem)
    (hl : lo ≤ lo') (hh : hi' ≤ hi) : Holds P data lo' hi' mem :=
  ⟨by have := h.1; omega, by have := h.2.1; omega, fun k h1 h2 => h.2.2 k (by omega) (by omega)⟩

/-- Memory holds no bytes wherever it reaches. -/
theorem Holds.empty {P : Nat} {mem : Mem} (h1 : P ≤ mem.bytes.size) (h2 : P ≤ 2 ^ 32) :
    Holds P .empty 0 ByteArray.empty.size mem :=
  ⟨by simpa using h1, by simpa using h2, fun k _ hk => absurd hk (by simp)⟩

/-- Two byte arrays held one after the other hold their concatenation. -/
theorem Holds.append {P : Nat} {a b : ByteArray} {mem : Mem} (ha : Holds P a 0 a.size mem)
    (hb : Holds (P + a.size) b 0 b.size mem) : Holds P (a ++ b) 0 (a ++ b).size mem := by
  obtain ⟨-, -, a3⟩ := ha
  obtain ⟨b1, b2, b3⟩ := hb
  rw [ByteArray.size_append]
  refine ⟨by omega, by omega, fun k _ hk => ?_⟩
  rw [getElem!_pos _ k (by rw [ByteArray.size_append]; omega)]
  by_cases h : k < a.size
  · rw [ByteArray.getElem_append_left h, ← getElem!_pos a k h]
    exact a3 k (Nat.zero_le _) h
  · rw [ByteArray.getElem_append_right (by omega), ← getElem!_pos b _ (by omega),
      show P + k = P + a.size + (k - a.size) by omega]
    exact b3 (k - a.size) (Nat.zero_le _) (by omega)

theorem address_ofNat {p : Nat} (h : p < 2 ^ 32) : address (Int32.ofNat p) = p := Nat.mod_eq_of_lt h

theorem address_add (P q : Nat) (h : P + q < 2 ^ 32) :
    address (Int32.ofNat P + Int32.ofNat q) = P + q := by
  simp only [address, Int32.toBitVec_add, BitVec.toNat_add]
  rw [show (Int32.ofNat P).toBitVec.toNat = P % 2 ^ 32 from rfl,
    show (Int32.ofNat q).toBitVec.toNat = q % 2 ^ 32 from rfl]
  omega

/-- A load of `data[q .. q + width)` from memory that holds it. -/
theorem load_returns [Bits α] (P q : Nat) (data : ByteArray) (lo hi F : Nat)
    (hq : lo ≤ q) (hw : q + Bits.width α ≤ hi) (hw1 : 0 < Bits.width α) :
    Returns F (Builtin.load (α := α) (Int32.ofNat P + Int32.ofNat q))
      (Bits.ofNat (digits 8 (fun k => data[q + k]!.toNat) (Bits.width α))) (Holds P data lo hi) := by
  intro mem ⟨hsz, h32, hb⟩
  have ha := address_add P q (by omega)
  have hd : (List.range (Bits.width α)).foldr (fun k acc => acc * 256 + mem.bytes[P + q + k]!.toNat) 0
      = digits 8 (fun k => data[q + k]!.toNat) (Bits.width α) := by
    rw [foldr_digits, Nat.zero_mul, Nat.add_zero]
    apply digits_congr; intro k hk; rw [Nat.add_assoc, (hb (q + k) (by omega) (by omega)).1]
  rw [Builtin.load_ok _ _ _ (by rw [ha]; omega)
    (fun k hk => by rw [ha, Nat.add_assoc]; exact (hb (q + k) (by omega) (by omega)).2), ha, hd]

theorem load_u8_returns (P q : Nat) (data : ByteArray) (lo hi F : Nat) (hq : lo ≤ q) (hw : q < hi) :
    Returns F (Builtin.load (α := UInt8) (Int32.ofNat P + Int32.ofNat q)) data[q]! (Holds P data lo hi) := by
  have h := load_returns (α := UInt8) P q data lo hi F hq hw (by decide)
  simpa [show Bits.width UInt8 = 1 from rfl, digits, Bits.ofNat] using h

/-! ## Linear memory written -/

/-- `mem'` is `mem` with the `w` bytes of `n`, least significant first,
written from `a`, as `store_ok` leaves it. -/
def Stored (a w n : Nat) (mem mem' : Mem) : Prop :=
  mem'.bytes.size = mem.bytes.size ∧ mem'.written.size = mem.written.size ∧
    mem'.blocks = mem.blocks ∧ mem'.globals = mem.globals ∧ mem'.cells = mem.cells ∧
    ∀ j, if a ≤ j ∧ j < a + w then mem'.bytes[j]! = UInt8.ofNat (n / 256 ^ (j - a)) ∧ mem'.written[j]! = 1
      else mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!

theorem store_runs [Bits α] (addr : Int32) (v : α) (F : Nat) (P : Mem → Prop)
    (hin : ∀ mem, P mem → address addr + Bits.width α ≤ mem.bytes.size ∧
      address addr + Bits.width α ≤ mem.written.size) :
    Runs F (Builtin.store addr v) ()
      P (fun mem' => ∃ mem, P mem ∧ Stored (address addr) (Bits.width α) (Bits.toNat v) mem mem') := by
  intro mem hm
  obtain ⟨mem', e, h⟩ := Builtin.store_ok addr v mem F (hin mem hm).1 (hin mem hm).2
  exact ⟨mem', e, mem, hm, h⟩

/-- `mem'` is `mem` with at most the `w` bytes from `a` changed. -/
def Touched (a w : Nat) (mem mem' : Mem) : Prop :=
  mem'.bytes.size = mem.bytes.size ∧ mem'.written.size = mem.written.size ∧
    mem'.blocks = mem.blocks ∧ mem'.globals = mem.globals ∧ mem'.cells = mem.cells ∧
    ∀ j, ¬ (a ≤ j ∧ j < a + w) → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!

theorem Touched.refl (a w : Nat) (m : Mem) : Touched a w m m :=
  ⟨rfl, rfl, rfl, rfl, rfl, fun _ _ => ⟨rfl, rfl⟩⟩

theorem Touched.trans {a w : Nat} {m1 m2 m3 : Mem} (h1 : Touched a w m1 m2) (h2 : Touched a w m2 m3) :
    Touched a w m1 m3 := by
  obtain ⟨a1, a2, a3, a4, a5, aj⟩ := h1
  obtain ⟨b1, b2, b3, b4, b5, bj⟩ := h2
  exact ⟨b1.trans a1, b2.trans a2, b3.trans a3, b4.trans a4, b5.trans a5,
    fun j hj => ⟨(bj j hj).1.trans (aj j hj).1, (bj j hj).2.trans (aj j hj).2⟩⟩

theorem Touched.widen {a w a' w' : Nat} {m1 m2 : Mem} (h : Touched a w m1 m2) (h1 : a' ≤ a)
    (h2 : a + w ≤ a' + w') : Touched a' w' m1 m2 := by
  obtain ⟨a1, a2, a3, a4, a5, aj⟩ := h
  exact ⟨a1, a2, a3, a4, a5, fun j hj => aj j (by omega)⟩

theorem bytes_ext {x y : ByteArray} (hs : x.size = y.size) (h : ∀ j, j < x.size → x[j]! = y[j]!) : x = y := by
  apply ByteArray.ext
  apply Array.ext hs
  intro i hi hi'
  have hx : i < x.size := hi
  have hy : i < y.size := hi'
  have := h i hx
  rw [getElem!_pos x i hx, getElem!_pos y i hy] at this
  exact this

/-- A write of no bytes changes nothing. -/
theorem Touched.zero {a : Nat} {m m' : Mem} (h : Touched a 0 m m') : m' = m := by
  obtain ⟨h1, h2, h3, h4, h5, hj⟩ := h
  have hb := bytes_ext h1 fun j _ => (hj j (by omega)).1
  have hw := bytes_ext h2 fun j _ => (hj j (by omega)).2
  cases m; cases m'
  simp_all

theorem Stored.touched {a w n : Nat} {mem mem' : Mem} (hs : Stored a w n mem mem') : Touched a w mem mem' := by
  obtain ⟨h1, h2, h3, h4, h5, hj⟩ := hs
  refine ⟨h1, h2, h3, h4, h5, fun j hn => ?_⟩
  have := hj j
  simp only [hn, ↓reduceIte] at this
  exact this

/-- A byte range a write missed holds what it held. -/
theorem Holds.touched {P lo hi a w : Nat} {data : ByteArray} {mem mem' : Mem} (hs : Touched a w mem mem')
    (hd : a + w ≤ P + lo ∨ P + hi ≤ a) (h : Holds P data lo hi mem) : Holds P data lo hi mem' := by
  obtain ⟨hsz, -, -, -, -, hj⟩ := hs
  obtain ⟨h1, h2, h3⟩ := h
  refine ⟨hsz ▸ h1, h2, fun k hk1 hk2 => ?_⟩
  rw [(hj (P + k) (by omega)).1, (hj (P + k) (by omega)).2]
  exact h3 k hk1 hk2

theorem extract_get! (data : ByteArray) (a b k : Nat) (hk : k < (data.extract a b).size) :
    (data.extract a b)[k]! = data[a + k]! := by
  rw [getElem!_pos _ k hk, ByteArray.getElem_extract, getElem!_pos data (a + k) (by simp at hk; omega)]

/-- `memory_copy` of `n` bytes of `data` from `S + q` to `D` leaves them at
`D`, and touches nothing else. -/
theorem copy_runs (D S q n F : Nat) (data : ByteArray) (P : Mem → Prop)
    (hP : ∀ mem, P mem → Holds S data 0 data.size mem ∧ D + n ≤ mem.bytes.size ∧ D + n ≤ mem.written.size)
    (hq : q + n ≤ data.size) (hS : S + data.size < 2 ^ 32) (hD : D + n < 2 ^ 32) :
    Runs F (Builtin.memory_copy (Int32.ofNat D) (Int32.ofNat (S + q)) (Int32.ofNat n)) ()
      P (fun mem' => ∃ mem, P mem ∧ Touched D n mem mem' ∧ Holds D (data.extract q (q + n)) 0 n mem') := by
  intro mem hm
  obtain ⟨⟨hs1, hs2, hs3⟩, hd1, hd2⟩ := hP mem hm
  have aD : address (Int32.ofNat D) = D := address_ofNat (by omega)
  have aN : address (Int32.ofNat n) = n := address_ofNat (by omega)
  have aS : address (Int32.ofNat (S + q)) = S + q := address_ofNat (by omega)
  have hws : n = 0 ∨ S + q + n ≤ mem.written.size := by
    rcases Nat.eq_zero_or_pos n with h | h
    · exact .inl h
    · refine .inr (Nat.le_of_not_lt fun hn => ?_)
      have := (hs3 (q + n - 1) (Nat.zero_le _) (by omega)).2
      rw [getElem!_neg _ _ (by omega)] at this
      exact absurd this (by decide)
  obtain ⟨mem', e, m1, m2, m3, m4, m5, hj⟩ := Builtin.memory_copy_ok (Int32.ofNat D)
    (Int32.ofNat (S + q)) (Int32.ofNat n) mem F (by rw [aD, aN]; exact hd1)
    (by rw [aS, aN]; omega) (by rw [aD, aN]; exact hd2) (by rw [aS, aN]; exact hws)
  refine ⟨mem', e, mem, hm, ⟨m1, m2, m3, m4, m5, fun j hn => ?_⟩, by omega, by omega, fun k _ hk => ?_⟩
  · have := hj j
    rw [aD, aN] at this
    simp only [hn, ↓reduceIte] at this
    exact this
  · have := hj (D + k)
    rw [aD, aN, aS] at this
    simp only [show D ≤ D + k ∧ D + k < D + n by omega, and_self, ↓reduceIte, show D + k - D = k by omega,
      Nat.add_assoc] at this
    rw [this.1, this.2, extract_get! data q (q + n) k (by simp; omega), (hs3 (q + k) (Nat.zero_le _) (by omega)).1,
      (hs3 (q + k) (Nat.zero_le _) (by omega)).2]
    exact ⟨rfl, rfl⟩

/-- Linear memory holds the 32-bit word `v`, least significant byte first and
written, at `P + 4 * k` for each `k` that `f` maps to some `v`. -/
def Words (P : Nat) (f : Nat → Option Nat) (mem : Mem) : Prop :=
  ∀ k v, f k = some v → P + 4 * k + 4 ≤ mem.bytes.size ∧ P + 4 * k + 4 ≤ 2 ^ 32 ∧
    ∀ t, t < 4 → mem.bytes[P + 4 * k + t]! = UInt8.ofNat (v / 256 ^ t) ∧ mem.written[P + 4 * k + t]! = 1

/-- A word stored into a table replaces the one at its index and leaves the
others. -/
theorem Words.stored {P k v : Nat} {f : Nat → Option Nat} {mem mem' : Mem} (hs : Stored (P + 4 * k) 4 v mem mem')
    (hsz : P + 4 * k + 4 ≤ mem.bytes.size) (h32 : P + 4 * k + 4 ≤ 2 ^ 32) (h : Words P f mem) :
    Words P (fun j => if j = k then some v else f j) mem' := by
  obtain ⟨hsz', -, -, -, -, hj⟩ := hs
  intro j u hu
  by_cases hjk : j = k
  · subst hjk
    simp only [↓reduceIte, Option.some.injEq] at hu
    subst hu
    refine ⟨by omega, h32, fun t ht => ?_⟩
    have := hj (P + 4 * j + t)
    simp only [show P + 4 * j ≤ P + 4 * j + t ∧ P + 4 * j + t < P + 4 * j + 4 by omega, and_self,
      ↓reduceIte, show P + 4 * j + t - (P + 4 * j) = t by omega] at this
    exact this
  · simp only [hjk, ↓reduceIte] at hu
    obtain ⟨h1, h2, h3⟩ := h j u hu
    refine ⟨by omega, h2, fun t ht => ?_⟩
    have := hj (P + 4 * j + t)
    simp only [show ¬ (P + 4 * k ≤ P + 4 * j + t ∧ P + 4 * j + t < P + 4 * k + 4) by omega,
      ↓reduceIte] at this
    rw [this.1, this.2]
    exact h3 t ht

theorem Words.stored_other {P : Nat} {f : Nat → Option Nat} {a w n : Nat} {mem mem' : Mem}
    (hs : Stored a w n mem mem') (hd : ∀ k v, f k = some v → a + w ≤ P + 4 * k ∨ P + 4 * k + 4 ≤ a)
    (h : Words P f mem) : Words P f mem' := by
  obtain ⟨hsz', -, -, -, -, hj⟩ := hs
  intro j u hu
  obtain ⟨h1, h2, h3⟩ := h j u hu
  have hdj := hd j u hu
  refine ⟨by omega, h2, fun t ht => ?_⟩
  have := hj (P + 4 * j + t)
  simp only [show ¬ (a ≤ P + 4 * j + t ∧ P + 4 * j + t < a + w) by omega, ↓reduceIte] at this
  rw [this.1, this.2]
  exact h3 t ht

/-- The bytes of `v`, read back, are `v` cut to their width. -/
theorem digits_bytes (v : Nat) : ∀ n, digits 8 (fun t => (UInt8.ofNat (v / 256 ^ t)).toNat) n = v % 2 ^ (8 * n)
  | 0 => by simp [digits, Nat.mod_one]
  | n + 1 => by
    have hb : (UInt8.ofNat (v / 256 ^ n)).toNat = v / 2 ^ (8 * n) % 2 ^ 8 := by
      rw [show (256 : Nat) ^ n = 2 ^ (8 * n) by rw [Nat.pow_mul]]
      exact UInt8.toNat_ofNat'
    rw [digits_succ, digits_bytes v n, hb, show 8 * (n + 1) = 8 * n + 8 by omega, Nat.pow_add, Nat.mod_mul,
      Nat.mul_comm (2 ^ (8 * n))]

theorem load_word_returns (P k v F : Nat) (f : Nat → Option Nat) (hk : f k = some v) :
    Returns F (Builtin.load (α := Int32) (Int32.ofNat (P + 4 * k))) (Int32.ofNat v) (Words P f) := by
  intro mem hm
  obtain ⟨h1, h2, h3⟩ := hm k v hk
  have ha : address (Int32.ofNat (P + 4 * k)) = P + 4 * k := address_ofNat (by omega)
  rw [Builtin.load_ok _ _ _ (by rw [ha]; exact h1) (fun t ht => by rw [ha]; exact (h3 t ht).2), ha]
  have hd : (List.range (Bits.width Int32)).foldr (fun t acc => acc * 256 + mem.bytes[P + 4 * k + t]!.toNat) 0
      = v % 2 ^ 32 := by
    rw [foldr_digits, Nat.zero_mul, Nat.add_zero, ← digits_bytes v 4]
    exact digits_congr _ _ _ _ (fun t ht => by rw [(h3 t ht).1])
  have hv : (Bits.ofNat (v % 2 ^ 32) : Int32) = Int32.ofNat v := by
    apply Int32.toBitVec_inj.mp
    show BitVec.ofNat 32 (v % 2 ^ 32) = BitVec.ofNat 32 v
    apply BitVec.eq_of_toNat_eq
    simp
  rw [hd, hv]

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

/-! ## Filling an array -/

/-- Filling an array of `v`s with `v` leaves it as it was: what `array_fill`
does to the array `array_new` makes, where `v` is the element's default. -/
theorem fill_replicate {α : Type} (n o : Nat) (v : α) :
    ∀ l : List Nat, l.foldl (fun acc k => acc.set! (o + k) v) (Array.replicate n v) = Array.replicate n v
  | [] => rfl
  | k :: l => by
    have hs : (Array.replicate n v).set! (o + k) v = Array.replicate n v := by
      apply Array.ext
      · simp
      · intro j h1 h2
        simp only [Array.set!]
        rw [Array.getElem_setIfInBounds (by simpa using h2)]
        simp
    rw [List.foldl_cons, hs]
    exact fill_replicate n o v l

end Wado
