import Zlib.Fuel

/-!
# A raw stream ends where it ends, whatever follows it

What the spec's DEFLATE decoder decodes from an input, it decodes the same
from that input followed by more, and where it fails for a reason other than
running out of input, it fails the same there. Each step reads only the bits it
decodes, and a loop's fuel, which grows with the input, never changes what a
loop that does not run out of it returns. `inflateRun_extends` concludes this
for a raw stream, and `inflateRun_append` for one that ends within an input: it
ends there, with the same output, whatever follows it. `decompress` is another matter: it refuses bytes past the stream
(`trailingData`).
-/

namespace Zlib.Extend

open Zlib.Fuel (left bitsLeft_run)

/-- A result more input cannot change: a success, or a failure for a reason
other than running out of input or of fuel. -/
def Settled : Result α → Prop
  | .ok _ _ => True
  | .error e _ => e ≠ .truncated ∧ e ≠ .outOfFuel

/-- Wherever `m` ends settled on an input, `m'` ends the same on that input
followed by any more. -/
def Extends (m m' : Dec α) : Prop :=
  ∀ (input more : ByteArray) (w : Nat) (s : State), Settled (m ⟨input, w⟩ s) →
    m' ⟨input ++ more, w⟩ s = m ⟨input, w⟩ s

theorem Extends.ok {m m' : Dec α} (h : Extends m m') {input more : ByteArray} {w : Nat} {s s' : State} {a : α}
    (hr : m ⟨input, w⟩ s = .ok a s') : m' ⟨input ++ more, w⟩ s = .ok a s' := by
  rw [h input more w s (by rw [hr]; trivial), hr]

/-- A step that reads no input extends itself. -/
theorem Extends.of_same {m : Dec α} (h : ∀ input input' w s, m ⟨input, w⟩ s = m ⟨input', w⟩ s) : Extends m m :=
  fun _ _ w s _ => h _ _ w s

theorem Extends.bind {m m' : Dec α} {f f' : α → Dec β} (hm : Extends m m')
    (hf : ∀ a, Extends (f a) (f' a)) : Extends (m >>= f) (m' >>= f') := by
  intro input more w s h
  simp only [Dec.bind_run] at h ⊢
  cases hr : m ⟨input, w⟩ s with
  | ok a t =>
    rw [hr] at h
    simp only [hm.ok hr]
    exact hf a input more w t h
  | error e t =>
    rw [hr] at h
    simp only [hm input more w s (by rw [hr]; exact h), hr]

theorem Extends.ite {c : Prop} [Decidable c] {m m' n n' : Dec α} (h1 : Extends m m') (h2 : Extends n n') :
    Extends (if c then m else n) (if c then m' else n') := by
  by_cases hc : c
  · simp only [hc, ↓reduceIte]; exact h1
  · simp only [hc, ↓reduceIte]; exact h2

theorem Extends.dite {c : Prop} [Decidable c] {m m' : c → Dec α} {n n' : ¬c → Dec α}
    (h1 : ∀ h, Extends (m h) (m' h)) (h2 : ∀ h, Extends (n h) (n' h)) :
    Extends (dite c m n) (dite c m' n') := by
  by_cases hc : c
  · simp only [hc, ↓reduceDIte]; exact h1 hc
  · simp only [hc, ↓reduceDIte]; exact h2 hc

/-- A loop given one more unit of fuel than there are bits left, which a longer
input only adds to. -/
theorem Extends.fueled {g g' : Nat → Dec α} {k k' : α → Dec β}
    (hg : ∀ n m, n ≤ m → Extends (g n) (g' m)) (hk : ∀ a, Extends (k a) (k' a)) :
    Extends (bitsLeft >>= fun x => g (x + 1) >>= k) (bitsLeft >>= fun x => g' (x + 1) >>= k') := by
  intro input more w s h
  rw [Dec.bind_run, bitsLeft_run] at h ⊢
  exact (Extends.bind (hg _ _ (by simp only [left, ByteArray.size_append]; omega)) hk) input more w s h

/-- `fueled` for `readLengths`, whose fuel is not its last argument. -/
theorem Extends.fueled_lengths {cl cl' : Huffman} {t t' : Nat} {acc acc' : Array Nat} {k k' : Array Nat → Dec β}
    (hg : ∀ n m, n ≤ m → Extends (readLengths cl t n acc) (readLengths cl' t' m acc'))
    (hk : ∀ a, Extends (k a) (k' a)) :
    Extends (bitsLeft >>= fun x => readLengths cl t (x + 1) acc >>= k)
      (bitsLeft >>= fun x => readLengths cl' t' (x + 1) acc' >>= k') :=
  Extends.fueled (g := fun n => readLengths cl t n acc) (g' := fun n => readLengths cl' t' n acc') hg hk

/-! ## Steps that read no input -/

theorem pure_ext (a : α) : Extends (pure a : Dec α) (pure a) := .of_same fun _ _ _ _ => rfl

theorem throw_ext (err : Error) : Extends (throw err : Dec α) (throw err) := .of_same fun _ _ _ _ => rfl

/-- What follows a failure never runs, whatever it reads. -/
theorem throw_bind_ext (err : Error) (f f' : α → Dec β) :
    Extends (throw err >>= f) (throw err >>= f') := fun _ _ _ _ _ => by
  simp only [Dec.bind_run, Dec.throw_run]

theorem get_ext : Extends (get : Dec State) get := .of_same fun _ _ _ _ => rfl

theorem set_ext (t : State) : Extends (set t : Dec PUnit) (set t) := .of_same fun _ _ _ _ => rfl

theorem modify_ext (g : State → State) : Extends (modify g : Dec Unit) (modify g) := .of_same fun _ _ _ _ => rfl

theorem emit_ext (b : UInt8) : Extends (emit b) (emit b) := modify_ext _

/-! ## Reading the input -/

theorem bit_ext : Extends bit bit := by
  intro input more w s h
  simp only [bit, Dec.bind_run, Dec.read_run, Dec.modifyGet_run] at h ⊢
  by_cases hi : s.pos / 8 < input.size
  · have hi' : s.pos / 8 < (input ++ more).size := by rw [ByteArray.size_append]; omega
    simp only [hi, hi', ↓reduceDIte, ByteArray.getElem_append_left hi]
    rfl
  · simp [hi, Settled] at h

theorem bits_ext : ∀ n, Extends (bits n) (bits n)
  | 0 => pure_ext 0
  | n + 1 => bit_ext.bind fun _ => (bits_ext n).bind fun _ => pure_ext _

/-- Closes `Extends m m` for a step proved to extend itself; each such theorem
below adds a rule. -/
syntax "ext_step" : tactic

macro_rules | `(tactic| ext_step) => `(tactic| exact pure_ext _)
macro_rules | `(tactic| ext_step) => `(tactic| exact throw_ext _)
macro_rules | `(tactic| ext_step) => `(tactic| exact get_ext)
macro_rules | `(tactic| ext_step) => `(tactic| exact set_ext _)
macro_rules | `(tactic| ext_step) => `(tactic| exact modify_ext _)
macro_rules | `(tactic| ext_step) => `(tactic| exact emit_ext _)
macro_rules | `(tactic| ext_step) => `(tactic| exact bit_ext)
macro_rules | `(tactic| ext_step) => `(tactic| exact bits_ext _)

/-- Proves an `Extends` goal by walking the binds and branches the two actions
share down to steps proved to extend. -/
macro "ext_steps" : tactic => `(tactic| repeat' first
  | with_reducible ext_step
  | with_reducible refine Extends.fueled (fun _ _ _ => ?_) fun _ => ?_
  | with_reducible refine Extends.fueled_lengths (fun _ _ _ => ?_) fun _ => ?_
  | with_reducible refine Extends.bind ?_ fun _ => ?_
  | with_reducible refine Extends.ite ?_ ?_
  | with_reducible refine Extends.dite (fun _ => ?_) fun _ => ?_
  | split
  | dsimp only)

theorem go_ext (h : Huffman) (len code first index : Nat) :
    Extends (Huffman.decode.go h len code first index) (Huffman.decode.go h len code first index) := by
  induction hk : maxBits + 1 - len generalizing len code first index with
  | zero =>
    rw [Huffman.decode.go]
    simp only [show ¬ len ≤ maxBits by omega, ↓reduceIte]
    exact throw_ext _
  | succ k ih =>
    rw [Huffman.decode.go]
    simp only [show len ≤ maxBits by omega, ↓reduceIte]
    refine bit_ext.bind fun _ => ?_
    ext_steps
    exact ih _ _ _ _ (by omega)

theorem decode_ext (h : Huffman) : Extends h.decode h.decode := go_ext h 1 0 0 0

macro_rules | `(tactic| ext_step) => `(tactic| exact decode_ext _)

theorem value_ext (r : Row) : Extends r.value r.value := by unfold Row.value; ext_steps

macro_rules | `(tactic| ext_step) => `(tactic| exact value_ext _)

theorem check_ext (h : Huffman) (b : Bool) : Extends (h.check b) (h.check b) := by
  unfold Huffman.check; ext_steps

macro_rules | `(tactic| ext_step) => `(tactic| exact check_ext _ _)

/-- `copyBack` reads the window and the output, and no input. -/
theorem copyBack_ext (dist len : Nat) : Extends (copyBack dist len) (copyBack dist len) :=
  .of_same fun _ _ _ _ => by
    unfold copyBack
    simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind, Dec.bind_run,
      Dec.get_run, Dec.read_run]
    split <;> rfl

macro_rules | `(tactic| ext_step) => `(tactic| exact copyBack_ext _ _)

theorem forIn_ext (l : List Nat) (init : β) (f : Nat → β → Dec (ForInStep β)) (hf : ∀ a b, Extends (f a b) (f a b)) :
    Extends (forIn l init f) (forIn l init f) := by
  induction l generalizing init with
  | nil => exact pure_ext init
  | cons a as ih =>
    rw [List.forIn_cons]
    refine (hf a init).bind fun r => ?_
    split
    · exact pure_ext _
    · exact ih _

theorem range_ext (r : Std.Legacy.Range) (init : β) (f : Nat → β → Dec (ForInStep β))
    (hf : ∀ a b, Extends (f a b) (f a b)) : Extends (forIn r init f) (forIn r init f) := by
  rw [Std.Legacy.Range.forIn_eq_forIn_range']
  exact forIn_ext _ init f hf

/-- A stored block's header past the byte boundary: its `LEN`. -/
def storedHead : Dec Nat := do
  modify fun s => { s with pos := (s.pos + 7) / 8 * 8 }
  let len ← bits 16
  let nlen ← bits 16
  if nlen != len ^^^ 0xFFFF then throw .storedLengthMismatch
  return len

/-- `len` bytes of a stored block, from a byte boundary. -/
def copy (len : Nat) : Dec Unit := do
  let input := (← read).input
  let s ← get
  let start := s.pos / 8
  if start + len > input.size then
    set { s with pos := input.size * 8, out := s.out ++ input.extract start input.size }
    throw .truncated
  set { s with pos := s.pos + len * 8, out := s.out ++ input.extract start (start + len) }

theorem stored_eq : stored = storedHead >>= copy := by
  simp only [stored, storedHead, bind_assoc]
  congr 1; funext _; congr 1; funext len; congr 1; funext nlen
  split
  · rfl
  · rw [pure_bind]; rfl

theorem storedHead_ext : Extends storedHead storedHead := by
  unfold storedHead; ext_steps

/-- Bytes the input holds, which the input followed by more holds at the same
place. -/
theorem copy_ext (len : Nat) : Extends (copy len) (copy len) := by
  intro input more w s h
  unfold copy at h ⊢
  simp only [Dec.bind_run, Dec.read_run, Dec.get_run] at h ⊢
  by_cases hl : s.pos / 8 + len > input.size
  · simp [hl, Settled] at h
  · have hl' : ¬ s.pos / 8 + len > (input ++ more).size := by rw [ByteArray.size_append]; omega
    have hx : (input ++ more).extract (s.pos / 8) (s.pos / 8 + len) = input.extract (s.pos / 8) (s.pos / 8 + len) := by
      rw [ByteArray.extract_append, show s.pos / 8 + len - input.size = 0 by omega,
        show s.pos / 8 - input.size = 0 by omega]
      simp
    simp only [hl, hl', hx, ↓reduceIte]
    rfl

theorem copy_safe (len : Nat) : Zlib.Fuel.Safe (copy len) := by
  rintro ⟨input, w⟩ ⟨pos, out⟩
  by_cases hc : input.size < pos / 8 + len <;>
    simp [Zlib.Fuel.SafeAt, copy, Dec.bind_run, Dec.read_run, Dec.get_run, Dec.set_run, Dec.throw_run,
      ByteArray.size_append, hc] <;> omega

theorem stored_ext : Extends stored stored := by
  rw [stored_eq]; exact storedHead_ext.bind copy_ext

macro_rules | `(tactic| ext_step) => `(tactic| exact stored_ext)

/-! ## The loops -/

theorem codes_ext (lit dist : Huffman) : ∀ n m, n ≤ m → Extends (codes lit dist n) (codes lit dist m)
  | 0, _, _ => fun _ _ _ _ h => by simp [codes, Settled] at h
  | n + 1, m, hm => by
    obtain ⟨m, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold codes
    ext_steps
    all_goals exact codes_ext lit dist n m (by omega)

theorem readLengths_ext (cl : Huffman) (total : Nat) :
    ∀ n m acc, n ≤ m → Extends (readLengths cl total n acc) (readLengths cl total m acc)
  | 0, _, _, _ => fun _ _ _ _ h => by simp [readLengths, Settled] at h
  | n + 1, m, acc, hm => by
    obtain ⟨m, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold readLengths
    ext_steps
    all_goals exact readLengths_ext cl total n m _ (by omega)

theorem dynamicTables_ext : Extends dynamicTables dynamicTables := by
  unfold dynamicTables
  ext_steps
  all_goals first
    | exact range_ext _ _ _ fun _ _ => by ext_steps
    | exact readLengths_ext _ _ _ _ _ (by omega)

macro_rules | `(tactic| ext_step) => `(tactic| exact dynamicTables_ext)

theorem blocks_ext : ∀ n m, n ≤ m → Extends (blocks n) (blocks m)
  | 0, _, _ => fun _ _ _ _ h => by simp [blocks, Settled] at h
  | n + 1, m, hm => by
    obtain ⟨m, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold blocks
    ext_steps
    all_goals first
      | exact codes_ext _ _ _ _ (by omega)
      | exact blocks_ext n m (by omega)

/-- A raw stream that ends settled within `input` ends the same within `input`
followed by any more. -/
theorem inflateRun_extends (input more : ByteArray) (start window : Nat) (h : Settled (inflateRun input start window)) :
    inflateRun (input ++ more) start window = inflateRun input start window :=
  blocks_ext _ _ (by simp only [ByteArray.size_append]; omega) input more window _ h

/-- A raw stream that ends within `input` ends at the same bit, with the same
output, within `input` followed by any more. -/
theorem inflateRun_append (input more : ByteArray) (start window : Nat) (s : State)
    (h : inflateRun input start window = .ok () s) : inflateRun (input ++ more) start window = .ok () s := by
  rw [inflateRun_extends input more start window (by rw [h]; trivial), h]

end Zlib.Extend
