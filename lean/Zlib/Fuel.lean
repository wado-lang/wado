import Zlib.Container
import Zlib.Canonical

/-!
# The decoder's fuel never runs out

Each loop of the spec decoder takes fuel so that it is a structural recursion.
This file proves the fuel is never what ends a loop, so the decoder means what
the RFCs say rather than what its fuel allows.

`codes`, `readLengths` and `blocks` get at least one more unit of fuel than
there are bits left, and each pass reads a bit before it recurses, so fewer
bits are left than fuel at every pass. `decode_nofuel` and `decompress_nofuel`
conclude that no input makes them fail with `outOfFuel`. The loops over a
zero-terminated gzip field and over gzip members end on running out of fuel
with an error other than `outOfFuel`, or with none. `skip_fuel` and
`members_fuel` prove more fuel than bytes left changes nothing, and
`skip_enough` and `members_enough` that the fuel the decoder passes is that
much, so the fuel is never what ends them.
-/

namespace Zlib.Fuel

/-- Bits of input after the position: what a loop's fuel must exceed. -/
def left (e : Env) (s : State) : Nat := e.input.size * 8 - s.pos

/-- Run from `s`, `m` fails for a reason other than fuel, or succeeds no
earlier in the input and with no less output. -/
def SafeAt (m : Dec α) (e : Env) (s : State) : Prop :=
  m e s ≠ .error .outOfFuel ∧ ∀ a s', m e s = .ok (a, s') → s.pos ≤ s'.pos ∧ s.out.size ≤ s'.out.size

def Safe (m : Dec α) : Prop := ∀ e s, SafeAt m e s

/-- Safe, and a success reads at least one bit of the input. -/
def Eats (m : Dec α) : Prop :=
  ∀ e s, m e s ≠ .error .outOfFuel ∧ ∀ a s', m e s = .ok (a, s') →
    s.pos ≤ s'.pos ∧ s.out.size ≤ s'.out.size ∧ left e s' < left e s

/-- Safe from every state with fewer than `n` bits left: what a loop given `n`
units of fuel is. -/
def Within (n : Nat) (m : Dec α) : Prop := ∀ e s, left e s < n → SafeAt m e s

theorem bind_run (m : Dec α) (f : α → Dec β) (e : Env) (s : State) :
    (m >>= f) e s = match m e s with
      | .ok (a, s') => f a e s'
      | .error err => .error err := by
  simp only [bind, ReaderT.bind, StateT.bind, Except.bind]
  cases m e s <;> rfl

theorem SafeAt.bind {m : Dec α} {f : α → Dec β} {e s} (hm : SafeAt m e s)
    (hf : ∀ a s', m e s = .ok (a, s') → SafeAt (f a) e s') : SafeAt (m >>= f) e s := by
  rw [SafeAt, bind_run]
  rcases hr : m e s with err | ⟨a, s'⟩
  · have := hm.1; rw [hr] at this; exact ⟨by simpa using this, by simp⟩
  · obtain ⟨g1, g2⟩ := hf a s' hr
    exact ⟨g1, fun b s'' h => ⟨Nat.le_trans (hm.2 a s' hr).1 (g2 b s'' h).1,
      Nat.le_trans (hm.2 a s' hr).2 (g2 b s'' h).2⟩⟩

theorem Safe.bind {m : Dec α} {f : α → Dec β} (hm : Safe m) (hf : ∀ a, Safe (f a)) : Safe (m >>= f) :=
  fun e s => (hm e s).bind fun a s' _ => hf a e s'

theorem Safe.at {m : Dec α} (h : Safe m) {e s} : SafeAt m e s := h e s

theorem Safe.within {m : Dec α} (h : Safe m) (n : Nat) : Within n m := fun e s _ => h e s

theorem Eats.safe {m : Dec α} (h : Eats m) : Safe m :=
  fun e s => ⟨(h e s).1, fun a s' hr => ⟨((h e s).2 a s' hr).1, ((h e s).2 a s' hr).2.1⟩⟩

theorem left_le {e : Env} {s s' : State} (h : s.pos ≤ s'.pos) : left e s' ≤ left e s := by
  unfold left; omega

theorem Safe.of_within {m : Dec α} (h : ∀ n, Within n m) : Safe m :=
  fun e s => h (left e s + 1) e s (Nat.lt_succ_self _)

theorem Within.bind {m : Dec α} {f : α → Dec β} (hm : Within n m) (hf : ∀ a, Within n (f a)) :
    Within n (m >>= f) :=
  fun e s hs => (hm e s hs).bind fun a s' hr =>
    hf a e s' (Nat.lt_of_le_of_lt (left_le ((hm e s hs).2 a s' hr).1) hs)

theorem Within.bind_eats {m : Dec α} {f : α → Dec β} (hm : Eats m) (hf : ∀ a, Within n (f a)) :
    Within (n + 1) (m >>= f) :=
  fun e s hs => (hm.safe e s).bind fun a s' hr => hf a e s' (by have := ((hm e s).2 a s' hr).2.2; omega)

theorem Eats.bind {m : Dec α} {f : α → Dec β} (hm : Eats m) (hf : ∀ a, Safe (f a)) : Eats (m >>= f) := by
  intro e s
  have h := (hm.safe.bind hf) e s
  refine ⟨h.1, fun b s'' hr => ⟨(h.2 b s'' hr).1, (h.2 b s'' hr).2, ?_⟩⟩
  rw [bind_run] at hr
  rcases hm' : m e s with err | ⟨a, s'⟩ <;> rw [hm'] at hr
  · cases hr
  · exact Nat.lt_of_le_of_lt (left_le ((hf a e s').2 b s'' hr).1) ((hm e s).2 a s' hm').2.2

/-! ## The primitive steps -/

theorem pure_safe (a : α) : Safe (pure a : Dec α) := by
  intro e s; simp [SafeAt, pure, ReaderT.pure, StateT.pure, Except.pure]

theorem throw_run (err : Error) (e : Env) (s : State) : (throw err : Dec α) e s = .error err := by
  simp [throw, throwThe, MonadExceptOf.throw, liftM, monadLift, MonadLift.monadLift, StateT.lift, bind,
    Except.bind]

theorem throw_eats (err : Error) (h : err ≠ .outOfFuel) : Eats (throw err : Dec α) := by
  intro e s; simp [throw_run, h]

theorem throw_safe (err : Error) (h : err ≠ .outOfFuel) : Safe (throw err : Dec α) :=
  (throw_eats err h).safe

theorem read_run (e : Env) (s : State) : (read : Dec Env) e s = .ok (e, s) := by
  simp [read, MonadReader.read, MonadReaderOf.read, readThe, ReaderT.read, pure, StateT.pure, Except.pure]

theorem get_run (e : Env) (s : State) : (get : Dec State) e s = .ok (s, s) := by
  simp [get, MonadState.get, MonadStateOf.get, getThe, StateT.get, liftM, monadLift, MonadLift.monadLift,
    pure, Except.pure]

theorem read_bindAt {f : Env → Dec β} {e s} (h : SafeAt (f e) e s) : SafeAt (read >>= f) e s := by
  rw [SafeAt, bind_run, read_run]; exact h

theorem throw_bindAt (err : Error) (h : err ≠ .outOfFuel) {f : α → Dec β} {e s} :
    SafeAt (throw err >>= f) e s :=
  (throw_safe err h e s).bind fun _ _ hr => by rw [throw_run] at hr; cases hr

theorem read_safe : Safe (read : Dec Env) := by
  intro e s; simp [SafeAt, read_run]

/-- What `get` hands on is the state the rest of the action starts from. -/
theorem get_bind {f : State → Dec β} (h : ∀ e s, left e s < n → SafeAt (f s) e s) : Within n (get >>= f) := by
  intro e s hs; rw [SafeAt, bind_run, get_run]; exact h e s hs

theorem modify_safe (g : State → State) (h : ∀ s, s.pos ≤ (g s).pos ∧ s.out.size ≤ (g s).out.size) :
    Safe (modify g : Dec Unit) := by
  intro e s
  simp [SafeAt, modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, MonadState.modifyGet,
    monadLift, MonadLift.monadLift, pure, Except.pure, h]

theorem set_run (t : State) (e : Env) (s : State) : (set t : Dec PUnit) e s = .ok (⟨⟩, t) := by
  simp [set, MonadStateOf.set, StateT.set, liftM, monadLift, MonadLift.monadLift, pure, Except.pure]

theorem set_safeAt {t : State} {e s} (h : s.pos ≤ t.pos ∧ s.out.size ≤ t.out.size) :
    SafeAt (set t : Dec PUnit) e s := by
  simp [SafeAt, set_run, h]

theorem set_bindAt {t : State} {f : PUnit → Dec β} {e s} (h : s.pos ≤ t.pos ∧ s.out.size ≤ t.out.size)
    (hf : SafeAt (f ⟨⟩) e t) :
    SafeAt (set t >>= f) e s :=
  (set_safeAt h).bind fun a s' hr => by
    rw [set_run] at hr; cases hr; exact hf

theorem bit_eats : Eats bit := by
  rintro ⟨input, w⟩ s
  by_cases h : s.pos / 8 < input.size
  · rw [Canonical.bit_run input s h]
    refine ⟨by simp, fun a s' hr => ?_⟩
    simp only [Except.ok.injEq, Prod.mk.injEq] at hr
    rw [← hr.2]; unfold left; dsimp only; exact ⟨by omega, Nat.le_refl _, by omega⟩
  · rw [Canonical.bit_trunc input s h]
    exact ⟨by simp, by simp⟩

theorem forIn_safe (l : List Nat) (init : β) (f : Nat → β → Dec (ForInStep β)) (hf : ∀ a b, Safe (f a b)) :
    Safe (forIn l init f) := by
  induction l generalizing init with
  | nil => exact pure_safe init
  | cons a as ih =>
    rw [List.forIn_cons]
    refine (hf a init).bind fun r => ?_
    split
    · exact pure_safe _
    · exact ih _

theorem range_safe (r : Std.Legacy.Range) (init : β) (f : Nat → β → Dec (ForInStep β)) (hf : ∀ a b, Safe (f a b)) :
    Safe (forIn r init f) := by
  rw [Std.Legacy.Range.forIn_eq_forIn_range']
  exact forIn_safe _ init f hf

/-! ## The decoder's steps -/

theorem bits_safe : ∀ n, Safe (bits n)
  | 0 => pure_safe 0
  | n + 1 => (bit_eats.bind fun _ => (bits_safe n).bind fun _ => pure_safe _).safe

theorem go_eats (h : Huffman) (len code first index : Nat) : Eats (Huffman.decode.go h len code first index) := by
  induction hk : maxBits + 1 - len generalizing len code first index with
  | zero =>
    rw [Huffman.decode.go]
    simp only [show ¬ len ≤ maxBits by omega, ↓reduceIte]
    exact throw_eats _ (by decide)
  | succ k ih =>
    rw [Huffman.decode.go]
    simp only [show len ≤ maxBits by omega, ↓reduceIte]
    refine bit_eats.bind fun b => ?_
    split
    · exact pure_safe _
    · exact (ih _ _ _ _ (by omega)).safe

theorem decode_eats (h : Huffman) : Eats h.decode := go_eats h 1 0 0 0

theorem emit_safe (b : UInt8) : Safe (emit b) := modify_safe _ fun _ => ⟨Nat.le_refl _, by simp⟩

/-- A loop given one more unit of fuel than there are bits left. -/
theorem fueled {g : Nat → Dec α} {k : α → Dec β} (hg : ∀ x, Within (x + 1) (g x)) (hk : ∀ a, Within n (k a)) :
    Within n (bitsLeft >>= fun x => g x >>= k) := by
  intro e s hs
  have : bitsLeft e s = .ok (left e s, s) := by
    simp only [bitsLeft, bind_run, read_run, get_run]; rfl
  rw [SafeAt, bind_run, this]
  exact (hg _ e s (Nat.lt_succ_self _)).bind fun a s' hr =>
    hk a e s' (Nat.lt_of_le_of_lt (left_le ((hg _ e s (Nat.lt_succ_self _)).2 a s' hr).1) hs)

/-- Closes `Safe m` for a step proved safe; each such theorem below adds a rule. -/
syntax "safe_step" : tactic

macro_rules | `(tactic| safe_step) => `(tactic| exact pure_safe _)
macro_rules | `(tactic| safe_step) => `(tactic| exact bits_safe _)
macro_rules | `(tactic| safe_step) => `(tactic| exact (decode_eats _).safe)
macro_rules | `(tactic| safe_step) => `(tactic| exact emit_safe _)
macro_rules | `(tactic| safe_step) => `(tactic| exact throw_safe _ (by decide))
macro_rules | `(tactic| safe_step) => `(tactic| exact read_safe)
macro_rules | `(tactic| safe_step) => `(tactic| exact modify_safe _ fun _ => ⟨Nat.le_refl _, Nat.le_refl _⟩)

/-- Closes `Within n m` for a loop proved to need no more fuel than `n`. -/
syntax "within_step" : tactic

/-- Proves a `Within` goal by walking the binds and branches of an action down
to steps proved safe. -/
macro "steps" : tactic => `(tactic| repeat' first
  | with_reducible exact Safe.within (by with_reducible safe_step) _
  | with_reducible within_step
  | with_reducible refine Within.bind_eats (decode_eats _) fun _ => ?_
  | with_reducible refine Within.bind_eats bit_eats fun _ => ?_
  | with_reducible refine fueled (fun _ => ?_) fun _ => ?_
  | with_reducible refine get_bind fun _ _ _ => ?_
  | with_reducible refine Within.bind ?_ fun _ => ?_
  | with_reducible refine Safe.within (range_safe _ _ _ fun _ _ => Safe.of_within fun _ => ?_) _
  -- After `get`, the state is a variable the action may `set` from.
  | with_reducible exact set_safeAt (by dsimp only; simp only [ByteArray.size_append]; omega)
  | with_reducible refine set_bindAt (by dsimp only; simp only [ByteArray.size_append]; omega) (Safe.at (Safe.of_within fun _ => ?_))
  | with_reducible refine read_bindAt ?_
  | with_reducible exact throw_bindAt _ (by decide)
  | split
  | dsimp only)

theorem value_safe (r : Row) : Safe r.value :=
  Safe.of_within fun _ => by unfold Row.value; steps

macro_rules | `(tactic| safe_step) => `(tactic| exact value_safe _)

theorem check_safe (h : Huffman) (b : Bool) : Safe (h.check b) :=
  Safe.of_within fun _ => by unfold Huffman.check; steps

macro_rules | `(tactic| safe_step) => `(tactic| exact check_safe _ _)

theorem foldl_push_size (dist : Nat) : ∀ (l : List Nat) (out : ByteArray),
    out.size ≤ (l.foldl (fun s _ => s.push s[s.size - dist]!) out).size
  | [], _ => Nat.le_refl _
  | _ :: l, out => Nat.le_trans (by simp) (foldl_push_size dist l _)

/-- `copyBack` empties the state's output while it copies, so `steps`, which
checks each step, would see the output shrink. -/
theorem copyBack_safe (dist len : Nat) : Safe (copyBack dist len) := by
  rintro ⟨input, w⟩ ⟨pos, out⟩
  unfold copyBack
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind]
  by_cases h : dist > out.size ∨ dist > w
  · rcases h with h | h <;>
    simp [SafeAt, h, get, getThe, MonadStateOf.get, StateT.get, read, readThe, MonadReaderOf.read, ReaderT.read,
      bind, ReaderT.bind, StateT.bind, Except.bind, pure, StateT.pure, Except.pure, monadLift, MonadLift.monadLift,
      liftM, throw, throwThe, MonadExceptOf.throw, StateT.lift]
  · simp [SafeAt, show ¬ dist > out.size by omega, show ¬ dist > w by omega, get, getThe, MonadStateOf.get,
      StateT.get, read, readThe, MonadReaderOf.read, ReaderT.read, set, MonadStateOf.set, StateT.set, modify,
      modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, bind, ReaderT.bind, StateT.bind, Except.bind, pure,
      StateT.pure, Except.pure, monadLift, MonadLift.monadLift, liftM]
    exact foldl_push_size dist _ out

macro_rules | `(tactic| safe_step) => `(tactic| exact copyBack_safe _ _)

theorem stored_safe : Safe stored :=
  Safe.of_within fun _ => by
    unfold stored
    refine Within.bind (Safe.within (modify_safe _ fun s => ?_) _) fun _ => ?_
    · dsimp only; exact ⟨by omega, Nat.le_refl _⟩
    · steps

macro_rules | `(tactic| safe_step) => `(tactic| exact stored_safe)

theorem codes_within (lit dist : Huffman) : ∀ fuel, Within fuel (codes lit dist fuel)
  | 0 => fun _ _ h => absurd h (Nat.not_lt_zero _)
  | fuel + 1 => by
    unfold codes
    steps
    all_goals exact codes_within lit dist fuel

macro_rules | `(tactic| within_step) => `(tactic| exact codes_within _ _ _)

theorem readLengths_within (cl : Huffman) (total : Nat) : ∀ fuel acc, Within fuel (readLengths cl total fuel acc)
  | 0, _ => fun _ _ h => absurd h (Nat.not_lt_zero _)
  | fuel + 1, acc => by
    unfold readLengths
    steps
    all_goals exact readLengths_within cl total fuel _

macro_rules | `(tactic| within_step) => `(tactic| exact readLengths_within _ _ _ _)

theorem dynamicTables_safe : Safe dynamicTables :=
  Safe.of_within fun _ => by unfold dynamicTables; steps

macro_rules | `(tactic| safe_step) => `(tactic| exact dynamicTables_safe)

theorem blocks_within : ∀ fuel, Within fuel (blocks fuel)
  | 0 => fun _ _ h => absurd h (Nat.not_lt_zero _)
  | fuel + 1 => by
    unfold blocks
    steps
    all_goals exact blocks_within fuel

/-- The decoder never runs out of fuel, and ends no earlier than it started. -/
theorem inflateAt_fuel (input : ByteArray) (start window : Nat) :
    inflateAt input start window ≠ .error .outOfFuel ∧
      ∀ out pos, inflateAt input start window = .ok (out, pos) → start * 8 ≤ pos := by
  obtain ⟨h1, h2⟩ := blocks_within (input.size * 8 + 1) ⟨input, window⟩ ⟨start * 8, .empty⟩
    (by unfold left; dsimp only; omega)
  unfold inflateAt
  simp only [ReaderT.run, StateT.run, bind, Except.bind, pure, Except.pure]
  rcases hr : blocks (input.size * 8 + 1) ⟨input, window⟩ ⟨start * 8, .empty⟩ with err | ⟨a, s⟩
  · rw [hr] at h1; exact ⟨by simpa using h1, by simp⟩
  · have := h2 a s hr
    simp_all

/-! ## The containers -/

def NoFuel (x : Except Error α) : Prop := x ≠ .error .outOfFuel

theorem NoFuel.bind {x : Except Error α} {f : α → Except Error β} (hx : NoFuel x) (hf : ∀ a, NoFuel (f a)) :
    NoFuel (x >>= f) := by
  cases x with
  | error err => intro h; apply hx; cases h; rfl
  | ok a => exact hf a

theorem NoFuel.ok (a : α) : NoFuel (.ok a : Except Error α) := by simp [NoFuel]

theorem NoFuel.pure (a : α) : NoFuel (pure a : Except Error α) := NoFuel.ok a

theorem NoFuel.error (err : Error) (h : err ≠ .outOfFuel) : NoFuel (.error err : Except Error α) := by
  simp [NoFuel, h]

theorem NoFuel.throw (err : Error) (h : err ≠ .outOfFuel) : NoFuel (throw err : Except Error α) :=
  NoFuel.error err h

theorem NoFuel.throw_bind (err : Error) (h : err ≠ .outOfFuel) {f : α → Except Error β} :
    NoFuel ((MonadExcept.throw err : Except Error α) >>= f) :=
  NoFuel.error err h

theorem NoFuel.list (l : List Nat) (init : β) (f : Nat → β → Except Error (ForInStep β))
    (hf : ∀ a b, NoFuel (f a b)) : NoFuel (forIn l init f) := by
  induction l generalizing init with
  | nil => exact NoFuel.pure init
  | cons a as ih =>
    rw [List.forIn_cons]
    refine (hf a init).bind fun r => ?_
    split
    · exact NoFuel.pure _
    · exact ih _

theorem NoFuel.range (r : Std.Legacy.Range) (init : β) (f : Nat → β → Except Error (ForInStep β))
    (hf : ∀ a b, NoFuel (f a b)) : NoFuel (forIn r init f) := by
  rw [Std.Legacy.Range.forIn_eq_forIn_range']
  exact NoFuel.list _ init f hf

theorem byteAt_nofuel (input : ByteArray) (i : Nat) (what : String) : NoFuel (byteAt input i what) := by
  unfold byteAt; split
  · exact NoFuel.ok _
  · exact NoFuel.error _ (by simp)

theorem inflateAt_nofuel (input : ByteArray) (start window : Nat) : NoFuel (inflateAt input start window) :=
  (inflateAt_fuel input start window).1

/-- Closes `NoFuel x` for a function proved never to run out of fuel. -/
syntax "nofuel_step" : tactic

macro_rules | `(tactic| nofuel_step) => `(tactic| exact NoFuel.ok _)
macro_rules | `(tactic| nofuel_step) => `(tactic| exact NoFuel.pure _)
macro_rules | `(tactic| nofuel_step) => `(tactic| exact NoFuel.error _ (by simp))
macro_rules | `(tactic| nofuel_step) => `(tactic| exact NoFuel.throw _ (by simp))
macro_rules | `(tactic| nofuel_step) => `(tactic| exact NoFuel.throw_bind _ (by simp))
macro_rules | `(tactic| nofuel_step) => `(tactic| exact byteAt_nofuel _ _ _)
macro_rules | `(tactic| nofuel_step) => `(tactic| exact inflateAt_nofuel _ _ _)

/-- Proves a `NoFuel` goal by walking the binds and branches of a computation. -/
macro "nofuel" : tactic => `(tactic| repeat' first
  | with_reducible nofuel_step
  | with_reducible refine NoFuel.bind ?_ fun _ => ?_
  | with_reducible refine NoFuel.range _ _ _ fun _ _ => ?_
  | split
  | dsimp only)

theorem u32be_nofuel (input : ByteArray) (i : Nat) : NoFuel (u32be input i) := by unfold u32be; nofuel

theorem u32le_nofuel (input : ByteArray) (i : Nat) : NoFuel (u32le input i) := by unfold u32le; nofuel

macro_rules | `(tactic| nofuel_step) => `(tactic| exact u32be_nofuel _ _)
macro_rules | `(tactic| nofuel_step) => `(tactic| exact u32le_nofuel _ _)

theorem skip_nofuel (input : ByteArray) (i : Nat) : NoFuel (skipZeroTerminated input i) := by
  unfold skipZeroTerminated
  generalize input.size - i + 1 = fuel
  induction fuel generalizing i with
  | zero => exact NoFuel.error _ (by decide)
  | succ fuel ih => unfold skipZeroTerminated.go; nofuel; exact ih _

macro_rules | `(tactic| nofuel_step) => `(tactic| exact skip_nofuel _ _)

theorem rawAt_nofuel (input : ByteArray) (start window : Nat) : NoFuel (rawAt input start window) := by
  unfold rawAt; nofuel

macro_rules | `(tactic| nofuel_step) => `(tactic| exact rawAt_nofuel _ _ _)

theorem extraField_nofuel (input : ByteArray) (on : Bool) (i : Nat) : NoFuel (extraField input on i) := by
  unfold extraField; nofuel

theorem zeroTerminated_nofuel (input : ByteArray) (on : Bool) (i : Nat) : NoFuel (zeroTerminated input on i) := by
  unfold zeroTerminated; nofuel

macro_rules | `(tactic| nofuel_step) => `(tactic| exact extraField_nofuel _ _ _)
macro_rules | `(tactic| nofuel_step) => `(tactic| exact zeroTerminated_nofuel _ _ _)

theorem gzipAt_nofuel (input : ByteArray) (start : Nat) : NoFuel (gzipAt input start) := by
  unfold gzipAt; rw [gzipHeaderEnd_eq]; unfold gzipHeader gzipFlags; nofuel

theorem decodeAt_nofuel (format : Format) (input : ByteArray) (start : Nat) :
    NoFuel (decodeAt format input start) := by
  cases format
  · exact rawAt_nofuel _ _ _
  · unfold decodeAt zlibAt; nofuel
  · exact gzipAt_nofuel _ _

macro_rules | `(tactic| nofuel_step) => `(tactic| exact gzipAt_nofuel _ _)
macro_rules | `(tactic| nofuel_step) => `(tactic| exact decodeAt_nofuel _ _ _)

theorem decode_nofuel (format : Format) (input : ByteArray) : NoFuel (decode format input) := by
  unfold decode; nofuel

theorem decompress_nofuel (format : Format) (input : ByteArray) : NoFuel (decompress format input) := by
  unfold decompress
  have members : ∀ out i fuel, NoFuel (decompress.members input out i fuel) := by
    intro out i fuel
    induction fuel generalizing out i with
    | zero => exact NoFuel.pure _
    | succ fuel ih => unfold decompress.members; nofuel; exact ih _ _
  nofuel
  exact members _ _ _

/-! ## Loops whose fuel ends them without an error -/

/-- More fuel than bytes left changes nothing: the fuel runs out only past the
end of the input, where reading the next byte fails the same way. -/
theorem skip_fuel (input : ByteArray) :
    ∀ fuel k i, input.size < i + fuel → skipZeroTerminated.go input i fuel = skipZeroTerminated.go input i (fuel + k)
  | 0, 0, _, _ => rfl
  | 0, k + 1, i, h => by
    rw [Nat.zero_add, skipZeroTerminated.go, skipZeroTerminated.go, byteAt]
    simp only [show ¬ i < input.size by omega, ↓reduceDIte]
    rfl
  | fuel + 1, k, i, h => by
    rw [Nat.add_right_comm, skipZeroTerminated.go, skipZeroTerminated.go, skip_fuel input fuel k (i + 1) (by omega)]

theorem skip_gt (input : ByteArray) :
    ∀ fuel i j, skipZeroTerminated.go input i fuel = .ok j → i < j
  | 0, _, _, h => by cases h
  | fuel + 1, i, j, h => by
    rw [skipZeroTerminated.go] at h
    rcases hb : byteAt input i "unterminated string" with err | b <;>
      simp only [hb, bind, Except.bind] at h
    · cases h
    · split at h
      · cases h; omega
      · have := skip_gt input fuel (i + 1) j h; omega

/-- What `x` returns ends at or past `b`. -/
def After (x : Except Error (α × Nat)) (b : Nat) : Prop := ∀ a n, x = .ok (a, n) → b ≤ n

theorem After.bind {x : Except Error γ} {f : γ → Except Error (α × Nat)} (h : ∀ v, After (f v) b) :
    After (x >>= f) b := by
  intro a n hr
  cases x with
  | error err => cases hr
  | ok v => exact h v a n hr

theorem After.pure (a : α) (h : b ≤ n) : After (pure (a, n) : Except Error (α × Nat)) b := by
  intro a' n' hr; cases hr; exact h

theorem After.throw_bind (err : Error) {f : γ → Except Error (α × Nat)} :
    After ((MonadExcept.throw err : Except Error γ) >>= f) b := by
  intro a n hr; cases hr

theorem After.bind_skip {f : Nat → Except Error (α × Nat)} (h : ∀ v, i < v → After (f v) b) :
    After (skipZeroTerminated input i >>= f) b := by
  intro a n hr
  rcases hs : skipZeroTerminated input i with err | v <;> rw [hs] at hr
  · cases hr
  · exact h v (skip_gt input _ i v hs) a n hr

theorem After.bind_raw {f : ByteArray × Nat → Except Error (α × Nat)}
    (h : ∀ out t, start ≤ t → After (f (out, t)) b) : After (Zlib.rawAt input start window >>= f) b := by
  intro a n hr
  rcases hs : rawAt input start window with err | ⟨out, t⟩ <;> rw [hs] at hr
  · cases hr
  · refine h out t ?_ a n hr
    unfold rawAt at hs
    rcases hi : inflateAt input start window with err | ⟨o, e⟩ <;> rw [hi] at hs
    · cases hs
    · have := (inflateAt_fuel input start window).2 o e hi
      cases hs; omega

/-- `skipZeroTerminated input j = .ok k`, under a name `simp` does not rewrite. -/
def SkipOk (input : ByteArray) (j k : Nat) : Prop := skipZeroTerminated input j = .ok k

/-- What `omega` needs of a field's end, put beside each hypothesis that it is one. -/
theorem skip_ok (input : ByteArray) (j k : Nat) :
    (skipZeroTerminated input j = .ok k) = (SkipOk input j k ∧ j < k) :=
  propext ⟨fun h => ⟨h, skip_gt input _ j k h⟩, And.left⟩

theorem extraField_ge (input : ByteArray) (on : Bool) (i : Nat) (r : Option ByteArray × Nat)
    (h : extraField input on i = .ok r) : i ≤ r.2 := by
  unfold extraField at h
  simp only [bind, Except.bind, pure, Except.pure] at h
  repeat' split at h
  all_goals first | (cases h; done) | (injection h with h; subst h; simp only; omega)

theorem zeroTerminated_ge (input : ByteArray) (on : Bool) (i : Nat) (r : Option ByteArray × Nat)
    (h : zeroTerminated input on i = .ok r) : i ≤ r.2 := by
  unfold zeroTerminated at h
  simp only [bind, Except.bind, pure, Except.pure] at h
  repeat' split at h
  all_goals first
    | (cases h; done)
    | (injection h with h; subst h; simp only; omega)
    | (injection h with h; subst h; simp only; have := skip_gt input _ i _ ‹_›; omega)

/-- A field's result, under a name `simp` does not rewrite. -/
def FieldOk (x : Except Error (Option ByteArray × Nat)) (r : Option ByteArray × Nat) : Prop := x = .ok r

/-- What `omega` needs of a field's end, put beside each hypothesis that it is one. -/
theorem field_ok (input : ByteArray) (on : Bool) (i : Nat) (r : Option ByteArray × Nat) :
    (extraField input on i = .ok r) = (FieldOk (extraField input on i) r ∧ i ≤ r.2) ∧
    (zeroTerminated input on i = .ok r) = (FieldOk (zeroTerminated input on i) r ∧ i ≤ r.2) :=
  ⟨propext ⟨fun h => ⟨h, extraField_ge input on i r h⟩, And.left⟩,
    propext ⟨fun h => ⟨h, zeroTerminated_ge input on i r h⟩, And.left⟩⟩

/-- A gzip header ends past its fixed ten bytes. -/
theorem header_ge (input : ByteArray) (start i : Nat) (h : gzipHeaderEnd input start = .ok i) : start + 10 ≤ i := by
  rw [gzipHeaderEnd_eq] at h
  rcases hg : gzipHeader input start with err | ⟨hd, j⟩ <;> rw [hg] at h
  · cases h
  obtain rfl : j = i := Except.ok.inj h
  unfold gzipHeader gzipFlags at hg
  simp only [bind, Except.bind, pure, Except.pure, throw, throwThe, MonadExceptOf.throw] at hg
  repeat' split at hg
  all_goals first
    | (cases hg; done)
    | (injection hg with hg; injection hg with _ hg
       simp only [(field_ok _ _ _ _).1, (field_ok _ _ _ _).2] at *
       omega)

theorem After.bind_header {f : Nat → Except Error (α × Nat)} (h : ∀ v, start < v → After (f v) b) :
    After (gzipHeaderEnd input start >>= f) b := by
  intro a n hr
  rcases hs : gzipHeaderEnd input start with err | v <;> rw [hs] at hr
  · cases hr
  · exact h v (by have := header_ge input start v hs; omega) a n hr

theorem gzipAt_after (input : ByteArray) (start : Nat) : After (gzipAt input start) (start + 1) := by
  unfold gzipAt
  refine After.bind_header fun _ _ => ?_
  repeat' first
    | with_reducible exact After.throw_bind _
    | with_reducible exact After.pure _ (by omega)
    | with_reducible refine After.bind_skip fun _ _ => ?_
    | with_reducible refine After.bind_raw fun _ _ _ => ?_
    | with_reducible refine After.bind fun _ => ?_
    | split
    | dsimp only

/-- The fuel `decompress` gives its loop over gzip members is never what ends
it: each member moves past at least one byte. -/
theorem members_fuel (input : ByteArray) :
    ∀ fuel k out i, input.size ≤ i + fuel →
      decompress.members input out i fuel = decompress.members input out i (fuel + k)
  | 0, 0, _, _, _ => rfl
  | 0, k + 1, out, i, h => by
    rw [Nat.zero_add, decompress.members, decompress.members]
    simp only [show startsGzipMember input i = false by simp [startsGzipMember]; omega, Bool.false_eq_true,
      ↓reduceIte]
  | fuel + 1, k, out, i, h => by
    rw [Nat.add_right_comm, decompress.members, decompress.members]
    split
    · rcases hg : gzipAt input i with err | ⟨more, next⟩
      · rfl
      · have := gzipAt_after input i more next hg
        simp only [bind, Except.bind]
        exact members_fuel input fuel k _ next (by omega)
    · rfl

/-- The fuel `skipZeroTerminated` gives its loop is more than any input uses. -/
theorem skip_enough (input : ByteArray) (i k : Nat) :
    skipZeroTerminated input i = skipZeroTerminated.go input i (input.size - i + 1 + k) :=
  skip_fuel input _ k i (by omega)

/-- The fuel `decompress` gives its loop over gzip members is more than any
input uses. -/
theorem members_enough (input out : ByteArray) (i k : Nat) :
    decompress.members input out i input.size = decompress.members input out i (input.size + k) :=
  members_fuel input _ k out i (by omega)

/-- info: 'Zlib.Fuel.decode_nofuel' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_nofuel

/-- info: 'Zlib.Fuel.decompress_nofuel' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decompress_nofuel

/-- info: 'Zlib.Fuel.skip_fuel' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms skip_fuel

/-- info: 'Zlib.Fuel.members_fuel' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms members_fuel

/-- info: 'Zlib.Fuel.skip_enough' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms skip_enough

/-- info: 'Zlib.Fuel.members_enough' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms members_enough

end Zlib.Fuel
