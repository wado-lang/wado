import TranslatedHuffmanLimit

/-!
# `clamped_depths` and `assign_lengths`, which `build_huffman_tree` runs

`clamped_depths` counts the tree's depths clamped to `max_bits`. Depths that
fill the Kraft sum exactly give counts that `limit_counts` takes.
`assign_lengths` hands the lengths of the counts `limit_counts` leaves to the
ranked symbols, which then fill the Kraft sum as the counts do.
-/

open Wado Translated TranslatedStep TranslatedMatcher TranslatedHuffman TranslatedHuffmanTree TranslatedHuffmanLimit

namespace TranslatedHuffmanBuild

theorem rows_push (l : Rows) (vs : List Row) (h : RowsHold l vs) (hc : l.repr.size < 2 ^ 30)
    (ht : vs.length < 2 ^ 28) (v : Row) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>::push» l v = pure ((), l') ∧
      RowsHold l' (vs ++ [v]) ∧ l'.repr.size < 2 ^ 30 := by
  obtain ⟨hu, hsz, hsm, hd⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hsz hd hc
  subst hu
  have set_hold : ∀ r : Array (Option Row), vs.length < r.size → r.size < 2 ^ 30 →
      (∀ k (hk : k < vs.length), r[k]? = some (some vs[k])) →
      RowsHold ⟨r.set! vs.length (some v), Int32.ofNat (vs.length + 1)⟩ (vs ++ [v]) ∧
        (r.set! vs.length (some v)).size < 2 ^ 30 := by
    intro r hr hrc hrd
    refine ⟨⟨by simp, by simp; omega, by simp; omega, fun k hk => ?_⟩, by simp; omega⟩
    simp only [Array.set!_eq_setIfInBounds, Array.getElem?_setIfInBounds]
    by_cases e : vs.length = k
    · subst e; simp [hr]
    · simp only [e, ↓reduceIte]
      simp only [List.length_append, List.length_singleton] at hk
      rw [List.getElem_append_left (by omega)]; exact hrd k (by omega)
  by_cases hg : vs.length < repr.size
  · obtain ⟨h1, h2⟩ := set_hold repr hg hc hd
    refine ⟨_, ?_, h1, h2⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>::push»,
      «core:prelude/array.wado/Array<[i32,i32,i32]>::len», Builtin.array_len,
      «core:prelude/array.wado/Array<[i32,i32,i32]>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg,
      Builtin.array_set, Int32.toInt_ofNat_of_lt (show vs.length < 2 ^ 31 by omega), Int.toNat_natCast, and_self]
    rfl
  · have hcp : ∀ k (hk : k < vs.length),
        (copied (Array.replicate (max (repr.size * 2) 4) default) 0 repr 0 vs.length)[k]? = some (some vs[k]) := by
      intro k hk
      have hgq := hd k hk
      rw [getElem?_pos _ k (by simp; omega), ← getElem!_pos _ k (by simp; omega),
        copied_get _ _ _ _ _ _ (by simp; omega)]
      simp only [Nat.zero_le, Nat.zero_add, Nat.sub_zero, hk, show k < repr.size by omega, and_self, ↓reduceIte]
      rw [getElem!_pos repr k (by omega)]
      rw [getElem?_pos repr k (by omega)] at hgq
      exact congrArg _ (Option.some.inj hgq)
    obtain ⟨h1, h2⟩ := set_hold _ (by simp; omega) (by simp; omega) hcp
    refine ⟨_, ?_, h1, h2⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>::push»,
      «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>::grow»,
      «core:prelude/array.wado/Array<[i32,i32,i32]>::len», Builtin.array_len, Builtin.array_move,
      «core:prelude/array.wado/Array<[i32,i32,i32]>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg,
      Builtin.array_set, Int32.toInt_ofNat_of_lt (show vs.length < 2 ^ 31 by omega), Int.toNat_natCast, and_self]
    rfl

/-! ## Clamping the depths -/

/-- How many of the first `n` lengths `e` gives are `b`. -/
def countOf (e : Nat → Nat) (n b : Nat) : Nat := sumTo (fun p => if e p = b then 1 else 0) n

/-- The Kraft sum of `n` lengths from 1 to `m`, summed length by length. -/
theorem kraft_regroup (e : Nat → Nat) (m : Nat) :
    ∀ n, (∀ p, p < n → 1 ≤ e p ∧ e p ≤ m) →
      sumTo (fun p => 2 ^ (m - e p)) n = kraftTo (countOf e n) m m ∧ total (countOf e n) m = n := by
  intro n
  induction n with
  | zero =>
    intro _
    have z : ∀ g : Nat → Nat, (∀ j, g j = 0) → sumTo g m = 0 := fun g hg => by
      rw [sumTo_congr g (fun _ => 0) m (fun j _ => hg j)]; exact sumTo_zero m
    exact ⟨(z _ (fun j => by simp [countOf, sumTo])).symm, z _ (fun j => by simp [countOf, sumTo])⟩
  | succ n ih =>
    intro he
    obtain ⟨ih1, ih2⟩ := ih (fun p hp => he p (by omega))
    have hb := he n (by omega)
    have hc : ∀ b, countOf e (n + 1) b = countOf e n b + (if e n = b then 1 else 0) := fun b => rfl
    have s1 := sumTo_put (fun j => countOf e n (j + 1) * 2 ^ (m - (j + 1)))
      (fun j => countOf e (n + 1) (j + 1) * 2 ^ (m - (j + 1))) (e n - 1) m (by omega)
      (fun j hj => by rw [hc]; simp [show ¬ e n = j + 1 by omega])
    have s2 := sumTo_put (fun j => countOf e n (j + 1)) (fun j => countOf e (n + 1) (j + 1)) (e n - 1) m
      (by omega) (fun j hj => by rw [hc]; simp [show ¬ e n = j + 1 by omega])
    simp only [show e n - 1 + 1 = e n by omega] at s1 s2
    rw [hc (e n)] at s1 s2
    simp only [↓reduceIte, Nat.add_mul, Nat.one_mul] at s1 s2
    simp only [kraftTo, total] at ih1 ih2 ⊢
    refine ⟨?_, by omega⟩
    simp only [sumTo]; omega

/-- Clamping depths to `m` raises their Kraft sum from exactly 1 to at least 1,
and by less than the number of depths clamped down to `m`. -/
theorem clamp_kraft (d : Nat → Nat) (n m N : Nat) (hN : m ≤ N)
    (hk : sumTo (fun p => 2 ^ (N - d p)) n = 2 ^ N) :
    2 ^ m ≤ sumTo (fun p => 2 ^ (m - min (d p) m)) n ∧
    (sumTo (fun p => 2 ^ (m - min (d p) m)) n ≤ 2 ^ m ∨
      sumTo (fun p => 2 ^ (m - min (d p) m)) n < 2 ^ m + sumTo (fun p => if m ≤ d p then 1 else 0) n) := by
  have hs : ∀ p, 2 ^ (N - m) * 2 ^ (m - min (d p) m) = 2 ^ (N - min (d p) m) := fun p => by
    rw [← Nat.pow_add]; congr 1; omega
  -- Scaled by `2^(N - m)`, each clamped term is its unclamped one plus what clamping added.
  let gap : Nat → Nat := fun p => 2 ^ (N - min (d p) m) - 2 ^ (N - d p)
  have hle : ∀ p, p < n → 2 ^ (N - d p) ≤ 2 ^ (N - min (d p) m) := fun p hp =>
    Nat.pow_le_pow_right (by omega) (by omega)
  have hsplit : 2 ^ (N - m) * sumTo (fun p => 2 ^ (m - min (d p) m)) n = 2 ^ N + sumTo gap n := by
    rw [← sumTo_mul, ← hk, ← sumTo_add]
    apply sumTo_congr
    intro p hp
    rw [hs p]; have := hle p hp; simp only [gap]; omega
  have hgap : ∀ p, p < n → gap p ≤ (2 ^ (N - m) - 1) * (if m < d p then 1 else 0) := by
    intro p hp
    by_cases e : m < d p
    · have h1 : min (d p) m = m := by omega
      have : 0 < 2 ^ (N - d p) := Nat.two_pow_pos _
      have h2 : 2 ^ (N - d p) ≤ 2 ^ (N - m) := Nat.pow_le_pow_right (by omega) (by omega)
      simp only [gap]; rw [h1]; simp only [e, ↓reduceIte, Nat.mul_one]
      omega
    · have h1 : min (d p) m = d p := by omega
      simp [gap, h1, e]
  let C' := sumTo (fun p => if m < d p then 1 else 0) n
  have hG : sumTo gap n ≤ (2 ^ (N - m) - 1) * C' := by
    rw [← sumTo_mul]; exact sumTo_le _ _ n hgap
  have hC : C' ≤ sumTo (fun p => if m ≤ d p then 1 else 0) n :=
    sumTo_le _ _ n (fun p _ => by split <;> split <;> omega)
  have hpm : 2 ^ N = 2 ^ (N - m) * 2 ^ m := by rw [← Nat.pow_add]; congr 1; omega
  have hpos : 0 < 2 ^ (N - m) := Nat.two_pow_pos _
  have hlo : 2 ^ m ≤ sumTo (fun p => 2 ^ (m - min (d p) m)) n :=
    Nat.le_of_mul_le_mul_left (by omega) hpos
  refine ⟨hlo, ?_⟩
  by_cases h0 : C' = 0
  · left
    have : sumTo gap n = 0 := by rw [h0, Nat.mul_zero] at hG; omega
    exact Nat.le_of_mul_le_mul_left (by omega) hpos
  · right
    have h1 : (2 ^ (N - m) - 1) * C' + C' = 2 ^ (N - m) * C' := by
      rw [Nat.sub_one_mul]; have := Nat.le_mul_of_pos_left C' hpos; omega
    have : 2 ^ (N - m) * sumTo (fun p => 2 ^ (m - min (d p) m)) n < 2 ^ (N - m) * (2 ^ m + C') := by
      rw [Nat.mul_add]; omega
    have := Nat.lt_of_mul_lt_mul_left this
    omega

theorem countOf_succ (e : Nat → Nat) (n : Nat) :
    upd (countOf e n) (e n) (countOf e n (e n) + 1) = countOf e (n + 1) := by
  funext b
  simp only [upd, countOf, sumTo]
  by_cases h : b = e n
  · subst h; simp
  · simp [h, show ¬ e n = b from fun c => h c.symm]

theorem countOf_le (e : Nat → Nat) (n b : Nat) : countOf e n b ≤ n := by
  induction n with
  | zero => exact Nat.le_refl _
  | succ n ih => simp only [countOf, sumTo] at ih ⊢; split <;> omega

/-- Depths from 1 whose Kraft sum is exactly 1, clamped to `m`, count up to
what `limit_counts_ok` takes. -/
theorem clamped_counts (d : Nat → Nat) (n m N : Nat) (hm : 1 ≤ m) (hN : m ≤ N)
    (hd : ∀ p, p < n → 1 ≤ d p) (hk : sumTo (fun p => 2 ^ (N - d p)) n = 2 ^ N) :
    let c := countOf (fun p => min (d p) m) n
    total c m = n ∧ c 0 = 0 ∧ 2 ^ m ≤ kraftTo c m m ∧ (kraftTo c m m ≤ 2 ^ m ∨ kraftTo c m m < 2 ^ m + c m) := by
  intro c
  obtain ⟨hr, ht⟩ := kraft_regroup (fun p => min (d p) m) m n (fun p hp => by have := hd p hp; omega)
  have hc0 : c 0 = 0 := by
    rw [show c 0 = sumTo (fun _ => 0) n from sumTo_congr _ _ n (fun p hp => by
      have := hd p hp; simp only [show min (d p) m ≠ 0 by omega, ↓reduceIte])]
    exact sumTo_zero n
  have hcm : sumTo (fun p => if m ≤ d p then 1 else 0) n = c m :=
    sumTo_congr _ _ n (fun p _ => by by_cases e : m ≤ d p <;> simp [e] <;> omega)
  obtain ⟨h1, h2⟩ := clamp_kraft d n m N hN hk
  rw [hr] at h1 h2
  rw [hcm] at h2
  exact ⟨ht, hc0, h1, h2⟩

/-- info: 'TranslatedHuffmanBuild.clamped_counts' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms clamped_counts

/-! ## `clamped_depths` -/

/-- The rows `clamped_depths` pushes for the first `p` leaves: the clamped
depth `e`, then the leaf's frequency and symbol. -/
def rankRows (vs : List Row) (e : Nat → Nat) (p : Nat) : List Row :=
  (List.range p).map (fun q => (Int32.ofNat (e q), (vs.getD q default).2.1, (vs.getD q default).2.2))

theorem rankRows_succ (vs : List Row) (e : Nat → Nat) (p : Nat) (hp : p < vs.length) :
    rankRows vs e (p + 1) = rankRows vs e p ++ [(Int32.ofNat (e p), vs[p].2.1, vs[p].2.2)] := by
  simp [rankRows, List.range_succ, List.getElem?_eq_getElem hp]

/-- `clamped_depths` over leaves whose depths `tree_depth` reads as `dep`
counts the depths clamped to `m` and lists the leaves with them. -/
theorem clamped_depths_ok (leaves : Rows) (vs : List Row) (hr : RowsHold leaves vs) (dl : Ints)
    (σ dep : Nat → Nat) (m F : Nat) (H : Mem → Prop)
    (hσ : ∀ p (hp : p < vs.length), vs[p].2.2 = Int32.ofNat (σ p))
    (hdep : ∀ p, p < vs.length →
      Yields F («core:zlib/tree_depth» dl (Int32.ofNat (σ p))) (Int32.ofNat (dep p)) H ∧ dep p < 2 ^ 30)
    (hm : m < 2 ^ 29) (hn : vs.length < 2 ^ 28) (hF : vs.length < F) :
    ∃ cl rl, Yields F («core:zlib/clamped_depths» leaves dl (Int32.ofNat m)) (cl, rl) H ∧
      Counts cl (countOf (fun p => min (dep p) m) vs.length) m ∧
      RowsHold rl (rankRows vs (fun p => min (dep p) m) vs.length) := by
  let e : Nat → Nat := fun p => min (dep p) m
  obtain ⟨cl0, hcl0, h0⟩ := ints_filled (m + 1) (by omega) 0
  have hm1 : Int32.ofNat m + 1 = Int32.ofNat (m + 1) := by simp only [i32_lit, i32_add]
  suffices hs : ∃ b, (∃ cl rl, b = (cl, rl) ∧ Counts cl (countOf e vs.length) m ∧
      RowsHold rl (rankRows vs e vs.length)) ∧ Yields F («core:zlib/clamped_depths» leaves dl (Int32.ofNat m)) b H by
    obtain ⟨_, ⟨cl, rl, rfl, h1, h2⟩, hy⟩ := hs
    exact ⟨cl, rl, hy, h1, h2⟩
  have hr0 : «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2503>>::from» #[] =
      pure ⟨#[], 0⟩ := rfl
  have hI0 : RowsHold ⟨#[], 0⟩ (rankRows vs e 0) :=
    ⟨rfl, by simp [rankRows], by simp [rankRows], fun k hk => absurd hk (by simp [rankRows])⟩
  simp only [«core:zlib/clamped_depths», «core:zlib/clamped_depths$loop_1».eq_unfold]
  rw [hm1, hcl0, hr0]
  simp only [pure_bind]
  let I : Ints × Rows × Int32 → Prop := fun s => ∃ p, s.2.2 = Int32.ofNat p ∧ p ≤ vs.length ∧
    Counts s.1 (countOf e p) m ∧ RowsHold s.2.1 (rankRows vs e p) ∧ s.2.1.repr.size < 2 ^ 30
  let μ : Ints × Rows × Int32 → Nat := fun s => vs.length - s.2.2.toBitVec.toNat
  let Q : Nat × (Ints × Rows × Int32) → Prop := fun r =>
    Counts r.2.1 (countOf e vs.length) m ∧ RowsHold r.2.2.1 (rankRows vs e vs.length)
  refine loop_bind_measure (cl0, ⟨#[], 0⟩, Int32.ofNat 0) _ _ I μ Q F ?_
    ⟨0, rfl, Nat.zero_le _, h0, hI0, by simp⟩
    (by show vs.length - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
  · rintro ⟨cl, rl, p'⟩ ⟨p, hp', hp, hc, hrl, hsz⟩
    simp only at hp'; subst hp'
    by_cases hpn : p < vs.length
    · obtain ⟨y1, hy1⟩ := hdep p hpn
      have he : min (dep p) m ≤ m := Nat.min_le_right _ _
      have hcnt : countOf e p (min (dep p) m) < 2 ^ 28 := by
        have := countOf_le e p (min (dep p) m); omega
      obtain ⟨eset, hcl'⟩ := counts_put cl _ m hc (min (dep p) m) he (countOf e p (min (dep p) m) + 1)
      rw [countOf_succ e p] at hcl'
      have hrlen : (rankRows vs e p).length = p := by simp [rankRows]
      obtain ⟨rl', epush, hrl', hsz'⟩ :=
        rows_push rl _ hrl hsz (by omega) (Int32.ofNat (min (dep p) m), vs[p].2.1, Int32.ofNat (σ p))
      have hrs := rankRows_succ vs e p hpn
      rw [hσ p hpn] at hrs
      rw [← hrs] at hrl'
      refine ⟨.next (_, rl', Int32.ofNat (p + 1)), Or.inl ⟨_, rfl, ⟨p + 1, rfl, by omega, hcl', hrl', hsz'⟩, ?_⟩, ?_⟩
      · simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
      · simp only [rows_len leaves vs hr, i32_lt p vs.length (by omega) (by omega), hpn, decide_true,
          Bool.not_true, Bool.false_eq_true, ↓reduceIte, rows_get leaves vs hr p hpn, hσ p hpn, pure_bind]
        refine Yields.bind y1 ?_
        simp only [i32_min (dep p) m (by omega) (by omega), pure_bind,
          ints_get cl _ (m + 1) hc (min (dep p) m) (by omega), i32_lit, i32_add, eset, epush]
        exact Yields.pure _ _ _
    · have hpe : p = vs.length := by omega
      refine ⟨.done 0 (cl, rl, Int32.ofNat p), Or.inr ⟨0, _, rfl, hpe ▸ hc, hpe ▸ hrl⟩, ?_⟩
      simp only [rows_len leaves vs hr, ← hpe, pure_bind, i32_lt p p (by omega) (by omega), Nat.lt_irrefl,
        decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _
  · rintro ⟨e', cl, rl, p⟩ ⟨hc, hrl⟩
    exact ⟨_, ⟨cl, rl, rfl, hc, hrl⟩, Yields.pure _ _ _⟩

/-- info: 'TranslatedHuffmanBuild.clamped_depths_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms clamped_depths_ok

/-! ## `assign_lengths` -/

abbrev Lens := «core:prelude/list.wado/List<u8>»

/-- `l` holds the lengths `L` of the `S` symbols. -/
structure LensHold (l : Lens) (L : Nat → Nat) (S : Nat) : Prop where
  used : l.used = Int32.ofNat S
  size : l.repr.size = S
  small : S < 2 ^ 30
  get : ∀ x, x < S → l.repr[x]! = (L x).toUInt8

/-- Entry `k` of a byte list whose first `S` entries are in use. -/
theorem u8_index (l : «core:prelude/list.wado/List<u8>») (S k : Nat) (hu : l.used = Int32.ofNat S)
    (hz : S ≤ l.repr.size) (hs : S < 2 ^ 30) (hk : k < S) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat k) = pure l.repr[k]! := by
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, i32_lit, i32_lt, i32_le,
    Nat.zero_le, hk, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos l.repr k (by omega), getElem!_pos l.repr k (by omega)]
  rfl

theorem lens_get (l : Lens) (L : Nat → Nat) (S : Nat) (h : LensHold l L S) (x : Nat) (hx : x < S) (F : Nat)
    (H : Mem → Prop) :
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat x)) (L x).toUInt8 H := by
  rw [u8_index l S x h.used (Nat.le_of_eq h.size.symm) h.small hx, h.get x hx]
  exact Yields.pure _ _ _

theorem lens_init (S : Nat) (hS : S < 2 ^ 30) :
    ∃ l, «core:prelude/list.wado/core:prelude/list.wado/List<u8>::filled» (Int32.ofNat S) 0 = pure l ∧
      LensHold l (fun _ => 0) S := by
  have hn' := Int32.toInt_ofNat_of_lt (show S < 2 ^ 31 by omega)
  refine ⟨⟨Array.replicate S 0, Int32.ofNat S⟩, ?_, ⟨rfl, by simp, hS, fun x hx => ?_⟩⟩
  · simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::filled», Builtin.array_new,
      show ¬ Int32.ofNat S < 0 by rw [Int32.lt_iff_toInt_lt, hn']; simp, ↓reduceIte, hn',
      Int.toNat_natCast, pure_bind, Builtin.array_fill, Array.size_replicate, Builtin.inside_whole S (by omega),
      show (default : UInt8) = 0 from rfl, show ∀ x : UInt8, Slot.write x = x from fun _ => rfl, fill_replicate]
  · simp [hx]

theorem lens_set (l : Lens) (L : Nat → Nat) (S : Nat) (h : LensHold l L S) (x : Nat) (hx : x < S)
    (w : Nat) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
      l (Int32.ofNat x) w.toUInt8 = pure ((), { l with repr := l.repr.set! x w.toUInt8 }) ∧
    LensHold { l with repr := l.repr.set! x w.toUInt8 } (upd L x w) S := by
  have hs := h.small
  have hz := h.size
  constructor
  · simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
      «core:prelude/array.wado/Array<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
      Builtin.array_set, h.used, Int32.toInt_ofNat_of_lt (show x < 2 ^ 31 by omega), Int.toNat_natCast, i32_lit,
      i32_le 0 x (by omega) (by omega), i32_lt x S (by omega) (by omega), Nat.zero_le, hx, decide_true,
      Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, show x < l.repr.size by omega, and_self]
    rfl
  · refine ⟨h.used, by simp [hz], hs, fun y hy => ?_⟩
    simp only [Array.set!_eq_setIfInBounds]
    rw [getElem!_pos _ y (by simp; omega), Array.getElem_setIfInBounds (by omega)]
    by_cases e : x = y
    · subst e; simp [upd]
    · simp only [e, ↓reduceIte, upd, show y ≠ x from fun h => e h.symm]
      rw [← getElem!_pos l.repr y (by omega)]; exact h.get y hy

/-- Rank `k` falls in the band of length `b`: after every code shorter than
`b`, and before every code longer than `b`. -/
def InBand (c : Nat → Nat) (k b : Nat) : Prop := 1 ≤ b ∧ total c (b - 1) ≤ k ∧ k < total c b

theorem total_succ (c : Nat → Nat) (b : Nat) : total c (b + 1) = total c b + c (b + 1) := rfl

theorem total_pred (c : Nat → Nat) (b : Nat) (hb : 1 ≤ b) : total c b = total c (b - 1) + c b := by
  rw [show b = b - 1 + 1 by omega, total_succ]; simp

/-- What `assign_lengths` has done once it has handed out the first `k` ranks:
each of their symbols has the length of its band, and every other symbol keeps 0. -/
def Assigned (c : Nat → Nat) (τ L : Nat → Nat) (S k : Nat) : Prop :=
  (∀ k', k' < k → InBand c k' (L (τ k'))) ∧ (∀ x, x < S → (∀ k', k' < k → τ k' ≠ x) → L x = 0)

theorem assigned_upd (c τ L : Nat → Nat) (S k b : Nat) (h : Assigned c τ L S k) (hb : InBand c k (b))
    (hinj : ∀ i, i < k → τ i ≠ τ k) : Assigned c τ (upd L (τ k) b) S (k + 1) := by
  refine ⟨fun k' hk' => ?_, fun x hx hn => ?_⟩
  · by_cases e : k' = k
    · subst e; simp only [upd, ↓reduceIte]; exact hb
    · rw [upd_ne L _ _ _ (hinj k' (by omega))]; exact h.1 k' (by omega)
  · rw [upd_ne L _ _ _ (fun e => hn k (by omega) e.symm)]
    exact h.2 x hx (fun k' hk' => hn k' (by omega))

/-- `assign_lengths` hands the ranked symbols, in rank order, the lengths the
counts give: the first `c 1` length 1, the next `c 2` length 2, and so on. -/
theorem assign_lengths_ok (cl : Ints) (c : Nat → Nat) (m : Nat) (hc : Counts cl c m) (hm : m < 2 ^ 8)
    (rl : Rows) (rs : List Row) (hr : RowsHold rl rs) (τ : Nat → Nat) (S : Nat)
    (hτ : ∀ k (hk : k < rs.length), rs[k].2.2 = Int32.ofNat (τ k)) (hτS : ∀ k, k < rs.length → τ k < S)
    (hinj : ∀ i j, i < rs.length → j < rs.length → τ i = τ j → i = j) (ht : total c m = rs.length)
    (ll : Lens) (hl : LensHold ll (fun _ => 0) S) (F : Nat) (hF : m + rs.length < F) (H : Mem → Prop) :
    ∃ ll' L, Yields F («core:zlib/assign_lengths» cl rl (Int32.ofNat m) ll) (Int32.ofNat rs.length, ll') H ∧
      LensHold ll' L S ∧ Assigned c τ L S rs.length := by
  have hn := hr.small
  have hS := hl.small
  have hcb : ∀ b, 1 ≤ b → b ≤ m → total c (b - 1) + c b ≤ rs.length := fun b h1 h2 => by
    rw [← ht, ← total_pred c b h1]
    exact sumTo_prefix _ _ _ h2
  suffices hs : ∃ r, (∃ ll' L, r = (Int32.ofNat rs.length, ll') ∧ LensHold ll' L S ∧ Assigned c τ L S rs.length) ∧
      Yields F («core:zlib/assign_lengths» cl rl (Int32.ofNat m) ll) r H by
    obtain ⟨_, ⟨ll', L, rfl, h1, h2⟩, hy⟩ := hs
    exact ⟨ll', L, hy, h1, h2⟩
  simp only [«core:zlib/assign_lengths», «core:zlib/assign_lengths$loop_1».eq_unfold,
    «core:zlib/assign_lengths$loop_2».eq_unfold]
  let I : Lens × Int32 × Int32 → Prop := fun s => ∃ b L, s.2.1 = Int32.ofNat (total c (b - 1)) ∧
    s.2.2 = Int32.ofNat b ∧ 1 ≤ b ∧ b ≤ m + 1 ∧ LensHold s.1 L S ∧ Assigned c τ L S (total c (b - 1))
  let μ : Lens × Int32 × Int32 → Nat := fun s => m + 1 - s.2.2.toBitVec.toNat
  let Q : Nat × (Lens × Int32 × Int32) → Prop := fun r => ∃ L, r.2.2.1 = Int32.ofNat rs.length ∧
    LensHold r.2.1 L S ∧ Assigned c τ L S rs.length
  refine loop_bind_measure (ll, Int32.ofNat 0, Int32.ofNat 1) _ _ I μ Q F ?_
    ⟨1, fun _ => 0, rfl, rfl, Nat.le_refl _, by omega, hl,
      fun k hk => absurd hk (by simp [total, sumTo]), fun _ _ _ => rfl⟩
    (by show m + 1 - (Int32.ofNat 1).toBitVec.toNat < F; rw [toNat_ofNat 1 (by omega)]; omega) _ ?_
  · rintro ⟨ls, nx, bt⟩ ⟨b, L, hnx, hbt, hb1, hbm, hls, has⟩
    simp only at hnx hbt; subst hnx hbt
    by_cases hbm' : b ≤ m
    · have hcb' := hcb b hb1 hbm'
      have hcm : c b < 2 ^ 30 := by omega
      let J : Lens × Int32 × Int32 → Prop := fun s => ∃ i L, s.2.1 = Int32.ofNat (total c (b - 1) + i) ∧
        s.2.2 = Int32.ofNat i ∧ i ≤ c b ∧ LensHold s.1 L S ∧ Assigned c τ L S (total c (b - 1) + i)
      let ν : Lens × Int32 × Int32 → Nat := fun s => c b - s.2.2.toBitVec.toNat
      let Q' : Nat × (Lens × Int32 × Int32) → Prop := fun r => ∃ L,
        r.2.2.1 = Int32.ofNat (total c b) ∧ LensHold r.2.1 L S ∧ Assigned c τ L S (total c b)
      have htb := total_pred c b hb1
      simp only [i32_le b m (by omega) (by omega), hbm', decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte]
      refine loop_bind_measure (ls, Int32.ofNat (total c (b - 1)), Int32.ofNat 0) _ _ J ν Q' F ?_
        ⟨0, L, rfl, rfl, Nat.zero_le _, hls, has⟩
        (by show c b - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
      · rintro ⟨ls', nx', ci⟩ ⟨i, L', hnx', hci, hi, hls', has'⟩
        simp only at hnx' hci; subst hnx' hci
        by_cases hic : i < c b
        · have hk : total c (b - 1) + i < rs.length := by omega
          have hτk := hτS _ hk
          obtain ⟨eset, hls''⟩ := lens_set ls' L' S hls' (τ (total c (b - 1) + i)) hτk b
          refine ⟨.next (_, Int32.ofNat (total c (b - 1) + (i + 1)), Int32.ofNat (i + 1)),
            Or.inl ⟨_, rfl, ⟨i + 1, _, rfl, rfl, by omega, hls'', ?_⟩, ?_⟩, ?_⟩
          · rw [← Nat.add_assoc]
            exact assigned_upd c τ L' S _ b has' ⟨hb1, by omega, by omega⟩
              (fun j hj e => absurd (hinj j _ (by omega) hk e) (by omega))
          · simp only [ν]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
          · simp only [ints_get cl _ (m + 1) hc b (by omega), i32_lt i (c b) (by omega) (by omega), hic,
              decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
              rows_get rl rs hr _ hk, hτ _ hk, cast_i32_u8 b (by omega), i32_lit, i32_add]
            rw [show UInt8.ofNat b = b.toUInt8 from rfl, eset]
            simp only [pure_bind, Nat.add_assoc]
            exact Yields.pure _ _ _
        · have hie : i = c b := by omega
          refine ⟨.done 0 _, Or.inr ⟨0, _, rfl, L', ?_, hls', ?_⟩, ?_⟩
          · show Int32.ofNat (total c (b - 1) + i) = _; rw [htb, hie]
          · rw [htb, ← hie]; exact has'
          · simp only [ints_get cl _ (m + 1) hc b (by omega), i32_lt i (c b) (by omega) (by omega), hic,
              decide_false, Bool.not_false, ↓reduceIte, pure_bind]
            exact Yields.pure _ _ _
      · rintro ⟨e', ls', nx', ci⟩ ⟨L', hnx', hls', has'⟩
        simp only at hnx'; subst hnx'
        refine ⟨.next (ls', Int32.ofNat (total c b), Int32.ofNat (b + 1)),
          Or.inl ⟨_, rfl, ⟨b + 1, L', by simp, rfl, by omega, by omega, hls', by simpa using has'⟩, ?_⟩, ?_⟩
        · simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · simp only [i32_lit, i32_add]
          exact Yields.pure _ _ _
    · have hbe : b = m + 1 := by omega
      subst hbe
      refine ⟨.done 0 _, Or.inr ⟨0, _, rfl, L, by simp [ht], hls, by simpa [ht] using has⟩, ?_⟩
      simp only [i32_le (m + 1) m (by omega) (by omega), hbm', decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _
  · rintro ⟨e', ls, nx, bt⟩ ⟨L, hnx, hls, has⟩
    simp only at hnx; subst hnx
    exact ⟨_, ⟨ls, L, rfl, hls, has⟩, Yields.pure _ _ _⟩

/-- info: 'TranslatedHuffmanBuild.assign_lengths_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms assign_lengths_ok

theorem total_mono (c : Nat → Nat) (i j : Nat) (h : i ≤ j) : total c i ≤ total c j := sumTo_prefix _ _ _ h

/-- Every rank lies in one band only. -/
theorem band_unique (c : Nat → Nat) (k b b' : Nat) (h : InBand c k b) (h' : InBand c k b') : b = b' := by
  obtain ⟨h1, h2, h3⟩ := h
  obtain ⟨h1', h2', h3'⟩ := h'
  by_cases e : b < b'
  · have := total_mono c b (b' - 1) (by omega); omega
  · by_cases e' : b' < b
    · have := total_mono c b' (b - 1) (by omega); omega
    · omega

theorem band_count (c e : Nat → Nat) (n b : Nat) (hb : 1 ≤ b) (h : ∀ k, k < n → InBand c k (e k)) :
    ∀ n', n' ≤ n → countOf e n' b = min (n' - total c (b - 1)) (c b) := by
  have htb := total_pred c b hb
  intro n' hn'
  induction n' with
  | zero => simp [countOf, sumTo]
  | succ k ih =>
    have ih := ih (by omega)
    simp only [countOf, sumTo] at ih ⊢
    rw [ih]
    have hk := h k (by omega)
    by_cases e1 : e k = b
    · rw [e1] at hk
      obtain ⟨_, h2, h3⟩ := hk
      simp only [e1, ↓reduceIte]; omega
    · simp only [e1, ↓reduceIte, Nat.add_zero]
      have : ¬ (total c (b - 1) ≤ k ∧ k < total c b) := fun hb' => e1 (band_unique c k _ _ hk ⟨hb, hb'⟩)
      omega

/-- The lengths `assign_lengths` hands to the ranks, one term per rank, fill the
Kraft sum when the counts do. -/
theorem assigned_kraft (c τ L : Nat → Nat) (S n m : Nat) (h : Assigned c τ L S n) (ht : total c m = n)
    (hK : kraftTo c m m = 2 ^ m) :
    (∀ k, k < n → 1 ≤ L (τ k) ∧ L (τ k) ≤ m) ∧ sumTo (fun k => 2 ^ (m - L (τ k))) n = 2 ^ m := by
  have hle : ∀ k, k < n → 1 ≤ L (τ k) ∧ L (τ k) ≤ m := fun k hk => by
    obtain ⟨h1, h2, h3⟩ := h.1 k hk
    refine ⟨h1, Nat.not_lt.mp fun e => ?_⟩
    have := total_mono c m (L (τ k) - 1) (by omega); omega
  refine ⟨hle, ?_⟩
  rw [(kraft_regroup (fun k => L (τ k)) m n hle).1, ← hK]
  apply sumTo_congr
  intro j hj
  rw [band_count c _ n (j + 1) (by omega) h.1 n (Nat.le_refl _)]
  have := total_mono c (j + 1) m (by omega)
  rw [total_succ] at this
  simp only [Nat.add_sub_cancel]
  congr 1; omega

/-- info: 'TranslatedHuffmanBuild.assigned_kraft' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms assigned_kraft

end TranslatedHuffmanBuild
