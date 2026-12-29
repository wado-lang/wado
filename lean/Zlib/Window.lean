import Zlib.Resume

/-!
# A decode reads no further back than its window

`InflateStream::update` keeps only the last window of what it has written: a
later call decodes with the earlier output gone. This module states the spec's
side of that: a run from a state whose output lost its first bytes `D` runs as
the run from the whole output does, but for `D`, as long as what is left holds
a whole window (`Dropped`). A distance reaches at most `window` bytes back
(section 3.2.5), so no distance the spec accepts reaches a byte that was
dropped, and every distance it refuses it refuses either way.

Only six steps read or write the state: `bitsLeft`, `bit`, `emit`,
`copyBack`, the byte alignment of a stored block, and a stored block's `copy`.
Every other step composes them, so `keep_steps` walks it down to those.
-/

namespace Zlib.Window

open Zlib.Extend (storedHead copy stored_eq)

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

theorem Keeps.ite {c : Prop} [Decidable c] {m n : Dec α} (h1 : Keeps m) (h2 : Keeps n) :
    Keeps (if c then m else n) := by
  by_cases hc : c
  · simp only [hc, ↓reduceIte]; exact h1
  · simp only [hc, ↓reduceIte]; exact h2

theorem Keeps.dite {c : Prop} [Decidable c] {m : c → Dec α} {n : ¬c → Dec α} (h1 : ∀ h, Keeps (m h))
    (h2 : ∀ h, Keeps (n h)) : Keeps (dite c m n) := by
  by_cases hc : c
  · simp only [hc, ↓reduceDIte]; exact h1 hc
  · simp only [hc, ↓reduceDIte]; exact h2 hc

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

theorem bits_keeps : ∀ n, Keeps (bits n)
  | 0 => pure_keeps 0
  | n + 1 => bit_keeps.bind fun _ => (bits_keeps n).bind fun _ => pure_keeps _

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

/-- Closes `Keeps m` for a step proved to keep the window; each such theorem
below adds a rule. -/
syntax "keep_step" : tactic

macro_rules | `(tactic| keep_step) => `(tactic| exact pure_keeps _)
macro_rules | `(tactic| keep_step) => `(tactic| exact throw_keeps _)
macro_rules | `(tactic| keep_step) => `(tactic| exact modify_pos_keeps _)
macro_rules | `(tactic| keep_step) => `(tactic| exact bitsLeft_keeps)
macro_rules | `(tactic| keep_step) => `(tactic| exact bit_keeps)
macro_rules | `(tactic| keep_step) => `(tactic| exact bits_keeps _)
macro_rules | `(tactic| keep_step) => `(tactic| exact emit_keeps _)
macro_rules | `(tactic| keep_step) => `(tactic| exact copyBack_keeps _ _)

/-- Proves a `Keeps` goal by walking binds and branches down to steps proved to
keep the window. -/
macro "keep_steps" : tactic => `(tactic| repeat' first
  | with_reducible keep_step
  | with_reducible refine Keeps.bind ?_ fun _ => ?_
  | with_reducible refine Keeps.ite ?_ ?_
  | with_reducible refine Keeps.dite (fun _ => ?_) fun _ => ?_
  | split
  | dsimp only)

theorem go_keeps (h : Huffman) (len code first index : Nat) : Keeps (Huffman.decode.go h len code first index) := by
  induction hk : maxBits + 1 - len generalizing len code first index with
  | zero =>
    rw [Huffman.decode.go]
    simp only [show ¬ len ≤ maxBits by omega, ↓reduceIte]
    exact throw_keeps _
  | succ k ih =>
    rw [Huffman.decode.go]
    simp only [show len ≤ maxBits by omega, ↓reduceIte]
    refine bit_keeps.bind fun _ => ?_
    keep_steps
    exact ih _ _ _ _ (by omega)

theorem decode_keeps (h : Huffman) : Keeps h.decode := go_keeps h 1 0 0 0

macro_rules | `(tactic| keep_step) => `(tactic| exact decode_keeps _)

theorem value_keeps (r : Row) : Keeps r.value := by unfold Row.value; keep_steps

macro_rules | `(tactic| keep_step) => `(tactic| exact value_keeps _)

theorem check_keeps (h : Huffman) (b : Bool) : Keeps (h.check b) := by unfold Huffman.check; keep_steps

macro_rules | `(tactic| keep_step) => `(tactic| exact check_keeps _ _)

theorem forIn_keeps (l : List Nat) (init : β) (f : Nat → β → Dec (ForInStep β)) (hf : ∀ a b, Keeps (f a b)) :
    Keeps (forIn l init f) := by
  induction l generalizing init with
  | nil => exact pure_keeps init
  | cons a as ih =>
    rw [List.forIn_cons]
    refine (hf a init).bind fun r => ?_
    split
    · exact pure_keeps _
    · exact ih _

theorem range_keeps (r : Std.Legacy.Range) (init : β) (f : Nat → β → Dec (ForInStep β))
    (hf : ∀ a b, Keeps (f a b)) : Keeps (forIn r init f) := by
  rw [Std.Legacy.Range.forIn_eq_forIn_range']
  exact forIn_keeps _ init f hf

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

theorem stored_keeps : Keeps stored := by
  rw [stored_eq]
  refine Keeps.bind ?_ copy_keeps
  unfold storedHead
  refine (modify_pos_keeps fun p => (p + 7) / 8 * 8).bind fun _ => ?_
  keep_steps

macro_rules | `(tactic| keep_step) => `(tactic| exact stored_keeps)

theorem codes_keeps (lit dist : Huffman) : ∀ n, Keeps (codes lit dist n)
  | 0 => by unfold codes; exact throw_keeps _
  | n + 1 => by
    unfold codes
    keep_steps
    all_goals exact codes_keeps lit dist n

theorem readLengths_keeps (cl : Huffman) (total : Nat) : ∀ n acc, Keeps (readLengths cl total n acc)
  | 0, _ => by unfold readLengths; exact throw_keeps _
  | n + 1, acc => by
    unfold readLengths
    keep_steps
    all_goals exact readLengths_keeps cl total n _

theorem dynamicTables_keeps : Keeps dynamicTables := by
  unfold dynamicTables
  keep_steps
  all_goals first
    | exact range_keeps _ _ _ fun _ _ => by keep_steps
    | exact readLengths_keeps _ _ _ _

macro_rules | `(tactic| keep_step) => `(tactic| exact dynamicTables_keeps)

theorem blocks_keeps : ∀ n, Keeps (blocks n)
  | 0 => by unfold blocks; exact throw_keeps _
  | n + 1 => by
    unfold blocks
    keep_steps
    all_goals first
      | exact codes_keeps _ _ _
      | exact blocks_keeps n

theorem rest_keeps : Keeps Zlib.Resume.rest := bitsLeft_keeps.bind fun _ => blocks_keeps _

theorem codesRest_keeps (lit dist : Huffman) : Keeps (Zlib.Resume.codesRest lit dist) :=
  bitsLeft_keeps.bind fun _ => codes_keeps _ _ _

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

theorem Grows.ite {c : Prop} [Decidable c] {m n : Dec α} (h1 : Grows m) (h2 : Grows n) :
    Grows (if c then m else n) := by
  by_cases hc : c
  · simp only [hc, ↓reduceIte]; exact h1
  · simp only [hc, ↓reduceIte]; exact h2

theorem Grows.dite {c : Prop} [Decidable c] {m : c → Dec α} {n : ¬c → Dec α} (h1 : ∀ h, Grows (m h))
    (h2 : ∀ h, Grows (n h)) : Grows (dite c m n) := by
  by_cases hc : c
  · simp only [hc, ↓reduceDIte]; exact h1 hc
  · simp only [hc, ↓reduceDIte]; exact h2 hc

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

theorem bits_grows : ∀ n, Grows (bits n)
  | 0 => pure_grows 0
  | n + 1 => bit_grows.bind fun _ => (bits_grows n).bind fun _ => pure_grows _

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

syntax "grow_step" : tactic

macro_rules | `(tactic| grow_step) => `(tactic| exact pure_grows _)
macro_rules | `(tactic| grow_step) => `(tactic| exact throw_grows _)
macro_rules | `(tactic| grow_step) => `(tactic| exact modify_pos_grows _)
macro_rules | `(tactic| grow_step) => `(tactic| exact bitsLeft_grows)
macro_rules | `(tactic| grow_step) => `(tactic| exact bit_grows)
macro_rules | `(tactic| grow_step) => `(tactic| exact bits_grows _)
macro_rules | `(tactic| grow_step) => `(tactic| exact emit_grows _)
macro_rules | `(tactic| grow_step) => `(tactic| exact copyBack_grows _ _)

/-- Proves a `Grows` goal by walking binds and branches down to steps proved to
grow the output. -/
macro "grow_steps" : tactic => `(tactic| repeat' first
  | with_reducible grow_step
  | with_reducible refine Grows.bind ?_ fun _ => ?_
  | with_reducible refine Grows.ite ?_ ?_
  | with_reducible refine Grows.dite (fun _ => ?_) fun _ => ?_
  | split
  | dsimp only)

theorem go_grows (h : Huffman) (len code first index : Nat) : Grows (Huffman.decode.go h len code first index) := by
  induction hk : maxBits + 1 - len generalizing len code first index with
  | zero =>
    rw [Huffman.decode.go]
    simp only [show ¬ len ≤ maxBits by omega, ↓reduceIte]
    exact throw_grows _
  | succ k ih =>
    rw [Huffman.decode.go]
    simp only [show len ≤ maxBits by omega, ↓reduceIte]
    refine bit_grows.bind fun _ => ?_
    grow_steps
    exact ih _ _ _ _ (by omega)

theorem decode_grows (h : Huffman) : Grows h.decode := go_grows h 1 0 0 0

macro_rules | `(tactic| grow_step) => `(tactic| exact decode_grows _)

theorem value_grows (r : Row) : Grows r.value := by unfold Row.value; grow_steps

macro_rules | `(tactic| grow_step) => `(tactic| exact value_grows _)

theorem check_grows (h : Huffman) (b : Bool) : Grows (h.check b) := by unfold Huffman.check; grow_steps

macro_rules | `(tactic| grow_step) => `(tactic| exact check_grows _ _)

theorem forIn_grows (l : List Nat) (init : β) (f : Nat → β → Dec (ForInStep β)) (hf : ∀ a b, Grows (f a b)) :
    Grows (forIn l init f) := by
  induction l generalizing init with
  | nil => exact pure_grows init
  | cons a as ih =>
    rw [List.forIn_cons]
    refine (hf a init).bind fun r => ?_
    split
    · exact pure_grows _
    · exact ih _

theorem copy_grows (len : Nat) : Grows (copy len) := fun ⟨input, w⟩ s => by
  unfold copy
  simp only [Dec.bind_run, Dec.read_run, Dec.get_run]
  split
  · simp only [Dec.bind_run, Dec.set_run, Dec.throw_run, Result.state]; exact ⟨_, rfl⟩
  · simp only [Dec.set_run, Result.state]; exact ⟨_, rfl⟩

theorem stored_grows : Grows stored := by
  rw [stored_eq]
  refine Grows.bind ?_ copy_grows
  unfold storedHead
  refine (modify_pos_grows fun p => (p + 7) / 8 * 8).bind fun _ => ?_
  grow_steps

macro_rules | `(tactic| grow_step) => `(tactic| exact stored_grows)

theorem codes_grows (lit dist : Huffman) : ∀ n, Grows (codes lit dist n)
  | 0 => by unfold codes; exact throw_grows _
  | n + 1 => by
    unfold codes
    grow_steps
    all_goals exact codes_grows lit dist n

theorem readLengths_grows (cl : Huffman) (total : Nat) : ∀ n acc, Grows (readLengths cl total n acc)
  | 0, _ => by unfold readLengths; exact throw_grows _
  | n + 1, acc => by
    unfold readLengths
    grow_steps
    all_goals exact readLengths_grows cl total n _

theorem dynamicTables_grows : Grows dynamicTables := by
  unfold dynamicTables
  grow_steps
  all_goals first
    | exact (by rw [Std.Legacy.Range.forIn_eq_forIn_range']; exact forIn_grows _ _ _ fun _ _ => by grow_steps)
    | exact readLengths_grows _ _ _ _

macro_rules | `(tactic| grow_step) => `(tactic| exact dynamicTables_grows)

theorem blocks_grows : ∀ n, Grows (blocks n)
  | 0 => by unfold blocks; exact throw_grows _
  | n + 1 => by
    unfold blocks
    grow_steps
    all_goals first
      | exact codes_grows _ _ _
      | exact blocks_grows n

end Zlib.Window
