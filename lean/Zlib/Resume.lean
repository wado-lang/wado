import Zlib.Extend

/-!
# The spec resumes from where its run on less input stopped

`InflateStream::update` decodes what it has been given and stops where the
input runs out, to resume when more arrives. This module states the spec's side
of that, a step at a time: where a step of the run succeeds on an input, the run
on that input followed by any more goes on from where the step ended. A step
ends at a block boundary (`rest`), a symbol boundary within a compressed block
(`codesRest`), or a byte within a stored block (`copy`), the last two followed
by what the block's `BFINAL` says comes after it (`after`).

Each loop takes as fuel the bits left plus one, so the continuations below
read the fuel where they start, as the spec's loops do. A loop with more fuel
than it needs returns what it returns with less (`blocks_fuel`, `codes_fuel`).
-/

namespace Zlib.Resume

open Zlib.Fuel (left bitsLeft_run Within)
open Zlib.Extend (Extends)

/-- Wherever `m` does not run out of fuel, `m'` returns what `m` does. -/
def Refines (m m' : Dec α) : Prop :=
  ∀ e s, (∀ t, m e s ≠ .error .outOfFuel t) → m' e s = m e s

theorem Refines.refl (m : Dec α) : Refines m m := fun _ _ _ => rfl

theorem Refines.bind {m m' : Dec α} {f f' : α → Dec β} (hm : Refines m m')
    (hf : ∀ a, Refines (f a) (f' a)) : Refines (m >>= f) (m' >>= f') := by
  intro e s h
  simp only [Dec.bind_run] at h ⊢
  cases hr : m e s with
  | ok a t =>
    rw [hr] at h
    rw [hm e s (by rw [hr]; intro _ hc; cases hc), hr]
    exact hf a e t h
  | error err t =>
    rw [hr] at h
    dsimp only at h
    rw [hm e s (by rw [hr]; intro _ hc; cases hc; exact h _ rfl), hr]

theorem Refines.ite {c : Prop} [Decidable c] {m m' n n' : Dec α} (h1 : Refines m m') (h2 : Refines n n') :
    Refines (if c then m else n) (if c then m' else n') := by
  by_cases hc : c
  · simp only [hc, ↓reduceIte]; exact h1
  · simp only [hc, ↓reduceIte]; exact h2

theorem Refines.dite {c : Prop} [Decidable c] {m m' : c → Dec α} {n n' : ¬c → Dec α}
    (h1 : ∀ h, Refines (m h) (m' h)) (h2 : ∀ h, Refines (n h) (n' h)) :
    Refines (dite c m n) (dite c m' n') := by
  by_cases hc : c
  · simp only [hc, ↓reduceDIte]; exact h1 hc
  · simp only [hc, ↓reduceDIte]; exact h2 hc

/-- Walks the binds and branches two actions share down to where they differ. -/
macro "refines_steps" : tactic => `(tactic| repeat' first
  | with_reducible exact Refines.refl _
  | with_reducible refine Refines.bind (Refines.refl _) fun _ => ?_
  | with_reducible refine Refines.ite ?_ ?_
  | with_reducible refine Refines.dite (fun _ => ?_) fun _ => ?_
  | split
  | dsimp only)

theorem blocks_refines : ∀ n m, n ≤ m → Refines (blocks n) (blocks m)
  | 0, _, _ => fun _ _ h => absurd rfl (h _)
  | n + 1, m, hm => by
    obtain ⟨k, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold blocks
    refines_steps
    all_goals exact blocks_refines n k (by omega)

theorem codes_refines (lit dist : Huffman) : ∀ n m, n ≤ m → Refines (codes lit dist n) (codes lit dist m)
  | 0, _, _ => fun _ _ h => absurd rfl (h _)
  | n + 1, m, hm => by
    obtain ⟨k, rfl⟩ : ∃ k, m = k + 1 := ⟨m - 1, by omega⟩
    unfold codes
    refines_steps
    all_goals exact codes_refines lit dist n k (by omega)

/-- A loop that does not run out of fuel returns the same with more. -/
theorem Refines.fuel {g : Nat → Dec α} (hr : ∀ n m, n ≤ m → Refines (g n) (g m)) (hw : ∀ n, Within n (g n))
    {e : Env} {s : State} {n m : Nat} (hn : left e s < n) (hm : left e s < m) : g n e s = g m e s := by
  rcases Nat.le_total n m with h | h
  · exact (hr n m h e s (hw n e s hn).1).symm
  · exact hr m n h e s (hw m e s hm).1

theorem blocks_fuel {e : Env} {s : State} {n m : Nat} (hn : left e s < n) (hm : left e s < m) :
    blocks n e s = blocks m e s :=
  Refines.fuel blocks_refines Fuel.blocks_within hn hm

theorem codes_fuel (lit dist : Huffman) {e : Env} {s : State} {n m : Nat} (hn : left e s < n)
    (hm : left e s < m) : codes lit dist n e s = codes lit dist m e s :=
  Refines.fuel (codes_refines lit dist) (Fuel.codes_within lit dist) hn hm

/-! ## The points a run passes -/

/-- The blocks from here to the end of the stream. -/
def rest : Dec Unit := bitsLeft >>= fun x => blocks (x + 1)

/-- What follows a block whose `BFINAL` is `final`. -/
def after (final : Nat) : Dec Unit := if final == 0 then rest else pure ()

/-- A compressed block's data from here to its end-of-block code. -/
def codesRest (lit dist : Huffman) : Dec Unit := bitsLeft >>= fun x => codes lit dist (x + 1)

/-- A block of type `btype`, past its header. -/
def body : Nat → Dec Unit
  | 0 => stored
  | 1 => codesRest fixedLit fixedDist
  | 2 => dynamicTables >>= fun (lit, dist) => codesRest lit dist
  | _ => throw .reservedBlockType

/-- One pass of `codes`: whether the block goes on past the symbol. -/
def symbol (lit dist : Huffman) : Dec Bool := do
  let value ← lit.decode
  if value < 256 then
    emit value.toUInt8
    return true
  else if value == 256 then
    return false
  else if h : value - 257 < lengthRows.length then
    let length ← lengthRows[value - 257].value
    let d ← dist.decode
    if h : d < distanceRows.length then
      copyBack (← distanceRows[d].value) length
      return true
    else throw .invalidDistanceSymbol
  else throw .invalidLengthSymbol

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

/-! ## The points split the spec's loops -/

/-- What follows a step matters only from where the step ends. -/
theorem bind_congr_ok {m : Dec α} {f g : α → Dec β} {e : Env} {s : State}
    (h : ∀ a t, m e s = .ok a t → f a e t = g a e t) : (m >>= f) e s = (m >>= g) e s := by
  simp only [Dec.bind_run]
  cases hr : m e s with
  | ok a t => exact h a t hr
  | error _ _ => rfl

theorem codesRest_safe (lit dist : Huffman) : Fuel.Safe (codesRest lit dist) := by
  intro e s
  rw [Fuel.SafeAt, codesRest, Dec.bind_run, bitsLeft_run]
  exact Fuel.codes_within lit dist _ e s (Nat.lt_succ_self _)

theorem body_safe : ∀ bt, Fuel.Safe (body bt)
  | 0 => Fuel.stored_safe
  | 1 => codesRest_safe _ _
  | 2 => Fuel.dynamicTables_safe.bind fun _ => codesRest_safe _ _
  | _ + 3 => Fuel.throw_safe _ (by decide)

theorem rest_eq (e : Env) (s : State) : rest e s = blocks (left e s + 1) e s := by
  simp only [rest, Dec.bind_run, bitsLeft_run]

theorem rest_run (e : Env) (s : State) :
    rest e s = (bit >>= fun final => bits 2 >>= fun btype => body btype >>= fun _ => after final) e s := by
  rw [rest_eq, blocks]
  refine bind_congr_ok fun final t ht => ?_
  have hlt := (Fuel.bit_eats e s).2 final t ht
  refine bind_congr_ok fun btype u hu => ?_
  have hu' := (Fuel.bits_safe 2 e t).2.2 btype u hu
  have key : ∀ v, u.pos ≤ v.pos → (if final == 0 then blocks (left e s) else pure ()) e v = after final e v := by
    intro v hv
    unfold after
    split
    · rw [rest_eq]; exact blocks_fuel (by simp only [left] at hlt ⊢; omega) (by omega)
    · rfl
  rcases btype with _ | _ | _ | k
  · exact bind_congr_ok fun _ v hv => key v ((Fuel.stored_safe e u).2.2 _ v hv)
  · show (bitsLeft >>= fun x => codes fixedLit fixedDist (x + 1) >>= _) e u = (codesRest _ _ >>= _) e u
    rw [codesRest, bind_assoc]
    refine bind_congr_ok fun _ u' hu'' => bind_congr_ok fun _ v hv => key v ?_
    rw [bitsLeft_run] at hu''
    cases hu''
    exact (Fuel.codes_within _ _ _ e u (Nat.lt_succ_self _)).2.2 _ v hv
  · show (dynamicTables >>= fun p => _) e u = ((dynamicTables >>= fun p => codesRest p.1 p.2) >>= _) e u
    rw [bind_assoc]
    refine bind_congr_ok fun ⟨lit, dist⟩ u1 h1 => ?_
    have h1' := (Fuel.dynamicTables_safe e u).2.2 _ u1 h1
    rw [codesRest, bind_assoc]
    refine bind_congr_ok fun _ u' hu'' => bind_congr_ok fun _ v hv => key v ?_
    rw [bitsLeft_run] at hu''
    cases hu''
    have := (Fuel.codes_within lit dist _ e u1 (Nat.lt_succ_self _)).2.2 _ v hv
    omega
  · rfl

theorem codesRest_eq (lit dist : Huffman) (e : Env) (s : State) :
    codesRest lit dist e s = codes lit dist (left e s + 1) e s := by
  simp only [codesRest, Dec.bind_run, bitsLeft_run]

theorem codesRest_run (lit dist : Huffman) (e : Env) (s : State) :
    codesRest lit dist e s = (symbol lit dist >>= fun more => if more then codesRest lit dist else pure ()) e s := by
  rw [codesRest_eq, codes, symbol, bind_assoc]
  refine bind_congr_ok fun value t ht => ?_
  have hlt := (Fuel.decode_eats lit e s).2 value t ht
  have key : ∀ v, t.pos ≤ v.pos → codes lit dist (left e s) e v = codesRest lit dist e v := by
    intro v hv
    rw [codesRest_eq]; exact codes_fuel lit dist (by simp only [left] at hlt ⊢; omega) (by omega)
  by_cases h1 : value < 256
  · simp only [h1, ↓reduceIte, bind_assoc, pure_bind]
    exact bind_congr_ok fun _ v hv => key v ((Fuel.emit_safe _ e t).2.2 _ v hv)
  simp only [h1, ↓reduceIte]
  by_cases h2 : (value == 256) = true
  · simp only [h2, ↓reduceIte, pure_bind, Bool.false_eq_true]
  simp only [h2, Bool.false_eq_true, ↓reduceIte]
  by_cases h3 : value - 257 < lengthRows.length
  · simp only [h3, ↓reduceDIte, bind_assoc]
    refine bind_congr_ok fun length t1 h1 => ?_
    have p1 := (Fuel.value_safe _ e t).2.2 _ t1 h1
    refine bind_congr_ok fun d t2 h2 => ?_
    have p2 := ((Fuel.decode_eats dist).safe e t1).2.2 _ t2 h2
    by_cases h4 : d < distanceRows.length
    · simp only [h4, ↓reduceDIte, bind_assoc, pure_bind]
      refine bind_congr_ok fun x t3 h3 => ?_
      have p3 := (Fuel.value_safe _ e t2).2.2 _ t3 h3
      refine bind_congr_ok fun _ v hv => ?_
      have p4 := (Fuel.copyBack_safe x length e t3).2.2 _ v hv
      simp only [↓reduceIte]
      exact key v (by omega)
    · simp only [h4, ↓reduceDIte]; rfl
  · simp only [h3, ↓reduceDIte]; rfl

theorem stored_eq : stored = storedHead >>= copy := by
  simp only [stored, storedHead, bind_assoc]
  congr 1; funext _; congr 1; funext len; congr 1; funext nlen
  split
  · rfl
  · rw [pure_bind]; rfl

/-- A stored block's bytes, copied in two runs. -/
theorem copy_add (h r : Nat) (e : Env) (s : State) : copy (h + r) e s = (copy h >>= fun _ => copy r) e s := by
  obtain ⟨input, w⟩ := e
  obtain ⟨pos, out⟩ := s
  have hp : (pos + h * 8) / 8 = pos / 8 + h := by omega
  simp only [copy, Dec.bind_run, Dec.read_run, Dec.get_run]
  by_cases ha : pos / 8 + h > input.size
  · simp only [show pos / 8 + (h + r) > input.size by omega, ha, ↓reduceIte]
    simp only [Dec.bind_run, Dec.set_run, Dec.throw_run]
  · by_cases hb : pos / 8 + (h + r) > input.size
    · simp only [ha, hb, ↓reduceIte]
      simp only [Dec.bind_run, Dec.set_run, Dec.throw_run, hp, show pos / 8 + h + r > input.size by omega,
        ↓reduceIte, ByteArray.append_assoc, ByteArray.extract_append_extract, Nat.min_eq_left (Nat.le_add_right _ h),
        Nat.max_eq_right (by omega : pos / 8 + h ≤ input.size)]
    · simp only [ha, hb, ↓reduceIte]
      simp only [Dec.set_run, hp, show ¬ pos / 8 + h + r > input.size by omega, ↓reduceIte]
      simp only [ByteArray.append_assoc, ByteArray.extract_append_extract, Nat.min_eq_left (Nat.le_add_right _ h),
        Nat.add_assoc, Nat.add_mul]
      rw [Nat.max_eq_right (by omega : pos / 8 + h ≤ pos / 8 + (h + r))]

/-! ## A run on a prefix passes the same points on the whole -/

/-- A step that succeeds on an input succeeds the same on it followed by more,
so what follows it there starts where it ended. -/
theorem resume {m : Dec α} (hm : Extends m m) {k : α → Dec β} {input more : ByteArray} {w : Nat} {s s' : State}
    {a : α} (h : m ⟨input, w⟩ s = .ok a s') : (m >>= k) ⟨input ++ more, w⟩ s = k a ⟨input ++ more, w⟩ s' := by
  rw [Dec.bind_run, hm input more w s a s' h]

theorem storedHead_ext : Extends storedHead storedHead := by
  unfold storedHead; ext_steps

theorem copy_ext (len : Nat) : Extends (copy len) (copy len) := by
  intro input more w s a s' h
  unfold copy at h ⊢
  simp only [Dec.bind_run, Dec.read_run, Dec.get_run] at h ⊢
  by_cases hl : s.pos / 8 + len > input.size
  · simp only [hl, ↓reduceIte] at h
    simp only [Dec.bind_run, Dec.set_run, Dec.throw_run] at h
    cases h
  · have hl' : ¬ s.pos / 8 + len > (input ++ more).size := by rw [ByteArray.size_append]; omega
    have hx : (input ++ more).extract (s.pos / 8) (s.pos / 8 + len) = input.extract (s.pos / 8) (s.pos / 8 + len) := by
      rw [ByteArray.extract_append, show s.pos / 8 + len - input.size = 0 by omega,
        show s.pos / 8 - input.size = 0 by omega]
      simp
    simp only [hl, hl', hx, ↓reduceIte] at h ⊢
    exact h

theorem symbol_ext (lit dist : Huffman) : Extends (symbol lit dist) (symbol lit dist) := by
  unfold symbol; ext_steps

theorem codesRest_ext (lit dist : Huffman) : Extends (codesRest lit dist) (codesRest lit dist) := by
  intro input more w s a s' h
  rw [codesRest_eq] at h ⊢
  exact Extend.codes_ext lit dist _ _ (by simp only [left, ByteArray.size_append]; omega) input more w s a s' h

/-- After a block's header, its body and what follows it. -/
theorem rest_head {input more : ByteArray} {w : Nat} {s s1 s2 : State} {final btype : Nat}
    (h1 : bit ⟨input, w⟩ s = .ok final s1) (h2 : bits 2 ⟨input, w⟩ s1 = .ok btype s2) :
    rest ⟨input ++ more, w⟩ s = (body btype >>= fun _ => after final) ⟨input ++ more, w⟩ s2 := by
  rw [rest_run, resume Extend.bit_ext h1, resume (Extend.bits_ext 2) h2]

/-- Past a symbol, the block goes on or ends there. -/
theorem codesRest_symbol {lit dist : Huffman} {k : Unit → Dec β} {input more : ByteArray} {w : Nat}
    {s s' : State} {c : Bool} (h : symbol lit dist ⟨input, w⟩ s = .ok c s') :
    (codesRest lit dist >>= k) ⟨input ++ more, w⟩ s =
      ((if c then codesRest lit dist else pure ()) >>= k) ⟨input ++ more, w⟩ s' := by
  rw [Dec.bind_run, codesRest_run, ← Dec.bind_run, bind_assoc, resume (symbol_ext lit dist) h]

/-- Past a stored block's header, its bytes. -/
theorem body_stored {k : Unit → Dec β} {input more : ByteArray} {w : Nat} {s s' : State} {len : Nat}
    (h : storedHead ⟨input, w⟩ s = .ok len s') :
    (body 0 >>= k) ⟨input ++ more, w⟩ s = (copy len >>= k) ⟨input ++ more, w⟩ s' := by
  rw [body, stored_eq, bind_assoc, resume storedHead_ext h]

/-- Past the first `here` bytes of a stored block, the rest of them. -/
theorem copy_resume {k : Unit → Dec β} {input more : ByteArray} {w : Nat} {s s' : State} {here r : Nat}
    (h : copy here ⟨input, w⟩ s = .ok () s') :
    (copy (here + r) >>= k) ⟨input ++ more, w⟩ s = (copy r >>= k) ⟨input ++ more, w⟩ s' := by
  rw [Dec.bind_run, copy_add, ← Dec.bind_run, bind_assoc, resume (copy_ext here) h]

/-- Past a dynamic block's tables, its data. -/
theorem body_dynamic {k : Unit → Dec β} {input more : ByteArray} {w : Nat} {s s' : State} {lit dist : Huffman}
    (h : dynamicTables ⟨input, w⟩ s = .ok (lit, dist) s') :
    (body 2 >>= k) ⟨input ++ more, w⟩ s = (codesRest lit dist >>= k) ⟨input ++ more, w⟩ s' := by
  rw [body, bind_assoc, resume Extend.dynamicTables_ext h]

theorem inflateRun_rest (input : ByteArray) (start window : Nat) :
    inflateRun input start window = rest ⟨input, window⟩ ⟨start * 8, .empty⟩ := by
  simp only [inflateRun, rest, Dec.bind_run, bitsLeft_run]
  exact blocks_fuel (by simp only [left]; omega) (by omega)

end Zlib.Resume
