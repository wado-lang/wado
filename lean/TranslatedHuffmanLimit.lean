import TranslatedHuffmanTree

/-!
# `limit_counts` ends with counts whose Kraft sum is exactly 1
-/

open Wado Translated TranslatedStep TranslatedMatcher TranslatedHuffman TranslatedHuffmanTree

namespace TranslatedHuffmanLimit

/-! ## The counts and their sums -/

/-- `f` with `x` mapped to `v`. -/
def put (f : Nat → Nat) (x v : Nat) : Nat → Nat := fun y => if y = x then v else f y

theorem put_eq (f : Nat → Nat) (x v : Nat) : put f x v x = v := by simp [put]

theorem put_ne (f : Nat → Nat) (x v y : Nat) (h : y ≠ x) : put f x v y = f y := by simp [put, h]

/-- `Σ_{b=1}^{i} c b * 2^(m - b)`: the Kraft sum of the codes of length 1 to
`i`, in units of `2^-m`. -/
def kraftTo (c : Nat → Nat) (m i : Nat) : Nat := sumTo (fun j => c (j + 1) * 2 ^ (m - (j + 1))) i

/-- How many codes have a length from 1 to `m`. -/
def total (c : Nat → Nat) (m : Nat) : Nat := sumTo (fun j => c (j + 1)) m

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

/-- How `limit_counts` fixes up one code: one of length `j` becomes two of
length `j + 1` (`fix2`), and one of length `m` goes. -/
def fix1 (c : Nat → Nat) (j : Nat) : Nat → Nat := put c j (c j - 1)

def fix2 (c : Nat → Nat) (j : Nat) : Nat → Nat := put (fix1 c j) (j + 1) (fix1 c j (j + 1) + 2)

def fix (c : Nat → Nat) (j m : Nat) : Nat → Nat := put (fix2 c j) m (fix2 c j m - 1)

/-- A fix-up takes one unit off the Kraft sum and keeps the number of codes. -/
theorem fix_sums (c : Nat → Nat) (j m : Nat) (hj : 1 ≤ j) (hjm : j < m) (hc : 1 ≤ c j)
    (hm : 1 ≤ c m ∨ j + 1 = m) :
    1 ≤ fix2 c j m ∧ c m ≤ fix c j m m + 1 ∧
    kraftTo (fix c j m) m m + 1 = kraftTo c m m ∧ total (fix c j m) m = total c m ∧ fix c j m 0 = c 0 := by
  have t1 : fix1 c j j = c j - 1 := put_eq _ _ _
  have e1 : fix1 c j (j + 1) = c (j + 1) := put_ne _ _ _ _ (by omega)
  have t2 : fix2 c j (j + 1) = c (j + 1) + 2 := by rw [fix2, put_eq, e1]
  have t3 : fix c j m m = fix2 c j m - 1 := put_eq _ _ _
  have e2 : 1 ≤ fix2 c j m := by
    by_cases h : j + 1 = m
    · subst h; rw [t2]; omega
    · rw [fix2, put_ne _ _ _ _ (fun e => h e.symm), fix1, put_ne _ _ _ _ (by omega)]; omega
  have u1 : ∀ i, i + 1 ≠ j → fix1 c j (i + 1) = c (i + 1) := fun i hi => put_ne _ _ _ _ hi
  have u2 : ∀ i, i + 1 ≠ j + 1 → fix2 c j (i + 1) = fix1 c j (i + 1) := fun i hi => put_ne _ _ _ _ hi
  have u3 : ∀ i, i + 1 ≠ m → fix c j m (i + 1) = fix2 c j (i + 1) := fun i hi => put_ne _ _ _ _ hi
  have e3 : c m ≤ fix2 c j m := by
    by_cases h : j + 1 = m
    · subst h; rw [t2]; omega
    · rw [fix2, put_ne _ _ _ _ (fun e => h e.symm), fix1, put_ne _ _ _ _ (by omega)]; omega
  refine ⟨e2, by omega, ?_, ?_, ?_⟩
  · have s1 := sumTo_put (fun i => c (i + 1) * 2 ^ (m - (i + 1))) (fun i => fix1 c j (i + 1) * 2 ^ (m - (i + 1)))
      (j - 1) m (by omega) (fun i hi => by rw [u1 i (by omega)])
    have s2 := sumTo_put (fun i => fix1 c j (i + 1) * 2 ^ (m - (i + 1)))
      (fun i => fix2 c j (i + 1) * 2 ^ (m - (i + 1))) j m (by omega) (fun i hi => by rw [u2 i (by omega)])
    have s3 := sumTo_put (fun i => fix2 c j (i + 1) * 2 ^ (m - (i + 1)))
      (fun i => fix c j m (i + 1) * 2 ^ (m - (i + 1))) (m - 1) m (by omega) (fun i hi => by rw [u3 i (by omega)])
    simp only [show j - 1 + 1 = j by omega, show m - 1 + 1 = m by omega, t1, e1, t2, t3, Nat.sub_self,
      Nat.pow_zero, Nat.mul_one, Nat.sub_one_mul, Nat.add_mul] at s1 s2 s3
    have hp : 2 ^ (m - j) = 2 * 2 ^ (m - (j + 1)) := by
      rw [← Nat.pow_succ']; congr 1; omega
    have : c j * 2 ^ (m - j) ≥ 2 ^ (m - j) := Nat.le_mul_of_pos_left _ hc
    simp only [kraftTo]
    omega
  · have s1 := sumTo_put (fun i => c (i + 1)) (fun i => fix1 c j (i + 1)) (j - 1) m (by omega)
      (fun i hi => u1 i (by omega))
    have s2 := sumTo_put (fun i => fix1 c j (i + 1)) (fun i => fix2 c j (i + 1)) j m (by omega)
      (fun i hi => u2 i (by omega))
    have s3 := sumTo_put (fun i => fix2 c j (i + 1)) (fun i => fix c j m (i + 1)) (m - 1) m (by omega)
      (fun i hi => u3 i (by omega))
    simp only [show j - 1 + 1 = j by omega, show m - 1 + 1 = m by omega, t1, e1, t2, t3] at s1 s2 s3
    simp only [total]
    omega
  · rw [fix, put_ne _ _ _ _ (by omega), fix2, put_ne _ _ _ _ (by omega), fix1, put_ne _ _ _ _ (by omega)]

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

theorem kraft_le (c : Nat → Nat) (m : Nat) : ∀ M, kraftTo c m M ≤ total c M * 2 ^ m := by
  intro M
  induction M with
  | zero => simp [kraftTo, total, sumTo]
  | succ M ih =>
    simp only [kraftTo, total, sumTo, Nat.add_mul] at ih ⊢
    have : c (M + 1) * 2 ^ (m - (M + 1)) ≤ c (M + 1) * 2 ^ m :=
      Nat.mul_le_mul_left _ (Nat.pow_le_pow_right (by omega) (by omega))
    omega

/-- With no code shorter than `m` but of length `m`, the Kraft sum counts the
codes of length `m`. -/
theorem kraft_last (c : Nat → Nat) (m : Nat) (hm : 1 ≤ m) (h : ∀ b, 0 < b → b < m → c b = 0) :
    kraftTo c m m = c m := by
  simp only [kraftTo]
  rw [sumTo_congr _ (fun j => if j = m - 1 then c m else 0) m (fun j hj => by
    by_cases e : j = m - 1
    · subst e; simp [show m - 1 + 1 = m by omega]
    · simp [e, h (j + 1) (by omega) (by omega)])]
  exact sumTo_single _ _ _ (by omega)

/-! ## The counts a list holds -/

/-- `l` holds the counts `c` of the lengths 0 to `m`. -/
abbrev Counts (l : Ints) (c : Nat → Nat) (m : Nat) : Prop := IntsHold l (fun b => Int32.ofNat (c b)) (m + 1)

theorem counts_put (l : Ints) (c : Nat → Nat) (m : Nat) (h : Counts l c m) (x : Nat) (hx : x ≤ m) (w : Nat) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
      l (Int32.ofNat x) (Int32.ofNat w) = pure ((), { l with repr := l.repr.set! x (Int32.ofNat w) }) ∧
    Counts { l with repr := l.repr.set! x (Int32.ofNat w) } (put c x w) m :=
  ints_set l _ (m + 1) h x (by omega) _ _ (fun y _ => by simp only [put]; split <;> rfl)

/-! ## `limit_counts` -/

/-- The Kraft sum of the counts a list holds, for a measure. -/
def kraftOf (l : Ints) (m : Nat) : Nat := kraftTo (fun b => l.repr[b]!.toBitVec.toNat) m m

theorem kraftOf_eq (l : Ints) (c : Nat → Nat) (m : Nat) (h : Counts l c m)
    (hc : ∀ b, 1 ≤ b → b ≤ m → c b < 2 ^ 30) : kraftOf l m = kraftTo c m m := by
  simp only [kraftOf, kraftTo]
  apply sumTo_congr
  intro j hj
  rw [h.get (j + 1) (by omega), toNat_ofNat _ (by have := hc (j + 1) (by omega) (by omega); omega)]

/-- `limit_counts` over counts whose Kraft sum is at least 1 and exceeds 1 by
less than the codes of length `m` ends with counts whose Kraft sum is exactly
1, as many codes, and the count of length 0 kept. -/
theorem limit_counts_ok (l : Ints) (c : Nat → Nat) (m : Nat) (h : Counts l c m) (hm1 : 1 ≤ m) (hm : m ≤ 15)
    (hB : total c m * 2 ^ m < 2 ^ 30) (hn : total c m ≤ 2 ^ m) (hK : 2 ^ m ≤ kraftTo c m m)
    (hK2 : kraftTo c m m ≤ 2 ^ m ∨ kraftTo c m m < 2 ^ m + c m) (F : Nat) (hF : kraftTo c m m + m + 2 < F)
    (H : Mem → Prop) :
    ∃ l' c', Counts l' c' m ∧ total c' m = total c m ∧ c' 0 = c 0 ∧ kraftTo c' m m = 2 ^ m ∧
      Yields F («core:zlib/limit_counts» l (Int32.ofNat m)) ((), l') H := by
  have hpm : 2 ^ m ≤ 2 ^ 15 := Nat.pow_le_pow_right (by omega) hm
  have hp15 : 2 ^ 15 = 32768 := by decide
  -- What every count the loop reaches satisfies.
  let Good : (Nat → Nat) → Prop := fun c' => total c' m = total c m ∧ c' 0 = c 0 ∧ 2 ^ m ≤ kraftTo c' m m ∧
    (kraftTo c' m m ≤ 2 ^ m ∨ kraftTo c' m m < 2 ^ m + c' m)
  have bounds : ∀ c', Good c' → (∀ b, 1 ≤ b → b ≤ m → c' b < 2 ^ 30) ∧ kraftTo c' m m < 2 ^ 30 := by
    intro c' ⟨ht, _, _, _⟩
    have hk := kraft_le c' m m
    rw [ht] at hk
    refine ⟨fun b h1 h2 => ?_, by omega⟩
    have h3 : c' (b - 1 + 1) ≤ total c' m := sumTo_term (fun j => c' (j + 1)) (b - 1) m (by omega)
    rw [show b - 1 + 1 = b by omega] at h3
    have h4 : total c m ≤ total c m * 2 ^ m := Nat.le_mul_of_pos_right _ (Nat.two_pow_pos m)
    omega
  suffices hs : ∃ b, (∃ l' c', b = ((), l') ∧ Counts l' c' m ∧ total c' m = total c m ∧ c' 0 = c 0 ∧
      kraftTo c' m m = 2 ^ m) ∧ Yields F («core:zlib/limit_counts» l (Int32.ofNat m)) b H by
    obtain ⟨_, ⟨l', c', rfl, h1, h2, h3, h4⟩, hy⟩ := hs
    exact ⟨l', c', h1, h2, h3, h4, hy⟩
  simp only [«core:zlib/limit_counts»]
  let I : Ints → Prop := fun s => ∃ c', Counts s c' m ∧ Good c'
  let μ : Ints → Nat := fun s => kraftOf s m
  let Q : Nat × Ints → Prop := fun r => ∃ c', Counts r.2 c' m ∧ total c' m = total c m ∧ c' 0 = c 0 ∧
    kraftTo c' m m = 2 ^ m
  have hg0 : Good c := ⟨rfl, rfl, hK, hK2⟩
  refine loop_bind_measure _ _ _ I μ Q F ?_ ⟨c, h, hg0⟩
    (by show kraftOf l m < F; rw [kraftOf_eq l c m h (bounds c hg0).1]; omega) _ ?_
  · rintro s ⟨c', hc', hg⟩
    obtain ⟨hb, hK30⟩ := bounds c' hg
    obtain ⟨ht, h0, hKlo, hKhi⟩ := hg
    have hμ : μ s = kraftTo c' m m := kraftOf_eq s c' m hc' hb
    -- The Kraft sum, length by length.
    let J : Int32 × Int32 → Prop := fun st => ∃ k, st = (Int32.ofNat (kraftTo c' m k), Int32.ofNat (k + 1)) ∧ k ≤ m
    let ν : Int32 × Int32 → Nat := fun st => m + 1 - st.2.toBitVec.toNat
    have hpre : ∀ k, k ≤ m → kraftTo c' m k ≤ kraftTo c' m m := fun k hk => sumTo_prefix _ k m hk
    refine loop_bind_measure _ _ _ J ν (fun r => r.2.1 = Int32.ofNat (kraftTo c' m m)) F ?_ ⟨0, rfl, Nat.zero_le _⟩
      (by show m + 1 - (Int32.ofNat 1).toBitVec.toNat < F; rw [toNat_ofNat 1 (by omega)]; omega) _ ?_
    · rintro ⟨kr, bi⟩ ⟨k, he, hk⟩
      obtain ⟨rfl, rfl⟩ := Prod.mk.inj he
      by_cases hkm : k < m
      · refine ⟨.next (Int32.ofNat (kraftTo c' m (k + 1)), Int32.ofNat (k + 1 + 1)),
          Or.inl ⟨_, rfl, ⟨k + 1, rfl, by omega⟩, ?_⟩, ?_⟩
        · simp only [ν]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · simp only [i32_le (k + 1) m (by omega) (by omega), show k + 1 ≤ m by omega, decide_true,
            Bool.not_true, Bool.false_eq_true, ↓reduceIte, ints_get s _ _ hc' (k + 1) (by omega), pure_bind,
            i32_sub m (k + 1) (by omega), TranslatedInflateTableRun.i32_shl _ (m - (k + 1)) (by omega), i32_add,
            i32_lit]
          exact Yields.pure _ _ _
      · obtain rfl : k = m := by omega
        refine ⟨.done 0 (Int32.ofNat (kraftTo c' k k), Int32.ofNat (k + 1)), Or.inr ⟨0, _, rfl, rfl⟩, ?_⟩
        simp only [i32_le (k + 1) k (by omega) (by omega), show ¬ k + 1 ≤ k by omega, decide_false,
          Bool.not_false, ↓reduceIte]
        exact Yields.pure _ _ _
    · rintro ⟨e, kr, bi⟩ hq
      simp only at hq; subst hq
      simp only [i32_lit, TranslatedInflateTableRun.i32_shl 1 m (by omega), Nat.one_mul,
        i32_le (kraftTo c' m m) (2 ^ m) (by omega) (by omega)]
      by_cases hle : kraftTo c' m m ≤ 2 ^ m
      · refine ⟨.done 0 s, Or.inr ⟨0, s, rfl, c', hc', ht, h0, by omega⟩, ?_⟩
        simp only [hle, decide_true, ↓reduceIte]
        exact Yields.pure _ _ _
      have hcm : 1 ≤ c' m := by omega
      have hcmt : c' (m - 1 + 1) ≤ total c' m := sumTo_term (fun j => c' (j + 1)) (m - 1) m (by omega)
      rw [show m - 1 + 1 = m by omega] at hcmt
      simp only [hle, decide_false, Bool.false_eq_true, ↓reduceIte, i32_sub m 1 hm1]
      -- The longest length below `m` that has a code.
      let J2 : Int32 → Prop := fun st => ∃ j, st = Int32.ofNat j ∧ j ≤ m - 1 ∧ ∀ b, j < b → b < m → c' b = 0
      let Q2 : Nat × Int32 → Prop := fun r => ∃ j, r.2 = Int32.ofNat j ∧ j ≤ m - 1 ∧
        (∀ b, j < b → b < m → c' b = 0) ∧ (j = 0 ∨ c' j ≠ 0)
      refine loop_bind_measure _ _ _ J2 (fun st => st.toBitVec.toNat) Q2 F ?_
        ⟨m - 1, rfl, Nat.le_refl _, fun b h1 h2 => by omega⟩
        (by show (Int32.ofNat (m - 1)).toBitVec.toNat < F; rw [toNat_ofNat _ (by omega)]; omega) _ ?_
      · rintro st ⟨j, rfl, hj, hz⟩
        by_cases j0 : j = 0
        · subst j0
          refine ⟨.done 0 (Int32.ofNat 0), Or.inr ⟨0, _, rfl, 0, rfl, hj, hz, Or.inl rfl⟩, ?_⟩
          simp only [gt_iff_lt, i32_lt 0 0 (by omega) (by omega), Nat.lt_irrefl, decide_false,
            Bool.false_eq_true, ↓reduceIte, pure_bind, Bool.not_false]
          exact Yields.pure _ _ _
        · have hcj := hb j (by omega) (by omega)
          by_cases cz : c' j = 0
          · refine ⟨.next (Int32.ofNat (j - 1)), Or.inl ⟨_, rfl, ⟨j - 1, rfl, by omega, fun b h1 h2 => ?_⟩, ?_⟩, ?_⟩
            · by_cases e : b = j
              · subst e; exact cz
              · exact hz b (by omega) h2
            · show (Int32.ofNat (j - 1)).toBitVec.toNat < (Int32.ofNat j).toBitVec.toNat
              rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
            · simp only [gt_iff_lt, i32_lt 0 j (by omega) (by omega), show 0 < j by omega, decide_true, ↓reduceIte,
                ints_get s _ _ hc' j (by omega), pure_bind, cz, i32_sub j 1 (by omega)]
              exact Yields.pure _ _ _
          · refine ⟨.done 0 (Int32.ofNat j), Or.inr ⟨0, _, rfl, j, rfl, hj, hz, Or.inr cz⟩, ?_⟩
            simp only [gt_iff_lt, i32_lt 0 j (by omega) (by omega), show 0 < j by omega, decide_true, ↓reduceIte,
              ints_get s _ _ hc' j (by omega), pure_bind, i32_beq (c' j) 0 (by omega) (by omega), cz,
              decide_false, Bool.not_false]
            exact Yields.pure _ _ _
      · rintro ⟨e, st⟩ ⟨j, hst, hj, hz, hj0⟩
        simp only at hst; subst hst
        have hjpos : 0 < j := by
          by_cases j0 : j = 0
          · have := kraft_last c' m hm1 (fun b h1 h2 => hz b (by omega) h2)
            omega
          · omega
        have cj : c' j ≠ 0 := by omega
        obtain ⟨hf2, hfm, hfK, hft, hf0⟩ := fix_sums c' j m (by omega) (by omega) (by omega) (Or.inl hcm)
        obtain ⟨e1, h1⟩ := counts_put s c' m hc' j (by omega) (c' j - 1)
        have h1' : Counts _ (fix1 c' j) m := h1
        obtain ⟨e2, h2⟩ := counts_put _ _ m h1' (j + 1) (by omega) (fix1 c' j (j + 1) + 2)
        have h2' : Counts _ (fix2 c' j) m := h2
        obtain ⟨e3, h3⟩ := counts_put _ _ m h2' m (Nat.le_refl _) (fix2 c' j m - 1)
        have h3' : Counts _ (fix c' j m) m := h3
        have hg' : Good (fix c' j m) := ⟨by rw [hft, ht], by rw [hf0, h0], by omega, Or.inr (by omega)⟩
        refine ⟨.next _, Or.inl ⟨_, rfl, ⟨fix c' j m, h3', hg'⟩, ?_⟩, ?_⟩
        · show kraftOf _ m < μ s
          rw [hμ, kraftOf_eq _ _ m h3' (bounds _ hg').1]; omega
        · simp only [gt_iff_lt, i32_lt 0 j (by omega) (by omega), hjpos, decide_true, Bool.not_true,
            Bool.false_eq_true, ↓reduceIte, ints_get s _ _ hc' j (by omega), pure_bind,
            i32_sub (c' j) 1 (by omega), e1, i32_add, ints_get _ _ _ h1' (j + 1) (by omega), e2,
            ints_get _ _ _ h2' m (by omega), i32_sub (fix2 c' j m) 1 hf2, e3]
          exact Yields.pure _ _ _
  · rintro ⟨e, s⟩ ⟨c', hc', h1, h2, h3⟩
    exact ⟨_, ⟨s, c', rfl, hc', h1, h2, h3⟩, Yields.pure _ _ _⟩

/-- info: 'TranslatedHuffmanLimit.limit_counts_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms limit_counts_ok

end TranslatedHuffmanLimit
