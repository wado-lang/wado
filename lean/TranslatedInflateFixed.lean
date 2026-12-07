import TranslatedInflateDynamicRun

/-!
# `load_fixed_tables` builds the tables of section 3.2.6

The four loops set the literal/length lengths of `fixedLitLengths`, and the
fifth the distance lengths of `fixedDistLengths`; `inflate_table` then builds
a complete code from each.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun TranslatedInflateDecode
  TranslatedInflateTableEdge TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTablePre

namespace TranslatedInflateDynamic

set_option linter.unusedVariables false in
/-- A pass of a loop of `load_fixed_tables`: the length `v` for each symbol
below `hi`. -/
def fillPass (hi : Int32) (v : UInt16) : State × Int32 → Wado.M (Step (State × Int32))
  | (self, sym) => do
    let mut self := self
    let mut sym := sym
    if (!(decide (sym < hi))) then
      return .done 0 (self, sym)
    let («$result_1», «$lent_2») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» self.lens sym v
    self := { self with lens := «$lent_2» }
    sym := (sym + (1 : Int32))
    return .next (self, sym)

set_option linter.unusedVariables false in
theorem fixed_eq (self : State) :
    «core:zlib/core:zlib/InflateState::load_fixed_tables» self = (do
      let mut self := self
      let mut sym : Int32 := (0 : Int32)
      let (_, «$state_3») ← Wado.loop (self, sym) (fillPass 144 8)
      (self, sym) := «$state_3»
      let (_, «$state_6») ← Wado.loop (self, sym) (fillPass 256 9)
      (self, sym) := «$state_6»
      let (_, «$state_9») ← Wado.loop (self, sym) (fillPass 280 7)
      (self, sym) := «$state_9»
      let (_, «$state_12») ← Wado.loop (self, sym) (fillPass 288 8)
      (self, sym) := «$state_12»
      let («$result_13», «$lent_14», «$lent_15») ← «core:zlib/inflate_table» (← «core:zlib/LENS_TYPE») self.lens (0 : Int32) (288 : Int32) self.codes (0 : Int32) (9 : Int32) self.work
      self := { self with codes := «$lent_14» }
      self := { self with work := «$lent_15» }
      let result : (Int32 × Int32 × Int32) := «$result_13»
      self := { self with lencode_off := (0 : Int32) }
      self := { self with lenbits := result.snd.fst }
      sym := (0 : Int32)
      let (_, «$state_18») ← Wado.loop (self, sym) (fillPass 32 5)
      (self, sym) := «$state_18»
      let dist_start : Int32 := result.snd.snd
      let («$result_19», «$lent_20», «$lent_21») ← «core:zlib/inflate_table» (← «core:zlib/DISTS_TYPE») self.lens (0 : Int32) (32 : Int32) self.codes dist_start (5 : Int32) self.work
      self := { self with codes := «$lent_20» }
      self := { self with work := «$lent_21» }
      let result2 : (Int32 × Int32 × Int32) := «$result_19»
      self := { self with distcode_off := dist_start }
      self := { self with distbits := result2.snd.fst }
      return ((), self)) := rfl

/-- `la` with the length `v` at the `k` symbols from `a`. -/
def fillArr (la : Array UInt16) (a k : Nat) (v : UInt16) : Array UInt16 :=
  (List.range k).foldl (fun x j => x.set! (a + j) v) la

theorem fillArr_size (la : Array UInt16) (a k : Nat) (v : UInt16) : (fillArr la a k v).size = la.size := by
  induction k with
  | zero => rfl
  | succ k ih => simp only [fillArr, List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil,
      Array.size_set!] at ih ⊢; exact ih

theorem fill_yields (st : State) (la : Array UInt16) (hl : st.lens = { repr := la, used := Int32.ofNat 320 })
    (hla : la.size = 320) (a k : Nat) (v : UInt16) (hi : Int32) (hhi : hi = Int32.ofNat (a + k)) (hak : a + k ≤ 320)
    (F : Nat) (hF : k < F) (H : Mem → Prop) :
    Yields F (Wado.loop (st, Int32.ofNat a) (fillPass hi v))
      (0, ({ st with lens := { repr := fillArr la a k v, used := Int32.ofNat 320 } }, Int32.ofNat (a + k))) H := by
  subst hhi
  refine loop_yields _ _ (fun i => ({ st with lens := { repr := fillArr la a i v, used := Int32.ofNat 320 } },
    Int32.ofNat (a + i))) k F ?_ hF ?_ ?_
  · simp only [fillArr, List.range_zero, List.foldl_nil, Nat.add_zero, ← hl]
  · intro i hi
    simp only [fillPass, i32_lt (a + i) (a + k) (by omega) (by omega), show a + i < a + k by omega, decide_true,
      Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    refine Yields.bind (set_yields _ 320 (by rw [fillArr_size, hla]) (by decide) (a + i) F (by omega) v H) ?_
    apply Yields.pure_of_eq
    simp only [i32_lit, i32_add, fillArr, List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil,
      Nat.add_assoc]
  · simp only [fillPass, i32_lt (a + k) (a + k) (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false,
      ↓reduceIte]
    exact Yields.pure _ _ _

theorem fillArr_get (la : Array UInt16) (a' k : Nat) (v : UInt16) (s : Nat) (hs : s < la.size) :
    (fillArr la a' k v)[s]! = if a' ≤ s ∧ s < a' + k then v else la[s]! := by
  induction k with
  | zero => simp only [fillArr, List.range_zero, List.foldl_nil]; split <;> first | rfl | omega
  | succ k ih =>
    have e : fillArr la a' (k + 1) v = (fillArr la a' k v).set! (a' + k) v := by
      simp only [fillArr, List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil]
    rw [e, set!_get! _ _ _ _ (by rw [fillArr_size]; exact hs), ih]
    by_cases h : a' + k = s
    · simp only [h, ↓reduceIte]; split <;> first | rfl | omega
    · simp only [h, ↓reduceIte]
      split <;> split <;> first | rfl | omega

theorem cntOf_congr (la lb : Array UInt16) (off i : Nat) (h : ∀ s, s < i → la[off + s]! = lb[off + s]!) :
    cntOf la off i = cntOf lb off i := by
  funext k
  induction i with
  | zero => rfl
  | succ i ih => rw [cntOf_succ, cntOf_succ, ih (fun s hs => h s (by omega)), h i (by omega)]

/-- The length section 3.2.6 gives literal/length value `s`. -/
def fixU (s : Nat) : UInt16 := if s < 144 then 8 else if s < 256 then 9 else if s < 280 then 7 else 8

def fixA : Array UInt16 := ((List.range 288).map fixU).toArray

def distA : Array UInt16 := Array.replicate 32 5

/-- The lengths once the four literal/length loops have run. -/
def litLa (la0 : Array UInt16) : Array UInt16 :=
  fillArr (fillArr (fillArr (fillArr la0 0 144 8) 144 112 9) 256 24 7) 280 8 8

/-- The lengths once the distance loop has run too. -/
def distLa (la0 : Array UInt16) : Array UInt16 := fillArr (litLa la0) 0 32 5

theorem litLa_size (la0 : Array UInt16) : (litLa la0).size = la0.size := by
  simp only [litLa, fillArr_size]

theorem distLa_size (la0 : Array UInt16) : (distLa la0).size = la0.size := by
  simp only [distLa, fillArr_size, litLa_size]

theorem fixA_get (s : Nat) (hs : s < 288) : fixA[s]! = fixU s := by
  rw [getElem!_pos fixA s (by simp [fixA]; omega)]
  simp [fixA]

theorem litLa_get (la0 : Array UInt16) (hla : la0.size = 320) (s : Nat) (hs : s < 288) :
    (litLa la0)[0 + s]! = fixA[0 + s]! := by
  rw [Nat.zero_add, fixA_get s hs, litLa]
  repeat rw [fillArr_get _ _ _ _ _ (by simp only [fillArr_size]; omega)]
  rw [fillArr_get la0 0 144 8 s (by omega)]
  simp only [fixU]
  by_cases h1 : s < 144
  · simp only [show ¬(280 ≤ s ∧ s < 280 + 8) by omega, show ¬(256 ≤ s ∧ s < 256 + 24) by omega,
      show ¬(144 ≤ s ∧ s < 144 + 112) by omega, show 0 ≤ s ∧ s < 0 + 144 by omega, and_self, ↓reduceIte]
  by_cases h2 : s < 256
  · simp only [show ¬(280 ≤ s ∧ s < 280 + 8) by omega, show ¬(256 ≤ s ∧ s < 256 + 24) by omega,
      show 144 ≤ s ∧ s < 144 + 112 by omega, h1, and_self, ↓reduceIte]
  by_cases h3 : s < 280
  · simp only [show ¬(280 ≤ s ∧ s < 280 + 8) by omega, show 256 ≤ s ∧ s < 256 + 24 by omega, h1, h2,
      and_self, ↓reduceIte]
  · simp only [show 280 ≤ s ∧ s < 280 + 8 by omega, h1, h2, h3, and_self, ↓reduceIte]

theorem distLa_get (la0 : Array UInt16) (hla : la0.size = 320) (s : Nat) (hs : s < 32) :
    (distLa la0)[0 + s]! = distA[0 + s]! := by
  rw [Nat.zero_add, distLa, fillArr_get _ _ _ _ _ (by simp only [litLa_size]; omega)]
  simp only [show 0 ≤ s ∧ s < 0 + 32 by omega, and_self, ↓reduceIte]
  rw [getElem!_pos distA s (by simp [distA]; omega)]
  simp [distA]

theorem fixA_counts :
    0 < offOf (cntOf fixA 0 288) 16 ∧ (∀ D, D ≤ 15 → 0 ≤ lft (cntOf fixA 0 288) D) ∧
      lft (cntOf fixA 0 288) 15 = 0 ∧ down (cntOf fixA 0 288) 15 = 9 ∧ ∀ s, s < 288 → fixA[0 + s]!.toNat < 16 := by
  decide +kernel

theorem distA_counts :
    offOf (cntOf distA 0 32) 16 = 32 ∧ (∀ D, D ≤ 15 → 0 ≤ lft (cntOf distA 0 32) D) ∧
      lft (cntOf distA 0 32) 15 = 0 ∧ down (cntOf distA 0 32) 15 = 5 ∧ ∀ s, s < 32 → distA[0 + s]!.toNat < 16 := by
  decide +kernel

theorem litLa_lens (la0 : Array UInt16) (hla : la0.size = 320) : lensOf (litLa la0) 0 288 = fixedLitLengths.toArray := by
  unfold lensOf fixedLitLengths
  refine congrArg List.toArray (List.map_congr_left fun s hs => ?_)
  have hs : s < 288 := by simpa using hs
  rw [litLa_get la0 hla s hs, Nat.zero_add, fixA_get s hs, fixU]
  by_cases h1 : s < 144
  · simp only [h1, ↓reduceIte]; rfl
  by_cases h2 : s < 256
  · simp only [h1, h2, ↓reduceIte]; rfl
  by_cases h3 : s < 280
  · simp only [h1, h2, h3, ↓reduceIte]; rfl
  · simp only [h1, h2, h3, ↓reduceIte]; rfl

theorem distLa_lens (la0 : Array UInt16) (hla : la0.size = 320) : lensOf (distLa la0) 0 32 = fixedDistLengths.toArray := by
  unfold lensOf fixedDistLengths
  refine congrArg List.toArray (List.eq_replicate_iff.mpr ⟨by simp, fun x hx => ?_⟩)
  obtain ⟨s, hs, rfl⟩ := List.mem_map.mp hx
  have hs : s < 32 := by simpa using hs
  rw [distLa_get la0 hla s hs, Nat.zero_add, distA, getElem!_pos (Array.replicate 32 (5 : UInt16)) s (by simp; omega)]
  simp

/-- What `load_fixed_tables` leaves: section 3.2.6's lengths, the
literal/length table complete at 0 and the distance table after it, under the
frame `Fr`. -/
def FixPost (st : State) (la0 wa0 : Array UInt16) (Q : Nat) (Fr : Mem → Prop) : Unit × State → Mem → Prop
  | (_, st'), mem => ∃ wr : Array UInt16, wr.size = 288 ∧
      st' = { withArrs st (distLa la0) wr with
        lencode_off := Int32.ofNat 0, lenbits := Int32.ofNat (rootOf 9 (cntOf (litLa la0) 0 288)),
        distcode_off := Int32.ofNat (litEnd (litLa la0) wa0 288),
        distbits := Int32.ofNat (rootOf 5 (cntOf (distLa la0) 0 32)) } ∧
      Complete 1 9 (litLa la0) 0 288 wa0 ∧
      Complete 2 5 (distLa la0) 0 32 (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288) ∧
      Words Q (tabOf 1 9 0 (litLa la0) 0 288 wa0) mem ∧
      Tbl Q 1450 (tabOf 2 5 (litEnd (litLa la0) wa0 288) (distLa la0) 0 32
        (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288)) Fr mem

theorem fixed_reaches (st : State) (la0 wa0 : Array UInt16) (Q F : Nat) (Fr : Mem → Prop)
    (hl : st.lens = { repr := la0, used := Int32.ofNat 320 }) (hla : la0.size = 320)
    (hw : st.work = { repr := wa0, used := Int32.ofNat 288 }) (hwa : wa0.size = 288)
    (hq : st.codes.block.ptr = Int32.ofNat Q) (hql : st.codes.len = Int32.ofNat 1450)
    (hFr : Framed Q 0 1450 Fr) (hF : 2 ^ 16 < F) :
    Reaches F («core:zlib/core:zlib/InflateState::load_fixed_tables» st) (Tbl Q 1450 (fun _ => none) Fr)
      (FixPost st la0 wa0 Q Fr) := by
  rw [fixed_eq]
  refine Reaches.bind_yields (fill_yields st la0 hl hla 0 144 8 _ rfl (by omega) F (by omega) _) (fun _ _ => trivial) ?_
  refine Reaches.bind_yields (fill_yields _ _ rfl (by rw [fillArr_size, hla]) 144 112 9 _ rfl (by omega) F (by omega) _)
    (fun _ _ => trivial) ?_
  refine Reaches.bind_yields (fill_yields _ _ rfl (by rw [fillArr_size, fillArr_size, hla]) 256 24 7 _ rfl (by omega) F
    (by omega) _) (fun _ _ => trivial) ?_
  refine Reaches.bind_yields (fill_yields _ _ rfl (by rw [fillArr_size, fillArr_size, fillArr_size, hla]) 280 8 8 _ rfl
    (by omega) F (by omega) _) (fun _ _ => trivial) ?_
  refine Reaches.bind_yields (fun _ _ => rfl : Yields F «core:zlib/LENS_TYPE» 1 _) (fun _ _ => trivial) ?_
  have hc1 : cntOf (litLa la0) 0 288 = cntOf fixA 0 288 := cntOf_congr _ _ 0 288 (litLa_get la0 hla)
  obtain ⟨hp1, hok1, hz1, hd1, hl1⟩ := fixA_counts
  rw [← hc1] at hp1 hok1 hz1 hd1
  have hl1' : ∀ s, s < 288 → (litLa la0)[0 + s]!.toNat < 16 := fun s hs => by rw [litLa_get la0 hla s hs]; exact hl1 s hs
  rw [hw]
  refine Reaches.bind (inflate_table_cases 1 (by decide) (litLa la0) 320 0 288 st.codes 0 9 wa0 288 F Q 1450 Fr
    (by rw [litLa_size, hla]) (by decide) (by decide) (by decide) hl1' (by decide) hwa (by decide) (by decide) (by decide)
    (.inr (.inl ⟨rfl, rfl, .inr (by omega)⟩)) hq hql (by decide) (by decide) hF hFr) ?_
  rintro ⟨r, t', wa'⟩ mem ⟨rfl, hcase⟩
  rcases hcase with ⟨hC, rfl, rfl, hm⟩ | ⟨h0, -⟩ | ⟨h12, -⟩ | ⟨hbad, -⟩
  rotate_left
  · omega
  · exact absurd h12 (by decide)
  · exact absurd ⟨hok1, .inl hz1⟩ hbad
  refine (?_ : Reaches F _ (Tbl Q 1450 (tabOf 1 9 0 (litLa la0) 0 288 wa0) Fr) _) mem hm
  dsimp only
  simp only [i32_add, Nat.zero_add]
  refine Reaches.bind_yields (fill_yields _ (litLa la0) (by rfl) (by rw [litLa_size, hla]) 0 32 5 _ (by rfl) (by omega) F
    (by omega) _) (fun _ _ => trivial) ?_
  refine Reaches.bind_yields (fun _ _ => rfl : Yields F «core:zlib/DISTS_TYPE» 2 _) (fun _ _ => trivial) ?_
  have hc2 : cntOf (distLa la0) 0 32 = cntOf distA 0 32 := cntOf_congr _ _ 0 32 (distLa_get la0 hla)
  obtain ⟨hp2, hok2, hz2, hd2, hl2⟩ := distA_counts
  rw [← hc2] at hp2 hok2 hz2 hd2
  have hl2' : ∀ s, s < 32 → (distLa la0)[0 + s]!.toNat < 16 := fun s hs => by rw [distLa_get la0 hla s hs]; exact hl2 s hs
  have hlu := hC.used_le 0
  simp only [enoughOf, ↓reduceIte] at hlu
  have hdom := run_dom (paramsOf 1 9 0 (cntOf (litLa la0) 0 288) (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288))
    (cntOf (litLa la0) 0 288) (offOf (cntOf (litLa la0) 0 288) 16)
  let Fr' : Mem → Prop := fun m => Fr m ∧ Words Q (tabOf 1 9 0 (litLa la0) 0 288 wa0) m
  have hFr' : Framed Q (litEnd (litLa la0) wa0 288) 1450 Fr' := by
    intro k v m m' hlo hk hs ⟨hFm, hWm⟩
    refine ⟨hFr k v m m' (Nat.zero_le _) hk hs hFm, Words.stored_other hs ?_ hWm⟩
    cases e : tabOf 1 9 0 (litLa la0) 0 288 wa0 k with
    | none => rfl
    | some u =>
      have := (hdom.2.2.2 k u e).2
      rw [show (paramsOf 1 9 0 (cntOf (litLa la0) 0 288)
        (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288)).ts = 0 from rfl] at this
      simp only [litEnd] at hlo
      omega
  dsimp only
  refine Reaches.mono (P := Tbl Q 1450 (fun _ => none) Fr') ?_
    (fun _ hm => ⟨hm.1, hm.2.1, hm.2.2.1, fun _ _ e => absurd e (by simp), hm.2.2.2.2, hm.2.2.2.1⟩) (fun _ _ h => h)
  refine Reaches.bind (inflate_table_cases 2 (by decide) (distLa la0) 320 0 32 st.codes (litEnd (litLa la0) wa0 288) 5
    (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288) 288 F Q 1450 Fr' (by rw [distLa_size, hla]) (by decide)
    (by decide) (by decide) hl2' (by decide) (by rw [workArr_size, hwa]) (by decide) (by decide) (by decide)
    (.inr (.inr ⟨rfl, .inr ⟨rfl, by omega⟩⟩)) hq hql (by simp only [litEnd, show enoughOf 2 = 598 from rfl]; omega)
    (by decide) hF hFr') ?_
  rintro ⟨r, t', wa''⟩ mem' ⟨rfl, hcase⟩
  rcases hcase with ⟨hCd, rfl, rfl, hmd⟩ | ⟨h0, -⟩ | ⟨-, hone, -⟩ | ⟨hbad, -⟩
  rotate_left
  · omega
  · omega
  · exact absurd ⟨hok2, .inl hz2⟩ hbad
  exact ⟨_, mem', rfl, workArr (distLa la0) 0 (cntOf (distLa la0) 0 32)
    (workArr (litLa la0) 0 (cntOf (litLa la0) 0 288) wa0 288) 32, by rw [workArr_size, workArr_size, hwa],
    by unfold withArrs; rfl, hC, hCd, hmd.2.2.2.2.2, hmd.1, hmd.2.1, hmd.2.2.1, hmd.2.2.2.1, hmd.2.2.2.2.1⟩

/-- info: 'TranslatedInflateDynamic.fixed_reaches' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms fixed_reaches

/-- info: 'TranslatedInflateDynamic.litLa_lens' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms litLa_lens

/-- info: 'TranslatedInflateDynamic.distLa_lens' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms distLa_lens

end TranslatedInflateDynamic
