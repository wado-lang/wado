import TranslatedInflateTableRun

/-!
# What `inflate_table` computes before its main loop

The counts of each length, the longest and shortest lengths, the check that the
lengths form a code, the offsets of each length, and the symbols sorted by
length.
-/

open Wado Translated TranslatedInflateTable TranslatedInflateTableRun

namespace TranslatedInflateTablePre

/-! ## The counts of each length -/

/-- How many of the first `i` symbols have length `k`. -/
def cntOf (la : Array UInt16) (off i k : Nat) : Nat :=
  ((List.range i).filter (fun s => la[off + s]!.toNat = k)).length

theorem cntOf_succ (la : Array UInt16) (off i k : Nat) :
    cntOf la off (i + 1) k = cntOf la off i k + if la[off + i]!.toNat = k then 1 else 0 := by
  simp only [cntOf, List.range_succ, List.filter_append, List.length_append, List.filter_cons,
    List.filter_nil]
  split <;> simp_all

theorem cntOf_le (la : Array UInt16) (off i k : Nat) : cntOf la off i k ≤ i := by
  have := List.length_filter_le (fun s => decide (la[off + s]!.toNat = k)) (List.range i)
  simpa [cntOf] using this

theorem filled_yields (F : Nat) (H : Mem → Prop) :
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u16>::filled» (Int32.ofNat 16) 0)
      (cntList fun _ => 0) H := by
  intro mem _
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u16>::filled», Builtin.array_new,
    show ¬ Int32.ofNat 16 < 0 by decide, ↓reduceIte, show (Int32.ofNat 16).toInt.toNat = 16 from rfl,
    pure_bind, Builtin.array_fill, Array.size_replicate, Builtin.inside_whole 16 (by decide),
    show (default : UInt16) = 0 from rfl, show ∀ x : UInt16, Slot.write x = x from fun _ => rfl,
    fill_replicate]
  show Except.ok _ = Except.ok _
  congr 2

theorem u16_succ (c : Nat) : UInt16.ofNat c + 1 = UInt16.ofNat (c + 1) := by
  rw [UInt16.ofNat_add]; rfl

/-- One pass of the loop that counts the lengths of the `n` symbols at `off`. -/
set_option linter.unusedVariables false in
theorem count_pass_yields (la : Array UInt16) (nl off n i F : Nat) (H : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hn : n < 2 ^ 16) (hi : i < n) (hin : off + i < nl)
    (hl : la[off + i]!.toNat < 16) :
    Yields F
      ((fun ((count, «sym$14») : L16 × Int32) => do
        let mut count := count
        let mut «sym$14» := «sym$14»
        if (!(decide («sym$14» < Int32.ofNat n))) then
          return Step.done 0 (count, «sym$14»)
        let «l$15» : Int32 := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» { repr := la, used := Int32.ofNat nl } (Int32.ofNat off + «sym$14»)) : Int32)
        let («$result_1», «$lent_2») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» count «l$15» ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» count «l$15») + (1 : UInt16))
        count := «$lent_2»
        «sym$14» := («sym$14» + (1 : Int32))
        return Step.next (count, «sym$14»)) (cntList (cntOf la off i), Int32.ofNat i))
      (.next (cntList (cntOf la off (i + 1)), Int32.ofNat (i + 1))) H := by
  simp only [i32_lt i n (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte, i32_add]
  refine Yields.bind (get_yields la nl hla hnl (off + i) F hin H) ?_
  simp only [cast_u16_i32]
  refine Yields.bind (cntList_get _ _ F hl H) ?_
  have hc : cntOf la off i la[off + i]!.toNat + 1 < 2 ^ 16 := by
    have := cntOf_le la off i la[off + i]!.toNat; omega
  rw [u16_succ]
  refine Yields.bind (cntList_set _ _ _ F hl H) ?_
  simp only [i32_lit, i32_add]
  refine Yields.pure_of_eq ?_
  congr 3
  funext k
  rw [cntOf_succ]
  by_cases e : k = la[off + i]!.toNat
  · subst e; simp
  · simp [e, Ne.symm e]

end TranslatedInflateTablePre
