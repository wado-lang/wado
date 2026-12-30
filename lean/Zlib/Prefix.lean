import Zlib.Window

/-!
# More input only adds to what a run writes

What the spec's DEFLATE decoder writes from an input, it writes as the start
of what it writes from that input followed by more, however either run ends.
Where the run on less input succeeds, the run on more succeeds the same
(`Extend`). Where it fails, it failed in a state the run on more reaches too,
or for want of input, where the run on more goes on: a run only appends to its
output (`Window.Grows`), so it ends with what the run on less wrote and more.
`inflateRun_prefix` concludes this for a raw stream.
-/

namespace Zlib.Prefix

open Zlib.Fuel (left bitsLeft_run)
open Zlib.Extend (Extends copy stored_eq storedHead storedHead_ext copy_ext)
open Zlib.Window (Grows grows)
open Zlib.Steps (Closed)

/-- What `m` writes on an input, `m'` writes as the start of what it writes on
that input followed by any more. -/
def Prefixes (m m' : Dec α) : Prop :=
  ∀ (input more : ByteArray) (w : Nat) (s : State),
    ∃ x, (Result.state (m' ⟨input ++ more, w⟩ s)).out = (Result.state (m ⟨input, w⟩ s)).out ++ x

theorem Prefixes.bind {m m' : Dec α} {f f' : α → Dec β} (hE : Extends m m') (hP : Prefixes m m')
    (hf : ∀ a, Prefixes (f a) (f' a)) (hg : ∀ a, Grows (f' a)) : Prefixes (m >>= f) (m' >>= f') := by
  intro input more w s
  simp only [Dec.bind_run]
  cases hr : m ⟨input, w⟩ s with
  | ok a t =>
    simp only [hE input more w s a t hr]
    exact hf a input more w t
  | error e t =>
    obtain ⟨x, hx⟩ := hP input more w s
    rw [hr] at hx
    cases hr' : m' ⟨input ++ more, w⟩ s with
    | ok a t' =>
      rw [hr'] at hx
      obtain ⟨y, hy⟩ := hg a ⟨input ++ more, w⟩ t'
      refine ⟨x ++ y, ?_⟩
      simp only [Zlib.Result.state] at hx hy ⊢
      rw [hy, hx, ByteArray.append_assoc]
    | error e' t' => rw [hr'] at hx; exact ⟨x, hx⟩

theorem Prefixes.ite {c : Prop} [Decidable c] {m m' n n' : Dec α} (h1 : Prefixes m m') (h2 : Prefixes n n') :
    Prefixes (if c then m else n) (if c then m' else n') := by
  by_cases hc : c
  · simp only [hc, ↓reduceIte]; exact h1
  · simp only [hc, ↓reduceIte]; exact h2

theorem Prefixes.dite {c : Prop} [Decidable c] {m m' : c → Dec α} {n n' : ¬c → Dec α}
    (h1 : ∀ h, Prefixes (m h) (m' h)) (h2 : ∀ h, Prefixes (n h) (n' h)) :
    Prefixes (dite c m n) (dite c m' n') := by
  by_cases hc : c
  · simp only [hc, ↓reduceDIte]; exact h1 hc
  · simp only [hc, ↓reduceDIte]; exact h2 hc

/-- A loop given one more unit of fuel than there are bits left, which a longer
input only adds to. -/
theorem Prefixes.fueled {g g' : Nat → Dec α} {k k' : α → Dec β}
    (hgE : ∀ n m, n ≤ m → Extends (g n) (g' m)) (hgP : ∀ n m, n ≤ m → Prefixes (g n) (g' m))
    (hk : ∀ a, Prefixes (k a) (k' a)) (hkG : ∀ a, Grows (k' a)) :
    Prefixes (bitsLeft >>= fun x => g (x + 1) >>= k) (bitsLeft >>= fun x => g' (x + 1) >>= k') := by
  intro input more w s
  have hle : left ⟨input, w⟩ s + 1 ≤ left ⟨input ++ more, w⟩ s + 1 := by
    simp only [left, ByteArray.size_append]; omega
  simp only [Dec.bind_run, bitsLeft_run]
  have := (Prefixes.bind (hgE _ _ hle) (hgP _ _ hle) hk hkG) input more w s
  simpa only [Dec.bind_run] using this

/-- `fueled` for `readLengths`, whose fuel is not its last argument. -/
theorem Prefixes.fueled_lengths {cl cl' : Huffman} {t t' : Nat} {acc acc' : Array Nat} {k k' : Array Nat → Dec β}
    (hgE : ∀ n m, n ≤ m → Extends (readLengths cl t n acc) (readLengths cl' t' m acc'))
    (hgP : ∀ n m, n ≤ m → Prefixes (readLengths cl t n acc) (readLengths cl' t' m acc'))
    (hk : ∀ a, Prefixes (k a) (k' a)) (hkG : ∀ a, Grows (k' a)) :
    Prefixes (bitsLeft >>= fun x => readLengths cl t (x + 1) acc >>= k)
      (bitsLeft >>= fun x => readLengths cl' t' (x + 1) acc' >>= k') :=
  Prefixes.fueled (g := fun n => readLengths cl t n acc) (g' := fun n => readLengths cl' t' n acc') hgE hgP hk hkG

/-- A step that reads no input does on any input what it does on another. -/
theorem Prefixes.of_same {m : Dec α} (h : ∀ input input' w s, m ⟨input, w⟩ s = m ⟨input', w⟩ s) :
    Prefixes m m := fun input more w s => ⟨.empty, by rw [h (input ++ more) input, ByteArray.append_empty]⟩

/-! ## Steps -/

theorem pure_pre (a : α) : Prefixes (pure a : Dec α) (pure a) := .of_same fun _ _ _ _ => rfl

theorem throw_pre (err : Error) : Prefixes (throw err : Dec α) (throw err) := .of_same fun _ _ _ _ => rfl

theorem get_pre : Prefixes (get : Dec State) get := .of_same fun _ _ _ _ => rfl

theorem set_pre (t : State) : Prefixes (set t : Dec PUnit) (set t) := .of_same fun _ _ _ _ => rfl

theorem modify_pre (g : State → State) : Prefixes (modify g : Dec Unit) (modify g) := .of_same fun _ _ _ _ => rfl

theorem emit_pre (b : UInt8) : Prefixes (emit b) (emit b) := modify_pre _

/-- Past the input, `bit` fails where it starts; on more, it reads and writes
nothing. -/
theorem bit_pre : Prefixes bit bit := by
  intro input more w s
  refine ⟨.empty, ?_⟩
  simp only [bit, Dec.bind_run, Dec.read_run, Dec.modifyGet_run]
  split <;> split <;> simp [Zlib.Result.state]

theorem bits_pre : ∀ n, Prefixes (bits n) (bits n)
  | 0 => pure_pre 0
  | n + 1 => Prefixes.bind Zlib.Extend.bit_ext bit_pre
      (fun _ => Prefixes.bind (Zlib.Extend.bits_ext n) (bits_pre n) (fun _ => pure_pre _) fun _ => grows.pure _)
      fun _ => grows.bind (grows.bits n) fun _ => grows.pure _

/-- `copyBack` reads the window and the output, and no input. -/
theorem copyBack_pre (dist len : Nat) : Prefixes (copyBack dist len) (copyBack dist len) :=
  .of_same fun _ _ _ _ => by
    unfold copyBack
    simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind, Dec.bind_run,
      Dec.get_run, Dec.read_run]
    split <;> rfl

/-- Closes `Prefixes m m` for a step proved to prefix itself; each such theorem
below adds a rule. -/
syntax "pre_step" : tactic

macro_rules | `(tactic| pre_step) => `(tactic| exact pure_pre _)
macro_rules | `(tactic| pre_step) => `(tactic| exact throw_pre _)
macro_rules | `(tactic| pre_step) => `(tactic| exact get_pre)
macro_rules | `(tactic| pre_step) => `(tactic| exact set_pre _)
macro_rules | `(tactic| pre_step) => `(tactic| exact modify_pre _)
macro_rules | `(tactic| pre_step) => `(tactic| exact emit_pre _)
macro_rules | `(tactic| pre_step) => `(tactic| exact bit_pre)
macro_rules | `(tactic| pre_step) => `(tactic| exact bits_pre _)
macro_rules | `(tactic| pre_step) => `(tactic| exact copyBack_pre _ _)

/-- Proves a `Prefixes` goal by walking the binds and branches the two actions
share, proving what each bind asks: that its first step extends, and that what
follows it grows. -/
macro "pre_steps" : tactic => `(tactic| repeat' first
  | with_reducible pre_step
  | with_reducible refine Prefixes.fueled (fun _ _ _ => ?_) (fun _ _ _ => ?_) (fun _ => ?_) fun _ => ?_
  | with_reducible refine Prefixes.fueled_lengths (fun _ _ _ => ?_) (fun _ _ _ => ?_) (fun _ => ?_) fun _ => ?_
  | with_reducible refine Extends.fueled (fun _ _ _ => ?_) fun _ => ?_
  | with_reducible refine Extends.fueled_lengths (fun _ _ _ => ?_) fun _ => ?_
  | with_reducible refine Prefixes.bind ?_ ?_ (fun _ => ?_) fun _ => ?_
  | with_reducible refine Prefixes.ite ?_ ?_
  | with_reducible refine Prefixes.dite (fun _ => ?_) fun _ => ?_
  | with_reducible ext_step
  | with_reducible refine Extends.bind ?_ fun _ => ?_
  | with_reducible refine Extends.ite ?_ ?_
  | with_reducible refine Extends.dite (fun _ => ?_) fun _ => ?_
  | with_reducible exact grows.pure _
  | with_reducible exact grows.throw _
  | with_reducible exact grows.bitsLeft
  | with_reducible exact grows.bit
  | with_reducible exact grows.emit _
  | with_reducible exact grows.copyBack _ _
  | with_reducible exact grows.bits _
  | with_reducible exact grows.decode _
  | with_reducible exact grows.value _
  | with_reducible exact grows.check _ _
  | with_reducible exact grows.stored
  | with_reducible exact grows.dynamicTables
  | with_reducible exact grows.codes _ _ _
  | with_reducible exact grows.readLengths _ _ _ _
  | with_reducible exact grows.blocks _
  | with_reducible refine grows.bind ?_ fun _ => ?_
  | with_reducible refine Closed.ite (P := Grows) ?_ ?_
  | with_reducible refine Closed.dite (P := Grows) (fun _ => ?_) fun _ => ?_
  | split
  | dsimp only)

theorem go_pre (h : Huffman) (len code first index : Nat) :
    Prefixes (Huffman.decode.go h len code first index) (Huffman.decode.go h len code first index) := by
  induction hk : maxBits + 1 - len generalizing len code first index with
  | zero =>
    rw [Huffman.decode.go]
    simp only [show ¬ len ≤ maxBits by omega, ↓reduceIte]
    exact throw_pre _
  | succ k ih =>
    rw [Huffman.decode.go]
    simp only [show len ≤ maxBits by omega, ↓reduceIte]
    pre_steps
    all_goals first
      | exact ih _ _ _ _ (by omega)
      | exact Zlib.Extend.go_ext _ _ _ _ _
      | exact grows.go _ _ _ _ _

theorem decode_pre (h : Huffman) : Prefixes h.decode h.decode := go_pre h 1 0 0 0

macro_rules | `(tactic| pre_step) => `(tactic| exact decode_pre _)

theorem value_pre (r : Row) : Prefixes r.value r.value := by unfold Row.value; pre_steps

macro_rules | `(tactic| pre_step) => `(tactic| exact value_pre _)

theorem check_pre (h : Huffman) (b : Bool) : Prefixes (h.check b) (h.check b) := by
  unfold Huffman.check; pre_steps

macro_rules | `(tactic| pre_step) => `(tactic| exact check_pre _ _)

theorem forIn_pre (l : List Nat) (init : β) (f : Nat → β → Dec (ForInStep β))
    (hE : ∀ a b, Extends (f a b) (f a b)) (hP : ∀ a b, Prefixes (f a b) (f a b)) (hG : ∀ a b, Grows (f a b)) :
    Prefixes (forIn l init f) (forIn l init f) := by
  induction l generalizing init with
  | nil => exact pure_pre init
  | cons a as ih =>
    rw [List.forIn_cons]
    refine Prefixes.bind (hE a init) (hP a init) (fun r => ?_) fun r => ?_
    · split
      · exact pure_pre _
      · exact ih _
    · split
      · exact grows.pure _
      · exact grows.forIn _ _ _ hG

theorem range_pre (r : Std.Legacy.Range) (init : β) (f : Nat → β → Dec (ForInStep β))
    (hE : ∀ a b, Extends (f a b) (f a b)) (hP : ∀ a b, Prefixes (f a b) (f a b)) (hG : ∀ a b, Grows (f a b)) :
    Prefixes (forIn r init f) (forIn r init f) := by
  rw [Std.Legacy.Range.forIn_eq_forIn_range']
  exact forIn_pre _ init f hE hP hG

/-- Past the input, a stored block's bytes stop where the input does; on more,
the same bytes come first. -/
theorem copy_pre (len : Nat) : Prefixes (copy len) (copy len) := by
  intro input more w s
  unfold copy
  simp only [Dec.bind_run, Dec.read_run, Dec.get_run]
  by_cases hl : s.pos / 8 + len > input.size
  · have hpast : ∀ E, input.size ≤ E →
        ∃ y, (input ++ more).extract (s.pos / 8) E = input.extract (s.pos / 8) input.size ++ y :=
      fun E hE => ⟨more.extract (s.pos / 8 - input.size) (E - input.size), by
        rw [ByteArray.extract_append]
        congr 1
        ext1
        simp only [ByteArray.data_extract]
        exact Array.extract_eq_extract_right.mpr (by
          change min (E - s.pos / 8) (input.size - s.pos / 8) =
            min (input.size - s.pos / 8) (input.size - s.pos / 8)
          omega)⟩
    simp only [hl, ↓reduceIte, Dec.bind_run, Dec.set_run, Dec.throw_run, Result.state]
    by_cases hl' : s.pos / 8 + len > (input ++ more).size
    · obtain ⟨y, hy⟩ := hpast (input ++ more).size (by rw [ByteArray.size_append]; omega)
      exact ⟨y, by
        simp only [hl', ↓reduceIte, Dec.bind_run, Dec.set_run, Dec.throw_run, hy, ByteArray.append_assoc]⟩
    · obtain ⟨y, hy⟩ := hpast (s.pos / 8 + len) (by omega)
      exact ⟨y, by simp only [hl', ↓reduceIte, Dec.set_run, hy, ByteArray.append_assoc]⟩
  · have hl' : ¬ s.pos / 8 + len > (input ++ more).size := by rw [ByteArray.size_append]; omega
    have hx : (input ++ more).extract (s.pos / 8) (s.pos / 8 + len) = input.extract (s.pos / 8) (s.pos / 8 + len) := by
      rw [ByteArray.extract_append, show s.pos / 8 + len - input.size = 0 by omega,
        show s.pos / 8 - input.size = 0 by omega]
      simp
    refine ⟨.empty, ?_⟩
    simp only [hl, hl', hx, ↓reduceIte, Dec.set_run, Result.state, ByteArray.append_empty]

theorem stored_pre : Prefixes stored stored := by
  rw [stored_eq]
  refine Prefixes.bind storedHead_ext ?_ copy_pre fun _ => grows.copy _
  unfold storedHead; pre_steps

macro_rules | `(tactic| pre_step) => `(tactic| exact stored_pre)

/-! ## The loops

A loop given less fuel stops where it runs out; what it wrote, the loop given
more goes on from. -/

/-- A loop out of fuel stops where it starts, so what it wrote is nothing. -/
theorem out_of_fuel {m' : Dec α} (hg : Grows m') : Prefixes (throw .outOfFuel : Dec α) m' :=
  fun input more w s => hg ⟨input ++ more, w⟩ s

theorem codes_pre (lit dist : Huffman) : ∀ n m, n ≤ m → Prefixes (codes lit dist n) (codes lit dist m)
  | 0, m, _ => by rw [codes]; exact out_of_fuel (grows.codes _ _ _)
  | n + 1, m, hm => by
    obtain ⟨m, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold codes
    pre_steps
    all_goals exact codes_pre lit dist n m (by omega)

theorem readLengths_pre (cl : Huffman) (total : Nat) :
    ∀ n m acc, n ≤ m → Prefixes (readLengths cl total n acc) (readLengths cl total m acc)
  | 0, m, _, _ => by rw [readLengths]; exact out_of_fuel (grows.readLengths _ _ _ _)
  | n + 1, m, acc, hm => by
    obtain ⟨m, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold readLengths
    pre_steps
    all_goals exact readLengths_pre cl total n m _ (by omega)

theorem dynamicTables_pre : Prefixes dynamicTables dynamicTables := by
  unfold dynamicTables
  pre_steps
  all_goals first
    | exact Zlib.Extend.readLengths_ext _ _ _ _ _ (by omega)
    | exact readLengths_pre _ _ _ _ _ (by omega)
    | exact range_pre _ _ _ (fun _ _ => by ext_steps) (fun _ _ => by pre_steps) fun _ _ => by pre_steps
    | exact Zlib.Extend.range_ext _ _ _ fun _ _ => by ext_steps
    | exact grows.range _ _ _ fun _ _ => by pre_steps

macro_rules | `(tactic| pre_step) => `(tactic| exact dynamicTables_pre)

theorem blocks_pre : ∀ n m, n ≤ m → Prefixes (blocks n) (blocks m)
  | 0, m, _ => by rw [blocks]; exact out_of_fuel (grows.blocks _)
  | n + 1, m, hm => by
    obtain ⟨m, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold blocks
    pre_steps
    all_goals first
      | exact Zlib.Extend.codes_ext _ _ _ _ (by omega)
      | exact codes_pre _ _ _ _ (by omega)
      | exact Zlib.Extend.blocks_ext n m (by omega)
      | exact blocks_pre n m (by omega)

theorem rest_pre : Prefixes Zlib.Resume.rest Zlib.Resume.rest := by
  unfold Zlib.Resume.rest
  simpa only [bind_pure] using
    Prefixes.fueled (k := pure) (k' := pure) (Zlib.Extend.blocks_ext) blocks_pre pure_pre fun _ => grows.pure _

theorem codesRest_pre (lit dist : Huffman) :
    Prefixes (Zlib.Resume.codesRest lit dist) (Zlib.Resume.codesRest lit dist) := by
  unfold Zlib.Resume.codesRest
  simpa only [bind_pure] using
    Prefixes.fueled (k := pure) (k' := pure) (Zlib.Extend.codes_ext lit dist) (codes_pre lit dist) pure_pre
      fun _ => grows.pure _

/-- What a raw stream writes from `input`, it writes as the start of what it
writes from `input` followed by any more, however either run ends. -/
theorem inflateRun_prefix (input more : ByteArray) (start window : Nat) :
    ∃ x, (Result.state (inflateRun (input ++ more) start window)).out =
      (Result.state (inflateRun input start window)).out ++ x :=
  blocks_pre _ _ (by simp only [ByteArray.size_append]; omega) input more window _

end Zlib.Prefix
