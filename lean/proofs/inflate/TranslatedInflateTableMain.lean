import TranslatedInflateTableSort
import TranslatedInflateTableLoop

/-!
# The translated `inflate_table` writes the model's table

`inflate_table_runs`: for a complete code, the translated `inflate_table` counts
the lengths, checks them, sorts the symbols, and runs its main loop over
`passBody`, so it writes the table `run` holds after the last code and returns
the root's bits and the end of what it used. `enough_ok`: at the calls the
decoder makes, the tables fit in the bound `inflate_table` asserts.
-/

open Wado Translated TranslatedInflateTable TranslatedInflateTableRun TranslatedInflateTablePre
  TranslatedInflateTableSort TranslatedInflateTableLoop
open Zlib.Canonical (lft)

namespace TranslatedInflateTableMain

/-! ## Steps of the code before the main loop -/

theorem from_yields (arr : Array UInt16) (F : Nat) (H : Mem → Prop) :
<<<<<<< HEAD
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2479>>::from» arr)
||||||| 2a7dc14b243
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2503>>::from» arr)
=======
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2518>>::from» arr)
>>>>>>> origin/main
      { repr := arr, used := Int32.ofNat arr.size } H := fun _ _ => rfl

theorem i32_max_yields (a b F : Nat) (H : Mem → Prop) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    Yields F («core:prelude/numeric.wado/i32::max» (Int32.ofNat a) (Int32.ofNat b)) (Int32.ofNat (max a b)) H := by
  simp only [«core:prelude/numeric.wado/i32::max», Builtin.select, gt_iff_lt, i32_lt b a hb ha]
  by_cases h : b < a
  · simp only [h, decide_true, ↓reduceIte, show max a b = a by omega]; exact Yields.pure _ _ _
  · simp only [h, decide_false, Bool.false_eq_true, ↓reduceIte, show max a b = b by omega]; exact Yields.pure _ _ _

theorem i32_ne_zero (k : Nat) (h1 : 1 ≤ k) (h : k < 2 ^ 31) : (Int32.ofNat k == 0) = false := by
  simp only [beq_eq_false_iff_ne, ne_eq]
  intro e
  have := congrArg Int32.toInt e
  rw [Int32.toInt_ofNat_of_lt h] at this
  simp at this; omega

/-- A join point Lean's `do` makes for a local an `if` assigns. -/
theorem runs_jp {α β ρ : Type} {F : Nat} {c : Bool} (u : ρ) (jp : ρ → β → M α) (a b v : β) {z : α}
    {P Q : Mem → Prop} (hv : (if c = true then a else b) = v) (h : Runs F (jp u v) z P Q) :
    Runs F (if c = true then jp u a else jp u b) z P Q := by
  cases c <;> simp_all

theorem runs_if_true {α : Type} {F : Nat} {c : Bool} {a b : M α} {z : α} {P Q : Mem → Prop}
    (hc : c = true) (h : Runs F a z P Q) : Runs F (if c = true then a else b) z P Q := by
  subst hc; exact h

theorem runs_if_false {α : Type} {F : Nat} {c : Bool} {a b : M α} {z : α} {P Q : Mem → Prop}
    (hc : c = false) (h : Runs F b z P Q) : Runs F (if c = true then a else b) z P Q := by
  subst hc; exact h

theorem runs_of_eq {α : Type} {F : Nat} {m : M α} {a b : α} {P Q : Mem → Prop} (h : Runs F m a P Q) (e : a = b) :
    Runs F m b P Q := e ▸ h

/-- `main_loop_runs`, its loop's start and the arguments the code computes
given by equations. -/
theorem runs_loop_pass {F : Nat} {z : Nat × Locals} {P Q : Mem → Prop} {s s' : Locals} {ts o M : Int32}
    {w e b l e' b' : L16} {mv mv' r r' E E' : Int32} {k k' : UInt32}
    (h : Runs F (Wado.loop s (passBody l o ts w r M b e mv k E)) z P Q) (hs : s = s') (hmv : mv = mv')
    (he : e = e') (hb : b = b') (hr : r = r') (hk : k = k') (hE : E = E') :
    Runs F (Wado.loop s' (passBody l o ts w r' M b' e' mv' k' E')) z P Q := by
  subst hs hmv he hb hr hk hE; exact h

/-! ## The tables `inflate_table` selects -/

/-- The length codes' base lengths, as `inflate_table` writes them. -/
def lbaseArr : Array UInt16 := #[3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83,
  99, 115, 131, 163, 195, 227, 258, 0, 0]

/-- The length codes' extra bits, plus 16. -/
def lextArr : Array UInt16 := #[16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 18, 18, 18, 18, 19, 19, 19, 19, 20,
  20, 20, 20, 21, 21, 21, 21, 16, 64, 204]

/-- The distance codes' base distances. -/
def dbaseArr : Array UInt16 := #[1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769,
  1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577, 0, 0]

/-- The distance codes' extra bits, plus 16. -/
def dextArr : Array UInt16 := #[16, 16, 16, 16, 17, 17, 18, 18, 19, 19, 20, 20, 21, 21, 22, 22, 23, 23, 24, 24, 25,
  25, 26, 26, 27, 27, 28, 28, 29, 29, 64, 64]

/-- The four tables hold section 3.2.5's rows: a base and the extra bits plus
16 for each of length codes 257 to 285 and distance codes 0 to 29, and past
them a base of 0 with an operation both decoding loops refuse: 64 or 204, not
96, which would end the block. -/
theorem tables_rows :
    lbaseArr.size = 31 ∧ lextArr.size = 31 ∧ dbaseArr.size = 32 ∧ dextArr.size = 32 ∧
    Zlib.lengthRows.zipIdx.all (fun (r, i) => lbaseArr[i]!.toNat == r.low && lextArr[i]!.toNat == r.extra + 16) ∧
    Zlib.distanceRows.zipIdx.all (fun (r, d) => dbaseArr[d]!.toNat == r.low && dextArr[d]!.toNat == r.extra + 16) ∧
    lbaseArr[29]! = 0 ∧ lbaseArr[30]! = 0 ∧ lextArr[29]! = 64 ∧ lextArr[30]! = 204 ∧
    dbaseArr[30]! = 0 ∧ dbaseArr[31]! = 0 ∧ dextArr[30]! = 64 ∧ dextArr[31]! = 64 := by
  decide

/-- What `inflate_table` takes for `codetype` 0 (code lengths), 1 (lengths)
and 2 (distances): the first symbol with a base, the extra bits and the bases. -/
def selOf (ct : Nat) (wa : Array UInt16) : Nat × Array UInt16 × Array UInt16 :=
  if ct = 0 then (20, wa, wa) else if ct = 1 then (257, lextArr, lbaseArr) else (0, dextArr, dbaseArr)

/-- The entries `inflate_table` may use, by `codetype`. -/
def enoughOf (ct : Nat) : Nat := if ct = 1 then 852 else if ct = 2 then 598 else 1450

/-- The root table's bits: `bits_in`, no more than the longest length and no
less than the shortest. -/
def rootOf (R0 : Nat) (c : Nat → Nat) : Nat := max (min R0 (down c 15)) (blk c 0)

theorem rootOf_def (R0 : Nat) (c : Nat → Nat) : max (min R0 (down c 15)) (blk c 0) = rootOf R0 c := rfl

/-- The code sequence the main loop takes, for the lengths counted as `c` and
the symbols sorted as `wa`. -/
def paramsOf (ct R0 ts : Nat) (c : Nat → Nat) (wa : Array UInt16) : Params :=
  { l := blk c, ent := entOf wa (selOf ct wa).2.1 (selOf ct wa).2.2 (selOf ct wa).1, M := down c 15,
    R := rootOf R0 c, ts }

theorem arr_lt (a : Array UInt16) (B : Nat) (hB : 0 < B) (h : ∀ j, j < a.size → a[j]!.toNat < B) (j : Nat) :
    a[j]!.toNat < B := by
  by_cases hj : j < a.size
  · exact h j hj
  · rw [getElem!_neg a j hj]; exact hB

theorem sel_bounds (ct : Nat) (wa : Array UInt16) (hct : ct ≤ 2) (hct0 : ct ≠ 0) (j : Nat) :
    (selOf ct wa).2.1[j]!.toNat < 256 ∧ (selOf ct wa).2.2[j]!.toNat < 2 ^ 15 := by
  rcases (show ct = 1 ∨ ct = 2 by omega) with rfl | rfl
  · exact ⟨arr_lt lextArr 256 (by decide) (by decide) j, arr_lt lbaseArr _ (by decide) (by decide) j⟩
  · exact ⟨arr_lt dextArr 256 (by decide) (by decide) j, arr_lt dbaseArr _ (by decide) (by decide) j⟩

theorem sel_size (ct : Nat) (wa : Array UInt16) (h : wa.size < 2 ^ 31) :
    (selOf ct wa).2.1.size < 2 ^ 31 ∧ (selOf ct wa).2.2.size < 2 ^ 31 := by
  simp only [selOf]
  split
  · exact ⟨h, h⟩
  · split <;> exact ⟨by decide, by decide⟩

/-- A symbol at or past the first with a base has one. -/
theorem sel_heb (ct : Nat) (wa : Array UInt16) (w n : Nat) (hw : w < n)
    (hsym : n ≤ if ct = 0 then 19 else if ct = 1 then 288 else 32) (hle : (selOf ct wa).1 ≤ w) :
    w - (selOf ct wa).1 < (selOf ct wa).2.1.size ∧ w - (selOf ct wa).1 < (selOf ct wa).2.2.size := by
  simp only [selOf] at hle ⊢
  by_cases h0 : ct = 0
  · simp only [h0, ↓reduceIte] at hle hsym; omega
  · by_cases h1 : ct = 1
    · simp only [h1, ↓reduceIte, show (1 : Nat) ≠ 0 by decide] at hle hsym ⊢
      exact ⟨by simp [lextArr]; omega, by simp [lbaseArr]; omega⟩
    · simp only [h0, h1, ↓reduceIte] at hle hsym ⊢
      exact ⟨by simp [dextArr]; omega, by simp [dbaseArr]; omega⟩

theorem sel_ent (ct : Nat) (hct : ct ≤ 2) (wa : Array UInt16) (i n : Nat) (hw : wa[i]!.toNat < n) (hn : n < 2 ^ 15)
    (hsym : n ≤ if ct = 0 then 19 else if ct = 1 then 288 else 32) :
    (entOf wa (selOf ct wa).2.1 (selOf ct wa).2.2 (selOf ct wa).1 i).1 < 256 ∧
      (entOf wa (selOf ct wa).2.1 (selOf ct wa).2.2 (selOf ct wa).1 i).2 < 2 ^ 15 := by
  simp only [entOf]
  split
  · exact ⟨by simp, by simp only; omega⟩
  · split
    · rename_i hle
      by_cases h0 : ct = 0
      · simp only [selOf, h0, ↓reduceIte] at hle hsym; omega
      · exact sel_bounds ct wa hct h0 _
    · exact ⟨by decide, by decide⟩

theorem mask_eq (R : Nat) (hR : R ≤ 15) :
    (Wado.cast (Int32.ofNat (2 ^ R) - Int32.ofNat 1) : UInt32) = UInt32.ofNat (2 ^ R - 1) := by
  have hp : 2 ^ R < 2 ^ 31 := Nat.lt_of_le_of_lt (Nat.pow_le_pow_right (by decide) hR) (by decide)
  rw [i32_sub _ _ (Nat.one_le_two_pow), cast_i32_u32 _ (by omega)]

/-- After the last code of a complete code, `huff` has wrapped to 0. -/
theorem run_huff_end {p : Params} {n : Nat} (h : Codes p (n + 1)) (hfull : seqCode p.l n + 1 = 2 ^ p.M)
    (cnt : Nat → Nat) (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l (n + 1) 0 k) : (run p cnt (n + 1)).huff = 0 := by
  obtain ⟨-, hl, hh, -, -⟩ := run_at h cnt hcnt n (by omega)
  have hlast : p.l n = p.M := by simpa using h.last
  show bincr (run p cnt n).huff (run p cnt n).len = 0
  rw [hh, hl, bincr_rev _ _ (h.fits n (by omega)), hlast]
  simp [hfull]

/-! ## The bound `inflate_table` asserts -/

theorem kraft_le_count (l : Nat → Nat) (m D L : Nat) (hL : ∀ i, i < m → L ≤ l i) :
    ∀ d j, m = j + d → kraft l m j D ≤ d * 2 ^ (D - L)
  | 0, j, h => by rw [kraft_end _ _ _ _ (by omega)]; omega
  | d + 1, j, h => by
    rw [kraft_succ _ _ _ _ (by omega), Nat.succ_mul]
    have ih := kraft_le_count l m D L hL d (j + 1) (by omega)
    have := hL j (by omega)
    have hp : 2 ^ (D - l j) ≤ 2 ^ (D - L) := Nat.pow_le_pow_right (by decide) (by omega)
    have := Nat.two_pow_pos (D - L)
    split <;> omega

/-- A complete code has at least `2 ^ l` codes, `l` its shortest length. -/
theorem codes_min_pow {p : Params} {m : Nat} (h : Codes p m) (hfull : seqCode p.l (m - 1) + 1 = 2 ^ p.M) :
    2 ^ p.l 0 ≤ m := by
  have hk := h.kraft_full hfull p.M (fun i hi => h.le_M i hi)
  have hle := kraft_le_count p.l m p.M (p.l 0) (fun i hi => by simpa using h.mono.le i 0 (by omega)) m 0 (by omega)
  have h0 := h.le_M 0 h.pos
  rw [hk, show 2 ^ p.M = 2 ^ p.l 0 * 2 ^ (p.M - p.l 0) by rw [← Nat.pow_add]; congr 1; omega] at hle
  exact Nat.le_of_mul_le_mul_right hle (Nat.two_pow_pos _)

/-- The calls `core:deflate`'s decoder makes: the code length code (root 7,
lengths of three bits), the length code (root 9: a dynamic one has at most 286
symbols, the fixed one is no longer than 9 bits), and the distance code (root
6 for at most 32 dynamic symbols, root 5 for the fixed one of 5 bits). -/
def Caller (ct R0 n M : Nat) : Prop :=
  (ct = 0 ∧ R0 = 7 ∧ M ≤ 7) ∨ (ct = 1 ∧ R0 = 9 ∧ (n ≤ 286 ∨ M ≤ 9)) ∨
    (ct = 2 ∧ ((R0 = 6 ∧ n ≤ 32) ∨ (R0 = 5 ∧ M ≤ 5)))

/-- At the decoder's calls, the root table and its sub-tables fit in the bound
`inflate_table` asserts. -/
theorem enough_ok (ct R0 n : Nat) (c : Nat → Nat) (hmn : offOf c 16 ≤ n) (hpos : 0 < offOf c 16)
    (hc16 : ∀ k, 16 ≤ k → c k = 0) (hok : ∀ D, D ≤ 15 → 0 ≤ lft c D) (hzero : lft c 15 = 0)
    (hcall : Caller ct R0 n (down c 15)) :
    2 ^ rootOf R0 c + subSum (blk c) (offOf c 16) (rootOf R0 c) (offOf c 16) ≤ enoughOf ct := by
  obtain ⟨hC, hfull⟩ := blk_codes c _ rfl hpos hc16 hok hzero (fun _ => (0, 0)) (rootOf R0 c) 0
  have hmin := codes_min_pow hC hfull
  have hl0 := hC.le_M 0 hpos
  have hM := down_le c 15
  simp only at hmin hl0
  have hR9 : R0 ≤ 9 := by simp only [Caller] at hcall; omega
  by_cases hMR : down c 15 ≤ R0
  · have hroot : rootOf R0 c = down c 15 := by simp only [rootOf]; omega
    rw [hroot, subSum_zero _ _ _ _ (fun j hj => hC.le_M j hj)]
    have := Nat.pow_le_pow_right (show 0 < 2 by decide) (show down c 15 ≤ 9 by omega)
    simp only [Caller] at hcall
    simp only [enoughOf]
    split <;> (try split) <;> omega
  · have hsmall : ∀ B, 2 ^ blk c 0 ≤ B → B < 2 ^ R0 → rootOf R0 c = R0 := by
      intro B h1 h2
      have : blk c 0 < R0 := Nat.lt_of_not_le fun hc => by
        have := Nat.pow_le_pow_right (show 0 < 2 by decide) hc
        omega
      simp only [rootOf]; omega
    simp only [Caller] at hcall
    rcases hcall with ⟨-, rfl, h7⟩ | ⟨rfl, rfl, h⟩ | ⟨rfl, ⟨rfl, h⟩ | ⟨rfl, h5⟩⟩
    · omega
    · have hroot := hsmall _ hmin (show offOf c 16 < 2 ^ 9 by omega)
      have := hC.enough_lens hfull hroot hM (by omega)
      simpa [enoughOf] using this
    · have hroot := hsmall _ hmin (show offOf c 16 < 2 ^ 6 by omega)
      have := hC.enough_dists hfull hroot hM (by omega)
      simp only at this; rw [show enoughOf 2 = 598 from rfl]; omega
    · omega

/-! ## The whole function -/

set_option hygiene false in
/-- The code up to the check for no lengths at all, the same for every input:
the tables, the count, the longest length and the root bounded by it. Needs
`hla`, `hnl`, `hl16`, `hc` and `hM` in the context. -/
macro "inflate_head" : tactic => `(tactic| (
  unfold «core:deflate/inflate_table»
  refine Runs.bind (Yields.runs (from_yields _ F (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (from_yields _ F (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (from_yields _ F (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (from_yields _ F (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (Yields.pure F (15 : Int32) (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (filled_yields F (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (Yields.pure F (15 : Int32) (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (filled_yields F (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (loop_exits _ _ (fun i => (cntList (cntOf la lo i), Int32.ofNat i)) n F _
    (by congr) (by omega)
    (fun i hi => count_pass_yields la nl lo n i F _ hla hnl (by omega) hi (by omega) (hl16 i hi))
    (count_end_yields la nl lo n F _ _ (by omega))) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (Yields.pure F (15 : Int32) (fun _ => True)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (max_loop_yields (cntOf la lo n) 15 F _ _ (by omega) hc
    (fun j hj => max_pass_yields _ j F _ (by omega))) (fun _ _ => trivial)) ?_
  split
  rename_i heq
  cases heq
  split
  extract_lets
  refine runs_jp _ _ _ _ (Int32.ofNat (min R0 (down (cntOf la lo n) 15))) ?_ ?_
  · by_cases h : down (cntOf la lo n) 15 < R0
    · simp (config := { zetaDelta := true }) only [gt_iff_lt, i32_lt (down (cntOf la lo n) 15) R0 (by omega) (by omega),
        h, decide_true, ↓reduceIte, show min R0 (down (cntOf la lo n) 15) = down (cntOf la lo n) 15 by omega]
    · simp (config := { zetaDelta := true }) only [gt_iff_lt, i32_lt (down (cntOf la lo n) 15) R0 (by omega) (by omega),
        h, decide_false, Bool.false_eq_true, ↓reduceIte, show min R0 (down (cntOf la lo n) 15) = R0 by omega]))

set_option hygiene false in
/-- What the code before the Kraft check needs of lengths not all zero. Needs
`hpos` in the context. -/
macro "inflate_facts" : tactic => `(tactic| (
  have hc : ∀ k, cntOf la lo n k < 2 ^ 16 := fun k => by have := cntOf_le la lo n k; omega
  have hM := down_le (cntOf la lo n) 15
  have hlast := blk_last (cntOf la lo n) _ rfl hpos
  have hM1 := (blk_spec (cntOf la lo n) (offOf (cntOf la lo n) 16 - 1) (by omega)).1
  rw [hlast] at hM1
  have hup := blk_first (cntOf la lo n) _ rfl hpos
  have hb0 := (blk_spec (cntOf la lo n) 0 (by omega)).2.1))

set_option hygiene false in
/-- From the start to the Kraft check, for lengths not all zero. Needs what
`inflate_facts` gives and `inflate_head` needs. -/
macro "inflate_to_check" : tactic => `(tactic| (
  inflate_head
  refine runs_if_false (i32_ne_zero _ hM1 (by omega)) ?_
  refine Runs.bind (Yields.runs (min_loop_yields (cntOf la lo n) _ 1 F _ _ hM1 (by omega) hc
    (fun j _ hj => min_pass_yields _ _ j F _ (by omega) (by omega))) (fun _ _ => trivial)) ?_
  rw [hup]
  refine Runs.bind (Yields.runs (i32_max_yields (min R0 (down (cntOf la lo n) 15)) (blk (cntOf la lo n) 0)
    F _ (by omega) (by omega)) (fun _ _ => trivial)) ?_))

set_option hygiene false in
/-- The offsets and the sort, after an accepted check, up to the choice of
tables by `codetype`. Needs `hwa`, `hnw` and what `inflate_head` needs. -/
macro "inflate_sort" : tactic => `(tactic| (
  refine Runs.bind (Yields.runs (cntList_set (fun _ => 0) 1 0 F (by omega) _) (fun _ _ => trivial)) ?_
  have e1 : (fun j => if j = 1 then 0 else 0) = offsAt (cntOf la lo n) 1 := by
    funext k
    simp only [offsAt]
    split <;> split <;> first | rfl | (rcases (show k = 0 ∨ k = 1 by omega) with h | h <;> subst h <;> rfl)
  refine Runs.bind (Yields.runs (loop_exits _ _
    (fun j => (cntList (offsAt (cntOf la lo n) (j + 1)), Int32.ofNat (j + 1)))
    14 F _ (by rw [e1]; rfl) (by omega)
    (fun j hj => offs_pass_yields _ (j + 1) F _ (by omega) (by omega))
    (offs_end_yields _ _ F _)) (fun _ _ => trivial)) ?_
  refine Runs.bind (Yields.runs (loop_exits _ _
    (fun i => (({ repr := workArr la lo (cntOf la lo n) wa0 i, used := Int32.ofNat nw } : L16),
      cntList (sortOffs la lo (cntOf la lo n) i), Int32.ofNat i))
    n F _ (by rw [sortOffs_zero]; rfl) (by omega)
    (fun i hi => sort_pass_yields la wa0 nl lo n nw i F _ _ hla hnl hwa hnw (by omega) hi (by omega) (hl16 i hi)
      (fun hz => by
        have hb := pos_block la lo n i hi (by omega)
        have := offOf_le (cntOf la lo n) (la[lo + i]!.toNat + 1) 16 (by have := hl16 i hi; omega)
        simp only [pos] at hb
        omega))
    (sort_end_yields la nl lo n F _ _ _ (by omega))) (fun _ _ => trivial)) ?_
  split
  rename_i heq
  cases heq
  split
  rename_i heq
  cases heq
  refine Runs.bind (Yields.runs (Yields.pure F (0 : Int32) _) (fun _ _ => trivial)) ?_
  extract_lets))

set_option hygiene false in
/-- What follows the bound `enough`, the same for each `codetype`: the
assertion, the main loop and the last entry's check. -/
local macro "inflate_tail" : tactic => `(tactic| (
  refine runs_if_false ?_ ?_
  · simp (config := { zetaDelta := true }) only [rootOf_def, i32_lit, i32_shl 1 (rootOf R0 (cntOf la lo n)) (by omega),
      Nat.one_mul, i32_le (2 ^ rootOf R0 (cntOf la lo n)) (enoughOf ct) hRp (by omega),
      show 2 ^ rootOf R0 (cntOf la lo n) ≤ enoughOf ct by omega, decide_true, Bool.not_true]
  refine Runs.bind (runs_loop_pass (main_loop_runs (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
    n' hcodes.1 hfull hR0' hM hRle (cntOf la lo n) hcnt hc t ts (workArr la lo (cntOf la lo n) wa0 n) nw
    (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).1 (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.1
    (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.2 la nl lo (enoughOf ct) F P N Fr
    hwa' hnw (by omega) hmv (fun _ _ => rfl) (fun i hi => by have := (hsorted i (by omega)).1; omega)
    (fun i hi hle => sel_heb ct _ _ n (hsorted i (by omega)).1 hsym hle)
    (sel_size ct _ (by omega)).1 (sel_size ct _ (by omega)).2
    (fun i hi => (sel_ent ct hct _ i n (hsorted i (by omega)).1 hn hsym).1)
    (fun i hi => (sel_ent ct hct _ i n (hsorted i (by omega)).1 hn hsym).2)
    rfl htp htl hE hEb hEN hN hF (by omega) hFr hla hnl
    (fun i hi => ⟨by have := (hsorted i (by omega)).1; omega, (hsorted i (by omega)).2.symm⟩))
    ?_ ?_ ?_ ?_ ?_ ?_ ?_) ?_
  · simp (config := { zetaDelta := true }) only [enc, start, paramsOf, rootOf_def, i32_lit, u32_lit,
      i32_shl 1 (rootOf R0 (cntOf la lo n)) (by omega), Nat.one_mul] <;> rfl
  · subst hcc; rfl
  · subst hcc; simp (config := { zetaDelta := true }) only [selOf, ↓reduceIte, workArr_size, hwa] <;> rfl
  · subst hcc; simp (config := { zetaDelta := true }) only [selOf, ↓reduceIte, workArr_size, hwa] <;> rfl
  · rfl
  · simp (config := { zetaDelta := true }) only [paramsOf, rootOf_def, i32_lit,
      i32_shl 1 (rootOf R0 (cntOf la lo n)) (by omega), Nat.one_mul, mask_eq _ hRle]
  · rfl
  split
  rename_i heq
  cases heq
  split
  rename_i heq
  cases heq
  extract_lets
  refine runs_if_false ?_ ?_
  · have hh : (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n)
        (n' + 1)).huff = 0 := run_huff_end hcodes.1 hfull _ hcnt
    rw [hh]; rfl
  exact Runs.pure _ _ _))

/-- Lengths below 16 count none of 16 or more. -/
theorem cnt_high (la : Array UInt16) (lo n : Nat) (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16) :
    ∀ k, 16 ≤ k → cntOf la lo n k = 0 := by
  intro k hk
  by_cases h : 0 < cntOf la lo n k
  · obtain ⟨s, hs, hL, -⟩ := cntOf_hit la lo k 0 n h
    have := hl16 s hs; omega
  · omega

/-- For lengths that form a complete code, `inflate_table` writes the table
the model's `run` holds after the last code, and returns the root's bits and
the end of the entries it used. -/
theorem inflate_table_runs (ct : Nat) (hct : ct ≤ 2) (la : Array UInt16) (nl lo n : Nat) (t : Table) (ts R0 : Nat)
    (wa0 : Array UInt16) (nw F P N : Nat) (Fr : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hin : lo + n ≤ nl) (hn : n < 2 ^ 15)
    (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16)
    (hsym : n ≤ if ct = 0 then 19 else if ct = 1 then 288 else 32)
    (hwa : wa0.size = nw) (hnw : nw < 2 ^ 31) (hnn : n ≤ nw) (hR0 : R0 ≤ 15)
    (hpos : 0 < offOf (cntOf la lo n) 16) (hok : ∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D)
    (hzero : lft (cntOf la lo n) 15 = 0)
    (hcall : Caller ct R0 n (down (cntOf la lo n) 15))
    (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N) (hEN : ts + enoughOf ct ≤ N)
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hFr : Framed P ts N Fr) :
    Runs F («core:deflate/inflate_table» (Int32.ofNat ct) { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo)
        (Int32.ofNat n) t (Int32.ofNat ts) (Int32.ofNat R0) { repr := wa0, used := Int32.ofNat nw })
      (((0 : Int32), Int32.ofNat (rootOf R0 (cntOf la lo n)),
          Int32.ofNat ts + Int32.ofNat (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
            (cntOf la lo n) (offOf (cntOf la lo n) 16)).used),
        t, { repr := workArr la lo (cntOf la lo n) wa0 n, used := Int32.ofNat nw })
      (Tbl P N (fun _ => none) Fr)
      (Tbl P N (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
        (cntOf la lo n) (offOf (cntOf la lo n) 16)).tab Fr) := by
  -- Facts about the lengths, the sort and the code, before the code runs.
  inflate_facts
  have hc16 := cnt_high la lo n hl16
  have hmn := offOf_cnt_le la lo n 16
  have hE := enough_ok ct R0 n _ hmn hpos hc16 hok hzero hcall
  have hRle : rootOf R0 (cntOf la lo n) ≤ 15 := by simp only [rootOf]; omega
  have hRp : 2 ^ rootOf R0 (cntOf la lo n) < 2 ^ 31 :=
    Nat.lt_of_le_of_lt (Nat.pow_le_pow_right (by decide) hRle) (by decide)
  have hEb : enoughOf ct < 2 ^ 15 := by simp only [enoughOf]; split <;> (try split) <;> decide
  obtain ⟨n', hn'⟩ : ∃ n', offOf (cntOf la lo n) 16 = n' + 1 := ⟨offOf (cntOf la lo n) 16 - 1, by omega⟩
  have hcodes := blk_codes (cntOf la lo n) (n' + 1) hn'.symm (by omega) hc16 hok hzero
    (entOf (workArr la lo (cntOf la lo n) wa0 n) (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.1
      (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.2 (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).1)
    (rootOf R0 (cntOf la lo n)) ts
  have hfull : seqCode (blk (cntOf la lo n)) n' + 1 = 2 ^ down (cntOf la lo n) 15 := by
    simpa using hcodes.2
  have hR0' : blk (cntOf la lo n) 0 ≤ rootOf R0 (cntOf la lo n) := by simp only [rootOf]; omega
  have hcnt := blk_rem (cntOf la lo n) (n' + 1) hn'.symm hc16
  have hwa' : (workArr la lo (cntOf la lo n) wa0 n).size = nw := by rw [workArr_size, hwa]
  have hmv : (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).1 < 2 ^ 15 := by
    simp only [selOf]; split <;> (try split) <;> simp
  have hsorted : ∀ i, i < n' + 1 → (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat < n ∧
      la[lo + (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat]!.toNat = blk (cntOf la lo n) i :=
    fun i hi => sorted_at la wa0 lo n i (by omega) (by omega) (by rw [hwa]; omega)
  rw [hn'] at hE ⊢
  -- The count, the longest and shortest lengths, the check, the offsets and the sort.
  inflate_to_check
  refine Runs.bind (Yields.runs (kraft_loop_ok (cntOf la lo n) F default _ _ (by omega)
    ⟨fun a j hj ha => kraft_pass_yields _ a j F _ _ hj ha (hc _), fun _ => kraft_end_yields _ _ F _ _⟩ hok)
    (fun _ _ => trivial)) ?_
  rw [hzero]
  split
  next _ _ _ heq =>
  cases heq
  split
  next _ _ _ _ heq =>
  cases heq
  refine runs_if_false rfl ?_
  extract_lets
  refine runs_if_false ?_ ?_
  · simp only [Int.toNat_zero, i32_lit, gt_iff_lt, i32_lt 0 0 (by decide) (by decide), Nat.lt_irrefl, decide_false]
  refine Runs.bind (Yields.runs (Yields.pure F false _) (fun _ _ => trivial)) ?_
  refine runs_if_false rfl ?_
  inflate_sort
  -- The tables and the bound `codetype` selects.
  rcases (show ct = 0 ∨ ct = 1 ∨ ct = 2 by omega) with hcc | hcc | hcc
  · refine runs_if_true (by subst hcc; rfl) ?_
    refine Runs.bind (Yields.runs (Yields.pure F (1 : Int32) _) (fun _ _ => trivial)) ?_
    extract_lets
    refine runs_if_false (by subst hcc; rfl) ?_
    refine Runs.bind (a := Int32.ofNat (enoughOf ct)) (Yields.runs (by subst hcc; exact fun _ _ => rfl)
      (fun _ _ => trivial)) ?_
    inflate_tail
  · refine runs_if_false (by subst hcc; rfl) ?_
    refine Runs.bind (Yields.runs (Yields.pure F (1 : Int32) _) (fun _ _ => trivial)) ?_
    refine runs_if_true (by subst hcc; rfl) ?_
    refine Runs.bind (Yields.runs (Yields.pure F (1 : Int32) _) (fun _ _ => trivial)) ?_
    extract_lets
    refine runs_if_true (by subst hcc; rfl) ?_
    refine Runs.bind (a := Int32.ofNat (enoughOf ct)) (Yields.runs (by subst hcc; exact fun _ _ => rfl)
      (fun _ _ => trivial)) ?_
    inflate_tail
  · refine runs_if_false (by subst hcc; rfl) ?_
    refine Runs.bind (Yields.runs (Yields.pure F (1 : Int32) _) (fun _ _ => trivial)) ?_
    refine runs_if_false (by subst hcc; rfl) ?_
    refine Runs.bind (Yields.runs (Yields.pure F (1 : Int32) _) (fun _ _ => trivial)) ?_
    extract_lets
    refine runs_if_false (by subst hcc; rfl) ?_
    refine Runs.bind (a := Int32.ofNat (enoughOf ct)) (Yields.runs (by subst hcc; exact fun _ _ => rfl)
      (fun _ _ => trivial)) ?_
    inflate_tail

end TranslatedInflateTableMain
