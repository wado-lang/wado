import Zlib.Steps

/-!
# A decode reads no further back than its window

`InflateStream::update` keeps only the last window of what it has written: a
later call decodes with the earlier output gone. This module states the spec's
side of that: a run from a state whose output lost its first bytes `D` runs as
the run from the whole output does, but for `D`, as long as what is left holds
a whole window (`Dropped`). A distance reaches at most `window` bytes back
(section 3.2.5), so no distance the spec accepts reaches a byte that was
dropped, and every distance it refuses it refuses either way.

A run also only appends to its output (`Grows`), and succeeds the same under a
wider window where it succeeds under a narrower one (`Widens`). Each holds of
each step that reads or writes the state, so `Steps.Closed` carries them to
every run.
-/

namespace Zlib.Window

open Zlib.Extend (copy)
open Zlib.Steps (Closed)

/-- `s` is `t` with the bytes `D` ahead of its output, and either `D` is empty
or `t`'s output holds a whole window `w`. -/
def Dropped (w : Nat) (D : ByteArray) (s t : State) : Prop :=
  s.pos = t.pos ∧ s.out = D ++ t.out ∧ (D.size = 0 ∨ w ≤ t.out.size)

/-- Two results with the same outcome, whose states are `Dropped`. -/
def Alike (w : Nat) (D : ByteArray) : Result α → Result α → Prop
  | .ok a s, .ok b t => a = b ∧ Dropped w D s t
  | .error e s, .error f t => e = f ∧ Dropped w D s t
  | _, _ => False

/-- `m` runs from a state as it runs from that state with its output's first
bytes dropped, where what is left holds a whole window. -/
def Keeps (m : Dec α) : Prop :=
  ∀ (input : ByteArray) (w : Nat) (D : ByteArray) (s t : State), Dropped w D s t →
    Alike w D (m ⟨input, w⟩ s) (m ⟨input, w⟩ t)

theorem Keeps.bind {m : Dec α} {f : α → Dec β} (hm : Keeps m) (hf : ∀ a, Keeps (f a)) : Keeps (m >>= f) := by
  intro input w D s t h
  have hr := hm input w D s t h
  rw [Dec.bind_run, Dec.bind_run]
  revert hr
  cases m ⟨input, w⟩ s <;> cases m ⟨input, w⟩ t <;> simp only [Alike, imp_self, false_imp_iff]
  · rintro ⟨rfl, hd⟩; exact hf _ input w D _ _ hd


theorem pure_keeps (a : α) : Keeps (pure a : Dec α) := fun _ _ _ _ _ h => ⟨rfl, h⟩

theorem throw_keeps (err : Error) : Keeps (throw err : Dec α) := fun _ _ _ _ _ h => ⟨rfl, h⟩

/-- A step that moves only the position. -/
theorem modify_pos_keeps (g : Nat → Nat) : Keeps (modify fun s : State => { s with pos := g s.pos }) :=
  fun _ _ _ _ _ ⟨hp, ho, hw⟩ => ⟨rfl, by simp only [hp], ho, hw⟩

theorem bitsLeft_keeps : Keeps bitsLeft := fun _ _ _ _ _ h => by
  simp only [bitsLeft, Dec.bind_run, Dec.read_run, Dec.get_run, Dec.pure_run, h.1]
  exact ⟨rfl, h⟩

theorem bit_keeps : Keeps bit := fun input _ _ ⟨sp, so⟩ ⟨tp, tout⟩ ⟨hp, ho, hw⟩ => by
  dsimp only at hp
  subst hp
  simp only [bit, Dec.bind_run, Dec.read_run, Dec.modifyGet_run]
  split <;> exact ⟨rfl, rfl, ho, hw⟩

theorem push_append (D x : ByteArray) (b : UInt8) : (D ++ x).push b = D ++ x.push b := by
  apply ByteArray.ext
  simp [ByteArray.data_append, ByteArray.data_push]

theorem emit_keeps (b : UInt8) : Keeps (emit b) := fun _ _ _ _ _ ⟨hp, ho, hw⟩ =>
  ⟨rfl, hp, by simp only [ho, push_append], by simp only [ByteArray.size_push]; omega⟩

theorem append_get_right (D x : ByteArray) (j : Nat) : (D ++ x)[D.size + j]! = x[j]! := by
  by_cases h : j < x.size
  · rw [getElem!_pos (D ++ x) _ (by rw [ByteArray.size_append]; omega), getElem!_pos x j h,
      ByteArray.getElem_append_right (by omega)]
    simp
  · rw [getElem!_neg (D ++ x) _ (by rw [ByteArray.size_append]; omega), getElem!_neg x j h]

theorem foldl_push (D : ByteArray) (dist : Nat) : ∀ (l : List Nat) (x : ByteArray), dist ≤ x.size →
    l.foldl (fun out _ => out.push out[out.size - dist]!) (D ++ x) =
      D ++ l.foldl (fun out _ => out.push out[out.size - dist]!) x
  | [], _, _ => rfl
  | _ :: l, x, h => by
    simp only [List.foldl_cons]
    rw [show (D ++ x).size - dist = D.size + (x.size - dist) by rw [ByteArray.size_append]; omega,
      append_get_right, push_append]
    exact foldl_push D dist l _ (by simp; omega)

theorem foldl_push_size (dist : Nat) : ∀ (l : List Nat) (x : ByteArray),
    x.size ≤ (l.foldl (fun out _ => out.push out[out.size - dist]!) x).size
  | [], _ => Nat.le_refl _
  | _ :: l, x => by
    simp only [List.foldl_cons]
    exact Nat.le_trans (by simp) (foldl_push_size dist l _)

/-- A distance the window allows reaches no byte the output dropped. -/
theorem copyBack_keeps (dist len : Nat) : Keeps (copyBack dist len) :=
    fun input w D ⟨sp, so⟩ ⟨tp, tout⟩ ⟨hp, ho, hw⟩ => by
  dsimp only at hp ho hw
  subst hp ho
  have hsz : (D ++ tout).size = D.size + tout.size := ByteArray.size_append
  unfold copyBack
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind, Dec.bind_run,
    Dec.get_run, Dec.read_run]
  by_cases hc : dist > tout.size ∨ dist > w
  · have h1 : (decide (dist > tout.size) || decide (dist > w)) = true := by simpa using hc
    have h2 : (decide (dist > (D ++ tout).size) || decide (dist > w)) = true := by
      simp only [Bool.or_eq_true, decide_eq_true_eq]; omega
    simp only [h1, h2, ↓reduceIte, Dec.bind_run, Dec.throw_run]
    exact ⟨rfl, rfl, rfl, hw⟩
  · have h1 : (decide (dist > tout.size) || decide (dist > w)) = false := by simpa using hc
    have h2 : (decide (dist > (D ++ tout).size) || decide (dist > w)) = false := by
      simp only [Bool.or_eq_false_iff, decide_eq_false_iff_not]; omega
    simp only [h1, h2, Bool.false_eq_true, ↓reduceIte, Dec.bind_run, Dec.set_run, Dec.modify_run]
    refine ⟨rfl, rfl, foldl_push D dist _ _ (by omega), ?_⟩
    rcases hw with hw | hw
    · exact .inl hw
    · exact .inr (Nat.le_trans hw (foldl_push_size dist _ _))

/-- A stored block's bytes come from the input, past whatever the output holds. -/
theorem copy_keeps (len : Nat) : Keeps (copy len) := fun input w D ⟨sp, so⟩ ⟨tp, tout⟩ ⟨hp, ho, hw⟩ => by
  dsimp only at hp ho hw
  subst hp ho
  unfold copy
  simp only [Dec.bind_run, Dec.read_run, Dec.get_run]
  have hw' : ∀ x : ByteArray, D.size = 0 ∨ w ≤ (tout ++ x).size := fun x => by
    rcases hw with hw | hw
    · exact .inl hw
    · exact .inr (by rw [ByteArray.size_append]; omega)
  split
  · simp only [Dec.bind_run, Dec.set_run, Dec.throw_run]
    exact ⟨rfl, rfl, ByteArray.append_assoc .., hw' _⟩
  · simp only [Dec.set_run]
    exact ⟨rfl, rfl, ByteArray.append_assoc .., hw' _⟩

theorem keeps : Closed Keeps where
  bind := Keeps.bind
  pure := pure_keeps
  throw := throw_keeps
  align := modify_pos_keeps fun p => (p + 7) / 8 * 8
  bitsLeft := bitsLeft_keeps
  bit := bit_keeps
  emit := emit_keeps
  copyBack := copyBack_keeps
  copy := copy_keeps

theorem blocks_keeps (n : Nat) : Keeps (blocks n) := keeps.blocks n

/-- The bytes `D` put back ahead of a result's output. -/
def Result.prepend (D : ByteArray) : Result α → Result α
  | .ok a s => .ok a { s with out := D ++ s.out }
  | .error e s => .error e { s with out := D ++ s.out }

theorem state_eq {s t : State} {D : ByteArray} (hp : s.pos = t.pos) (ho : s.out = D ++ t.out) :
    s = { t with out := D ++ t.out } := by
  cases s
  dsimp only at hp ho
  rw [hp, ho]

/-- A run from an output with `D` ahead of it is the run without `D`, with `D`
put back, where the output without `D` holds a whole window or `D` is empty. -/
theorem Keeps.prepend {m : Dec α} (hm : Keeps m) (input D out : ByteArray) (w pos : Nat)
    (hw : D.size = 0 ∨ w ≤ out.size) :
    m ⟨input, w⟩ ⟨pos, D ++ out⟩ = Result.prepend D (m ⟨input, w⟩ ⟨pos, out⟩) := by
  have h := hm input w D ⟨pos, D ++ out⟩ ⟨pos, out⟩ ⟨rfl, rfl, hw⟩
  revert h
  cases m ⟨input, w⟩ ⟨pos, D ++ out⟩ <;> cases m ⟨input, w⟩ ⟨pos, out⟩ <;>
    simp only [Alike, Result.prepend, false_imp_iff]
  all_goals
    rintro ⟨rfl, hp, ho, -⟩
    rw [state_eq hp ho]

/-! ## A run only appends

Every step writes past the output it finds, so a run from an output ends with
that output and more. -/

/-- `m` ends, failing or not, with the output it started from and more. -/
def Grows (m : Dec α) : Prop := ∀ e s, ∃ x, (Zlib.Result.state (m e s)).out = s.out ++ x

theorem Grows.bind {m : Dec α} {f : α → Dec β} (hm : Grows m) (hf : ∀ a, Grows (f a)) : Grows (m >>= f) := by
  intro e s
  obtain ⟨x, hx⟩ := hm e s
  rw [Dec.bind_run]
  revert hx
  cases m e s with
  | ok a s' =>
    intro hx
    obtain ⟨y, hy⟩ := hf a e s'
    exact ⟨x ++ y, by simp only [Zlib.Result.state] at hx hy ⊢; rw [hy, hx, ByteArray.append_assoc]⟩
  | error err s' => exact fun hx => ⟨x, hx⟩

/-- What keeps the output keeps it from where it starts. -/
theorem Grows.of_out {m : Dec α} (h : ∀ e s, (Zlib.Result.state (m e s)).out = s.out) : Grows m :=
  fun e s => ⟨.empty, by rw [h, ByteArray.append_empty]⟩

theorem pure_grows (a : α) : Grows (pure a : Dec α) := .of_out fun _ _ => rfl

theorem throw_grows (err : Error) : Grows (throw err : Dec α) := .of_out fun _ _ => rfl

theorem modify_pos_grows (g : Nat → Nat) : Grows (modify fun s : State => { s with pos := g s.pos }) :=
  .of_out fun _ _ => rfl

theorem bitsLeft_grows : Grows bitsLeft := .of_out fun _ _ => rfl

theorem bit_grows : Grows bit := .of_out fun e s => by
  simp only [bit, Dec.bind_run, Dec.read_run, Dec.modifyGet_run]
  split <;> rfl

theorem emit_grows (b : UInt8) : Grows (emit b) := fun _ s =>
  ⟨⟨#[b]⟩, by apply ByteArray.ext; simp [emit, ByteArray.data_append, ByteArray.data_push]⟩

theorem foldl_push_grows (dist : Nat) : ∀ (l : List Nat) (x : ByteArray),
    ∃ y, l.foldl (fun out _ => out.push out[out.size - dist]!) x = x ++ y
  | [], _ => ⟨.empty, ByteArray.append_empty.symm⟩
  | _ :: l, x => by
    obtain ⟨y, hy⟩ := foldl_push_grows dist l (x.push x[x.size - dist]!)
    refine ⟨⟨#[x[x.size - dist]!]⟩ ++ y, ?_⟩
    rw [List.foldl_cons, hy, ← ByteArray.append_assoc]
    congr 1
    apply ByteArray.ext; simp [ByteArray.data_append, ByteArray.data_push]

theorem copyBack_grows (dist len : Nat) : Grows (copyBack dist len) := fun ⟨input, w⟩ s => by
  unfold copyBack
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind, Dec.bind_run,
    Dec.get_run, Dec.read_run]
  split
  · exact ⟨.empty, ByteArray.append_empty.symm⟩
  · simp only [Dec.bind_run, Dec.set_run, Dec.modify_run, Result.state]
    exact foldl_push_grows dist _ _

theorem copy_grows (len : Nat) : Grows (copy len) := fun ⟨input, w⟩ s => by
  unfold copy
  simp only [Dec.bind_run, Dec.read_run, Dec.get_run]
  split
  · simp only [Dec.bind_run, Dec.set_run, Dec.throw_run, Result.state]; exact ⟨_, rfl⟩
  · simp only [Dec.set_run, Result.state]; exact ⟨_, rfl⟩

theorem grows : Closed Grows where
  bind := Grows.bind
  pure := pure_grows
  throw := throw_grows
  align := modify_pos_grows fun p => (p + 7) / 8 * 8
  bitsLeft := bitsLeft_grows
  bit := bit_grows
  emit := emit_grows
  copyBack := copyBack_grows
  copy := copy_grows

theorem blocks_grows (n : Nat) : Grows (blocks n) := grows.blocks n

/-! ## A wider window

Only a distance reads the window, and a wider one refuses none that a narrower
one accepts. So a run that succeeds under a window succeeds the same under any
wider one. -/

/-- `m`, where it succeeds under a window, succeeds the same under any wider one. -/
def Widens (m : Dec α) : Prop :=
  ∀ (input : ByteArray) (w w' : Nat) (s : State) (a : α) (t : State), w ≤ w' →
    m ⟨input, w⟩ s = .ok a t → m ⟨input, w'⟩ s = .ok a t

theorem Widens.bind {m : Dec α} {f : α → Dec β} (hm : Widens m) (hf : ∀ a, Widens (f a)) : Widens (m >>= f) := by
  intro input w w' s b u hw h
  rw [Dec.bind_run] at h ⊢
  cases hr : m ⟨input, w⟩ s with
  | ok a t => rw [hr] at h; rw [hm input w w' s a t hw hr]; exact hf a input w w' t b u hw h
  | error e t => rw [hr] at h; cases h

/-- What reads no window widens. -/
theorem Widens.of_eq {m : Dec α} (h : ∀ input w w' s, m ⟨input, w⟩ s = m ⟨input, w'⟩ s) : Widens m :=
  fun input w w' s _ _ _ hr => by rw [← h input w w' s]; exact hr

theorem copyBack_widens (dist len : Nat) : Widens (copyBack dist len) := fun input w w' s a t hw h => by
  unfold copyBack at h ⊢
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind, Dec.bind_run,
    Dec.get_run, Dec.read_run] at h ⊢
  by_cases hc : dist > s.out.size ∨ dist > w
  · have h1 : (decide (dist > s.out.size) || decide (dist > w)) = true := by simpa using hc
    simp only [h1, ↓reduceIte] at h
    cases h
  · have h2 : (decide (dist > s.out.size) || decide (dist > w')) = false := by
      simp only [Bool.or_eq_false_iff, decide_eq_false_iff_not]; omega
    have h1 : (decide (dist > s.out.size) || decide (dist > w)) = false := by simpa using hc
    simp only [h1, Bool.false_eq_true, ↓reduceIte] at h
    simp only [h2, Bool.false_eq_true, ↓reduceIte]
    exact h

theorem widens : Closed Widens where
  bind := Widens.bind
  pure _ := .of_eq fun _ _ _ _ => rfl
  throw _ := .of_eq fun _ _ _ _ => rfl
  align := .of_eq fun _ _ _ _ => rfl
  bitsLeft := .of_eq fun _ _ _ _ => rfl
  bit := .of_eq fun _ _ _ _ => by
    simp only [bit, Dec.bind_run, Dec.read_run, Dec.modifyGet_run]
    split <;> rfl
  emit _ := .of_eq fun _ _ _ _ => rfl
  copyBack := copyBack_widens
  copy _ := .of_eq fun _ _ _ _ => by
    simp only [copy, Dec.bind_run, Dec.read_run, Dec.get_run]
    split <;> simp only [Dec.bind_run, Dec.set_run, Dec.throw_run]

theorem blocks_widens (n : Nat) : Widens (blocks n) := widens.blocks n

/-- A stream the spec decodes under a window, it decodes the same under any
wider one. -/
theorem inflateRun_widens {input : ByteArray} {start w w' : Nat} {st : State} (hw : w ≤ w')
    (h : inflateRun input start w = .ok () st) : inflateRun input start w' = .ok () st :=
  blocks_widens _ input w w' _ () st hw h

end Zlib.Window
