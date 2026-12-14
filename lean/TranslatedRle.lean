import Zlib.BlockWrite

open Zlib Encode BlockWrite

/-!
# The code length instructions `plan_dynamic_block` writes

`rleOps` cuts the lengths of a dynamic block's two codes into runs, as
`plan_dynamic_block` does, and writes each run with the instructions of section
3.2.7. For lengths below 16, `rle_opsOk` shows the instructions describe
exactly those lengths (`OpsOk`), which is what `lengths_reads` needs for the
decoder's `readLengths` to read them back. `rle_two` shows that at least four
lengths, one of them not zero, take at least two symbols of the code length
code, so the code `build_huffman_tree` builds for them is complete.
-/

namespace TranslatedRle

/-- How many copies of `v` the list starts with. -/
def runLen (v : Nat) : List Nat → Nat
  | [] => 0
  | x :: r => if x = v then runLen v r + 1 else 0

theorem runLen_split (v : Nat) : ∀ l : List Nat, l = List.replicate (runLen v l) v ++ l.drop (runLen v l)
  | [] => rfl
  | x :: r => by
    by_cases h : x = v
    · simp only [runLen, h, ↓reduceIte, List.replicate_succ, List.drop_succ_cons, List.cons_append]
      exact congrArg _ (runLen_split v r)
    · simp [runLen, h]

theorem runLen_le (v : Nat) : ∀ l : List Nat, runLen v l ≤ l.length
  | [] => Nat.le_refl _
  | x :: r => by
    have := runLen_le v r
    simp only [runLen, List.length_cons]; split <;> omega

/-- A run of `rem` zeros, as `plan_dynamic_block` writes it: 18 for 11 to 138 of
them, 17 for 3 to 10, and 0 one at a time below 3. -/
def zeroRun (rem : Nat) : List LenOp :=
  if rem = 0 then []
  else if 11 ≤ rem then .zerosLong (min rem 138) :: zeroRun (rem - min rem 138)
  else if 3 ≤ rem then [.zeros rem]
  else .len 0 :: zeroRun (rem - 1)
termination_by rem
decreasing_by all_goals omega

/-- `rem` more copies of the length `val` just written: 16 for 3 to 6 of them,
and `val` again below 3. -/
def repRun (val rem : Nat) : List LenOp :=
  if rem = 0 then []
  else if 3 ≤ rem then .rep (min rem 6) :: repRun val (rem - min rem 6)
  else .len val :: repRun val (rem - 1)
termination_by rem
decreasing_by all_goals omega

/-- A run of `count` copies of `val`. -/
def runOps (val count : Nat) : List LenOp :=
  if val = 0 then zeroRun count else .len val :: repRun val (count - 1)

/-- The instructions `plan_dynamic_block` writes for the lengths `l`, a run at a
time. -/
def rleOps : List Nat → List LenOp
  | [] => []
  | v :: rest => runOps v (runLen v rest + 1) ++ rleOps (rest.drop (runLen v rest))
termination_by l => l.length
decreasing_by simp; omega

/-- Each instruction fits the lengths before it. -/
def Chain : Array Nat → List LenOp → Prop
  | _, [] => True
  | acc, op :: ops => op.Ok acc ∧ Chain (op.apply acc) ops

theorem chain_append : ∀ (ops ops' : List LenOp) (acc : Array Nat),
    Chain acc (ops ++ ops') ↔ Chain acc ops ∧ Chain (ops.foldl LenOp.apply acc) ops'
  | [], _, _ => by simp [Chain]
  | op :: ops, ops', acc => by
    simp only [List.cons_append, Chain, List.foldl_cons, chain_append ops ops' (op.apply acc), and_assoc]

theorem apply_grows (acc : Array Nat) : ∀ op : LenOp, op.Ok acc → acc.size < (op.apply acc).size
  | .len _, _ => by simp [LenOp.apply]
  | .rep _, h => by simp [LenOp.apply, LenOp.Ok] at *; omega
  | .zeros _, h => by simp [LenOp.apply, LenOp.Ok] at *; omega
  | .zerosLong _, h => by simp [LenOp.apply, LenOp.Ok] at *; omega

theorem fold_grows : ∀ (ops : List LenOp) (acc : Array Nat), Chain acc ops →
    acc.size ≤ (ops.foldl LenOp.apply acc).size
  | [], _, _ => Nat.le_refl _
  | op :: ops, acc, ⟨h1, h2⟩ => by
    have := apply_grows acc op h1
    have := fold_grows ops _ h2
    simp only [List.foldl_cons]; omega

theorem opsOk_of (clL : Array Nat) (total : Nat) : ∀ (ops : List LenOp) (acc : Array Nat),
    (∀ op ∈ ops, HasCode clL op.sym) → Chain acc ops → (ops.foldl LenOp.apply acc).size = total →
    OpsOk clL total acc ops
  | [], acc, _, _, h => h
  | op :: ops, acc, hc, ⟨h1, h2⟩, h => by
    have := apply_grows acc op h1
    have := fold_grows ops _ h2
    simp only [List.foldl_cons] at h
    exact ⟨hc op (by simp), h1, by omega, by omega,
      opsOk_of clL total ops _ (fun o ho => hc o (by simp [ho])) h2 h⟩

theorem zeroRun_ok (rem : Nat) : ∀ acc : Array Nat, Chain acc (zeroRun rem) ∧
    (zeroRun rem).foldl LenOp.apply acc = acc ++ Array.replicate rem 0 := by
  induction rem using Nat.strongRecOn with
  | _ rem ih =>
    intro acc
    rw [zeroRun]
    by_cases h0 : rem = 0
    · subst h0; simp [Chain]
    by_cases h11 : 11 ≤ rem
    · obtain ⟨hc, hf⟩ := ih (rem - min rem 138) (by omega) (acc ++ Array.replicate (min rem 138) 0)
      simp only [h0, h11, ↓reduceIte, Chain, LenOp.Ok, List.foldl_cons, LenOp.apply, hf, Array.append_assoc,
        Array.replicate_append_replicate]
      exact ⟨⟨⟨by omega, by omega⟩, hc⟩, by rw [show min rem 138 + (rem - min rem 138) = rem by omega]⟩
    by_cases h3 : 3 ≤ rem
    · simp [h0, h11, h3, Chain, LenOp.Ok, LenOp.apply]; omega
    · obtain ⟨hc, hf⟩ := ih (rem - 1) (by omega) (acc.push 0)
      simp only [h0, h11, h3, ↓reduceIte, Chain, LenOp.Ok, List.foldl_cons, LenOp.apply, hf]
      refine ⟨⟨by omega, hc⟩, ?_⟩
      rw [Array.push_eq_append, Array.append_assoc, show #[0] = Array.replicate 1 0 from rfl,
        Array.replicate_append_replicate, show 1 + (rem - 1) = rem by omega]

theorem back_rep (acc : Array Nat) (n v : Nat) (hb : acc.back! = v) : (acc ++ Array.replicate n v).back! = v := by
  cases n with
  | zero => simpa using hb
  | succ n => simp [Array.back!, getElem!_pos, Array.getElem_append_right]

theorem repRun_ok (val : Nat) (hv : val < 16) (rem : Nat) : ∀ acc : Array Nat, acc.size ≠ 0 → acc.back! = val →
    Chain acc (repRun val rem) ∧ (repRun val rem).foldl LenOp.apply acc = acc ++ Array.replicate rem val := by
  induction rem using Nat.strongRecOn with
  | _ rem ih =>
    intro acc hs hb
    rw [repRun]
    by_cases h0 : rem = 0
    · subst h0; simp [Chain]
    by_cases h3 : 3 ≤ rem
    · obtain ⟨hc, hf⟩ := ih (rem - min rem 6) (by omega) (acc ++ Array.replicate (min rem 6) val)
        (by simp; omega) (back_rep acc _ _ hb)
      simp only [h0, h3, ↓reduceIte, Chain, LenOp.Ok, List.foldl_cons, LenOp.apply, hb, hf, Array.append_assoc,
        Array.replicate_append_replicate]
      exact ⟨⟨⟨hs, by omega, by omega⟩, hc⟩,
        by rw [show min rem 6 + (rem - min rem 6) = rem by omega]⟩
    · have hpb : (acc.push val).back! = val := by simp
      obtain ⟨hc, hf⟩ := ih (rem - 1) (by omega) (acc.push val) (by simp) hpb
      simp only [h0, h3, ↓reduceIte, Chain, LenOp.Ok, List.foldl_cons, LenOp.apply, hf]
      refine ⟨⟨hv, hc⟩, ?_⟩
      rw [Array.push_eq_append, Array.append_assoc, show #[val] = Array.replicate 1 val from rfl,
        Array.replicate_append_replicate, show 1 + (rem - 1) = rem by omega]

theorem runOps_ok (v k : Nat) (hv : v < 16) (acc : Array Nat) :
    Chain acc (runOps v (k + 1)) ∧ (runOps v (k + 1)).foldl LenOp.apply acc = acc ++ Array.replicate (k + 1) v := by
  unfold runOps
  by_cases h : v = 0
  · subst h; simpa using zeroRun_ok (k + 1) acc
  · obtain ⟨hc, hf⟩ := repRun_ok v hv k (acc.push v) (by simp) (by simp)
    simp only [h, ↓reduceIte, Chain, LenOp.Ok, List.foldl_cons, LenOp.apply, Nat.add_sub_cancel, hf]
    refine ⟨⟨hv, hc⟩, ?_⟩
    rw [Array.push_eq_append, Array.append_assoc, show #[v] = Array.replicate 1 v from rfl,
      Array.replicate_append_replicate, Nat.add_comm 1 k]

theorem rle_ok : ∀ (l : List Nat) (acc : Array Nat), (∀ x ∈ l, x < 16) →
    Chain acc (rleOps l) ∧ (rleOps l).foldl LenOp.apply acc = acc ++ l.toArray
  | [], acc, _ => by simp [rleOps, Chain]
  | v :: rest, acc, hl => by
    have hsplit := runLen_split v rest
    have := runLen_le v rest
    obtain ⟨hc, hf⟩ := runOps_ok v (runLen v rest) (hl v (by simp)) acc
    obtain ⟨hc', hf'⟩ := rle_ok (rest.drop (runLen v rest)) (acc ++ Array.replicate (runLen v rest + 1) v)
      (fun x hx => hl x (List.mem_cons_of_mem _ (List.mem_of_mem_drop hx)))
    rw [rleOps, chain_append, List.foldl_append, hf]
    refine ⟨⟨hc, hc'⟩, ?_⟩
    rw [hf', Array.append_assoc]
    congr 1
    conv => rhs; rw [hsplit]
    simp [List.replicate_succ, Array.replicate]
termination_by l => l.length
decreasing_by simp; omega

/-- The instructions write the lengths `l` and nothing else, and fit a code
length code with a code for each symbol they use (`OpsOk`). -/
theorem rle_opsOk (clL : Array Nat) (l : List Nat) (hl : ∀ x ∈ l, x < 16)
    (hc : ∀ op ∈ rleOps l, HasCode clL op.sym) :
    OpsOk clL l.length #[] (rleOps l) ∧ (rleOps l).foldl LenOp.apply #[] = l.toArray := by
  obtain ⟨h1, h2⟩ := rle_ok l #[] hl
  rw [Array.empty_append] at h2
  exact ⟨opsOk_of clL _ _ _ hc h1 (by rw [h2]; simp), h2⟩

/-- A symbol of the code length code that writes zeros. -/
def ZeroSym (s : Nat) : Prop := s = 0 ∨ s = 17 ∨ s = 18

theorem zeroRun_syms (rem : Nat) : ∀ op ∈ zeroRun rem, ZeroSym op.sym := by
  induction rem using Nat.strongRecOn with
  | _ rem ih =>
    intro op hop
    rw [zeroRun] at hop
    split at hop
    · simp at hop
    split at hop
    · rcases List.mem_cons.mp hop with rfl | h
      · simp [LenOp.sym, ZeroSym]
      · exact ih _ (by omega) op h
    split at hop
    · simp at hop; subst hop; simp [LenOp.sym, ZeroSym]
    · rcases List.mem_cons.mp hop with rfl | h
      · simp [LenOp.sym, ZeroSym]
      · exact ih _ (by omega) op h

theorem zeroRun_ne (rem : Nat) (h : rem ≠ 0) : zeroRun rem ≠ [] := by
  rw [zeroRun]
  simp only [h, ↓reduceIte]
  split
  · simp
  · split <;> simp

/-- The symbols the instructions for `l` use: each nonzero length, a zero
symbol where `l` holds a zero. -/
theorem rle_uses : ∀ l : List Nat, (∀ v ∈ l, v ≠ 0 → ∃ op ∈ rleOps l, op.sym = v) ∧
    (0 ∈ l → ∃ op ∈ rleOps l, ZeroSym op.sym)
  | [] => by simp
  | x :: rest => by
    have hsplit := runLen_split x rest
    obtain ⟨ih1, ih2⟩ := rle_uses (rest.drop (runLen x rest))
    have hmem : ∀ v ∈ x :: rest, v = x ∨ v ∈ rest.drop (runLen x rest) := by
      intro v hv
      rw [hsplit] at hv
      simp only [List.mem_cons, List.mem_append, List.mem_replicate] at hv
      rcases hv with h | ⟨_, h⟩ | h
      · exact Or.inl h
      · exact Or.inl h
      · exact Or.inr h
    rw [rleOps]
    refine ⟨fun v hv hv0 => ?_, fun h0 => ?_⟩
    · rcases hmem v hv with rfl | h
      · exact ⟨.len v, by simp [runOps, hv0], rfl⟩
      · obtain ⟨op, h1, h2⟩ := ih1 v h hv0
        exact ⟨op, by simp [h1], h2⟩
    · rcases hmem 0 h0 with h | h
      · subst h
        obtain ⟨op, hop⟩ := List.exists_mem_of_ne_nil _ (zeroRun_ne (runLen 0 rest + 1) (by omega))
        exact ⟨op, by simp [runOps, hop], zeroRun_syms _ op hop⟩
      · obtain ⟨op, h1, h2⟩ := ih2 h
        exact ⟨op, by simp [h1], h2⟩
termination_by l => l.length
decreasing_by simp; omega

theorem rle_rep (v n : Nat) (hv : v ≠ 0) (hn : 4 ≤ n) : ∃ op ∈ rleOps (List.replicate n v), op.sym = 16 := by
  obtain ⟨k, rfl⟩ : ∃ k, n = k + 1 := ⟨n - 1, by omega⟩
  have hr : runLen v (List.replicate k v) = k := by
    clear hn; induction k with
    | zero => rfl
    | succ k ih => simp [List.replicate_succ, runLen, ih]
  rw [List.replicate_succ, rleOps, hr]
  refine ⟨.rep (min k 6), ?_, rfl⟩
  simp only [runOps, hv, ↓reduceIte, Nat.add_sub_cancel, List.mem_append, List.mem_cons]
  left; right
  rw [repRun]
  simp [show k ≠ 0 by omega, show 3 ≤ k by omega]

/-- Lengths below 16, at least four of them and one not zero, take at least two
symbols of the code length code. -/
theorem rle_two (l : List Nat) (hl : ∀ x ∈ l, x < 16) (hv : ∃ v ∈ l, v ≠ 0) (h4 : 4 ≤ l.length) :
    ∃ a b, a ≠ b ∧ (∃ op ∈ rleOps l, op.sym = a) ∧ ∃ op ∈ rleOps l, op.sym = b := by
  obtain ⟨u1, u2⟩ := rle_uses l
  obtain ⟨v, hvl, hv0⟩ := hv
  have hvl16 := hl v hvl
  by_cases h0 : 0 ∈ l
  · obtain ⟨op, h1, h2⟩ := u2 h0
    exact ⟨v, op.sym, by unfold ZeroSym at h2; omega, u1 v hvl hv0, op, h1, rfl⟩
  by_cases hw : ∃ w ∈ l, w ≠ v
  · obtain ⟨w, hwl, hwv⟩ := hw
    exact ⟨v, w, fun e => hwv e.symm, u1 v hvl hv0, u1 w hwl (fun e => h0 (e ▸ hwl))⟩
  · have hrep : l = List.replicate l.length v :=
      List.eq_replicate_iff.mpr ⟨rfl, fun w hw' => Classical.byContradiction fun e => hw ⟨w, hw', e⟩⟩
    obtain ⟨op, h1, h2⟩ := rle_rep v l.length hv0 h4
    rw [← hrep] at h1
    exact ⟨v, 16, by omega, u1 v hvl hv0, op, h1, h2⟩

theorem chain_sym : ∀ (ops : List LenOp) (acc : Array Nat), Chain acc ops → ∀ op ∈ ops, op.sym < 19
  | [], _, _ => by simp
  | o :: ops, acc, ⟨h1, h2⟩ => by
    intro op hop
    rcases List.mem_cons.mp hop with rfl | h
    · cases op <;> simp_all [LenOp.sym, LenOp.Ok]; omega
    · exact chain_sym ops _ h2 op h

theorem rle_sym_lt (l : List Nat) (hl : ∀ x ∈ l, x < 16) : ∀ op ∈ rleOps l, op.sym < 19 :=
  chain_sym _ _ (rle_ok l #[] hl).1

/-- info: 'TranslatedRle.rle_opsOk' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms rle_opsOk
/-- info: 'TranslatedRle.rle_two' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms rle_two

end TranslatedRle
