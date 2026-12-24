import TranslatedHuffmanBuild

/-!
# `build_huffman_tree` gives every used symbol a length, and the lengths fill the Kraft sum
-/

open Wado Translated TranslatedStep TranslatedMatcher TranslatedHuffman TranslatedHuffmanTree TranslatedHuffmanLimit
  TranslatedHuffmanBuild

namespace TranslatedHuffmanLengths

/-- The symbols below `i` of nonzero frequency, in increasing order. -/
def usedTo (f : Nat → Nat) (i : Nat) : List Nat := (List.range i).filter (fun x => 0 < f x)

/-- The row `build_huffman_tree` collects for symbol `x`. -/
def leafRow (f : Nat → Nat) (x : Nat) : Row := (0, Int32.ofNat (f x), Int32.ofNat x)

theorem usedTo_succ (f : Nat → Nat) (i : Nat) :
    usedTo f (i + 1) = usedTo f i ++ (if 0 < f i then [i] else []) := by
  simp only [usedTo, List.range_succ, List.filter_append, List.filter_cons, List.filter_nil]
  by_cases h : 0 < f i <;> simp [h]

theorem mem_usedTo (f : Nat → Nat) (i x : Nat) : x ∈ usedTo f i ↔ x < i ∧ 0 < f x := by
  simp [usedTo]

theorem usedTo_nodup (f : Nat → Nat) (i : Nat) : (usedTo f i).Nodup :=
  List.Nodup.sublist List.filter_sublist List.nodup_range

/-- Rows whose symbols are those of nonzero frequency below `S`, in any order. -/
def Syms (f : Nat → Nat) (S : Nat) (ws : List Row) : Prop :=
  (ws.map (·.2.2)).Perm ((usedTo f S).map Int32.ofNat)

theorem syms_leaves (f : Nat → Nat) (S : Nat) : Syms f S ((usedTo f S).map (leafRow f)) := by
  simp only [Syms, List.map_map]
  exact List.Perm.refl _

/-- What rows naming the used symbols say: each names one, no two the same one,
and every used symbol is named. -/
theorem syms_facts (f : Nat → Nat) (S : Nat) (hS : S < 2 ^ 28) (ws : List Row) (h : Syms f S ws) :
    ws.length = (usedTo f S).length ∧ ∃ σ : Nat → Nat,
      (∀ p (hp : p < ws.length), ws[p].2.2 = Int32.ofNat (σ p)) ∧
      (∀ p, p < ws.length → σ p < S ∧ 0 < f (σ p)) ∧
      (∀ p p', p < ws.length → p' < ws.length → σ p = σ p' → p = p') ∧
      (∀ x, x < S → 0 < f x → ∃ p, p < ws.length ∧ σ p = x) := by
  have hlen : ws.length = (usedTo f S).length := by simpa using h.length_eq
  refine ⟨hlen, fun p => (ws.getD p default).2.2.toBitVec.toNat, ?_⟩
  have hget : ∀ p (hp : p < ws.length), ∃ x, x < S ∧ 0 < f x ∧ ws[p].2.2 = Int32.ofNat x := fun p hp => by
    have hm : ws[p].2.2 ∈ ws.map (·.2.2) := List.mem_map.mpr ⟨_, List.getElem_mem hp, rfl⟩
    obtain ⟨x, hx, e⟩ := List.mem_map.mp (h.mem_iff.mp hm)
    exact ⟨x, ((mem_usedTo f S x).mp hx).1, ((mem_usedTo f S x).mp hx).2, e.symm⟩
  have hσ : ∀ p (hp : p < ws.length), ws[p].2.2 = Int32.ofNat ((ws.getD p default).2.2.toBitVec.toNat) :=
    fun p hp => by
      obtain ⟨x, hx, _, e⟩ := hget p hp
      rw [List.getD_eq_getElem?_getD, List.getElem?_eq_getElem hp, Option.getD_some, e,
        toNat_ofNat x (by omega)]
  have hnd : (ws.map (·.2.2)).Nodup := by
    refine h.nodup_iff.mpr ?_
    refine List.pairwise_map.mpr ((usedTo_nodup f S).imp_of_mem fun {a b} ha hb hab e => hab ?_)
    exact i32_ofNat_inj e (by have := ((mem_usedTo f S a).mp ha).1; omega)
      (by have := ((mem_usedTo f S b).mp hb).1; omega)
  have hval : ∀ p (hp : p < ws.length) x, x < S → ws[p].2.2 = Int32.ofNat x →
      (ws.getD p default).2.2.toBitVec.toNat = x := fun p hp x hx e => by
    rw [hσ p hp] at e
    exact i32_ofNat_inj e (BitVec.isLt _) (by omega)
  refine ⟨hσ, fun p hp => ?_, fun p p' hp hp' e => ?_, fun x hx hfx => ?_⟩
  · obtain ⟨x, hx, hfx, e⟩ := hget p hp
    simp only [hval p hp x hx e]; exact ⟨hx, hfx⟩
  · have e' : ws[p].2.2 = ws[p'].2.2 := by rw [hσ p hp, hσ p' hp']; exact congrArg _ e
    have := (List.Nodup.getElem_inj (hi := by simpa using hp) (hj := by simpa using hp') hnd).mp
      (by simpa using e')
    exact this
  · have hm : Int32.ofNat x ∈ ws.map (·.2.2) :=
      h.mem_iff.mpr (List.mem_map.mpr ⟨x, (mem_usedTo f S x).mpr ⟨hx, hfx⟩, rfl⟩)
    obtain ⟨p, hp, e⟩ := List.mem_iff_getElem.mp hm
    simp only [List.length_map] at hp
    simp only [List.getElem_map] at e
    exact ⟨p, hp, hval p hp x hx e⟩

theorem syms_perm (f : Nat → Nat) (S : Nat) (vs ws : List Row) (h : Syms f S vs) (hp : ws.Perm vs) :
    Syms f S ws := (hp.map _).trans h

theorem syms_rank (f : Nat → Nat) (S : Nat) (ws : List Row) (e : Nat → Nat) (h : Syms f S ws) :
    Syms f S (rankRows ws e ws.length) := by
  have : (rankRows ws e ws.length).map (·.2.2) = ws.map (·.2.2) := by
    apply List.ext_getElem (by simp [rankRows])
    intro q h1 h2
    simp only [List.length_map] at h2
    simp [rankRows, List.getD_eq_getElem?_getD, List.getElem?_eq_getElem h2]
  simpa only [Syms, this] using h

theorem usedTo_length (f : Nat → Nat) (i : Nat) : (usedTo f i).length ≤ i := by
  simpa [usedTo] using List.length_filter_le (fun x => decide (0 < f x)) (List.range i)

theorem sumTo_const_le (g : Nat → Nat) (B n : Nat) (h : ∀ p, p < n → g p ≤ B) : sumTo g n ≤ n * B := by
  induction n with
  | zero => simp [sumTo]
  | succ n ih =>
    simp only [sumTo]; have := ih (fun p hp => h p (by omega)); have := h n (by omega)
    rw [Nat.succ_mul]; omega

/-- `build_huffman_tree` over the frequencies `f` of `S` symbols, at least one
of them used, gives a length from 1 to `m` to every used symbol and 0 to the
rest. Over two or more used symbols the lengths fill the Kraft sum exactly;
over one, its length is 1. -/
theorem build_huffman_tree_ok (fl : Ints) (f : Nat → Nat) (S M m : Nat)
    (hf : IntsHold fl (fun x => Int32.ofNat (f x)) M) (hSM : S ≤ M) (hfb : ∀ x, x < S → f x < 2 ^ 31)
    (hS : S < 2 ^ 28) (hm1 : 1 ≤ m) (hm : m ≤ 15) (hSm : S ≤ 2 ^ m) (hSm' : S * 2 ^ m < 2 ^ 30)
    (hused : ∃ x, x < S ∧ 0 < f x) (F : Nat) (hF : S * 2 ^ m + 2 * S + m + 3 < F) (H : Mem → Prop) :
    ∃ ll L, Yields F («core:deflate/build_huffman_tree» fl (Int32.ofNat S) (Int32.ofNat m)) ll H ∧
      LensHold ll L S ∧ (∀ x, x < S → (0 < f x ↔ 1 ≤ L x) ∧ L x ≤ m) ∧
      (2 ≤ (usedTo f S).length → sumTo (fun x => if 0 < f x then 2 ^ (m - L x) else 0) S = 2 ^ m) ∧
      ((usedTo f S).length = 1 → ∀ x, x < S → 0 < f x → L x = 1) := by
  let R : «core:prelude/list.wado/List<u8>» → Prop := fun ll => ∃ L, LensHold ll L S ∧
    (∀ x, x < S → (0 < f x ↔ 1 ≤ L x) ∧ L x ≤ m) ∧
    (2 ≤ (usedTo f S).length → sumTo (fun x => if 0 < f x then 2 ^ (m - L x) else 0) S = 2 ^ m) ∧
    ((usedTo f S).length = 1 → ∀ x, x < S → 0 < f x → L x = 1)
  suffices hs : ∃ ll, R ll ∧ Yields F («core:deflate/build_huffman_tree» fl (Int32.ofNat S) (Int32.ofNat m)) ll H by
    obtain ⟨ll, ⟨L, h1, h2, h3, h4⟩, hy⟩ := hs
    exact ⟨ll, L, hy, h1, h2, h3, h4⟩
<<<<<<< HEAD
  have hr0 : «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2479>>::from» #[] =
||||||| 2a7dc14b243
  have hr0 : «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2503>>::from» #[] =
=======
  have hr0 : «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2518>>::from» #[] =
>>>>>>> origin/main
      pure ⟨#[], 0⟩ := rfl
  simp only [«core:deflate/build_huffman_tree», «core:deflate/build_huffman_tree$loop_1».eq_unfold, hr0, pure_bind]
  let I : Rows × Int32 → Prop := fun s => ∃ i, s.2 = Int32.ofNat i ∧ i ≤ S ∧
    RowsHold s.1 ((usedTo f i).map (leafRow f)) ∧ s.1.repr.size < 2 ^ 30
  let μ : Rows × Int32 → Nat := fun s => S - s.2.toBitVec.toNat
  let Q : Nat × (Rows × Int32) → Prop := fun r =>
    RowsHold r.2.1 ((usedTo f S).map (leafRow f)) ∧ r.2.1.repr.size < 2 ^ 30
  refine loop_bind_measure (⟨#[], 0⟩, Int32.ofNat 0) _ _ I μ Q F ?_
    ⟨0, rfl, Nat.zero_le _, ⟨rfl, by simp [usedTo], by simp [usedTo], fun k hk => absurd hk (by simp [usedTo])⟩,
      by simp⟩
    (by show S - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
  · rintro ⟨lv, i'⟩ ⟨i, hi', hi, hlv, hsz⟩
    simp only at hi'; subst hi'
    have hlen := usedTo_length f i
    by_cases hiS : i < S
    · have hfi := hfb i hiS
      have hnext : ∀ lv', RowsHold lv' ((usedTo f (i + 1)).map (leafRow f)) → lv'.repr.size < 2 ^ 30 →
          Passes I μ Q (lv, Int32.ofNat i) (.next (lv', Int32.ofNat (i + 1))) := fun lv' h1 h2 =>
        Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega, h1, h2⟩, by
          simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega⟩
      simp only [i32_lt i S (by omega) (by omega), hiS, decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte, ints_get fl _ M hf i (by omega), gt_iff_lt, i32_lit, i32_lt 0 (f i) (by omega) hfi, pure_bind]
      by_cases hpos : 0 < f i
      · obtain ⟨lv', epush, h1, h2⟩ := rows_push lv _ hlv hsz (by simp; omega) (leafRow f i)
        rw [show (usedTo f i).map (leafRow f) ++ [leafRow f i] = (usedTo f (i + 1)).map (leafRow f) by
          rw [usedTo_succ]; simp [hpos]] at h1
        refine ⟨_, hnext lv' h1 h2, ?_⟩
        simp only [hpos, decide_true, ↓reduceIte, i32_add]
        rw [show (Int32.ofNat 0, Int32.ofNat (f i), Int32.ofNat i) = leafRow f i from rfl, epush]
        exact Yields.pure _ _ _
      · rw [show usedTo f i = usedTo f (i + 1) by rw [usedTo_succ]; simp [hpos]] at hlv
        refine ⟨_, hnext lv hlv hsz, ?_⟩
        simp only [hpos, decide_false, Bool.false_eq_true, ↓reduceIte, i32_add]
        exact Yields.pure _ _ _
    · have hiS' : i = S := by omega
      subst hiS'
      refine ⟨.done 0 (lv, Int32.ofNat i), Or.inr ⟨0, _, rfl, hlv, hsz⟩, ?_⟩
      simp only [i32_lt i i (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _
  · rintro ⟨e', lv, i'⟩ ⟨hlv, hsz⟩
    have hsy := syms_leaves f S
    obtain ⟨hn, σ, hσ, hσS, hσi, hσs⟩ := syms_facts f S hS _ hsy
    simp only [List.length_map] at hn hσ hσS hσi hσs
    have hn0 : 1 ≤ (usedTo f S).length := by
      obtain ⟨x, hx, hfx⟩ := hused
      obtain ⟨p, hp, _⟩ := hσs x hx hfx
      omega
    have hnS := usedTo_length f S
    obtain ⟨ll0, hll0, hl0⟩ := lens_init S (by omega)
    simp only [rows_len lv _ hlv, List.length_map, gt_iff_lt, i32_lit, i32_lt 0 (usedTo f S).length (by omega) (by omega),
      show 0 < (usedTo f S).length by omega, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
      hll0, pure_bind]
    have hσ1 : ∀ x, x < S → 0 < f x → ∃ p, p < (usedTo f S).length ∧ σ p = x := hσs
    by_cases h1 : (usedTo f S).length = 1
    · have hp0 : 0 < ((usedTo f S).map (leafRow f)).length := by simp; omega
      obtain ⟨eset, hl1⟩ := lens_set ll0 _ S hl0 (σ 0) (hσS 0 (by omega)).1 1
      simp only [h1, i32_beq 1 1 (by omega) (by omega), decide_true, ↓reduceIte,
        rows_get lv _ hlv 0 hp0, pure_bind, hσ 0 (by omega)]
      rw [show (1 : UInt8) = (1 : Nat).toUInt8 from rfl, eset]
      refine ⟨_, ⟨_, hl1, fun x hx => ?_, fun h2 => by omega, fun _ x hx hfx => ?_⟩, ?_⟩
      · by_cases e : x = σ 0
        · subst e; simp [upd, (hσS 0 (by omega)).2]; omega
        · simp only [upd, e, ↓reduceIte, Nat.zero_le, and_true]
          refine ⟨fun hfx => ?_, fun h => by omega⟩
          obtain ⟨p, hp, hpx⟩ := hσ1 x hx hfx
          obtain rfl : p = 0 := by omega
          exact absurd hpx.symm e
      · obtain ⟨p, hp, hpx⟩ := hσ1 x hx hfx
        obtain rfl : p = 0 := by omega
        simp [upd, hpx]
      · simp only [pure_bind]; exact Yields.pure _ _ _
    · have hn2 : 2 ≤ (usedTo f S).length := by omega
      simp only [i32_beq (usedTo f S).length 1 (by omega) (by omega), h1, decide_false, Bool.false_eq_true,
        ↓reduceIte]
      -- Sort the leaves, and read their depths off the tree `huffman_parents` builds.
      obtain ⟨lw, ws, hws, hpw, hy1⟩ := sort_ranked_ok lv _ hlv F (by simp; omega) H
      have hsw := syms_perm f S _ ws hsy hpw
      obtain ⟨hnw, σw, hσw, hσwS, hσwi, -⟩ := syms_facts f S hS ws hsw
      refine bind_ex hy1 ?_
      obtain ⟨dl, hyd, dep, hdep, hk⟩ := huffman_depths lw ws hws S σw hσw
        ⟨fun p hp => (hσwS p hp).1, hσwi, Nat.le_refl _⟩ (by omega) (by omega) hS F (by omega) H
        ((usedTo f S).length + m) (by omega)
      refine bind_ex hyd ?_
      -- Clamp the depths to `m`, and move codes until the Kraft sum is exactly 1.
      obtain ⟨cl, rl, hyc, hcl, hrl⟩ := clamped_depths_ok lw ws hws dl σw dep m F H hσw
        (fun p hp => ⟨(hdep p hp).1, by have := (hdep p hp).2.2; omega⟩) (by omega) (by omega) (by omega)
      refine bind_ex hyc ?_
      obtain ⟨ht, hc0, hK1, hK2⟩ := clamped_counts dep ws.length m ((usedTo f S).length + m) hm1 (by omega)
        (fun p hp => (hdep p hp).2.1) hk
      have hKle : kraftTo (countOf (fun p => min (dep p) m) ws.length) m m ≤ S * 2 ^ m := by
        rw [← (kraft_regroup (fun p => min (dep p) m) m ws.length (fun p hp => by
          have := (hdep p hp).2.1; show 1 ≤ min (dep p) m ∧ min (dep p) m ≤ m; omega)).1]
        have := sumTo_const_le (fun p => 2 ^ (m - min (dep p) m)) (2 ^ m) ws.length
          (fun p _ => Nat.pow_le_pow_right (by omega) (by omega))
        have := Nat.mul_le_mul_right (2 ^ m) (show ws.length ≤ S by omega)
        omega
      obtain ⟨cl', c', hcl', ht', hc0', hK', hyl⟩ := limit_counts_ok cl _ m hcl hm1 hm
        (by rw [ht]; have := Nat.mul_le_mul_right (2 ^ m) (show ws.length ≤ S by omega); omega)
        (by rw [ht]; omega) hK1 hK2 F (by omega) H
      refine bind_ex hyl ?_
      -- Sort the leaves by their lengths, and hand the lengths out.
      obtain ⟨rl', rs, hrs, hpr, hy2⟩ := sort_ranked_ok rl _ hrl F (by simp [rankRows]; omega) H
      refine bind_ex hy2 ?_
      have hsr := syms_perm f S _ rs (syms_rank f S ws (fun p => min (dep p) m) hsw) hpr
      obtain ⟨hnr, τ, hτ, hτS, hτi, hτs⟩ := syms_facts f S hS rs hsr
      obtain ⟨ll', L, hya, hll', has⟩ := assign_lengths_ok cl' c' m hcl' (by omega) rl' rs hrs τ S hτ
        (fun k hk => (hτS k hk).1) hτi (by rw [ht', ht, hnw, hnr]) ll0 hl0 F (by omega) H
      refine bind_ex hya ?_
      simp only [hnr, i32_beq (usedTo f S).length (usedTo f S).length (by omega) (by omega), decide_true,
        Bool.not_true, Bool.false_eq_true, ↓reduceIte]
      rw [hnr] at has
      obtain ⟨hle, hsum⟩ := assigned_kraft c' τ L S _ m has (by rw [ht', ht, hnw]) hK'
      have hin : ∀ x, x < S → (0 < f x ↔ ∃ k, k < (usedTo f S).length ∧ τ k = x) := fun x hx =>
        ⟨fun hfx => by obtain ⟨k, hk, e⟩ := hτs x hx hfx; exact ⟨k, by omega, e⟩,
          fun ⟨k, hk, e⟩ => e ▸ (hτS k (by omega)).2⟩
      refine ⟨_, ⟨L, hll', fun x hx => ?_, fun _ => ?_, fun h1' => absurd h1' h1⟩, Yields.pure _ _ _⟩
      · by_cases hfx : 0 < f x
        · obtain ⟨k, hk, e⟩ := (hin x hx).mp hfx
          have := hle k hk; rw [e] at this
          exact ⟨⟨fun _ => this.1, fun _ => hfx⟩, this.2⟩
        · have : L x = 0 := has.2 x hx (fun k hk e => hfx ((hin x hx).mpr ⟨k, hk, e⟩))
          omega
      · rw [← hsum, ← sumTo_reindex τ (fun x => 2 ^ (m - L x)) S _ (fun k hk => (hτS k (by omega)).1)
          (fun k k' hk hk' => hτi k k' (by omega) (by omega))]
        apply sumTo_congr
        intro x hx
        by_cases hfx : 0 < f x
        · simp [hfx, (hin x hx).mp hfx]
        · have : ¬ ∃ k, k < (usedTo f S).length ∧ τ k = x := fun h => hfx ((hin x hx).mpr h)
          simp only [hfx, this, ↓reduceIte]

end TranslatedHuffmanLengths
