import Zlib.Window

/-!
# A decode reads no input behind its position

`InflateStream::update` keeps only the input it has not read yet: a later call
decodes with the bytes before them gone. This module states the spec's side of
that: a run on input with the bytes `P` ahead of it, from a position past them,
runs as the run on the input without `P` does, from the position `P` moved it
by (`Shifted`). Every step reads the input at or past the position, so none
reads a byte of `P`.
-/

namespace Zlib.Shift

open Zlib.Extend (copy)
open Zlib.Steps (Closed)

/-- `s` is `t` with its position past the bytes `P` ahead of the input. -/
def Shifted (P : ByteArray) (s t : State) : Prop := s.pos = t.pos + 8 * P.size ∧ s.out = t.out

/-- Two results with the same outcome, whose states are `Shifted`. -/
def Alike (P : ByteArray) : Result α → Result α → Prop
  | .ok a s, .ok b t => a = b ∧ Shifted P s t
  | .error e s, .error f t => e = f ∧ Shifted P s t
  | _, _ => False

/-- `m` runs on input with bytes ahead of it as it runs on the input without
them, from a position moved past them. -/
def Shifts (m : Dec α) : Prop :=
  ∀ (P input : ByteArray) (w : Nat) (s t : State), Shifted P s t →
    Alike P (m ⟨P ++ input, w⟩ s) (m ⟨input, w⟩ t)

theorem Shifts.bind {m : Dec α} {f : α → Dec β} (hm : Shifts m) (hf : ∀ a, Shifts (f a)) : Shifts (m >>= f) := by
  intro P input w s t h
  have hr := hm P input w s t h
  rw [Dec.bind_run, Dec.bind_run]
  revert hr
  cases m ⟨P ++ input, w⟩ s <;> cases m ⟨input, w⟩ t <;> simp only [Alike, imp_self, false_imp_iff]
  · rintro ⟨rfl, hd⟩; exact hf _ P input w _ _ hd

theorem pure_shifts (a : α) : Shifts (pure a : Dec α) := fun _ _ _ _ _ h => ⟨rfl, h⟩

theorem throw_shifts (err : Error) : Shifts (throw err : Dec α) := fun _ _ _ _ _ h => ⟨rfl, h⟩

theorem align_shifts : Shifts (modify fun s : State => { s with pos := (s.pos + 7) / 8 * 8 }) :=
  fun _ _ _ _ _ ⟨hp, ho⟩ => ⟨rfl, by simp only [hp]; omega, ho⟩

theorem bitsLeft_shifts : Shifts bitsLeft := fun P input _ _ _ ⟨hp, ho⟩ => by
  simp only [bitsLeft, Dec.bind_run, Dec.read_run, Dec.get_run, Dec.pure_run, hp, ByteArray.size_append]
  exact ⟨by omega, hp, ho⟩

theorem append_get_right (P x : ByteArray) (j : Nat) (h : j < x.size) :
    (P ++ x)[P.size + j]'(by rw [ByteArray.size_append]; omega) = x[j] := by
  rw [ByteArray.getElem_append_right (by omega)]
  simp

theorem bit_shifts : Shifts bit := fun P input _ ⟨sp, so⟩ ⟨tp, tout⟩ ⟨hp, ho⟩ => by
  dsimp only at hp ho
  subst hp ho
  simp only [bit, Dec.bind_run, Dec.read_run, Dec.modifyGet_run]
  have hi : (tp + 8 * P.size) / 8 = P.size + tp / 8 := by omega
  have hm : (tp + 8 * P.size) % 8 = tp % 8 := by omega
  by_cases h : tp / 8 < input.size
  · rw [dite_eq_left (by rw [hi, ByteArray.size_append]; omega), dite_eq_left h]
    simp only [Dec.pure_run, hm]
    refine ⟨?_, by simp only; omega, rfl⟩
    congr 3
    simp only [hi]
    exact append_get_right P input _ h
  · rw [dite_eq_right (by rw [hi, ByteArray.size_append]; omega), dite_eq_right h]
    simp only [Dec.throw_run]
    exact ⟨rfl, by simp only; omega, rfl⟩

theorem emit_shifts (b : UInt8) : Shifts (emit b) := fun _ _ _ _ _ ⟨hp, ho⟩ =>
  ⟨rfl, hp, by simp only [ho]⟩

theorem copyBack_shifts (dist len : Nat) : Shifts (copyBack dist len) :=
    fun _ _ _ ⟨sp, so⟩ ⟨tp, tout⟩ ⟨hp, ho⟩ => by
  dsimp only at hp ho
  subst hp ho
  unfold copyBack
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind, Dec.bind_run,
    Dec.get_run, Dec.read_run]
  split
  · simp only [Dec.bind_run, Dec.throw_run]
    exact ⟨rfl, rfl, rfl⟩
  · simp only [Dec.bind_run, Dec.set_run, Dec.modify_run]
    exact ⟨rfl, rfl, rfl⟩

theorem extract_append_right (P x : ByteArray) (a b : Nat) :
    (P ++ x).extract (P.size + a) (P.size + b) = x.extract a b := by
  rw [ByteArray.extract_append, ByteArray.extract_eq_empty_iff.mpr (by omega), ByteArray.empty_append]
  congr 1 <;> omega

theorem extract_split (x : ByteArray) {d : Nat} (h : d ≤ x.size) : x.extract 0 d ++ x.extract d x.size = x := by
  rw [ByteArray.extract_append_extract, Nat.zero_min, Nat.max_eq_right h, ByteArray.extract_zero_size]

/-- A stored block's bytes come from the input at the position, past `P`. -/
theorem copy_shifts (len : Nat) : Shifts (copy len) := fun P input _ ⟨sp, so⟩ ⟨tp, tout⟩ ⟨hp, ho⟩ => by
  dsimp only at hp ho
  subst hp ho
  unfold copy
  simp only [Dec.bind_run, Dec.read_run, Dec.get_run]
  have hs : (tp + 8 * P.size) / 8 = P.size + tp / 8 := by omega
  have hsz : (P ++ input).size = P.size + input.size := ByteArray.size_append
  rw [hs, hsz]
  by_cases h : tp / 8 + len > input.size
  · rw [ite_eq_left (by omega), ite_eq_left h]
    simp only [Dec.bind_run, Dec.set_run, Dec.throw_run]
    refine ⟨rfl, by simp only; omega, ?_⟩
    simp only [← extract_append_right P input (tp / 8) input.size]
  · rw [ite_eq_right (by omega), ite_eq_right h]
    simp only [Dec.set_run]
    refine ⟨rfl, by simp only; omega, ?_⟩
    simp only [Nat.add_assoc, extract_append_right]

theorem shifts : Closed Shifts where
  bind := Shifts.bind
  pure := pure_shifts
  throw := throw_shifts
  align := align_shifts
  bitsLeft := bitsLeft_shifts
  bit := bit_shifts
  emit := emit_shifts
  copyBack := copyBack_shifts
  copy := copy_shifts

theorem blocks_shifts (n : Nat) : Shifts (blocks n) := shifts.blocks n

theorem state_eq {s t : State} {k : Nat} (hp : s.pos = t.pos + k) (ho : s.out = t.out) :
    s = { t with pos := t.pos + k } := by
  cases s
  dsimp only at hp ho
  rw [hp, ho]

/-- `P`'s bytes put back ahead of a result's position. -/
def Result.unshift (P : ByteArray) : Result α → Result α
  | .ok a s => .ok a { s with pos := s.pos + 8 * P.size }
  | .error e s => .error e { s with pos := s.pos + 8 * P.size }

/-- A run on input with `P` ahead of it, from a position past `P`, is the run
on the input without `P`, with the position moved past `P` again. -/
theorem Shifts.unshift {m : Dec α} (hm : Shifts m) (P input out : ByteArray) (w pos : Nat) :
    m ⟨P ++ input, w⟩ ⟨pos + 8 * P.size, out⟩ = Result.unshift P (m ⟨input, w⟩ ⟨pos, out⟩) := by
  have h := hm P input w ⟨pos + 8 * P.size, out⟩ ⟨pos, out⟩ ⟨rfl, rfl⟩
  revert h
  cases m ⟨P ++ input, w⟩ ⟨pos + 8 * P.size, out⟩ <;> cases m ⟨input, w⟩ ⟨pos, out⟩ <;>
    simp only [Alike, Result.unshift, false_imp_iff]
  all_goals
    rintro ⟨rfl, hp, ho⟩
    rw [state_eq hp ho]

end Zlib.Shift
