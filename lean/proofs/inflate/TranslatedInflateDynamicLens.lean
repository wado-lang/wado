import TranslatedInflateDynamic

/-!
# The code lengths `read_dynamic_tables` reads

The header loop leaves the code length code's lengths the spec reads, and the
length loop reads the literal/length and distance code lengths as the spec's
`readLengths` does, for any decoder of the code length code `decode` follows.
-/

open Wado Translated Zlib TranslatedStep TranslatedInflateBits TranslatedInflateTableRun TranslatedInflateSymbol

namespace TranslatedInflateDynamic

abbrev L32 := «core:prelude/list.wado/List<i32>»

theorem get_i32_returns (r : Array Int32) (n : Nat) (hr : r.size = n) (hn : n < 2 ^ 31) (i F : Nat)
    (hi : i < n) (H : Mem → Prop) :
    Returns F
      («core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index»
        { repr := r, used := Int32.ofNat n } (Int32.ofNat i))
      r[i]! H := by
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>::len», i32_lit, i32_lt, i32_le,
    Nat.zero_le, hi, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos r i (by omega), getElem!_pos r i (by omega)]
  exact Returns.pure _ _ _

theorem order_list_returns (F : Nat) (H : Mem → Prop) :
    Returns F «core:deflate/CODE_LENGTH_ORDER» ({ repr := orderArr, used := Int32.ofNat 19 } : L32) H := fun _ _ => rfl

theorem order_eq : ∀ i, i < 19 → orderArr[i]! = Int32.ofNat codeLengthOrder[i]! := by decide

/-- The lengths once the loop has taken `i` passes: the first `i` in section
3.2.7's order set, to three bits each for the first `k`, the rest zero. -/
def clL (data : ByteArray) (p k : Nat) (la0 : Array UInt16) (i : Nat) : Array UInt16 :=
  (List.range i).foldl (fun a j => a.set! codeLengthOrder[j]! (if j < k then UInt16.ofNat (lsb data (p + 3 * j) 3) else 0)) la0

theorem clL_size (data : ByteArray) (p k : Nat) (la0 : Array UInt16) (i : Nat) : (clL data p k la0 i).size = la0.size := by
  induction i with
  | zero => rfl
  | succ i ih => simp only [clL, List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil, Array.size_set!] at ih ⊢; exact ih

theorem cl_pass_returns (st : State) (data : ByteArray) (a p b k : Nat) (la0 : Array UInt16) (F : Nat) (H : Mem → Prop)
    (hl : st.lens = { repr := la0, used := Int32.ofNat 320 }) (hla : la0.size = 320)
    (hf : FitsIn data a p b) (hk : k ≤ 19) (hkb : 3 * k ≤ b) (hF : 19 < F) :
    Returns F (Wado.loop (seekIn st data a p b, (0 : Int32)) (clPass (Int32.ofNat k)))
      (0, (seekIn { st with lens := { repr := clL data p k la0 19, used := Int32.ofNat 320 } } data a (p + 3 * k)
        (b - 3 * k), Int32.ofNat 19)) H := by
  have hb64 := hf.2.2.2
  have e : ∀ j, j = min 19 k → p + 3 * k = p + 3 * j ∧ b - 3 * k = b - 3 * j := fun j hj => by omega
  rw [(e _ rfl).1, (e _ rfl).2]
  refine loop_returns _ _ (fun i => (seekIn { st with lens := { repr := clL data p k la0 i, used := Int32.ofNat 320 } }
    data a (p + 3 * min i k) (b - 3 * min i k), Int32.ofNat i)) 19 F ?_ hF ?_ ?_
  · simp only [Nat.zero_min, Nat.mul_zero, Nat.add_zero, Nat.sub_zero, clL, List.range_zero, List.foldl_nil, ← hl]
    rfl
  · intro i hi
    simp only [clPass, i32_lit, i32_lt i 19 (by omega) (by decide), hi, decide_true, Bool.not_true, Bool.false_eq_true,
      ↓reduceIte]
    refine Returns.bind (order_list_returns F H) ?_
    refine Returns.bind (get_i32_returns orderArr 19 rfl (by decide) i F hi H) ?_
    rw [order_eq i hi]
    have ho := codeLengthOrder_lt i hi
    have hk31 : k < 2 ^ 31 := by omega
    by_cases hik : i < k
    · simp only [i32_lt i k (by omega) hk31, hik, decide_true, ↓reduceIte]
      refine Returns.bind (take_bits_in_returns _ data a (p + 3 * min i k) (b - 3 * min i k) 3 F H
        ⟨hf.1, by have := hf.2.1; omega, by have := hf.2.2.1; omega, by omega⟩ (by omega) (by omega)) ?_
      have hl8 := lsb_lt data (p + 3 * min i k) 3
      simp only [cast_i32_u16 _ (show lsb data (p + 3 * min i k) 3 < 2 ^ 16 by omega)]
      refine Returns.bind (set_returns _ 320 (by rw [clL_size, hla]) (by decide) _ F (by omega) _ H) ?_
      apply Returns.pure_of_eq
      simp only [i32_add, clL, List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil, hik, ↓reduceIte,
        seekIn, seek, show min i k = i by omega, show min (i + 1) k = i + 1 by omega, Nat.mul_add, Nat.add_assoc,
        Nat.sub_sub]
    · simp only [i32_lt i k (by omega) hk31, hik, decide_false, Bool.false_eq_true, ↓reduceIte]
      refine Returns.bind (set_returns _ 320 (by rw [clL_size, hla]) (by decide) _ F (by omega) _ H) ?_
      apply Returns.pure_of_eq
      simp only [i32_add, clL, List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil, hik, ↓reduceIte,
        seekIn, seek, show min i k = k by omega, show min (i + 1) k = k by omega]
  · simp only [clPass, i32_lit, i32_lt 19 19 (by decide) (by decide), Nat.lt_irrefl, decide_false, Bool.not_false,
      ↓reduceIte]
    exact Returns.pure _ _ _

theorem set!_get! {α : Type} [Inhabited α] (a : Array α) (i s : Nat) (v : α) (hs : s < a.size) :
    (a.set! i v)[s]! = if i = s then v else a[s]! := by
  rw [getElem!_pos _ s (by simpa using hs), getElem!_pos a s hs]
  simp only [Array.set!_eq_setIfInBounds, Array.getElem_setIfInBounds hs]

theorem foldl_set_size {α : Type} (g : Nat → Nat) (f : Nat → α) :
    ∀ (l : List Nat) (a : Array α), (l.foldl (fun a i => a.set! (g i) (f i)) a).size = a.size
  | [], _ => rfl
  | i :: l, a => by rw [List.foldl_cons, foldl_set_size g f l, Array.size_set!]

/-- Where each length sits in section 3.2.7's order. -/
def invArr : Array Nat := #[3, 17, 15, 13, 11, 9, 7, 5, 4, 6, 8, 10, 12, 14, 16, 18, 0, 1, 2]

theorem inv_iff : ∀ j, j < 19 → ∀ s, s < 19 → (codeLengthOrder[j]! = s ↔ invArr[s]! = j) := by decide

theorem inv_lt : ∀ s, s < 19 → invArr[s]! < 19 := by decide

/-- Setting the first `j` lengths in the order sets the one at `s` where its
place in the order is below `j`. -/
theorem order_fold_get {α : Type} [Inhabited α] (f : Nat → α) (a : Array α) (ha : 19 ≤ a.size) (s : Nat)
    (hs : s < 19) : ∀ j, j ≤ 19 →
      ((List.range j).foldl (fun a i => a.set! codeLengthOrder[i]! (f i)) a)[s]! =
        if invArr[s]! < j then f invArr[s]! else a[s]!
  | 0, _ => by simp
  | j + 1, hj => by
    have ih := order_fold_get f a ha s hs j (by omega)
    have hsz := foldl_set_size (fun i => codeLengthOrder[i]!) f (List.range j) a
    simp only [List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil]
    rw [set!_get! _ _ _ _ (by rw [hsz]; omega), ih]
    by_cases e : codeLengthOrder[j]! = s
    · have := (inv_iff j (by omega) s hs).1 e
      simp only [e, ↓reduceIte, this, show j < j + 1 by omega]
    · have := mt (inv_iff j (by omega) s hs).2 e
      simp only [e, ↓reduceIte]
      by_cases h : invArr[s]! < j
      · simp only [h, ↓reduceIte, show invArr[s]! < j + 1 by omega]
      · simp only [h, ↓reduceIte, show ¬ invArr[s]! < j + 1 by omega]

open TranslatedInflateTableHuffman in
/-- The loop leaves, as the code length code's lengths, those the spec reads. -/
theorem clL_lens (data : ByteArray) (p k : Nat) (la0 : Array UInt16) (hla : 19 ≤ la0.size) (hk : k ≤ 19) :
    lensOf (clL data p k la0 19) 0 19 = clArr data p k := by
  have hsz : (clArr data p k).size = 19 := by
    simp only [clArr]; rw [foldl_set_size (fun i => codeLengthOrder[i]!) (fun i => lsb data (p + 3 * i) 3)]; simp
  apply Array.ext
  · rw [lensOf_size, hsz]
  · intro s h1 h2
    rw [lensOf_size] at h1
    rw [← getElem!_pos _ s (by rw [lensOf_size]; exact h1), ← getElem!_pos _ s h2, lensOf_get _ _ _ _ h1, Nat.zero_add,
      clL, order_fold_get _ _ hla s h1 19 (Nat.le_refl _), clArr, order_fold_get _ _ (by simp) s h1 k hk]
    have := inv_lt s h1
    simp only [this, ↓reduceIte]
    split
    · have := lsb_lt data (p + 3 * invArr[s]!) 3
      simp only [UInt16.toNat_ofNat', Nat.reducePow]
      omega
    · rw [getElem!_pos _ s (by simp; omega)]; simp

/-! ## The literal/length and distance code lengths -/


def readLens (dec : Dec Nat) (total : Nat) : Nat → Array Nat → Dec (Array Nat)
  | 0, _ => throw .outOfFuel
  | fuel + 1, acc => do
    if acc.size ≥ total then return acc
    let sym ← dec
    let acc ← if sym < 16 then pure (acc.push sym)
      else if sym == 16 then do
        if acc.isEmpty then throw .repeatWithoutPrevious
        let n := 3 + (← bits 2)
        pure (acc ++ Array.replicate n acc.back!)
      else if sym == 17 then do
        let n := 3 + (← bits 3)
        pure (acc ++ Array.replicate n 0)
      else do
        let n := 11 + (← bits 7)
        pure (acc ++ Array.replicate n 0)
    if acc.size > total then throw .codeLengthsOverrun
    readLens dec total fuel acc

/-- The extra bits of a repeat code, and the fewest it repeats. -/
def ext (sym : Nat) : Nat := if sym = 16 then 2 else if sym = 17 then 3 else 7
def mn (sym : Nat) : Nat := if sym = 16 ∨ sym = 17 then 3 else 11

theorem readLens_step (dec : Dec Nat) (total f : Nat) (acc : Array Nat) (env : Env) (s : Zlib.State)
    (hlt : acc.size < total) :
    readLens dec total (f + 1) acc env s = match dec env s with
      | .error e s1 => .error e s1
      | .ok sym s1 =>
        if sym < 16 then (if acc.size + 1 > total then .error .codeLengthsOverrun s1
          else readLens dec total f (acc.push sym) env s1)
        else if sym = 16 ∧ acc.size = 0 then .error .repeatWithoutPrevious s1
        else match bits (ext sym) env s1 with
          | .error e s2 => .error e s2
          | .ok x s2 => if acc.size + (mn sym + x) > total then .error .codeLengthsOverrun s2
            else readLens dec total f (acc ++ Array.replicate (mn sym + x) (if sym = 16 then acc[acc.size - 1]! else 0)) env s2 := by
  rw [readLens]
  simp only [Dec.bind_run, show ¬ acc.size ≥ total by omega, ↓reduceIte]
  cases dec env s with
  | error e s1 => rfl
  | ok sym s1 =>
  dsimp only
  by_cases h16 : sym < 16
  · simp only [h16, ↓reduceIte]
    rw [Dec.bind_run, Dec.pure_run]
    dsimp only
    rw [Array.size_push]
    split
    · rw [Dec.bind_run]; rfl
    · rfl
  simp only [h16, ↓reduceIte]
  rcases (show sym = 16 ∨ sym = 17 ∨ sym ≥ 18 by omega) with rfl | rfl | h18
  · by_cases he : acc.size = 0
    · simp [he, Array.isEmpty]
    · have hne : acc.isEmpty = false := by simpa [Array.isEmpty_iff_size_eq_zero] using he
      simp only [hne, Bool.false_eq_true, ↓reduceIte, he, and_false, show ext 16 = 2 from rfl, show mn 16 = 3 from rfl,
        Dec.bind_run, beq_self_eq_true]
      cases bits 2 env s1 with
      | error e s2 => rfl
      | ok x s2 =>
      dsimp only
      rw [Dec.pure_run]
      dsimp only
      by_cases hc : acc.size + (3 + x) > total
      · simp only [Array.size_append, Array.size_replicate, hc, ↓reduceIte, Array.back!]
        rw [Dec.bind_run]; rfl
      · simp only [Array.size_append, Array.size_replicate, hc, ↓reduceIte, Array.back!]
  · simp only [show ¬ (17 = 16) by decide, ↓reduceIte, false_and, show ext 17 = 3 from rfl, show mn 17 = 3 from rfl,
      Dec.bind_run, show ((17 : Nat) == 16) = false from rfl, beq_self_eq_true, Bool.false_eq_true]
    cases bits 3 env s1 with
    | error e s2 => rfl
    | ok x s2 =>
    dsimp only
    rw [Dec.pure_run]
    dsimp only
    by_cases hc : acc.size + (3 + x) > total
    · simp only [Array.size_append, Array.size_replicate, hc, ↓reduceIte]
      rw [Dec.bind_run]; rfl
    · simp only [Array.size_append, Array.size_replicate, hc, ↓reduceIte]
  · have n16 : (sym == 16) = false := by simp; omega
    have n17 : (sym == 17) = false := by simp; omega
    have he7 : ext sym = 7 := by simp only [ext]; split <;> (try split) <;> omega
    have hm11 : mn sym = 11 := by simp only [mn]; split <;> omega
    simp only [show ¬ (sym = 16) by omega, ↓reduceIte, false_and, he7, hm11, Dec.bind_run, n16, n17,
      Bool.false_eq_true]
    cases bits 7 env s1 with
    | error e s2 => rfl
    | ok x s2 =>
    dsimp only
    rw [Dec.pure_run]
    dsimp only
    by_cases hc : acc.size + (11 + x) > total
    · simp only [Array.size_append, Array.size_replicate, hc, ↓reduceIte]
      rw [Dec.bind_run]; rfl
    · simp only [Array.size_append, Array.size_replicate, hc, ↓reduceIte]


def stL (st0 : State) (la : Array UInt16) : State := { st0 with lens := { repr := la, used := Int32.ofNat 320 } }

/-- The arrays a state reads code lengths and their sort into, at the sizes
`read_dynamic_tables` and `load_fixed_tables` read. -/
structure Arrs (st : State) : Prop where
  hl : ∃ la, st.lens = { repr := la, used := Int32.ofNat 320 } ∧ la.size = 320
  hw : ∃ wa, st.work = { repr := wa, used := Int32.ofNat 288 } ∧ wa.size = 288

/-- `la` with the `i` places from `h` set to `v`. -/
def fillL (la : Array UInt16) (h : Nat) (v : UInt16) (i : Nat) : Array UInt16 :=
  ((List.range la.size).map fun k => if h ≤ k ∧ k < h + i then v else la[k]!).toArray

theorem fillL_size (la : Array UInt16) (h : Nat) (v : UInt16) (i : Nat) : (fillL la h v i).size = la.size := by
  simp [fillL]

theorem fillL_get (la : Array UInt16) (h : Nat) (v : UInt16) (k : Nat) (hk : k < la.size) (i : Nat) :
    (fillL la h v i)[k]! = if h ≤ k ∧ k < h + i then v else la[k]! := by
  rw [getElem!_pos (fillL la h v i) k (by rw [fillL_size]; exact hk)]
  simp [fillL]

theorem fillL_zero (la : Array UInt16) (h : Nat) (v : UInt16) : fillL la h v 0 = la := by
  apply Array.ext (fillL_size la h v 0)
  intro k h1 h2
  have := fillL_get la h v k h2 0
  rw [getElem!_pos _ k h1, getElem!_pos la k h2] at this
  rw [this]
  simp only [Nat.add_zero, show ¬ (h ≤ k ∧ k < h) by omega, ↓reduceIte]

/-- The loop's next store. -/
theorem fillL_succ (la : Array UInt16) (h : Nat) (v : UInt16) (i : Nat) :
    fillL la h v (i + 1) = (fillL la h v i).set! (h + i) v := by
  apply Array.ext (by rw [Array.size_set!, fillL_size, fillL_size])
  intro k h1 h2
  rw [fillL_size] at h1
  have e1 := fillL_get la h v k h1 (i + 1)
  have e2 := set!_get! (fillL la h v i) (h + i) k v (by rw [fillL_size]; exact h1)
  rw [fillL_get la h v k h1 i] at e2
  rw [getElem!_pos _ k (by rw [fillL_size]; exact h1)] at e1
  rw [getElem!_pos _ k h2] at e2
  rw [e1, e2]
  by_cases e : h + i = k
  · simp only [e, ↓reduceIte, show h ≤ k ∧ k < h + (i + 1) by omega, and_self]
  · simp only [e, ↓reduceIte]
    by_cases c : h ≤ k ∧ k < h + i
    · simp only [c, show h ≤ k ∧ k < h + (i + 1) by omega, and_self, ↓reduceIte]
    · simp only [c, show ¬ (h ≤ k ∧ k < h + (i + 1)) by omega, ↓reduceIte]

theorem rep_loop_returns (st0 : State) (data : ByteArray) (a pos b : Nat) (la : Array UInt16) (h : Nat) (v : UInt16)
    (r F : Nat) (H : Mem → Prop) (hla : la.size = 320) (hr : h + r ≤ 320) (hF : r < F) :
    Returns F (Wado.loop (seekIn (stL st0 la) data a pos b, Int32.ofNat h, (0 : Int32)) (repPass v (Int32.ofNat r)))
      (0, (seekIn (stL st0 (fillL la h v r)) data a pos b, Int32.ofNat (h + r), Int32.ofNat r)) H := by
  refine loop_returns _ _ (fun i => (seekIn (stL st0 (fillL la h v i)) data a pos b, Int32.ofNat (h + i), Int32.ofNat i))
    r F (by simp [fillL_zero]) hF ?_ ?_
  · intro i hi
    simp only [repPass, i32_lt i r (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
      ↓reduceIte]
    refine Returns.bind (set_returns _ 320 (by rw [fillL_size, hla]) (by decide) (h + i) F (by omega) v H) ?_
    apply Returns.pure_of_eq
    simp only [i32_lit, i32_add, fillL_succ, Nat.add_assoc]
    rfl
  · simp only [repPass, i32_lt r r (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
    exact Returns.pure _ _ _

/-- The bits held once a code of `L` bits is taken with `b` held. -/
def nb (b L : Nat) : Nat := b + 8 * ((L - b + 7) / 8) - L


/-- What the length loop needs of its surroundings: the piece of the input from
byte `a`, and a decoder of the code length code that `decode` follows, `E`
giving each symbol's entry. The decoder reads at most 15 bits, and fails only
for want of input. -/
structure LensCtx (st0 : State) (data : ByteArray) (w : Nat) (input : Input) (a P total R : Nat) (dec : Dec Nat)
    (E : Nat → Nat) (F : Nat) (H : Mem → Prop) : Prop where
  hp : input.block.ptr = Int32.ofNat P
  he : st0.«end» = Int32.ofNat (data.size - a)
  hH : ∀ mem, H mem → Piece data a P mem
  ht : total ≤ 320
  hF : 256 < F
  dec_returns : ∀ (la : Array UInt16) pos b out, FitsIn data a pos b → 8 * a ≤ pos + b →
    Returns F («core:deflate/core:deflate/InflateState::decode» (seekIn (stL st0 la) data a pos b) input 0
        (Int32.ofNat R))
      (match dec ⟨data, w⟩ ⟨pos, out⟩ with
       | .ok s st' => (.Ok (Int32.ofNat (E s)), seekIn (stL st0 la) data a st'.pos (nb b (st'.pos - pos)))
       | .error _ _ => (.Err .TruncatedDeflateData, seekIn (stL st0 la) data a pos (data.size * 8 - pos))) H
  dec_sound : ∀ pos out s st', dec ⟨data, w⟩ ⟨pos, out⟩ = .ok s st' →
    st'.out = out ∧ pos < st'.pos ∧ st'.pos ≤ data.size * 8 ∧ s < 19
  dec_reads : Zlib.Reads.Reads 15 dec
  dec_fails : ∀ env s e s', dec env s = .error e s' → e = .truncated
  val : ∀ pos out s st', dec ⟨data, w⟩ ⟨pos, out⟩ = .ok s st' →
    Returns F («core:deflate/code_val» (Int32.ofNat (E s))) (Int32.ofNat s) H

/-- Where a pass of the loop starts: `acc` read so far, as the first lengths,
the spec's answer `Rs` that of reading on from `pos` with fuel to spare, and
22 bits for each length still to read before bit `B`. -/
def LInv (st0 : State) (data : ByteArray) (a w total : Nat) (out : ByteArray) (dec : Dec Nat)
    (Rs : Zlib.Result (Array Nat)) (B n : Nat) : State × Int32 × Unit' → Prop
  | (state, hv, _) => ∃ (pos b : Nat) (la : Array UInt16) (acc : Array Nat) (f : Nat), n = data.size * 8 - pos ∧
    state = seekIn (stL st0 la) data a pos b ∧ FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧ la.size = 320 ∧
    hv = Int32.ofNat acc.size ∧ acc.size ≤ total ∧
    (∀ k, k < acc.size → la[k]!.toNat = acc[k]! ∧ acc[k]! < 16) ∧ data.size * 8 - pos < f ∧
    Rs = readLens dec total f acc ⟨data, w⟩ ⟨pos, out⟩ ∧ pos + 22 * (total - acc.size) ≤ B

/-- Where the loop leaves: with an error where the spec fails too, short input
where the spec runs out of it, the input ending before bit `B`; or with the
`total` lengths the spec reads. Short input leaves the array the lengths are
read into at its size. -/
def LOut (st0 : State) (data : ByteArray) (a total : Nat) (out : ByteArray)
    (Rs : Zlib.Result (Array Nat)) (B : Nat) : Nat × (State × Int32 × Unit') → Prop
  | (e, (state, _, ret)) => (e = 1 ∧ state.codes = st0.codes ∧ state.«$moved» = st0.«$moved» ∧
      ∃ werr err st, ret = .Err werr ∧ Rs = .error err st ∧ (err = .truncated → werr = .TruncatedDeflateData) ∧
        (werr = .TruncatedDeflateData → (∃ la p b, la.size = 320 ∧ state = seekIn (stL st0 la) data a p b) ∧
          data.size * 8 < B)) ∨
    (e = 0 ∧ ∃ (pos b : Nat) (la : Array UInt16) (acc : Array Nat), state = seekIn (stL st0 la) data a pos b ∧
      FitsIn data a pos b ∧ 8 * a ≤ pos + b ∧ b < 8 ∧ la.size = 320 ∧
      acc.size = total ∧ (∀ k, k < total → la[k]!.toNat = acc[k]! ∧ acc[k]! < 16) ∧ Rs = .ok acc ⟨pos, out⟩)


theorem nb_fits (data : ByteArray) (a pos b pos1 : Nat) (hf : FitsIn data a pos b) (hp : pos ≤ pos1)
    (hle : pos1 ≤ data.size * 8) : FitsIn data a pos1 (nb b (pos1 - pos)) := by
  obtain ⟨h1, h2, h3, h4⟩ := hf
  refine ⟨h1, ?_, ?_, ?_⟩ <;> simp only [nb] <;> omega

theorem push_get! (acc : Array Nat) (x k : Nat) (hk : k < acc.size + 1) :
    (acc.push x)[k]! = if k < acc.size then acc[k]! else x := by
  rw [getElem!_pos _ k (by simpa using hk), Array.getElem_push]
  split
  · rw [getElem!_pos acc k (by omega)]
  · rfl

theorem Returns.bind_iff {F : Nat} {m : M α} {f : α → M β} {a : α} {b : β} {H : Mem → Prop}
    (h1 : Returns F m a H) : Returns F (m >>= f) b H ↔ Returns F (f a) b H := by
  refine ⟨fun h mem hm => ?_, Returns.bind h1⟩
  have e := h mem hm
  change (do let (a, s) ← m mem F; f a s F : Except Trap (β × Mem)) = _ at e
  rwa [h1 mem hm] at e

theorem ext_i32 (sym : Nat) (h1 : 16 ≤ sym) (h2 : sym < 19) :
    (if (Int32.ofNat sym == Int32.ofNat 16) = true then Int32.ofNat 2
      else if (Int32.ofNat sym == Int32.ofNat 17) = true then Int32.ofNat 3 else Int32.ofNat 7) =
      Int32.ofNat (ext sym) := by
  rcases (show sym = 16 ∨ sym = 17 ∨ sym = 18 by omega) with rfl | rfl | rfl <;> decide

theorem mn_i32 (sym : Nat) (h1 : 16 ≤ sym) (h2 : sym < 19) :
    (if (Int32.ofNat sym == Int32.ofNat 18) = true then Int32.ofNat 11 else Int32.ofNat 3) = Int32.ofNat (mn sym) := by
  rcases (show sym = 16 ∨ sym = 17 ∨ sym = 18 by omega) with rfl | rfl | rfl <;> decide

theorem ext_le (sym : Nat) : 2 ≤ ext sym ∧ ext sym ≤ 7 ∧ mn sym ≤ 11 := by
  simp only [ext, mn]; split <;> (try split) <;> (try split) <;> omega

theorem seekIn_stL_lens (st0 : State) (la : Array UInt16) (data : ByteArray) (a pos b : Nat) :
    (seekIn (stL st0 la) data a pos b).lens = { repr := la, used := Int32.ofNat 320 } := rfl

theorem app_get! (acc : Array Nat) (r x k : Nat) (hk : k < acc.size + r) :
    (acc ++ Array.replicate r x)[k]! = if k < acc.size then acc[k]! else x := by
  rw [getElem!_pos _ k (by simpa using hk), Array.getElem_append]
  split
  · rw [getElem!_pos acc k (by omega)]
  · simp

theorem lens_pass {st0 : State} {data : ByteArray} {w : Nat} {input : Input} {a P total R : Nat} {dec : Dec Nat}
    {E : Nat → Nat} {F : Nat} {H : Mem → Prop} (c : LensCtx st0 data w input a P total R dec E F H) (out : ByteArray)
    (Rs : Zlib.Result (Array Nat)) (n : Nat) (s : State × Int32 × Unit')
    (B : Nat) (hI : LInv st0 data a w total out dec Rs B n s) :
    ∃ r, Returns F (lensPass input (Int32.ofNat total) (Int32.ofNat R) s) r H ∧
      (match r with
       | .next s' => ∃ n', n' < n ∧ LInv st0 data a w total out dec Rs B n' s'
       | .done e z => LOut st0 data a total out Rs B (e, z)) := by
  obtain ⟨state, hv, ret⟩ := s
  obtain ⟨pos, b, la, acc, f, rfl, rfl, hf, hlo, hb8, hla, rfl, hat, hpre, hfuel, hRs, hB⟩ := hI
  obtain ⟨f, rfl⟩ : ∃ f', f = f' + 1 := ⟨f - 1, by omega⟩
  have ht := c.ht
  have hF := c.hF
  have ht31 : total < 2 ^ 31 := by omega
  by_cases hdone : acc.size = total
  · refine ⟨.done 0 (seekIn (stL st0 la) data a pos b, Int32.ofNat acc.size, ret), ?_, ?_⟩
    · simp only [lensPass, hdone, i32_lt total total ht31 ht31, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
      exact Returns.pure _ _ _
    · refine .inr ⟨rfl, pos, b, la, acc, rfl, hf, hlo, hb8, hla, hdone, fun k hk => hpre k (by omega), ?_⟩
      rw [hRs, readLens]
      simp only [show acc.size ≥ total by omega, ↓reduceIte]
      rfl
  have hlt : acc.size < total := by omega
  rw [readLens_step dec total f acc _ _ hlt] at hRs
  have hdec := c.dec_returns la pos b out hf hlo
  simp only [lensPass, i32_lt acc.size total (by omega) ht31, hlt, decide_true, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte]
  rcases hd : dec ⟨data, w⟩ ⟨pos, out⟩ with ⟨sym, st1⟩ | ⟨e, st1⟩
  rotate_left
  · rw [hd] at hdec hRs
    refine ⟨.done 1 (seekIn (stL st0 la) data a pos (data.size * 8 - pos), Int32.ofNat acc.size,
      .Err .TruncatedDeflateData), Returns.bind hdec (Returns.pure _ _ _), .inl ⟨rfl, rfl, rfl, _, e, _, rfl, hRs,
        fun _ => rfl, fun _ => ⟨⟨la, _, _, hla, rfl⟩, by
          have := (c.dec_reads ⟨data, w⟩ ⟨pos, out⟩).2 st1 (by rw [← c.dec_fails _ _ _ _ hd]; exact hd)
          dsimp only at this; omega⟩⟩⟩
  rw [hd] at hdec hRs
  obtain ⟨hout, hpp, hple, hs19⟩ := c.dec_sound pos out sym st1 hd
  have hval := c.val pos out sym st1 hd
  have hp15 := (c.dec_reads ⟨data, w⟩ ⟨pos, out⟩).1 sym st1 hd
  obtain ⟨pos1, out1⟩ := st1
  dsimp only at hout hpp hple hdec hRs hp15
  subst hout
  have hf1 := nb_fits data a pos b pos1 hf (by omega) hple
  have hlo1 : 8 * a ≤ pos1 + nb b (pos1 - pos) := by simp only [nb]; omega
  by_cases h16 : sym < 16
  · simp only [h16, ↓reduceIte, show ¬ acc.size + 1 > total by omega] at hRs
    refine ⟨.next (seekIn (stL st0 (la.set! acc.size (UInt16.ofNat sym))) data a pos1 (nb b (pos1 - pos)),
      Int32.ofNat (acc.size + 1), ret), ?_, ?_⟩
    · refine Returns.bind hdec ?_
      dsimp only
      refine Returns.bind hval ?_
      simp only [i32_lit, i32_lt sym 16 (by omega) (by decide), h16, decide_true, ↓reduceIte]
      refine Returns.bind (set_returns la 320 hla (by decide) acc.size F (by omega) _ H) ?_
      simp only [cast_i32_u16 sym (by omega)]
      apply Returns.pure_of_eq
      simp only [i32_add]
      rfl
    · refine ⟨data.size * 8 - pos1, by omega, pos1, nb b (pos1 - pos), la.set! acc.size (UInt16.ofNat sym),
        acc.push sym, f, rfl, rfl, hf1, hlo1, by simp only [nb]; omega, by simp [hla], by simp, by simp; omega,
        fun k hk => ?_, by omega, hRs, by simp; omega⟩
      rw [Array.size_push] at hk
      rw [set!_get! _ _ _ _ (by omega)]
      rw [push_get! acc sym k hk]
      by_cases e : acc.size = k
      · subst e
        simp only [↓reduceIte, Nat.lt_irrefl, UInt16.toNat_ofNat', Nat.reducePow]
        omega
      · simp only [e, ↓reduceIte, show k < acc.size by omega]
        exact hpre k (by omega)
  simp only [h16, ↓reduceIte] at hRs
  simp only [Returns.bind_iff hdec]
  simp only [Returns.bind_iff hval, i32_lit]
  simp only [ext_i32 sym (by omega) hs19, mn_i32 sym (by omega) hs19]
  simp only [i32_lt sym 16 (by omega) (by decide), h16, decide_false, Bool.false_eq_true, ↓reduceIte,
    i32_beq sym 16 (by omega) (by decide), i32_beq acc.size 0 (by omega) (by decide)]
  have hx := ext_le sym
  have hmn : 3 ≤ mn sym := by simp only [mn]; split <;> omega
  have hN := Returns.mono (need_bits_checked_in_returns (stL st0 la) data input P a pos1 (nb b (pos1 - pos)) (ext sym) F
    c.hp hf1 hlo1 c.he (by omega) (by have := c.hF; omega)) c.hH
  simp only [Returns.bind_iff hN]
  by_cases htr : pos1 + ext sym ≤ data.size * 8
  · simp only [htr, ↓reduceIte]
    obtain ⟨b2, hb2⟩ : ∃ b2, b2 = nb b (pos1 - pos) + 8 * ((ext sym - nb b (pos1 - pos) + 7) / 8) := ⟨_, rfl⟩
    rw [← hb2]
    have hf2 : FitsIn data a pos1 b2 := by
      obtain ⟨h1, h2, h3, h4⟩ := hf1
      exact ⟨h1, by omega, by omega, by omega⟩
    have hlo2 : 8 * a ≤ pos1 + ext sym + (b2 - ext sym) := by omega
    have hT := take_bits_in_returns (stL st0 la) data a pos1 b2 (ext sym) F H hf2 (by omega) (by omega)
    simp only [Returns.bind_iff hT]
    rw [bits_run data w (ext sym) ⟨pos1, out1⟩ htr] at hRs
    dsimp only at hRs
    obtain ⟨x, hxd⟩ : ∃ x, x = lsb data pos1 (ext sym) := ⟨_, rfl⟩
    rw [← hxd] at hRs ⊢
    have hx128 : x < 128 := by
      have := lsb_lt data pos1 (ext sym)
      have : 2 ^ ext sym ≤ 2 ^ 7 := Nat.pow_le_pow_right (by decide) hx.2.1
      omega
    simp only [i32_add, i32_lt total (acc.size + (mn sym + x)) ht31 (by omega)]
    by_cases hz : sym = 16 ∧ acc.size = 0
    · simp only [hz.1, hz.2, decide_true, ↓reduceIte, and_self] at hRs ⊢
      exact ⟨_, Returns.pure _ _ _, .inl ⟨rfl, rfl, rfl, _, _, _, rfl, hRs, nofun, nofun⟩⟩
    have hcond : (if decide (sym = 16) = true then decide (acc.size = 0) else false) = false := by
      by_cases e : sym = 16
      · simp only [e, decide_true, ↓reduceIte, decide_eq_false_iff_not]; omega
      · simp only [e, decide_false, Bool.false_eq_true, ↓reduceIte]
    simp only [hz, ↓reduceIte] at hRs
    simp only [hcond, Bool.false_eq_true, ↓reduceIte]
    by_cases ho : total < acc.size + (mn sym + x)
    · simp only [ho, decide_true, ↓reduceIte] at hRs ⊢
      exact ⟨_, Returns.pure _ _ _, .inl ⟨rfl, rfl, rfl, _, _, _, rfl, hRs, nofun, nofun⟩⟩
    simp only [ho, decide_false, Bool.false_eq_true, ↓reduceIte] at hRs ⊢
    have hr320 : acc.size + (mn sym + x) ≤ 320 := by omega
    have key : ∀ v : UInt16, v.toNat = (if sym = 16 then acc[acc.size - 1]! else 0) →
        ∃ n', n' < data.size * 8 - pos ∧ LInv st0 data a w total out1 dec Rs B n'
          (seekIn (stL st0 (fillL la acc.size v (mn sym + x))) data a (pos1 + ext sym) (b2 - ext sym),
           Int32.ofNat (acc.size + (mn sym + x)), ret) := by
      intro v hv
      refine ⟨data.size * 8 - (pos1 + ext sym), by omega, pos1 + ext sym, b2 - ext sym,
        fillL la acc.size v (mn sym + x),
        acc ++ Array.replicate (mn sym + x) (if sym = 16 then acc[acc.size - 1]! else 0), f, rfl, rfl, ?_, hlo2,
        by simp only [nb] at hb2; omega, by rw [fillL_size, hla], by simp, by simp; omega, fun k hk => ?_, by omega,
        hRs, by simp; omega⟩
      · obtain ⟨h1, h2, h3, h4⟩ := hf2
        exact ⟨h1, by omega, by omega, by omega⟩
      · simp only [Array.size_append, Array.size_replicate] at hk
        rw [fillL_get la acc.size v k (by omega), app_get! acc _ _ k hk]
        by_cases hk' : k < acc.size
        · simp only [show ¬ (acc.size ≤ k ∧ k < acc.size + (mn sym + x)) by omega, ↓reduceIte, hk']
          exact hpre k hk'
        · simp only [show acc.size ≤ k ∧ k < acc.size + (mn sym + x) by omega, ↓reduceIte, hk']
          refine ⟨hv, ?_⟩
          split
          · exact (hpre _ (by omega)).2
          · omega
    by_cases e : sym = 16
    · have hpe := hpre (acc.size - 1) (by omega)
      simp only [show decide (sym = 16) = true from decide_eq_true e, ↓reduceIte]
      refine ⟨_, Returns.bind ?_ (Returns.bind (rep_loop_returns st0 data a (pos1 + ext sym) (b2 - ext sym) la acc.size
        la[acc.size - 1]! (mn sym + x) F H hla hr320 (by omega)) (Returns.pure _ _ _)), key _ ?_⟩
      · simp only [seekIn_stL_lens, i32_sub acc.size 1 (by omega)]
        exact get_returns la 320 hla (by decide) _ F (by omega) H
      · simp only [e, ↓reduceIte]; exact hpe.1
    · simp only [show decide (sym = 16) = false from decide_eq_false e, Bool.false_eq_true, ↓reduceIte]
      refine ⟨_, Returns.bind (Returns.pure _ _ _) (Returns.bind (rep_loop_returns st0 data a (pos1 + ext sym)
        (b2 - ext sym) la acc.size 0 (mn sym + x) F H hla hr320 (by omega)) (Returns.pure _ _ _)), key 0 ?_⟩
      simp only [e, ↓reduceIte]; rfl
  · simp only [htr, ↓reduceIte]
    refine ⟨_, Returns.pure _ _ _, .inl ⟨rfl, rfl, rfl, ?_⟩⟩
    by_cases hz : sym = 16 ∧ acc.size = 0
    · simp only [hz, and_self, ↓reduceIte] at hRs
      exact ⟨_, _, _, rfl, hRs, nofun, fun _ => ⟨⟨la, _, _, hla, rfl⟩, by omega⟩⟩
    · simp only [hz, ↓reduceIte, bits_trunc data w (ext sym) ⟨pos1, out1⟩ hple (by dsimp only; omega)] at hRs
      exact ⟨_, _, _, rfl, hRs, fun _ => rfl, fun _ => ⟨⟨la, _, _, hla, rfl⟩, by omega⟩⟩

theorem lens_loop {st0 : State} {data : ByteArray} {w : Nat} {input : Input} {a P total R : Nat} {dec : Dec Nat}
    {E : Nat → Nat} {F : Nat} {H : Mem → Prop} (c : LensCtx st0 data w input a P total R dec E F H) (out : ByteArray)
    (Rs : Zlib.Result (Array Nat)) (n : Nat) (s : State × Int32 × Unit')
    (B : Nat) (hI : LInv st0 data a w total out dec Rs B n s) (hn : n < F) :
    Reaches F (Wado.loop s (lensPass input (Int32.ofNat total) (Int32.ofNat R))) H
      (fun r mem => LOut st0 data a total out Rs B r ∧ H mem) := by
  refine (loop_measure (lensPass input (Int32.ofNat total) (Int32.ofNat R))
    (fun n s mem => LInv st0 data a w total out dec Rs B n s ∧ H mem)
    (fun r mem => LOut st0 data a total out Rs B r ∧ H mem)
    F (fun n s mem hm => ?_) n s hn).mono (fun mem hm => ⟨hI, hm⟩) (fun _ _ h => h)
  obtain ⟨r, hy, hr⟩ := lens_pass c out Rs n s B hm.1
  refine ⟨r, mem, hy mem hm.2, ?_⟩
  cases r with
  | next s' => obtain ⟨n', h1, h2⟩ := hr; exact ⟨n', h1, h2, hm.2⟩
  | done e z => exact ⟨hr, hm.2⟩

/-! ## The code length code's decoders -/

open TranslatedInflateTable TranslatedInflateDecode TranslatedInflateTableEdge


/-- With no code at all, every entry is `invalid`, which `decode` takes as a
one-bit code: it returns `invalid` wherever a bit is left. -/
theorem decode_empty_returns (st : State) (data : ByteArray) (input : Input) (P Q a ts pos b F : Nat)
    (f : Nat → Option Nat) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Piece data a P mem ∧ Words Q f mem)
    (hf0 : f ts = some invalid) (hf1 : f (ts + 1) = some invalid)
    (hp : input.block.ptr = Int32.ofNat P) (hq : st.codes.block.ptr = Int32.ofNat Q)
    (he : st.«end» = Int32.ofNat (data.size - a)) (hlo : 8 * a ≤ pos + b) (hf : FitsIn data a pos b) (hF : 8 < F) :
    Returns F («core:deflate/core:deflate/InflateState::decode» (seekIn st data a pos b) input (Int32.ofNat ts)
        (Int32.ofNat 1))
      (if pos + 1 ≤ data.size * 8 then (.Ok (Int32.ofNat invalid), seekIn st data a (pos + 1) (nb b 1))
       else (.Err .TruncatedDeflateData, seekIn st data a pos (data.size * 8 - pos))) H := by
  simp only [«core:deflate/core:deflate/InflateState::decode»]
  have hHi : ∀ mem, H mem → Piece data a P mem :=
    fun mem hm => (hH mem hm).1
  have hlook : ∀ m, FitsIn data a pos m → Returns F («core:deflate/decode_entry» st.codes (Int32.ofNat ts) (Int32.ofNat 1)
      (UInt64.ofNat (lsb data pos m))) (Int32.ofNat invalid, Int32.ofNat 1) H := fun m hm => by
    have hv : f (ts + lsb data pos m % 2 ^ 1) = some (pack 64 1 0) := by
      rcases Nat.mod_two_eq_zero_or_one (lsb data pos m) with h | h <;> simp only [Nat.pow_one, h, Nat.add_zero] <;>
        assumption
    exact decode_entry_root st.codes Q ts 1 _ F f H (fun mem hm => (hH mem hm).2) hq (by decide)
      (lsb_lt_pow data pos m 64 hm.2.2.2) 64 1 0 hv (.inr (by decide)) (by decide) (by decide) (by decide)
  have pass := fun m ret (hm : FitsIn data a pos m) (hlm : 8 * a ≤ pos + m) =>
    decode_pass_in st data input P a ts 1 pos m F H hHi hp he hlm hF ret invalid 1 hm (Nat.le_refl _) (by decide)
      (hlook m hm)
  obtain ⟨hs31, ha, hw, hb⟩ := hf
  by_cases hb1 : 1 ≤ b
  · have := pass b default ⟨hs31, ha, hw, hb⟩ hlo
    simp only [hb1, ↓reduceIte] at this
    simp only [show pos + 1 ≤ data.size * 8 by omega, ↓reduceIte, nb, show b + 8 * ((1 - b + 7) / 8) - 1 = b - 1 by omega]
    exact Returns.bind (loop_leaves (H := H) _ _ (fun _ => (seekIn st data a pos b, default)) 0 F 1 _ rfl (by omega)
      (fun i h => absurd h (Nat.not_lt_zero _)) this) (Returns.pure _ _ _)
  have hb0 : b = 0 := by omega
  subst hb0
  by_cases hin : pos + 1 ≤ data.size * 8
  · have h0 := pass 0 default ⟨hs31, ha, hw, hb⟩ hlo
    have h8 := pass 8 default ⟨hs31, by omega, by omega, by omega⟩ (by omega)
    simp only [show ¬ (1 ≤ 0) by omega, ↓reduceIte, show pos + (0 + 1) ≤ data.size * 8 by omega] at h0
    simp only [show 1 ≤ 8 by omega, ↓reduceIte] at h8
    simp only [hin, ↓reduceIte, nb]
    exact Returns.bind (loop_leaves (H := H) _ _ (fun i => (seekIn st data a pos (8 * i), default)) 1 F 1 _ rfl
      (by omega) (fun i h => by obtain rfl : i = 0 := by omega
                                exact h0) h8) (Returns.pure _ _ _)
  · have h0 := pass 0 default ⟨hs31, ha, hw, hb⟩ hlo
    simp only [show ¬ (1 ≤ 0) by omega, ↓reduceIte, show ¬ pos + (0 + 1) ≤ data.size * 8 by omega] at h0
    simp only [hin, ↓reduceIte]
    exact Returns.bind (loop_leaves (H := H) _ _ (fun _ => (seekIn st data a pos 0, default)) 0 F 1 _ rfl (by omega)
      (fun i h => absurd h (Nat.not_lt_zero _)) h0) (Returns.pure _ _ _)

theorem code_val_returns (o b v F : Nat) (H : Mem → Prop) (ho : o < 256) (hb : b < 256) (hv : v < 32768) :
    Returns F («core:deflate/code_val» (Int32.ofNat (pack o b v))) (Int32.ofNat v) H := by
  simp only [«core:deflate/code_val», i32_lit, val_of_pack o b v ho hb hv]
  exact Returns.pure _ _ _

open TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTablePre in
/-- A complete code length code: `decode` follows the spec's. -/
theorem lens_ctx_complete {wa0 : Array UInt16} {lc : Array UInt16} (h : Complete 0 7 lc 0 19 wa0)
    (st0 : State) (data : ByteArray) (w : Nat) (input : Input) (a P Q total F : Nat) (H : Mem → Prop)
    (hp : input.block.ptr = Int32.ofNat P) (hq : st0.codes.block.ptr = Int32.ofNat Q)
    (he : st0.«end» = Int32.ofNat (data.size - a))
    (hH : ∀ mem, H mem → Piece data a P mem ∧
      Words Q (tabOf 0 7 0 lc 0 19 wa0) mem)
    (ht : total ≤ 320) (hF : 256 < F) :
    LensCtx st0 data w input a P total (rootOf 7 (cntOf lc 0 19)) (Huffman.ofLengths (lensOf lc 0 19)).decode
      (fun s => decEnt 0 (rootOf 7 (cntOf lc 0 19)) (lensOf lc 0 19)[s]! s) F H where
  hp := hp
  he := he
  hH := fun mem hm => (hH mem hm).1
  ht := ht
  hF := hF
  dec_returns la pos b out hf hlo := by
    have := decode_in_returns h (stL st0 la) data input P Q a 0 pos b F w out H hH hp hq he hlo hf (by omega)
    cases hr : (Huffman.ofLengths (lensOf lc 0 19)).decode ⟨data, w⟩ ⟨pos, out⟩ with
    | error e _ => rw [hr] at this; exact this
    | ok s st' =>
      obtain ⟨-, -, -, rfl, -, -⟩ := Canonical.decode_sound (lensOf lc 0 19) data pos out s st' hr
      rw [hr] at this
      simp only [nb, Nat.add_sub_cancel_left]
      exact this
  dec_reads := Zlib.Reads.decode_reads _
  dec_fails _ _ e _ hr := h.fails _ _ _ e _ hr
  dec_sound pos out s st' hr := by
    obtain ⟨hs, hL1, -, rfl, -, hin⟩ := Canonical.decode_sound (lensOf lc 0 19) data pos out s st' hr
    rw [lensOf_size] at hs
    exact ⟨rfl, by dsimp only; omega, by dsimp only; omega, hs⟩
  val pos out s st' hr := by
    have hs := (Canonical.decode_sound (lensOf lc 0 19) data pos out s st' hr).1
    rw [lensOf_size] at hs
    have := h.len_le s hs
    simp only [decEnt, symEnt, ↓reduceIte]
    exact code_val_returns _ _ _ F H (by decide) (by split <;> omega) (by omega)

/-- The decoder a code length code of no codes leaves: every bit read is the
symbol 0. -/
def dec0 : Dec Nat := fun env s =>
  if s.pos + 1 ≤ env.input.size * 8 then .ok 0 { s with pos := s.pos + 1 } else .error .truncated s

theorem lens_ctx_empty (st0 : State) (data : ByteArray) (w : Nat) (input : Input) (a P Q total F : Nat)
    (f : Nat → Option Nat) (H : Mem → Prop)
    (hp : input.block.ptr = Int32.ofNat P) (hq : st0.codes.block.ptr = Int32.ofNat Q)
    (he : st0.«end» = Int32.ofNat (data.size - a))
    (hH : ∀ mem, H mem → Piece data a P mem ∧ Words Q f mem)
    (hf0 : f 0 = some invalid) (hf1 : f 1 = some invalid) (ht : total ≤ 320) (hF : 256 < F) :
    LensCtx st0 data w input a P total 1 dec0 (fun _ => invalid) F H where
  hp := hp
  he := he
  hH := fun mem hm => (hH mem hm).1
  ht := ht
  hF := hF
  dec_returns la pos b out hf hlo := by
    have := decode_empty_returns (stL st0 la) data input P Q a 0 pos b F f H hH hf0 hf1 hp hq he hlo hf (by omega)
    by_cases hin : pos + 1 ≤ data.size * 8
    · simp only [hin, ↓reduceIte] at this
      simp only [dec0, hin, ↓reduceIte, Nat.add_sub_cancel_left]
      exact this
    · simp only [hin, ↓reduceIte] at this
      simp only [dec0, hin, ↓reduceIte]
      exact this
  dec_reads env s := by
    simp only [dec0]
    split
    · exact ⟨fun _ _ hr => (by cases hr; show s.pos + 1 ≤ s.pos + 15; omega), fun _ hr => nomatch hr⟩
    · exact ⟨fun _ _ hr => (nomatch hr), fun _ _ => by omega⟩
  dec_fails env s e s' hr := by
    simp only [dec0] at hr
    split at hr
    · cases hr
    · cases hr; rfl
  dec_sound pos out s st' hr := by
    simp only [dec0] at hr
    split at hr
    · cases hr; exact ⟨rfl, by dsimp only; omega, by dsimp only; omega, by decide⟩
    · cases hr
  val pos out s st' hr := by
    simp only [dec0] at hr
    split at hr
    · cases hr; exact code_val_returns 64 1 0 F H (by decide) (by decide) (by decide)
    · cases hr

theorem readLengths_eq (cl : Huffman) (total : Nat) :
    ∀ f acc, readLengths cl total f acc = readLens cl.decode total f acc
  | 0, _ => rfl
  | f + 1, acc => by simp only [readLengths, readLens, readLengths_eq cl total f]

/-- `dec0` reads only zeros. -/
theorem readLens_dec0 (total : Nat) : ∀ f (acc : Array Nat) env s acc' s', (∀ k, k < acc.size → acc[k]! = 0) →
    readLens dec0 total f acc env s = .ok acc' s' → ∀ k, k < acc'.size → acc'[k]! = 0
  | 0, _, _, _, _, _, _, h => by cases h
  | f + 1, acc, env, s, acc', s', h0, h => by
    by_cases hge : acc.size ≥ total
    · rw [readLens] at h
      simp only [hge, ↓reduceIte] at h
      cases h
      exact h0
    rw [readLens_step dec0 total f acc env s (by omega)] at h
    by_cases hin : s.pos + 1 ≤ env.input.size * 8
    · rw [show dec0 env s = .ok 0 { s with pos := s.pos + 1 } by simp only [dec0, hin, ↓reduceIte]] at h
      simp only [show (0 : Nat) < 16 by decide, ↓reduceIte] at h
      split at h
      · cases h
      · refine readLens_dec0 total f _ env _ acc' s' (fun k hk => ?_) h
        rw [Array.size_push] at hk
        rw [push_get! acc 0 k hk]
        split
        · exact h0 k (by omega)
        · rfl
    · rw [show dec0 env s = .error .truncated s by simp only [dec0, hin, ↓reduceIte]] at h
      cases h

end TranslatedInflateDynamic
