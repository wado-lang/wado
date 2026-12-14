import TranslatedHuffmanCodes

/-!
# The tables `write_tokens` reads hold the rows of section 3.2.5
-/

open Wado Translated Zlib BlockWrite TranslatedStep TranslatedHuffmanTree TranslatedHuffmanBuild
  TranslatedHuffmanCodes

namespace TranslatedCodeTables

/-- `length_codes_table`: the row of each length from 3 to 258. -/
def lenL (l : Nat) : Nat := rowOf lengthRows (l + 3)

/-- `dist_codes_table`: the row of each distance up to 256, then of every 128
past it, from the third such block on. -/
def distL (i : Nat) : Nat :=
  if i < 256 then rowOf distanceRows (i + 1) else if i < 258 then 0 else rowOf distanceRows ((i - 256) * 128 + 1)

def lenTab : Array UInt8 := ((List.range 256).map fun l => (lenL l).toUInt8).toArray

def distTab : Array UInt8 := ((List.range 512).map fun i => (distL i).toUInt8).toArray

set_option maxRecDepth 100000 in
theorem length_codes_run (mem : Mem) (F : Nat) :
    (do let e ← «core:zlib/LENGTH_EXTRA»; «core:zlib/build_length_codes» e) mem (F + 300) =
      .ok (⟨lenTab, 256⟩, mem) := by
  rfl

set_option maxRecDepth 100000 in
set_option maxHeartbeats 4000000 in
theorem dist_codes_run (mem : Mem) (F : Nat) :
    (do let e ← «core:zlib/DIST_EXTRA»; «core:zlib/build_dist_codes» e) mem (F + 300) =
      .ok (⟨distTab, 512⟩, mem) := by
  rfl

theorem length_codes_ok (F : Nat) (hF : 300 ≤ F) (H : Mem → Prop) :
    Yields F (do let e ← «core:zlib/LENGTH_EXTRA»; «core:zlib/build_length_codes» e) ⟨lenTab, 256⟩ H := by
  obtain ⟨G, rfl⟩ : ∃ G, F = G + 300 := ⟨F - 300, by omega⟩
  exact fun mem _ => length_codes_run mem G

theorem dist_codes_ok (F : Nat) (hF : 300 ≤ F) (H : Mem → Prop) :
    Yields F (do let e ← «core:zlib/DIST_EXTRA»; «core:zlib/build_dist_codes» e) ⟨distTab, 512⟩ H := by
  obtain ⟨G, rfl⟩ : ∃ G, F = G + 300 := ⟨F - 300, by omega⟩
  exact fun mem _ => dist_codes_run mem G

theorem lenL_lt (l : Nat) (h : l < 256) : lenL l < 29 := by
  revert l; decide +kernel

theorem distL_lt (i : Nat) (h : i < 512) : distL i < 30 := by
  revert i; decide +kernel

theorem lenTab_hold : LensHold ⟨lenTab, 256⟩ lenL 256 :=
  ⟨rfl, by simp [lenTab], by decide, fun x hx => by
    rw [getElem!_pos _ x (by simpa [lenTab] using hx)]; simp [lenTab]⟩

theorem distTab_hold : LensHold ⟨distTab, 512⟩ distL 512 :=
  ⟨rfl, by simp [distTab], by decide, fun x hx => by
    rw [getElem!_pos _ x (by simpa [distTab] using hx)]; simp [distTab]⟩

/-- A length's entry is its row. -/
theorem lenL_row (len : Nat) (h1 : 3 ≤ len) (h2 : len ≤ 258) : lenL (len - 3) = rowOf lengthRows len := by
  simp only [lenL, show len - 3 + 3 = len by omega]

/-- The entry `dist_code` reads for a distance is the distance's row. -/
theorem distL_row (d : Nat) (hd : d < 32768) :
    (if d < 256 then distL d else distL (256 + d / 128)) = rowOf distanceRows (d + 1) := by
  by_cases h : d < 256
  · simp [h, distL]
  · have hd2 : 2 ≤ d / 128 := by omega
    simp only [h, ↓reduceIte, distL, show ¬ 256 + d / 128 < 256 by omega, show ¬ 256 + d / 128 < 258 by omega,
      show 256 + d / 128 - 256 = d / 128 by omega, rowOf]
    apply findIdx_congr
    intro r hr
    have := highs_blocks r hr
    simp only [decide_eq_decide]
    omega

where
  findIdx_congr {p q : Row → Bool} : ∀ {rows : List Row}, (∀ r ∈ rows, p r = q r) →
      rows.findIdx p = rows.findIdx q
    | [], _ => rfl
    | r :: rs, h => by
      have ih : rs.findIdx p = rs.findIdx q :=
        findIdx_congr (fun x (hx : x ∈ rs) => h x (List.mem_cons_of_mem r hx))
      simp only [List.findIdx_cons, h r (by simp), ih]
  /-- Past 256, the distance rows end on multiples of 128. -/
  highs_blocks : ∀ r ∈ distanceRows, r.high < 256 ∨ r.high % 128 = 0 := by decide

/-- `dist_code` reads entry `d` below 256, else entry `256 + d / 128`, of `d = dist - 1`. -/
theorem dist_code_entry (l : Lens) (L : Nat → Nat) (hold : LensHold l L 512) (hL : ∀ i, i < 512 → L i < 256)
    (dist F : Nat) (h1 : 1 ≤ dist) (h2 : dist ≤ 32768) (H : Mem → Prop) :
    Yields F («core:zlib/dist_code» l (Int32.ofNat dist))
      (Int32.ofNat (if dist - 1 < 256 then L (dist - 1) else L (256 + (dist - 1) / 128))) H := by
  simp only [«core:zlib/dist_code», i32_lit, i32_sub dist 1 h1, bind_pure]
  by_cases hd : dist - 1 < 256
  · simp only [i32_lt (dist - 1) 256 (by omega) (by omega), hd, decide_true, ↓reduceIte]
    refine Yields.bind (lens_get _ _ 512 hold (dist - 1) (by omega) F H) ?_
    simp only [TranslatedInflateCopy.cast_u8_i32, toNat_toUInt8 (v := L (dist - 1)) (hL _ (by omega))]
    exact Yields.pure _ _ _
  · simp only [i32_lt (dist - 1) 256 (by omega) (by omega), hd, decide_false, Bool.false_eq_true, ↓reduceIte,
      i32_shr (dist - 1) 7 (by omega) (by omega), i32_add, Nat.reducePow]
    refine Yields.bind (lens_get _ _ 512 hold (256 + (dist - 1) / 128) (by omega) F H) ?_
    simp only [TranslatedInflateCopy.cast_u8_i32, toNat_toUInt8 (v := L (256 + (dist - 1) / 128)) (hL _ (by omega))]
    exact Yields.pure _ _ _

/-- `dist_code` reads the row of a distance from 1 to 32768. -/
theorem dist_code_ok (dist F : Nat) (h1 : 1 ≤ dist) (h2 : dist ≤ 32768) (H : Mem → Prop) :
    Yields F («core:zlib/dist_code» ⟨distTab, 512⟩ (Int32.ofNat dist)) (Int32.ofNat (rowOf distanceRows dist)) H := by
  have hrow := distL_row (dist - 1) (by omega)
  rw [show dist - 1 + 1 = dist by omega] at hrow
  rw [← hrow]
  exact dist_code_entry _ distL distTab_hold (fun i hi => by have := distL_lt i hi; omega) dist F h1 h2 H

/-! ## The rows' fields, as the global tables hold them -/

/-- One field of the first `n` rows, as a global table holds it. -/
def column (rows : List Row) (n : Nat) (f : Row → Nat) : Ints :=
  ⟨((List.range n).map fun c => Int32.ofNat (f (rowAt rows c))).toArray, Int32.ofNat n⟩

theorem column_hold (rows : List Row) (n : Nat) (f : Row → Nat) (hn : n < 2 ^ 30) :
    IntsHold (column rows n f) (fun c => Int32.ofNat (f (rowAt rows c))) n :=
  ⟨rfl, by simp [column], hn, fun c hc => by simp [column, hc]⟩

/-- A global table, read at `c`, gives the field of row `c` to what follows. -/
theorem global_bind {β : Type} (g : Wado.M Ints) (rows : List Row) (n : Nat) (f : Row → Nat) (hn : n < 2 ^ 30)
    (hg : ∀ F H, Yields (F + 1) g (column rows n f) H) (c : Nat) (hc : c < n) (F : Nat) (hF : 1 ≤ F)
    (H : Mem → Prop) (k : Int32 → M β) (R : β → Prop)
    (hk : ∃ b, R b ∧ Yields F (k (Int32.ofNat (f (rowAt rows c)))) b H) :
    ∃ b, R b ∧ Yields F (g >>= fun t =>
      «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        t (Int32.ofNat c) >>= k) b H := by
  obtain ⟨G, rfl⟩ : ∃ G, F = G + 1 := ⟨F - 1, by omega⟩
  obtain ⟨b, hb, hy⟩ := hk
  refine ⟨b, hb, Yields.bind (hg G H) ?_⟩
  rw [ints_get _ _ n (column_hold rows n f hn) c hc, pure_bind]
  exact hy

theorem length_extra (F : Nat) (H : Mem → Prop) :
    Yields (F + 1) «core:zlib/LENGTH_EXTRA» (column lengthRows 29 Row.extra) H := fun _ _ => rfl

theorem length_base (F : Nat) (H : Mem → Prop) :
    Yields (F + 1) «core:zlib/LENGTH_BASE» (column lengthRows 29 Row.low) H := fun _ _ => rfl

theorem dist_extra (F : Nat) (H : Mem → Prop) :
    Yields (F + 1) «core:zlib/DIST_EXTRA» (column distanceRows 30 Row.extra) H := fun _ _ => rfl

theorem dist_base (F : Nat) (H : Mem → Prop) :
    Yields (F + 1) «core:zlib/DIST_BASE» (column distanceRows 30 Row.low) H := fun _ _ => rfl

/-- info: 'TranslatedCodeTables.length_codes_ok' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms length_codes_ok
/-- info: 'TranslatedCodeTables.dist_codes_ok' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms dist_codes_ok
/-- info: 'TranslatedCodeTables.dist_code_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms dist_code_ok
/-- info: 'TranslatedCodeTables.global_bind' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms global_bind
/-- info: 'TranslatedCodeTables.lenL_row' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms lenL_row
/-- info: 'TranslatedCodeTables.lenL_lt' does not depend on any axioms -/
#guard_msgs in #print axioms lenL_lt
/-- info: 'TranslatedCodeTables.lenTab_hold' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms lenTab_hold
/-- info: 'TranslatedCodeTables.length_extra' depends on axioms: [propext] -/
#guard_msgs in #print axioms length_extra
/-- info: 'TranslatedCodeTables.length_base' depends on axioms: [propext] -/
#guard_msgs in #print axioms length_base
/-- info: 'TranslatedCodeTables.dist_extra' depends on axioms: [propext] -/
#guard_msgs in #print axioms dist_extra
/-- info: 'TranslatedCodeTables.dist_base' depends on axioms: [propext] -/
#guard_msgs in #print axioms dist_base

end TranslatedCodeTables
