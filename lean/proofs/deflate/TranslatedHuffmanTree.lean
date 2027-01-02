import TranslatedHuffman
import Wado.VC

/-!
# `huffman_parents` builds a full binary tree, whose leaves fill the Kraft sum
-/

open Wado Translated TranslatedStep TranslatedMatcher TranslatedHuffman

namespace TranslatedHuffmanTree

/-! ## Full binary trees -/

/-- `f 0 + … + f (M - 1)`. -/
def sumTo (f : Nat → Nat) : Nat → Nat
  | 0 => 0
  | M + 1 => sumTo f M + f M

theorem sumTo_add (f g : Nat → Nat) (M : Nat) : sumTo (fun x => f x + g x) M = sumTo f M + sumTo g M := by
  induction M with
  | zero => rfl
  | succ M ih => simp only [sumTo, ih]; omega

theorem sumTo_congr (f g : Nat → Nat) (M : Nat) (h : ∀ x, x < M → f x = g x) : sumTo f M = sumTo g M := by
  induction M with
  | zero => rfl
  | succ M ih => simp only [sumTo, ih (fun x hx => h x (by omega)), h M (by omega)]

theorem sumTo_zero (M : Nat) : sumTo (fun _ => 0) M = 0 := by
  induction M <;> simp_all [sumTo]

theorem sumTo_single (k c M : Nat) (hk : k < M) : sumTo (fun x => if x = k then c else 0) M = c := by
  induction M with
  | zero => omega
  | succ M ih =>
    simp only [sumTo]
    by_cases e : k = M
    · subst e
      rw [sumTo_congr _ (fun _ => 0) k (fun x hx => by simp; omega)]
      simp [sumTo_zero]
    · rw [ih (by omega)]; simp; omega

/-- Changing `g` at `x` alone changes its sum by what changed at `x`. -/
theorem sumTo_put (g g' : Nat → Nat) (x M : Nat) (hx : x < M) (h : ∀ j, j ≠ x → g' j = g j) :
    sumTo g' M + g x = sumTo g M + g' x := by
  induction M with
  | zero => omega
  | succ M ih =>
    simp only [sumTo]
    by_cases e : x = M
    · subst e
      rw [sumTo_congr g' g x (fun j hj => h j (by omega))]
      omega
    · have := ih (by omega)
      rw [h M (fun c => e c.symm)]
      omega

theorem sumTo_term (g : Nat → Nat) (x M : Nat) (hx : x < M) : g x ≤ sumTo g M := by
  induction M with
  | zero => omega
  | succ M ih =>
    simp only [sumTo]
    by_cases e : x = M
    · subst e; omega
    · have := ih (by omega); omega

theorem sumTo_prefix (g : Nat → Nat) (i M : Nat) (hi : i ≤ M) : sumTo g i ≤ sumTo g M := by
  induction M with
  | zero => rw [show i = 0 by omega]; exact Nat.le_refl _
  | succ M ih =>
    by_cases e : i = M + 1
    · rw [e]; exact Nat.le_refl _
    · have := ih (by omega); simp only [sumTo]; omega

theorem sumTo_le (f g : Nat → Nat) (M : Nat) (h : ∀ x, x < M → f x ≤ g x) : sumTo f M ≤ sumTo g M := by
  induction M with
  | zero => exact Nat.le_refl _
  | succ M ih => simp only [sumTo]; have := ih (fun x hx => h x (by omega)); have := h M (by omega); omega

theorem sumTo_pos (f : Nat → Nat) (M : Nat) (h : sumTo f M ≠ 0) : ∃ x, x < M ∧ f x ≠ 0 := by
  induction M with
  | zero => exact absurd rfl h
  | succ M ih =>
    by_cases e : f M = 0
    · obtain ⟨x, hx, hf⟩ := ih (by simp only [sumTo, e] at h; omega)
      exact ⟨x, by omega, hf⟩
    · exact ⟨M, by omega, e⟩

theorem sumTo_mul (f : Nat → Nat) (c M : Nat) : sumTo (fun x => c * f x) M = c * sumTo f M := by
  induction M with
  | zero => rfl
  | succ M ih => simp only [sumTo, ih, Nat.mul_add]

/-- A full binary tree on the nodes below `M` that `node` picks, rooted at
`R`: every other node has a parent above it, every node has no children or
two, and `dep` counts the steps to the root. -/
structure FullTree (M R : Nat) (node : Nat → Bool) (dad dep : Nat → Nat) : Prop where
  root : node R = true ∧ R < M
  up : ∀ x, node x = true → x ≠ R → node (dad x) = true ∧ x < dad x ∧ dad x ≤ R
  dep_root : dep R = 0
  dep_up : ∀ x, node x = true → x ≠ R → dep x = dep (dad x) + 1
  kids : ∀ p, node p = true →
    sumTo (fun x => if node x = true ∧ x ≠ R ∧ dad x = p then 1 else 0) M = 0 ∨
    sumTo (fun x => if node x = true ∧ x ≠ R ∧ dad x = p then 1 else 0) M = 2

namespace FullTree

variable {M R : Nat} {node : Nat → Bool} {dad dep : Nat → Nat}

abbrev leaf (node : Nat → Bool) (dad : Nat → Nat) (R M x : Nat) : Prop :=
  sumTo (fun y => if node y = true ∧ y ≠ R ∧ dad y = x then 1 else 0) M = 0

/-- The nodes that are the root or whose parent lies at or above `k`, and that
lie below `k` or are leaves. -/
abbrev front (node : Nat → Bool) (dad : Nat → Nat) (R M k x : Nat) : Prop :=
  node x = true ∧ (x = R ∨ k ≤ dad x) ∧ (x < k ∨ leaf node dad R M x)

theorem front_top (h : FullTree M R node dad dep) (N : Nat) :
    sumTo (fun x => if front node dad R M (R + 1) x then 2 ^ (N - dep x) else 0) M = 2 ^ N := by
  rw [sumTo_congr _ (fun x => if x = R then 2 ^ N else 0) M (fun x _ => by
    by_cases e : x = R
    · subst e; simp [front, h.root.1, h.dep_root]
    · simp only [front, e, false_or, ↓reduceIte]
      split
      · rename_i hf
        have := h.up x hf.1 e
        omega
      · rfl)]
  exact sumTo_single R _ M h.root.2

theorem front_step (h : FullTree M R node dad dep) (N : Nat) (hN : ∀ x, node x = true → dep x ≤ N)
    (k : Nat) (hk : k ≤ R) :
    sumTo (fun x => if front node dad R M k x then 2 ^ (N - dep x) else 0) M =
    sumTo (fun x => if front node dad R M (k + 1) x then 2 ^ (N - dep x) else 0) M := by
  let w : Nat → Nat := fun x => 2 ^ (N - dep x)
  let I : Prop := node k = true ∧ ¬ leaf node dad R M k
  have point : ∀ x, x < M →
      (if front node dad R M k x then w x else 0) + (if x = k ∧ I then w x else 0) =
      (if front node dad R M (k + 1) x then w x else 0) +
        (if node x = true ∧ x ≠ R ∧ dad x = k then 2 ^ (N - dep k - 1) else 0) := by
    intro x _
    by_cases e : x = k
    · subst e
      have hnc : ¬ (node x = true ∧ x ≠ R ∧ dad x = x) := fun ⟨hn, hr, hd⟩ => by
        have := h.up x hn hr; omega
      have hup : node x = true → x = R ∨ x ≤ dad x := fun hn => by
        by_cases hr : x = R
        · exact Or.inl hr
        · have := h.up x hn hr; omega
      have hup' : node x = true → x = R ∨ x + 1 ≤ dad x := fun hn => by
        by_cases hr : x = R
        · exact Or.inl hr
        · have := h.up x hn hr; omega
      simp only [front, I, hnc, ↓reduceIte, Nat.lt_irrefl, false_or, Nat.lt_succ_self, true_or, and_true,
        true_and, Nat.add_zero]
      by_cases hn : node x = true
      · by_cases hl : leaf node dad R M x
        · simp [hn, hl, hup hn, hup' hn]
        · simp [hn, hl, hup' hn]
      · simp [hn]
    · by_cases hc : node x = true ∧ x ≠ R ∧ dad x = k
      · obtain ⟨hn, hr, hd⟩ := hc
        have hu := h.up x hn hr
        have hdep := h.dep_up x hn hr
        have hdN := hN x hn
        simp only [front, e, false_and, ↓reduceIte, hn, hr, hd, ne_eq, not_false_eq_true, and_self, Nat.add_zero,
          true_and, false_or, Nat.le_refl, show ¬ k + 1 ≤ k by omega, show x < k by omega, true_or,
          Nat.zero_add, w]
        rw [hdep, hd]
        congr 1
      · have hc' : ¬ (node x = true ∧ x ≠ R ∧ dad x = k) := hc
        simp only [hc', ↓reduceIte, Nat.add_zero, e, false_and]
        simp only [front]
        by_cases hn : node x = true
        · by_cases hr : x = R
          · subst hr
            simp only [show ¬ x < k by omega, show ¬ x < k + 1 by omega, false_or, true_or, true_and]
          · have hdk : dad x ≠ k := fun hd => hc ⟨hn, hr, hd⟩
            have : (k ≤ dad x ↔ k + 1 ≤ dad x) := by omega
            have : (x < k ↔ x < k + 1) := by omega
            simp_all
        · simp [hn]
  have hs := sumTo_congr _ _ M point
  rw [sumTo_add, sumTo_add,
    sumTo_congr (fun x => if x = k ∧ I then w x else 0) (fun x => if x = k then (if I then w k else 0) else 0) M
      (fun x _ => by by_cases e : x = k <;> simp [e]),
    sumTo_single k _ M (by have := h.root.2; omega),
    sumTo_congr (fun x => if node x = true ∧ x ≠ R ∧ dad x = k then 2 ^ (N - dep k - 1) else 0)
      (fun x => 2 ^ (N - dep k - 1) * (if node x = true ∧ x ≠ R ∧ dad x = k then 1 else 0)) M
      (fun x _ => by split <;> simp), sumTo_mul] at hs
  show sumTo (fun x => if front node dad R M k x then w x else 0) M =
    sumTo (fun x => if front node dad R M (k + 1) x then w x else 0) M
  by_cases hnk : node k = true
  · rcases h.kids k hnk with h0 | h2
    · have hl : leaf node dad R M k := h0
      simp only [I, h0, Nat.mul_zero, Nat.add_zero] at hs
      split at hs
      · rename_i hc; exact absurd hl hc.2
      · omega
    · have hl : ¬ leaf node dad R M k := by simp only [leaf]; omega
      obtain ⟨x, hx, hfx⟩ := sumTo_pos _ M (by omega)
      have hc : node x = true ∧ x ≠ R ∧ dad x = k := by
        by_cases c : node x = true ∧ x ≠ R ∧ dad x = k
        · exact c
        · simp [c] at hfx
      have hdep := h.dep_up x hc.1 hc.2.1
      have hdN := hN x hc.1
      rw [hc.2.2] at hdep
      have hw : 2 ^ (N - dep k - 1) * 2 = w k := by
        simp only [w]
        rw [← Nat.pow_succ]; congr 1; omega
      simp only [I, hnk, hl, not_false_eq_true, and_self, ↓reduceIte, h2] at hs
      omega
  · have h0 : sumTo (fun x => if node x = true ∧ x ≠ R ∧ dad x = k then 1 else 0) M = 0 := by
      rw [sumTo_congr _ (fun _ => 0) M (fun x _ => by
        by_cases c : node x = true ∧ x ≠ R ∧ dad x = k
        · have := (h.up x c.1 c.2.1).1; rw [c.2.2] at this; exact absurd this hnk
        · simp [c])]
      exact sumTo_zero M
    simp only [I, hnk, Bool.false_eq_true, false_and, ↓reduceIte, h0, Nat.mul_zero, Nat.add_zero] at hs
    omega

/-- The leaves of a full binary tree fill the Kraft sum exactly:
`Σ 2^-dep = 1`, counted in units of `2^-N`. -/
theorem kraft (h : FullTree M R node dad dep) (N : Nat) (hN : ∀ x, node x = true → dep x ≤ N) :
    sumTo (fun x => if node x = true ∧ leaf node dad R M x then 2 ^ (N - dep x) else 0) M = 2 ^ N := by
  have : ∀ j, j ≤ R + 1 →
      sumTo (fun x => if front node dad R M (R + 1 - j) x then 2 ^ (N - dep x) else 0) M = 2 ^ N := by
    intro j
    induction j with
    | zero => intro _; exact front_top h N
    | succ j ih =>
      intro hj
      rw [front_step h N hN (R + 1 - (j + 1)) (by omega), show R + 1 - (j + 1) + 1 = R + 1 - j by omega]
      exact ih (by omega)
  rw [← this (R + 1) (Nat.le_refl _)]
  apply sumTo_congr
  intro x _
  simp only [front, Nat.sub_self, Nat.zero_le, or_true, true_and, Nat.not_lt_zero, false_or]

end FullTree

/-! ## Parent lists -/

abbrev Ints := «core:prelude/list.wado/List<i32>»

/-- The list's entry for a parent: the node, or -1 for none. -/
def link : Option Nat → Int32
  | none => -1
  | some p => Int32.ofNat p

/-- `l` holds `v x` at each `x` below `M`. -/
structure IntsHold (l : Ints) (v : Nat → Int32) (M : Nat) : Prop where
  used : l.used = Int32.ofNat M
  size : l.repr.size = M
  small : M < 2 ^ 30
  get : ∀ x, x < M → l.repr[x]! = v x

theorem IntsHold.congr {l : Ints} {v v' : Nat → Int32} {M : Nat} (h : IntsHold l v M)
    (he : ∀ x, x < M → v x = v' x) : IntsHold l v' M :=
  ⟨h.used, h.size, h.small, fun x hx => by rw [← he x hx]; exact h.get x hx⟩

theorem ints_get (l : Ints) (v : Nat → Int32) (M : Nat) (h : IntsHold l v M) (x : Nat) (hx : x < M) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index»
      l (Int32.ofNat x) = pure (v x) := by
  have hs := h.small
  have hz := h.size
  have hg := h.get x hx
  rw [getElem!_pos l.repr x (by omega)] at hg
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>::len», h.used, Builtin.array_get_value,
    Int32.toInt_ofNat_of_lt (show x < 2 ^ 31 by omega), Int.toNat_natCast, getElem?_pos l.repr x (by omega), hg,
    i32_lit, i32_le 0 x (by omega) (by omega), i32_lt x M (by omega) (by omega), Nat.zero_le, hx, decide_true,
    Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, i32_lt x 0 (by omega) (by omega),
    Nat.not_lt_zero]
  rfl

open Std.WP in
theorem ints_get_at (l : Ints) (v : Nat → Int32) (M : Nat) (h : IntsHold l v M) (m0 : Mem) (F : Nat) (k : Int32) :
    ⦃ fun mem fu => RunAt m0 F mem fu ∧ k.toBitVec.toNat < M ⦄
      «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index» l k
      ⦃ fun r mem fu => r = v k.toBitVec.toNat ∧ RunAt m0 F mem fu ⦄ :=
  at_spec m0 F fun hk => ⟨_, rfl, by
    have e := ints_get l v M h _ hk; rw [i32_ofNat_toNat] at e; rw [e]; rfl⟩

theorem ints_set (l : Ints) (v : Nat → Int32) (M : Nat) (h : IntsHold l v M) (x : Nat) (hx : x < M)
    (w : Int32) (v' : Nat → Int32) (hv : ∀ y, y < M → v' y = if y = x then w else v y) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
      l (Int32.ofNat x) w = pure ((), { l with repr := l.repr.set! x w }) ∧
    IntsHold { l with repr := l.repr.set! x w } v' M := by
  have hs := h.small
  have hz := h.size
  constructor
  · simp only [«core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
      «core:prelude/array.wado/Array<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
      Builtin.array_set, h.used, Int32.toInt_ofNat_of_lt (show x < 2 ^ 31 by omega), Int.toNat_natCast, i32_lit,
      i32_le 0 x (by omega) (by omega), i32_lt x M (by omega) (by omega), Nat.zero_le, hx, decide_true,
      Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, show x < l.repr.size by omega, and_self]
    rfl
  · refine ⟨h.used, by simp [hz], hs, fun y hy => ?_⟩
    simp only [Array.set!_eq_setIfInBounds]
    rw [getElem!_pos _ y (by simp; omega), Array.getElem_setIfInBounds (by omega), hv y hy]
    by_cases e : x = y
    · subst e; simp
    · simp only [e, ↓reduceIte, show y ≠ x from fun h => e h.symm]
      rw [← getElem!_pos l.repr y (by omega)]; exact h.get y hy

/-- `l` holds the parents `P` of the `M` nodes. -/
structure DadHolds (l : Ints) (P : Nat → Option Nat) (M : Nat) : Prop where
  ints : IntsHold l (fun x => link (P x)) M
  below : ∀ x p, P x = some p → p < M

theorem dad_set (l : Ints) (P : Nat → Option Nat) (M : Nat) (h : DadHolds l P M) (x : Nat) (hx : x < M)
    (q : Option Nat) (hq : ∀ p, q = some p → p < M) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
      l (Int32.ofNat x) (link q) = pure ((), { l with repr := l.repr.set! x (link q) }) ∧
    DadHolds { l with repr := l.repr.set! x (link q) } (upd P x q) M := by
  obtain ⟨e, hi⟩ := ints_set l _ M h.ints x hx (link q) (fun y => link (upd P x q y))
    (fun y _ => by simp only [upd]; split <;> rfl)
  refine ⟨e, hi, fun y p hp => ?_⟩
  simp only [upd] at hp
  split at hp
  · exact hq p hp
  · exact h.below y p hp

/-- Steps from `x` up to a node without a parent, `f` at most. -/
def walk (P : Nat → Option Nat) : Nat → Nat → Nat
  | 0, _ => 0
  | f + 1, x => match P x with
    | none => 0
    | some p => walk P f p + 1

/-- Every parent lies above its child, below `M`. -/
def Rising (P : Nat → Option Nat) (M : Nat) : Prop := ∀ x p, P x = some p → x < p ∧ p < M

theorem walk_succ (P : Nat → Option Nat) (M : Nat) (hP : Rising P M) :
    ∀ f x, x < M → M - x ≤ f → walk P (f + 1) x = walk P f x := by
  intro f
  induction f with
  | zero => intro x hx hf; omega
  | succ f ih =>
    intro x hx hf
    show (match P x with | none => 0 | some p => walk P (f + 1) p + 1) =
      (match P x with | none => 0 | some p => walk P f p + 1)
    cases e : P x with
    | none => rfl
    | some p =>
      have := hP x p e
      simp only [ih p this.2 (by omega)]

theorem walk_stable (P : Nat → Option Nat) (M : Nat) (hP : Rising P M) (x : Nat) (hx : x < M) :
    ∀ f, M - x ≤ f → walk P f x = walk P M x := by
  have up : ∀ j, walk P (M - x + j) x = walk P (M - x) x := by
    intro j
    induction j with
    | zero => rfl
    | succ j ih => rw [← Nat.add_assoc, walk_succ P M hP _ x hx (by omega), ih]
  intro f hf
  have h1 := up (f - (M - x))
  have h2 := up x
  rw [show M - x + (f - (M - x)) = f by omega] at h1
  rw [show M - x + x = M by omega] at h2
  rw [h1, h2]

theorem walk_up (P : Nat → Option Nat) (M : Nat) (hP : Rising P M) (x p : Nat) (hp : P x = some p) :
    walk P M x = walk P M p + 1 := by
  have := hP x p hp
  obtain ⟨f, hf⟩ : ∃ f, M = f + 1 := ⟨M - 1, by omega⟩
  rw [hf]
  show (match P x with | none => 0 | some p => walk P f p + 1) = _
  rw [hp]
  simp only
  rw [walk_stable P M hP p this.2 f (by omega), hf]

theorem tree_depth_ok (l : Ints) (P : Nat → Option Nat) (M : Nat) (h : DadHolds l P M) (hP : Rising P M)
    (x : Nat) (hx : x < M) (F : Nat) (hF : M < F) (H : Mem → Prop) :
    Returns F («core:deflate/tree_depth» l (Int32.ofNat x)) (Int32.ofNat (walk P M x)) H := by
  have hs := h.ints.small
  simp only [«core:deflate/tree_depth», «core:deflate/tree_depth$loop_1».eq_unfold]
  let I : Int32 × Int32 → Prop := fun s => ∃ y d, s = (Int32.ofNat d, Int32.ofNat y) ∧ y < M ∧
    d + walk P M y = walk P M x
  let μ : Int32 × Int32 → Nat := fun s => M - s.2.toBitVec.toNat
  let Q : Nat × (Int32 × Int32) → Prop := fun r => r.2.1 = Int32.ofNat (walk P M x)
  suffices hs' : ∃ v, v = Int32.ofNat (walk P M x) ∧ Returns F _ v H by
    obtain ⟨_, rfl, hy⟩ := hs'; exact hy
  refine loop_bind_measure _ _ _ I μ Q F ?_ ⟨x, 0, rfl, hx, by omega⟩
    (by show M - (Int32.ofNat x).toBitVec.toNat < F; omega) _ ?_
  · rintro ⟨d', n'⟩ ⟨y, d, he, hy, hd⟩
    obtain ⟨rfl, rfl⟩ := Prod.mk.inj he
    cases e : P y with
    | none =>
      refine ⟨.done 0 (Int32.ofNat d, Int32.ofNat y), Or.inr ⟨0, _, rfl, ?_⟩, ?_⟩
      · show Int32.ofNat d = _
        have : walk P M y = 0 := by
          obtain ⟨f, hf⟩ : ∃ f, M = f + 1 := ⟨M - 1, by omega⟩
          rw [hf]; show (match P y with | none => 0 | some p => walk P f p + 1) = 0; rw [e]
        rw [← hd, this, Nat.add_zero]
      · simp only [ints_get l _ M h.ints y hy, e, link, pure_bind, ge_iff_le, i32_lit, i32_le_m1 0 (by omega),
          decide_false, Bool.not_false, ↓reduceIte]
        exact Returns.pure _ _ _
    | some p =>
      have hp := hP y p e
      have hw := walk_up P M hP y p e
      refine ⟨.next (Int32.ofNat (d + 1), Int32.ofNat p), Or.inl ⟨_, rfl, ⟨p, d + 1, rfl, hp.2, by omega⟩, ?_⟩, ?_⟩
      · simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
      · simp only [ints_get l _ M h.ints y hy, e, link, pure_bind, ge_iff_le, i32_lit, i32_le 0 p (by omega) (by omega),
          Nat.zero_le, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, i32_add]
        exact Returns.pure _ _ _
  · rintro ⟨e, d', n'⟩ hq
    exact ⟨_, hq, Returns.pure _ _ _⟩

/-! ## The queue of merged nodes -/

abbrev Pairs := «core:prelude/list.wado/List<[i32,i32]>»

/-- `l` holds `t` merged nodes, `Int32.ofNat (S + q)` at place `q`, whatever their
frequencies. That names node `S + q` only where the caller bounds `S + q` below `2^31`. -/
structure MergedHold (l : Pairs) (S t : Nat) : Prop where
  used : l.used = Int32.ofNat t
  size : t ≤ l.repr.size
  cap : l.repr.size < 2 ^ 30
  get : ∀ q, q < t → ∃ f, l.repr[q]? = some (some (f, Int32.ofNat (S + q)))

theorem merged_len (l : Pairs) (S t : Nat) (h : MergedHold l S t) :
    «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>::len» l = pure (Int32.ofNat t) := by
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>::len», h.used]

theorem merged_get (l : Pairs) (S t : Nat) (h : MergedHold l S t) (q : Nat) (hq : q < t) :
    ∃ f, «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>^core:prelude/traits.wado/Index<i32>::index»
      l (Int32.ofNat q) = pure (f, Int32.ofNat (S + q)) := by
  have hc := h.cap
  have hz := h.size
  obtain ⟨f, hf⟩ := h.get q hq
  refine ⟨f, ?_⟩
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>^core:prelude/traits.wado/Index<i32>::index»,
    «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>^core:prelude/traits.wado/Index<i32>::index$unchecked»,
    merged_len l S t h, Builtin.array_get_value, Int32.toInt_ofNat_of_lt (show q < 2 ^ 31 by omega), Int.toNat_natCast,
    hf, i32_lit, i32_le 0 q (by omega) (by omega), i32_lt q t (by omega) (by omega), Nat.zero_le, hq, decide_true,
    Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, i32_lt q 0 (by omega) (by omega),
    Nat.not_lt_zero]
  rfl

theorem merged_push (l : Pairs) (S t : Nat) (h : MergedHold l S t) (f : Int32) (ht : t < 2 ^ 28) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>::push» l (f, Int32.ofNat (S + t)) =
      pure ((), l') ∧ MergedHold l' S (t + 1) := by
  obtain ⟨hu, hsz, hcap, hd⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hsz hcap hd
  subst hu
  have set_hold : ∀ r : Array (Option (Int32 × Int32)), t < r.size → r.size < 2 ^ 30 →
      (∀ q, q < t → ∃ f, r[q]? = some (some (f, Int32.ofNat (S + q)))) →
      MergedHold ⟨r.set! t (some (f, Int32.ofNat (S + t))), Int32.ofNat (t + 1)⟩ S (t + 1) := by
    intro r hr hrc hrd
    refine ⟨rfl, by simp; omega, by simp; omega, fun q hq => ?_⟩
    simp only [Array.set!_eq_setIfInBounds, Array.getElem?_setIfInBounds]
    by_cases e : t = q
    · subst e; exact ⟨f, by simp [hr]⟩
    · simp only [e, ↓reduceIte]; exact hrd q (by omega)
  by_cases hg : t < repr.size
  · refine ⟨_, ?_, set_hold repr hg hcap hd⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>::push»,
      «core:prelude/array.wado/Array<[i32,i32]>::len», Builtin.array_len,
      «core:prelude/array.wado/Array<[i32,i32]>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg,
      Builtin.array_set, Int32.toInt_ofNat_of_lt (show t < 2 ^ 31 by omega), Int.toNat_natCast, and_self]
    rfl
  · refine ⟨_, ?_, set_hold (copied (Array.replicate (max (repr.size * 2) 4) default) 0 repr 0 t)
      (by simp; omega) (by simp; omega) (fun q hq => ?_)⟩
    · wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>::push»,
        «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>::grow»,
        «core:prelude/array.wado/Array<[i32,i32]>::len», Builtin.array_len, Builtin.array_move,
        «core:prelude/array.wado/Array<[i32,i32]>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg,
        Builtin.array_set, Int32.toInt_ofNat_of_lt (show t < 2 ^ 31 by omega), Int.toNat_natCast, and_self]
      rfl
    · obtain ⟨g, hgq⟩ := hd q hq
      refine ⟨g, ?_⟩
      rw [getElem?_pos _ q (by simp; omega), ← getElem!_pos _ q (by simp; omega),
        copied_get _ _ _ _ _ _ (by simp; omega)]
      simp only [Nat.zero_le, Nat.zero_add, Nat.sub_zero, hq, show q < repr.size by omega, and_self, ↓reduceIte]
      rw [getElem!_pos repr q (by omega)]
      rw [getElem?_pos repr q (by omega)] at hgq
      exact congrArg _ (Option.some.inj hgq)

/-! ## The forest the merges build -/

/-- How many nodes below `M` have `y` as their parent. -/
def kids (P : Nat → Option Nat) (M y : Nat) : Nat := sumTo (fun x => if P x = some y then 1 else 0) M

theorem kids_upd (P : Nat → Option Nat) (M z π y : Nat) (hz : z < M) (hn : P z = none) :
    kids (upd P z (some π)) M y = kids P M y + (if π = y then 1 else 0) := by
  simp only [kids]
  rw [← sumTo_single z (if π = y then 1 else 0) M hz, ← sumTo_add]
  apply sumTo_congr
  intro x _
  simp only [upd]
  by_cases e : x = z
  · subst e; simp [hn]
  · simp [e]

/-- After `t` merges, which took the first `a` leaves and the first `b` merged
nodes: the parents point up into the merged nodes made so far, below `S + top`,
exactly the taken nodes have one, and each merged node has two children. -/
structure Forest (S n M : Nat) (σ : Nat → Nat) (P : Nat → Option Nat) (t a b top : Nat) : Prop where
  par : ∀ x p, P x = some p → x < p ∧ S ≤ p ∧ p < S + top
  leafs : ∀ p, p < n → ((P (σ p)).isSome ↔ p < a)
  inner : ∀ q, q ≤ t → ((P (S + q)).isSome ↔ q < b)
  only : ∀ x, (P x).isSome → (∃ p, p < n ∧ x = σ p) ∨ (∃ q, q < t ∧ x = S + q)
  two : ∀ q, q < t → kids P M (S + q) = 2

/-- The leaves are distinct symbols below `S`, and the nodes fit below `M`. -/
structure Leaves (S n M : Nat) (σ : Nat → Nat) : Prop where
  below : ∀ p, p < n → σ p < S
  inj : ∀ p p', p < n → p' < n → σ p = σ p' → p = p'
  room : 2 * S + 1 ≤ M

theorem Forest.pick_leaf {S n M : Nat} {σ : Nat → Nat} {P : Nat → Option Nat} {t a b : Nat}
    (hl : Leaves S n M σ) (h : Forest S n M σ P t a b (t + 1)) (ha : a < n) (hbt : b ≤ t) :
    Forest S n M σ (upd P (σ a) (some (S + t))) t (a + 1) b (t + 1) ∧
    kids (upd P (σ a) (some (S + t))) M (S + t) = kids P M (S + t) + 1 := by
  have hσ := hl.below a ha
  have hn : P (σ a) = none := by
    have := h.leafs a ha
    cases e : P (σ a) with
    | none => rfl
    | some _ => simp [e] at this
  refine ⟨⟨fun x p hp => ?_, fun p hp => ?_, fun q hq => ?_, fun x hx => ?_, fun q hq => ?_⟩, ?_⟩
  · simp only [upd] at hp
    split at hp
    · rename_i e; subst e; cases hp; exact ⟨by omega, by omega, by omega⟩
    · exact h.par x p hp
  · simp only [upd]
    by_cases e : σ p = σ a
    · have := hl.inj p a hp ha e; subst this; simp
    · have hpa : p ≠ a := fun c => e (c ▸ rfl)
      simp only [e, ↓reduceIte, h.leafs p hp]; omega
  · simp only [upd, show S + q ≠ σ a by omega, ↓reduceIte]; exact h.inner q hq
  · simp only [upd] at hx
    split at hx
    · rename_i e; exact Or.inl ⟨a, ha, e⟩
    · exact h.only x hx
  · rw [kids_upd P M (σ a) (S + t) (S + q) (by have := hl.room; omega) hn, h.two q hq]
    simp; omega
  · rw [kids_upd P M (σ a) (S + t) (S + t) (by have := hl.room; omega) hn]; simp

theorem Forest.pick_merged {S n M : Nat} {σ : Nat → Nat} {P : Nat → Option Nat} {t a b : Nat}
    (hl : Leaves S n M σ) (h : Forest S n M σ P t a b (t + 1)) (hb : b < t) (hM : S + t < M) :
    Forest S n M σ (upd P (S + b) (some (S + t))) t a (b + 1) (t + 1) ∧
    kids (upd P (S + b) (some (S + t))) M (S + t) = kids P M (S + t) + 1 := by
  have hn : P (S + b) = none := by
    have := h.inner b (by omega)
    cases e : P (S + b) with
    | none => rfl
    | some _ => simp [e] at this
  refine ⟨⟨fun x p hp => ?_, fun p hp => ?_, fun q hq => ?_, fun x hx => ?_, fun q hq => ?_⟩, ?_⟩
  · simp only [upd] at hp
    split at hp
    · rename_i e; subst e; cases hp; exact ⟨by omega, by omega, by omega⟩
    · exact h.par x p hp
  · have := hl.below p hp
    simp only [upd, show σ p ≠ S + b by omega, ↓reduceIte]; exact h.leafs p hp
  · simp only [upd]
    by_cases e : q = b
    · subst e; simp
    · simp only [show S + q ≠ S + b by omega, ↓reduceIte, h.inner q hq]; omega
  · simp only [upd] at hx
    split at hx
    · rename_i e; exact Or.inr ⟨b, hb, e⟩
    · exact h.only x hx
  · rw [kids_upd P M (S + b) (S + t) (S + q) (by omega) hn, h.two q hq]
    simp; omega
  · rw [kids_upd P M (S + b) (S + t) (S + t) (by omega) hn]; simp

theorem sumTo_reindex (σ : Nat → Nat) (g : Nat → Nat) (M : Nat) :
    ∀ n, (∀ p, p < n → σ p < M) → (∀ p p', p < n → p' < n → σ p = σ p' → p = p') →
      sumTo (fun x => if ∃ p, p < n ∧ σ p = x then g x else 0) M = sumTo (fun p => g (σ p)) n := by
  intro n
  induction n with
  | zero => intro _ _; simp only [Nat.not_lt_zero, false_and, exists_false, ↓reduceIte]; exact sumTo_zero M
  | succ n ih =>
    intro hb hi
    rw [sumTo, ← ih (fun p hp => hb p (by omega)) (fun p p' hp hp' => hi p p' (by omega) (by omega)),
      ← sumTo_single (σ n) (g (σ n)) M (hb n (by omega)), ← sumTo_add]
    apply sumTo_congr
    intro x _
    by_cases e : x = σ n
    · subst e
      have : ¬ ∃ p, p < n ∧ σ p = σ n := fun ⟨p, hp, he⟩ => by have := hi p n (by omega) (by omega) he; omega
      simp only [this, ↓reduceIte, Nat.zero_add]
      have hn : ∃ p, p < n + 1 ∧ σ p = σ n := ⟨n, by omega, rfl⟩
      simp only [hn, ↓reduceIte]
    · have : (∃ p, p < n + 1 ∧ σ p = x) ↔ (∃ p, p < n ∧ σ p = x) := by
        constructor
        · rintro ⟨p, hp, he⟩
          refine ⟨p, ?_, he⟩
          by_cases c : p = n
          · subst c; exact absurd he.symm e
          · omega
        · rintro ⟨p, hp, he⟩; exact ⟨p, by omega, he⟩
      simp only [this, e, ↓reduceIte, Nat.add_zero]

/-- What the walk from a node can be, in a forest whose parents lie in `[S, R]`. -/
theorem walk_bound (P : Nat → Option Nat) (S R : Nat) (hP : ∀ x p, P x = some p → x < p ∧ S ≤ p ∧ p ≤ R) :
    ∀ f x, (S ≤ x → walk P f x ≤ R - x) ∧ walk P f x ≤ R + 1 - S := by
  intro f
  induction f with
  | zero => intro x; simp [walk]
  | succ f ih =>
    intro x
    show (S ≤ x → (match P x with | none => 0 | some p => walk P f p + 1) ≤ R - x) ∧
      (match P x with | none => 0 | some p => walk P f p + 1) ≤ R + 1 - S
    cases e : P x with
    | none => simp
    | some p =>
      have := hP x p e
      have := ih p
      simp only
      omega

/-- A merge starts: nothing points at the node it makes yet. -/
theorem Forest.open {S n M : Nat} {σ : Nat → Nat} {P : Nat → Option Nat} {t a b : Nat}
    (h : Forest S n M σ P t a b t) :
    Forest S n M σ P t a b (t + 1) ∧ kids P M (S + t) = 0 := by
  refine ⟨⟨fun x p hp => by have := h.par x p hp; omega, h.leafs, h.inner, h.only, h.two⟩, ?_⟩
  simp only [kids]
  rw [sumTo_congr _ (fun _ => 0) M (fun x _ => by
    have : P x ≠ some (S + t) := fun e => by have := h.par x _ e; omega
    simp [this])]
  exact sumTo_zero M

/-- A merge ends with its node's two children taken. -/
theorem Forest.close {S n M : Nat} {σ : Nat → Nat} {P : Nat → Option Nat} {t a b : Nat}
    (hl : Leaves S n M σ) (h : Forest S n M σ P t a b (t + 1)) (hb : b ≤ t) (h2 : kids P M (S + t) = 2) :
    Forest S n M σ P (t + 1) a b (t + 1) := by
  refine ⟨h.par, h.leafs, fun q hq => ?_, fun x hx => ?_, fun q hq => ?_⟩
  · by_cases e : q = t + 1
    · subst e
      have : P (S + (t + 1)) = none := by
        cases c : P (S + (t + 1)) with
        | none => rfl
        | some _ =>
          rcases h.only (S + (t + 1)) (by rw [c]; rfl) with ⟨p, hp, e⟩ | ⟨q, hq, e⟩
          · have := hl.below p hp; omega
          · omega
      simp [this]; omega
    · exact h.inner q (by omega)
  · rcases h.only x hx with h1 | ⟨q, hq, e⟩
    · exact Or.inl h1
    · exact Or.inr ⟨q, by omega, e⟩
  · by_cases e : q = t
    · subst e; exact h2
    · exact h.two q (by omega)

/-- When the merges end, at one root, the leaves' depths fill the Kraft sum. -/
theorem Forest.kraft {S n M : Nat} {σ : Nat → Nat} {P : Nat → Option Nat}
    (hl : Leaves S n M σ) (h : Forest S n M σ P (n - 1) n (n - 2) (n - 1)) (hn : 2 ≤ n) (hnS : n ≤ S)
    (N : Nat) (hN : n ≤ N) :
    Rising P M ∧ (∀ p, p < n → 1 ≤ walk P M (σ p) ∧ walk P M (σ p) < n) ∧
      sumTo (fun p => 2 ^ (N - walk P M (σ p))) n = 2 ^ N := by
  have hroom := hl.room
  let R := S + n - 2
  have hpar : ∀ x p, P x = some p → x < p ∧ S ≤ p ∧ p ≤ R := fun x p hp => by
    have := h.par x p hp; omega
  have hrise : Rising P M := fun x p hp => by have := h.par x p hp; omega
  have hR : P R = none := by
    have := h.inner (n - 2) (by omega)
    show P (S + n - 2) = none
    rw [show S + n - 2 = S + (n - 2) by omega]
    cases e : P (S + (n - 2)) with
    | none => rfl
    | some _ => simp [e] at this
  -- Every node but the root has a parent.
  have hhas : ∀ x, ((∃ p, p < n ∧ σ p = x) ∨ (S ≤ x ∧ x ≤ R)) → x ≠ R → ∃ p, P x = some p := by
    intro x hx hxR
    rcases hx with ⟨p, hp, rfl⟩ | ⟨h1, h2⟩
    · have := (h.leafs p hp).mpr hp
      exact Option.isSome_iff_exists.mp this
    · have := (h.inner (x - S) (by omega)).mpr (by omega)
      rw [show S + (x - S) = x by omega] at this
      exact Option.isSome_iff_exists.mp this
  let node : Nat → Bool := fun x => decide ((∃ p, p < n ∧ σ p = x) ∨ (S ≤ x ∧ x ≤ R))
  let dad : Nat → Nat := fun x => (P x).getD 0
  -- A node's children are the nodes whose parent it is.
  have hkid : ∀ x y, (node x = true ∧ x ≠ R ∧ dad x = y) ↔ (S ≤ y ∧ P x = some y) := by
    intro x y
    constructor
    · rintro ⟨hx, hxR, hd⟩
      obtain ⟨p, hp⟩ := hhas x (of_decide_eq_true hx) hxR
      simp only [dad, hp, Option.getD_some] at hd
      subst hd
      exact ⟨(hpar x p hp).2.1, hp⟩
    · rintro ⟨hy, hp⟩
      have hxR : x ≠ R := fun e => by rw [e, hR] at hp; cases hp
      refine ⟨decide_eq_true ?_, hxR, by simp [dad, hp]⟩
      rcases h.only x (by simp [hp]) with ⟨p, hp', e⟩ | ⟨q, hq, e⟩
      · exact Or.inl ⟨p, hp', e.symm⟩
      · exact Or.inr ⟨by omega, by omega⟩
  have hcount : ∀ y, sumTo (fun x => if node x = true ∧ x ≠ R ∧ dad x = y then 1 else 0) M =
      if S ≤ y then kids P M y else 0 := by
    intro y
    by_cases hy : S ≤ y
    · simp only [hy, ↓reduceIte, kids]
      apply sumTo_congr; intro x _
      by_cases c : node x = true ∧ x ≠ R ∧ dad x = y
      · simp [c, ((hkid x y).mp c).2]
      · have : P x ≠ some y := fun e => c ((hkid x y).mpr ⟨hy, e⟩)
        simp [c, this]
    · simp only [hy, ↓reduceIte]
      rw [sumTo_congr _ (fun _ => 0) M (fun x _ => by
        have : ¬ (node x = true ∧ x ≠ R ∧ dad x = y) := fun c => hy ((hkid x y).mp c).1
        simp [this])]
      exact sumTo_zero M
  have hwb := walk_bound P S R hpar M
  have ht : FullTree M R node dad (walk P M) := by
    refine ⟨⟨decide_eq_true (Or.inr ⟨by omega, Nat.le_refl _⟩), by omega⟩, fun x hx hxR => ?_, ?_,
      fun x hx hxR => ?_, fun p hp => ?_⟩
    · obtain ⟨p, hp⟩ := hhas x (of_decide_eq_true hx) hxR
      have := hpar x p hp
      simp only [dad, hp, Option.getD_some]
      exact ⟨decide_eq_true (Or.inr ⟨this.2.1, this.2.2⟩), this.1, this.2.2⟩
    · obtain ⟨f, hf⟩ : ∃ f, M = f + 1 := ⟨M - 1, by omega⟩
      rw [hf]; show (match P R with | none => 0 | some p => walk P f p + 1) = 0; rw [hR]
    · obtain ⟨p, hp⟩ := hhas x (of_decide_eq_true hx) hxR
      simp only [dad, hp, Option.getD_some]
      exact walk_up P M hrise x p hp
    · rw [hcount p]
      by_cases hs : S ≤ p
      · simp only [hs, ↓reduceIte]
        rcases of_decide_eq_true hp with ⟨p', hp', e⟩ | ⟨_, h2⟩
        · have := hl.below p' hp'; omega
        · have := h.two (p - S) (by omega)
          rw [show S + (p - S) = p by omega] at this
          exact Or.inr this
      · simp [hs]
  have hk := FullTree.kraft ht N (fun x hx => by
    rcases of_decide_eq_true hx with ⟨p, hp, rfl⟩ | ⟨h1, _⟩
    · have := (hwb (σ p)).2; omega
    · have := (hwb x).1 h1; omega)
  refine ⟨hrise, fun p hp => ?_, ?_⟩
  · obtain ⟨q, hq⟩ := hhas (σ p) (Or.inl ⟨p, hp, rfl⟩) (by have := hl.below p hp; omega)
    have := walk_up P M hrise (σ p) q hq
    have := (hwb (σ p)).2
    omega
  · rw [← sumTo_reindex σ (fun x => 2 ^ (N - walk P M x)) M n (fun p hp => by have := hl.below p hp; omega)
      hl.inj, ← hk]
    apply sumTo_congr
    intro x _
    have : (node x = true ∧ FullTree.leaf node dad R M x) ↔ ∃ p, p < n ∧ σ p = x := by
      simp only [FullTree.leaf]
      rw [hcount x]
      constructor
      · rintro ⟨hx, hlf⟩
        rcases of_decide_eq_true hx with h1 | ⟨h1, h2⟩
        · exact h1
        · simp only [h1, ↓reduceIte] at hlf
          have := h.two (x - S) (by omega)
          rw [show S + (x - S) = x by omega] at this
          omega
      · rintro ⟨p, hp, rfl⟩
        have := hl.below p hp
        exact ⟨decide_eq_true (Or.inl ⟨p, hp, rfl⟩), by simp; omega⟩
    by_cases c : ∃ p, p < n ∧ σ p = x
    · simp [c, this.mpr c]
    · have : ¬ (node x = true ∧ FullTree.leaf node dad R M x) := fun d => c (this.mp d)
      simp only [c, ↓reduceIte]
      split
      · rename_i hh; exact absurd hh this
      · rfl

/-! ## `huffman_parents` -/

theorem fill_get (v : Int32) (o : Nat) :
    ∀ (l : List Nat) (a : Array Int32), (l.foldl (fun acc k => acc.set! (o + k) v) a).size = a.size ∧
      ∀ x, x < a.size → (l.foldl (fun acc k => acc.set! (o + k) v) a)[x]! = if x - o ∈ l ∧ o ≤ x then v else a[x]!
  | [], a => ⟨rfl, fun x _ => by simp⟩
  | k :: l, a => by
    obtain ⟨hs, hg⟩ := fill_get v o l (a.set! (o + k) v)
    simp only [Array.set!_eq_setIfInBounds, Array.size_setIfInBounds] at hs hg
    refine ⟨by simp only [List.foldl_cons, Array.set!_eq_setIfInBounds]; exact hs, fun x hx => ?_⟩
    simp only [List.foldl_cons, Array.set!_eq_setIfInBounds]
    rw [hg x hx, getElem!_pos _ x (by simp; omega), Array.getElem_setIfInBounds (by omega),
      getElem!_pos a x hx]
    by_cases e : o + k = x
    · subst e; simp
    · simp only [e, ↓reduceIte, List.mem_cons]
      by_cases c : x - o ∈ l ∧ o ≤ x
      · simp [c]
      · have : ¬ ((x - o = k ∨ x - o ∈ l) ∧ o ≤ x) := fun ⟨d, ho⟩ => by
          rcases d with d | d
          · omega
          · exact c ⟨d, ho⟩
        simp [c, this]

theorem ints_filled (M : Nat) (hM : M < 2 ^ 30) (v : Int32) :
    ∃ l, «core:prelude/list.wado/core:prelude/list.wado/List<i32>::filled» (Int32.ofNat M) v = pure l ∧
      IntsHold l (fun _ => v) M := by
  have hn' := Int32.toInt_ofNat_of_lt (show M < 2 ^ 31 by omega)
  obtain ⟨hs, hg⟩ := fill_get v 0 (List.range M) (Array.replicate M default)
  refine ⟨⟨(List.range M).foldl (fun acc k => acc.set! (0 + k) v) (Array.replicate M default),
    Int32.ofNat M⟩, ?_, ⟨rfl, ?_, hM, fun x hx => ?_⟩⟩
  · simp only [«core:prelude/list.wado/core:prelude/list.wado/List<i32>::filled», Builtin.array_new,
      show ¬ Int32.ofNat M < 0 by rw [Int32.lt_iff_toInt_lt, hn']; simp, ↓reduceIte, hn',
      Int.toNat_natCast, pure_bind, Builtin.array_fill, Array.size_replicate,
      Builtin.inside_whole M (by omega), show ∀ x : Int32, Slot.write x = x from fun _ => rfl]
    rfl
  · simp only [Array.size_replicate] at hs; exact hs
  · simp only [Array.size_replicate] at hg
    rw [hg x hx]; simp [hx]

/-- The parent list starts with no node holding a parent. -/
theorem dad_init (M : Nat) (hM : M < 2 ^ 30) :
    ∃ l, «core:prelude/list.wado/core:prelude/list.wado/List<i32>::filled» (Int32.ofNat M) (-1) = pure l ∧
      DadHolds l (fun _ => none) M := by
  obtain ⟨l, e, h⟩ := ints_filled M hM (-1)
  exact ⟨l, e, h, fun _ _ e => by cases e⟩

/-- The queue of merged nodes starts empty. -/
theorem merged_init (S : Nat) :
    «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32]>^core:prelude/traits.wado/From<Array<[i32,i32]>>::from» #[] =
      pure ⟨#[], 0⟩ ∧ MergedHold ⟨#[], 0⟩ S 0 :=
  ⟨rfl, ⟨rfl, Nat.le_refl _, by simp, fun _ h => absurd h (Nat.not_lt_zero _)⟩⟩

/-- `huffman_parents` over `n ≥ 2` distinct leaves below `S` ends at one root,
with the forest `Forest.kraft` reads: the leaves' depths fill the Kraft sum. -/
theorem huffman_parents_ok (l : Rows) (vs : List Row) (hr : RowsHold l vs) (S : Nat) (σ : Nat → Nat)
    (hσ : ∀ p (hp : p < vs.length), vs[p].2.2 = Int32.ofNat (σ p))
    (hl : Leaves S vs.length (2 * S + 1) σ) (hn : 2 ≤ vs.length) (hnS : vs.length ≤ S) (hS : S < 2 ^ 28)
    (F : Nat) (hF : vs.length < F) (H : Mem → Prop) :
    ∃ dl P, Returns F («core:deflate/huffman_parents» l (Int32.ofNat S)) dl H ∧ DadHolds dl P (2 * S + 1) ∧
      Forest S vs.length (2 * S + 1) σ P (vs.length - 1) vs.length (vs.length - 2) (vs.length - 1) := by
  obtain ⟨dl, hdl, hd0⟩ := dad_init (2 * S + 1) (by omega)
  have h2S : (2 : Int32) * Int32.ofNat S + 1 = Int32.ofNat (2 * S + 1) := by
    simp only [i32_lit, i32_mul, i32_add]
  simp only [«core:deflate/huffman_parents», «core:deflate/huffman_parents$loop_1».eq_unfold,
    «core:deflate/huffman_parents$loop_2».eq_unfold]
  rw [h2S, hdl]
  simp only [(merged_init S).1, rows_len l vs hr, pure_bind]
  suffices h : ∃ b, (∃ P, DadHolds b P (2 * S + 1) ∧
      Forest S vs.length (2 * S + 1) σ P (vs.length - 1) vs.length (vs.length - 2) (vs.length - 1)) ∧
      Returns F _ b H by
    obtain ⟨b, ⟨P, hP, hf⟩, hy⟩ := h; exact ⟨b, P, hy, hP, hf⟩
  let I : Ints × Pairs × Int32 × Int32 × Int32 → Prop := fun s => ∃ t a b P,
    s.2.2.1 = Int32.ofNat a ∧ s.2.2.2.1 = Int32.ofNat b ∧ s.2.2.2.2 = Int32.ofNat (vs.length - t) ∧
    DadHolds s.1 P (2 * S + 1) ∧ MergedHold s.2.1 S t ∧ a + b = 2 * t ∧ a ≤ vs.length ∧ b ≤ t ∧
    (1 ≤ t → b < t) ∧ t ≤ vs.length - 1 ∧ Forest S vs.length (2 * S + 1) σ P t a b t
  let μ : Ints × Pairs × Int32 × Int32 × Int32 → Nat := fun s => s.2.2.2.2.toBitVec.toNat
  let Q : Nat × (Ints × Pairs × Int32 × Int32 × Int32) → Prop := fun r => ∃ P, DadHolds r.2.1 P (2 * S + 1) ∧
    Forest S vs.length (2 * S + 1) σ P (vs.length - 1) vs.length (vs.length - 2) (vs.length - 1)
  have hF0 : Forest S vs.length (2 * S + 1) σ (fun _ => none) 0 0 0 0 :=
    ⟨fun _ _ e => (by cases e), fun p _ => (by simp), fun q _ => (by simp), fun _ e => (by simp at e),
      fun q hq => absurd hq (Nat.not_lt_zero _)⟩
  refine loop_bind_measure _ _ _ I μ Q F ?_
    ⟨0, 0, 0, fun _ => none, rfl, rfl, rfl, hd0, (merged_init S).2, rfl, Nat.zero_le _, Nat.le_refl _,
      fun h => absurd h (by omega), Nat.zero_le _, hF0⟩
    (by show (Int32.ofNat vs.length).toBitVec.toNat < F; rw [toNat_ofNat _ (by omega)]; omega) _ ?_
  · rintro ⟨d, m, li, mi, ro⟩ ⟨t, a, b, P, hli, hmi, hro, hd, hm, hab, ha, hb, hb1, ht, hf⟩
    simp only at hli hmi hro; subst hli hmi hro
    by_cases hlive : t + 1 < vs.length
    · obtain ⟨hf1, hk0⟩ := hf.open
      let J : Ints × Int32 × Int32 × Int32 × Int32 → Prop := fun s => ∃ k a' b' P',
        s.2.1 = Int32.ofNat a' ∧ s.2.2.1 = Int32.ofNat b' ∧ s.2.2.2.2 = Int32.ofNat k ∧ k ≤ 2 ∧
        DadHolds s.1 P' (2 * S + 1) ∧ a' + b' = 2 * t + k ∧ a' ≤ vs.length ∧ b' ≤ t ∧
        Forest S vs.length (2 * S + 1) σ P' t a' b' (t + 1) ∧ kids P' (2 * S + 1) (S + t) = k
      let ν : Ints × Int32 × Int32 × Int32 × Int32 → Nat := fun s => 2 - s.2.2.2.2.toBitVec.toNat
      simp only [gt_iff_lt, i32_lit, i32_lt 1 (vs.length - t) (by omega) (by omega),
        show 1 < vs.length - t by omega, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        merged_len m S t hm, i32_add, pure_bind, bind_assoc]
      refine loop_bind_measure _ _ _ J ν (fun r => J r.2 ∧ r.2.2.2.2.2 = Int32.ofNat 2) F ?_
        ⟨0, a, b, P, rfl, rfl, rfl, by omega, hd, by omega, ha, hb, hf1, hk0⟩
        (by show 2 - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
      · rintro ⟨d', li', mi', fr, k'⟩ ⟨k, a', b', P', hli, hmi, hk, hk2, hd', hab', ha', hb', hf', hkids⟩
        simp only at hli hmi hk; subst hli hmi hk
        by_cases hk2' : k < 2
        · have hS1 : S + t < 2 * S + 1 := by omega
          simp only [i32_lt k 2 (by omega) (by omega), hk2', decide_true, Bool.not_true,
            Bool.false_eq_true, ↓reduceIte]
          have leafS : a' < vs.length → ∃ d'', «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» d' (Int32.ofNat (σ a')) (Int32.ofNat (S + t)) = pure ((), d'') ∧
              ∀ x, J (d'', Int32.ofNat (a' + 1), Int32.ofNat b', x, Int32.ofNat (k + 1)) := by
            intro ha2
            have hx := hl.below a' ha2
            obtain ⟨e, hd''⟩ := dad_set d' P' (2 * S + 1) hd' (σ a') (by omega) (some (S + t))
              (fun p hp => by cases hp; omega)
            obtain ⟨hf'', hk''⟩ := hf'.pick_leaf hl ha2 hb'
            exact ⟨_, e, fun x => ⟨k + 1, a' + 1, b', _, rfl, rfl, rfl, by omega, hd'', by omega, by omega, hb', hf'',
              by omega⟩⟩
          have mergS : b' < t → ∃ d'', «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» d' (Int32.ofNat (S + b')) (Int32.ofNat (S + t)) = pure ((), d'') ∧
              ∀ x, J (d'', Int32.ofNat a', Int32.ofNat (b' + 1), x, Int32.ofNat (k + 1)) := by
            intro hb2
            obtain ⟨e, hd''⟩ := dad_set d' P' (2 * S + 1) hd' (S + b') (by omega) (some (S + t))
              (fun p hp => by cases hp; omega)
            obtain ⟨hf'', hk''⟩ := hf'.pick_merged hl hb2 hS1
            exact ⟨_, e, fun x => ⟨k + 1, a', b' + 1, _, rfl, rfl, rfl, by omega, hd'', by omega, ha', by omega, hf'',
              by omega⟩⟩
          have hν : ∀ (s : Ints) (x y z : Int32),
              ν (s, x, y, z, Int32.ofNat (k + 1)) < ν (d', Int32.ofNat a', Int32.ofNat b', fr, Int32.ofNat k) := by
            intro s x y z; simp only [ν]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
          by_cases ha2 : a' < vs.length
          · have hv := hσ a' ha2
            by_cases hbt : t ≤ b'
            · obtain ⟨d'', e, hJ⟩ := leafS ha2
              refine ⟨.next (d'', Int32.ofNat (a' + 1), Int32.ofNat b', fr + vs[a'].2.1, Int32.ofNat (k + 1)),
                Or.inl ⟨_, rfl, hJ _, hν _ _ _ _⟩, ?_⟩
              simp only [i32_lt a' vs.length (by omega) (by omega), ha2, decide_true, ↓reduceIte, ge_iff_le,
                i32_le t b' (by omega) (by omega), hbt, rows_get l vs hr a' ha2, hv, pure_bind, e, i32_add]
              exact Returns.pure _ _ _
            · obtain ⟨f, hgf⟩ := merged_get m S t hm b' (by omega)
              by_cases c : vs[a'].2.1 ≤ f
              · obtain ⟨d'', e, hJ⟩ := leafS ha2
                refine ⟨.next (d'', Int32.ofNat (a' + 1), Int32.ofNat b', fr + vs[a'].2.1, Int32.ofNat (k + 1)),
                  Or.inl ⟨_, rfl, hJ _, hν _ _ _ _⟩, ?_⟩
                simp only [i32_lt a' vs.length (by omega) (by omega), ha2, decide_true, ↓reduceIte, ge_iff_le,
                  i32_le t b' (by omega) (by omega), hbt, decide_false, Bool.false_eq_true, rows_get l vs hr a' ha2,
                  hgf, c, hv, pure_bind, e, i32_add]
                exact Returns.pure _ _ _
              · obtain ⟨d'', e, hJ⟩ := mergS (by omega)
                refine ⟨.next (d'', Int32.ofNat a', Int32.ofNat (b' + 1), fr + f, Int32.ofNat (k + 1)),
                  Or.inl ⟨_, rfl, hJ _, hν _ _ _ _⟩, ?_⟩
                simp only [i32_lt a' vs.length (by omega) (by omega), ha2, decide_true, ↓reduceIte, ge_iff_le,
                  i32_le t b' (by omega) (by omega), hbt, decide_false, Bool.false_eq_true, rows_get l vs hr a' ha2,
                  hgf, c, pure_bind, e, i32_add]
                exact Returns.pure _ _ _
          · obtain ⟨f, hgf⟩ := merged_get m S t hm b' (by omega)
            obtain ⟨d'', e, hJ⟩ := mergS (by omega)
            refine ⟨.next (d'', Int32.ofNat a', Int32.ofNat (b' + 1), fr + f, Int32.ofNat (k + 1)),
              Or.inl ⟨_, rfl, hJ _, hν _ _ _ _⟩, ?_⟩
            simp only [i32_lt a' vs.length (by omega) (by omega), ha2, decide_false, Bool.false_eq_true,
              ↓reduceIte, hgf, pure_bind, e, i32_add]
            exact Returns.pure _ _ _
        · have hk2'' : k = 2 := by omega
          refine ⟨.done 0 (d', Int32.ofNat a', Int32.ofNat b', fr, Int32.ofNat k), Or.inr ⟨0, _, rfl,
            ⟨k, a', b', P', rfl, rfl, rfl, hk2, hd', hab', ha', hb', hf', hkids⟩, by rw [hk2'']⟩, ?_⟩
          simp only [i32_lt k 2 (by omega) (by omega), hk2', decide_false, Bool.not_false, ↓reduceIte]
          exact Returns.pure _ _ _
      · rintro ⟨e, d', li', mi', fr, k'⟩ ⟨⟨k, a', b', P', hli, hmi, hk, hk2, hd', hab', ha', hb', hf', hkids⟩, hk'⟩
        simp only at hli hmi hk hk'; subst hli hmi hk
        have hk2 : k = 2 := i32_ofNat_inj hk' (by omega) (by omega)
        subst hk2
        obtain ⟨m', hpush, hm'⟩ := merged_push m S t hm fr (by omega)
        refine ⟨.next (d', m', Int32.ofNat a', Int32.ofNat b', Int32.ofNat (vs.length - (t + 1))),
          Or.inl ⟨_, rfl, ⟨t + 1, a', b', P', rfl, rfl, rfl, hd', hm', by omega, ha', by omega, fun _ => by omega,
            by omega, hf'.close hl hb' hkids⟩, ?_⟩, ?_⟩
        · simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · simp only [hpush, pure_bind, i32_sub (vs.length - t) 1 (by omega),
            show vs.length - t - 1 = vs.length - (t + 1) by omega]
          exact Returns.pure _ _ _
    · refine ⟨.done 0 (d, m, Int32.ofNat a, Int32.ofNat b, Int32.ofNat (vs.length - t)), Or.inr ⟨0, _, rfl, ?_⟩, ?_⟩
      · obtain rfl : a = vs.length := by omega
        refine ⟨P, hd, ?_⟩
        rw [show vs.length - 1 = t by omega, show vs.length - 2 = b by omega]
        exact hf
      · simp only [gt_iff_lt, i32_lit, i32_lt 1 (vs.length - t) (by omega) (by omega),
          show ¬ 1 < vs.length - t by omega, decide_false, Bool.not_false, ↓reduceIte]
        exact Returns.pure _ _ _
  · rintro ⟨e, d, m, li, mi, ro⟩ ⟨P, hP, hf⟩
    exact ⟨d, ⟨P, hP, hf⟩, Returns.pure _ _ _⟩

/-- The depths `tree_depth` reads off `huffman_parents`' tree fill the Kraft
sum exactly, each at least 1 and below the number of leaves: `Σ 2^-d = 1`,
counted in units of `2^-N`. -/
theorem huffman_depths (l : Rows) (vs : List Row) (hr : RowsHold l vs) (S : Nat) (σ : Nat → Nat)
    (hσ : ∀ p (hp : p < vs.length), vs[p].2.2 = Int32.ofNat (σ p))
    (hl : Leaves S vs.length (2 * S + 1) σ) (hn : 2 ≤ vs.length) (hnS : vs.length ≤ S) (hS : S < 2 ^ 28)
    (F : Nat) (hF : 2 * S + 1 < F) (H : Mem → Prop) (N : Nat) (hN : vs.length ≤ N) :
    ∃ dl, Returns F («core:deflate/huffman_parents» l (Int32.ofNat S)) dl H ∧ ∃ dep : Nat → Nat,
      (∀ p, p < vs.length →
        Returns F («core:deflate/tree_depth» dl (Int32.ofNat (σ p))) (Int32.ofNat (dep p)) H ∧
        1 ≤ dep p ∧ dep p < vs.length) ∧
      sumTo (fun p => 2 ^ (N - dep p)) vs.length = 2 ^ N := by
  obtain ⟨dl, P, hy, hd, hf⟩ := huffman_parents_ok l vs hr S σ hσ hl hn hnS hS F (by omega) H
  obtain ⟨hrise, hdep, hk⟩ := hf.kraft hl hn hnS N hN
  refine ⟨dl, hy, fun p => walk P (2 * S + 1) (σ p), fun p hp => ⟨?_, hdep p hp⟩, hk⟩
  exact tree_depth_ok dl P _ hd hrise (σ p) (by have := hl.below p hp; omega) F hF H

end TranslatedHuffmanTree
