import TranslatedInflateDecode

/-!
# `Output`, as `wado lean` translates it, is the spec's `emit` and `copyBack`
-/

open Wado Translated Zlib TranslatedInflateBits

namespace TranslatedInflateOutput

/-! ## The spec -/

/-- `out` with `n` bytes appended, each the byte `dist` before it. -/
def copied (out : ByteArray) (dist : Nat) : Nat → ByteArray
  | 0 => out
  | n + 1 => (copied out dist n).push (copied out dist n)[(copied out dist n).size - dist]!

theorem foldl_copied (out : ByteArray) (dist : Nat) :
    ∀ n, (List.range' 0 n).foldl (fun s _ => s.push s[s.size - dist]!) out = copied out dist n
  | 0 => rfl
  | n + 1 => by
    rw [List.range'_1_concat, List.foldl_append, foldl_copied out dist n]
    rfl

theorem copyBack_ok (dist len : Nat) (input : ByteArray) (w pos : Nat) (out : ByteArray)
    (h1 : dist ≤ out.size) (h2 : dist ≤ w) :
    copyBack dist len ⟨input, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos, copied out dist len⟩) := by
  unfold copyBack
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, Std.Legacy.Range.size,
    Nat.sub_zero, Nat.add_sub_cancel, Nat.div_one, foldl_copied, pure_bind]
  simp [show ¬ dist > out.size by omega, show ¬ dist > w by omega, get, getThe, MonadStateOf.get,
    StateT.get, read, readThe, MonadReaderOf.read, ReaderT.read, set, MonadStateOf.set,
    StateT.set, modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, bind, ReaderT.bind, StateT.bind,
    Except.bind, pure, StateT.pure, Except.pure, monadLift, MonadLift.monadLift, liftM]

theorem copyBack_far (dist len : Nat) (input : ByteArray) (w pos : Nat) (out : ByteArray)
    (h : out.size < dist ∨ w < dist) :
    copyBack dist len ⟨input, w⟩ ⟨pos, out⟩ = .error .distanceTooFar := by
  unfold copyBack
  rcases h with h | h <;>
  simp [h, get, getThe, MonadStateOf.get, StateT.get, read, readThe, MonadReaderOf.read, ReaderT.read, bind,
    ReaderT.bind, StateT.bind, Except.bind, pure, StateT.pure, Except.pure, monadLift, MonadLift.monadLift, liftM,
    throw, throwThe, MonadExceptOf.throw, StateT.lift]

theorem emit_ok (b : UInt8) (env : Env) (pos : Nat) (out : ByteArray) :
    emit b env ⟨pos, out⟩ = .ok ((), ⟨pos, out.push b⟩) := by
  simp [emit, modify, modifyGet, MonadStateOf.modifyGet, StateT.modifyGet, monadLift, MonadLift.monadLift,
    pure, Except.pure]

theorem copied_size (out : ByteArray) (dist : Nat) : ∀ n, (copied out dist n).size = out.size + n
  | 0 => rfl
  | n + 1 => by rw [copied, ByteArray.size_push, copied_size out dist n]; rfl

theorem copied_prefix (out : ByteArray) (dist n : Nat) :
    ∀ d q, q < out.size + n → (copied out dist (n + d))[q]! = (copied out dist n)[q]!
  | 0, _, _ => rfl
  | d + 1, q, hq => by
    rw [← Nat.add_assoc, copied, ByteArray.getElem!_push_lt _ _ _ (by rw [copied_size]; omega),
      copied_prefix out dist n d q hq]

/-- Each byte past `out` is the one `dist` before it. -/
theorem copied_back (out : ByteArray) (dist : Nat) (h1 : 1 ≤ dist) (h2 : dist ≤ out.size) :
    ∀ n q, out.size ≤ q → q < out.size + n → (copied out dist n)[q]! = (copied out dist n)[q - dist]!
  | 0, _, _, _ => by omega
  | n + 1, q, hlo, hq => by
    have hs := copied_size out dist n
    rw [copied, ByteArray.getElem!_push_lt _ _ (q - dist) (by omega)]
    by_cases hqn : q = out.size + n
    · subst hqn
      rw [← hs, ByteArray.getElem!_push_eq]
    · rw [ByteArray.getElem!_push_lt _ _ _ (by omega), copied_back out dist h1 h2 n q hlo (by omega)]

/-! ## The output's memory -/

/-- The output's block of `cap` bytes at `P` is in memory, and `Fr` holds of
the rest of it. -/
def Blk (P cap : Nat) (Fr : Mem → Prop) (mem : Mem) : Prop :=
  P + cap ≤ mem.bytes.size ∧ P + cap ≤ mem.written.size ∧ P + cap ≤ 2 ^ 32 ∧ Fr mem

/-- `Fr` survives a store into the block. -/
def BlkFramed (P cap : Nat) (Fr : Mem → Prop) : Prop :=
  ∀ a w n mem mem', P ≤ a → a + w ≤ P + cap → Stored a w n mem mem' → Fr mem → Fr mem'

/-- The block holds the spec's output `out` from `s`, where the output starts. -/
def Outs (P cap s : Nat) (out : ByteArray) (Fr : Mem → Prop) (mem : Mem) : Prop :=
  Blk P cap Fr mem ∧ Holds (P + s) out 0 out.size mem

theorem cast_i32_u8 (n : Nat) (h : n < 2 ^ 8) : (Wado.cast (Int32.ofNat n) : UInt8) = UInt8.ofNat n := by
  have h31 : n < 2 ^ 31 := by omega
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.toInt_ofNat_of_lt h31, UInt8.ofInt]
  congr 1; omega

/-- A store into the block keeps it in memory. -/
theorem store_blk [Bits α] (P cap a : Nat) (v : α) (F : Nat) (Fr : Mem → Prop) (Q : Mem → Prop)
    (hFr : BlkFramed P cap Fr) (ha : a + Bits.width α ≤ cap) (hw : 0 < Bits.width α) :
    Runs F (Builtin.store (Int32.ofNat (P + a)) v) ()
      (fun mem => Blk P cap Fr mem ∧ Q mem)
      (fun mem' => ∃ mem, Q mem ∧ Stored (P + a) (Bits.width α) (Bits.toNat v) mem mem' ∧ Blk P cap Fr mem') := by
  intro mem ⟨⟨h1, h2, h3, hf⟩, hq⟩
  have hA : address (Int32.ofNat (P + a)) = P + a := by
    show (P + a) % 2 ^ 32 = _
    exact Nat.mod_eq_of_lt (by omega)
  obtain ⟨mem', e, m0, hm0, hs⟩ := store_runs (Int32.ofNat (P + a)) v F (fun m => m = mem)
    (fun m hm => by subst hm; rw [hA]; exact ⟨by omega, by omega⟩) mem rfl
  rw [hA, hm0] at hs
  have ⟨s1, s2, _⟩ := hs
  exact ⟨mem', e, mem, hq, hs, by omega, by omega, h3, hFr _ _ _ _ _ (by omega) (by omega) hs hf⟩

/-! ## Literals -/

/-- A literal below `max` is the spec's `emit`. -/
theorem literal_runs (o : «core:zlib/Output») (P cap s mx c F : Nat) (out : ByteArray) (Fr : Mem → Prop)
    (env : Env) (pos : Nat) (hFr : BlkFramed P cap Fr)
    (hp : o.bytes.block.ptr = Int32.ofNat P) (hl : o.len = Int32.ofNat (s + out.size)) (hm : o.max = Int32.ofNat mx)
    (hmx : s + out.size < mx) (h31 : mx < 2 ^ 31) (hroom : s + out.size < cap) (hc : c < 256) :
    emit (UInt8.ofNat c) env ⟨pos, out⟩ = .ok ((), ⟨pos, out.push (UInt8.ofNat c)⟩) ∧
    Runs F («core:zlib/core:zlib/Output::literal» o (Int32.ofNat c))
      (.Ok, { o with len := Int32.ofNat (s + out.size + 1) })
      (Outs P cap s out Fr) (Outs P cap s (out.push (UInt8.ofNat c)) Fr) := by
  refine ⟨emit_ok _ _ _ _, ?_⟩
  simp (disch := omega) only [«core:zlib/core:zlib/Output::literal», «core:linear/core:linear/LinearArray<u8>::set$unchecked», hl, hm,
    i32_beq, show s + out.size ≠ mx by omega, decide_false, Bool.false_eq_true, ↓reduceIte,
    hp, Builtin.size_of, show Bits.width UInt8 = 1 from rfl, i32_mul, Nat.mul_one, cast_i32_u8 c hc, pure_bind,
    i32_lit, i32_add, bind_assoc]
  refine Runs.bind (Runs.mono (store_blk P cap (s + out.size) (UInt8.ofNat c) F Fr (Holds (P + s) out 0 out.size)
    hFr (by show _ + 1 ≤ _; omega) (by decide)) (fun _ h => h) (fun _ h => h)) ?_
  intro mem ⟨mem0, hh, hs, hb⟩
  refine ⟨mem, rfl, hb, ?_⟩
  obtain ⟨-, -, -, -, -, hj⟩ := hs
  obtain ⟨hz, h32, hk⟩ := hh
  obtain ⟨hb1, -, hb3, -⟩ := id hb
  refine ⟨by rw [ByteArray.size_push]; omega, by rw [ByteArray.size_push]; omega, fun k _ hk2 => ?_⟩
  rw [ByteArray.size_push] at hk2
  have := hj (P + s + k)
  by_cases hkn : k = out.size
  · subst hkn
    simp only [show P + (s + out.size) ≤ P + s + out.size ∧ P + s + out.size < P + (s + out.size) + Bits.width UInt8
      from ⟨by omega, by show _ < _ + 1; omega⟩, and_self, ↓reduceIte] at this
    rw [this.1, this.2, ByteArray.getElem!_push_eq, show P + s + out.size - (P + (s + out.size)) = 0 by omega]
    simp [Bits.toNat, Nat.mod_eq_of_lt hc]
  · simp only [show ¬ (P + (s + out.size) ≤ P + s + k ∧ P + s + k < P + (s + out.size) + Bits.width UInt8) by
      show ¬ (_ ∧ _ < _ + 1); omega, ↓reduceIte] at this
    rw [this.1, this.2, ByteArray.getElem!_push_lt _ _ _ (by omega)]
    exact hk k (by omega) (by omega)

/-! ## Copying a match -/

abbrev Bytes := «core:linear/LinearArray<u8>»

/-- `copy_forward`, for any type of loads and stores. -/
def copyFwd (α : Type) [Bits α] (bytes : Bytes) («from$1» : Int32) («to$2» : Int32) («end» : Int32) :
    Wado.M (Unit × Bytes) := do
  let mut bytes := bytes
  let step : Int32 := (← (Wado.Builtin.size_of (α := α)))
  let mut «from$5» : Int32 := «from$1»
  let mut «to$6» : Int32 := «to$2»
  let (_, «$state_3») ← Wado.loop (bytes, «from$5», «to$6») fun (bytes, «from$5», «to$6») => do
    let mut bytes := bytes
    let mut «from$5» := «from$5»
    let mut «to$6» := «to$6»
    if (!(decide («to$6» < «end»))) then
      return .done 0 (bytes, «from$5», «to$6»)
    let v ← (do return (← (Wado.Builtin.load (α := α) (bytes.block.ptr + «from$5»))) : Wado.M α)
    let (_, «$lent_2») ← (do
      let mut self := bytes
      let _ := (← (Wado.Builtin.store (α := α) (self.block.ptr + «to$6») v))
      return ((), self) : Wado.M (Unit × Bytes))
    bytes := «$lent_2»
    «from$5» := («from$5» + step)
    «to$6» := («to$6» + step)
    return .next (bytes, «from$5», «to$6»)
  (bytes, «from$5», «to$6») := «$state_3»
  return ((), bytes)

theorem copy_v128 : «core:zlib/core:zlib/copy_forward<v128>» = copyFwd V128 := rfl
theorem copy_u64 : «core:zlib/core:zlib/copy_forward<u64>» = copyFwd UInt64 := rfl
theorem copy_u8 : «core:zlib/core:zlib/copy_forward<u8>» = copyFwd UInt8 := rfl

theorem load_blk [Bits α] (P q : Nat) (data : ByteArray) (hi F : Nat) (hq : q + Bits.width α ≤ hi)
    (hw : 0 < Bits.width α) :
    Yields F (Builtin.load (α := α) (Int32.ofNat (P + q)))
      (Bits.ofNat (digits 8 (fun k => data[q + k]!.toNat) (Bits.width α))) (Holds P data 0 hi) := by
  intro mem ⟨hsz, h32, hb⟩
  have ha : address (Int32.ofNat (P + q)) = P + q := by
    show (P + q) % 2 ^ 32 = _
    exact Nat.mod_eq_of_lt (by omega)
  have hd : (List.range (Bits.width α)).foldr (fun k acc => acc * 256 + mem.bytes[P + q + k]!.toNat) 0
      = digits 8 (fun k => data[q + k]!.toNat) (Bits.width α) := by
    rw [foldr_digits, Nat.zero_mul, Nat.add_zero]
    apply digits_congr; intro k hk; rw [Nat.add_assoc, (hb (q + k) (by omega) (by omega)).1]
  rw [Builtin.load_ok _ _ _ (by rw [ha]; omega)
    (fun k hk => by rw [ha, Nat.add_assoc]; exact (hb (q + k) (by omega) (by omega)).2), ha, hd]

/-- A shorter copy is a prefix of a longer one. -/
theorem Outs.prefix {P cap s dist m n : Nat} {out : ByteArray} {Fr : Mem → Prop} {mem : Mem} (hnm : n ≤ m)
    (h : Outs P cap s (copied out dist m) Fr mem) : Outs P cap s (copied out dist n) Fr mem := by
  obtain ⟨hb, h1, h2, h3⟩ := h
  rw [copied_size] at h1 h2 h3
  refine ⟨hb, by rw [copied_size]; omega, by rw [copied_size]; omega, fun k _ hk => ?_⟩
  rw [copied_size] at hk
  have e := copied_prefix out dist n (m - n) k hk
  rw [show n + (m - n) = m by omega] at e
  rw [← e]
  exact h3 k (Nat.zero_le _) (by omega)

/-- A chunk of `W` bytes stored `dist` past where it was loaded extends the copy by `W` bytes. -/
theorem chunk_holds (P s dist W i : Nat) (out : ByteArray) (mem0 mem : Mem) (hW : W ≤ dist) (hW1 : 1 ≤ W)
    (hd : dist ≤ out.size)
    (hh : Holds (P + s) (copied out dist (W * i)) 0 (copied out dist (W * i)).size mem0)
    (hs : Stored (P + (s + out.size + W * i)) W
      (digits 8 (fun k => (copied out dist (W * i))[out.size - dist + W * i + k]!.toNat) W) mem0 mem)
    (hsz : P + s + out.size + W * (i + 1) ≤ mem.bytes.size) (h32 : P + s + out.size + W * (i + 1) ≤ 2 ^ 32) :
    Holds (P + s) (copied out dist (W * (i + 1))) 0 (copied out dist (W * (i + 1))).size mem := by
  obtain ⟨-, -, -, -, -, hj⟩ := hs
  obtain ⟨-, -, hk⟩ := hh
  rw [copied_size] at hk ⊢
  have hWi : W * (i + 1) = W * i + W := by rw [Nat.mul_succ]
  refine ⟨by omega, by omega, fun t _ ht => ?_⟩
  have := hj (P + s + t)
  by_cases hlo : t < out.size + W * i
  · simp only [show ¬ (P + (s + out.size + W * i) ≤ P + s + t ∧ P + s + t < P + (s + out.size + W * i) + W) by omega,
      ↓reduceIte] at this
    rw [this.1, this.2, hWi, copied_prefix out dist (W * i) W t hlo]
    exact hk t (Nat.zero_le _) hlo
  · simp only [show P + (s + out.size + W * i) ≤ P + s + t ∧ P + s + t < P + (s + out.size + W * i) + W by omega,
      and_self, ↓reduceIte] at this
    refine ⟨?_, this.2⟩
    rw [this.1, copied_back out dist (by omega) hd _ t (by omega) ht, hWi,
      copied_prefix out dist (W * i) W (t - dist) (by omega)]
    rw [show P + s + t - (P + (s + out.size + W * i)) = t - (out.size + W * i) by omega]
    apply UInt8.toNat_inj.mp
    rw [UInt8.toNat_ofNat', show (256 : Nat) ^ (t - (out.size + W * i)) = 2 ^ (8 * (t - (out.size + W * i))) by
      rw [Nat.pow_mul]]
    rw [digits_get 8 _ (fun k => UInt8.toNat_lt _) W _ (by omega),
      show out.size - dist + W * i + (t - (out.size + W * i)) = t - dist by omega]

/-- `copy_forward` a chunk of `Bits.width α` bytes at a time, each loaded at
least that far behind where it is stored, extends the output as `copyBack`
does. -/
theorem copyFwd_runs (α : Type) [Bits α] (hrt : ∀ d, d < 2 ^ (8 * Bits.width α) → Bits.toNat (Bits.ofNat d : α) = d)
    (hw : 0 < Bits.width α) (bytes : Bytes) (P cap s dist len F : Nat) (out : ByteArray) (Fr : Mem → Prop)
    (hFr : BlkFramed P cap Fr) (hp : bytes.block.ptr = Int32.ofNat P)
    (hd : Bits.width α ≤ dist) (hd2 : dist ≤ out.size) (hroom : s + out.size + len + Bits.width α ≤ cap)
    (hcap : cap < 2 ^ 31) (hF : len < F) :
    Runs F (copyFwd α bytes (Int32.ofNat (s + out.size - dist)) (Int32.ofNat (s + out.size))
        (Int32.ofNat (s + out.size + len)))
      ((), bytes) (Outs P cap s out Fr) (Outs P cap s (copied out dist len) Fr) := by
  obtain ⟨W, hW⟩ : ∃ W, W = Bits.width α := ⟨_, rfl⟩
  obtain ⟨k, hk⟩ : ∃ k, k = (len + W - 1) / W := ⟨_, rfl⟩
  have hkW : len ≤ W * k ∧ W * k < len + W := by
    subst hk; constructor
    · have := Nat.div_add_mod (len + W - 1) W; have := Nat.mod_lt (len + W - 1) (show 0 < W by omega); omega
    · have := Nat.div_mul_le_self (len + W - 1) W; rw [Nat.mul_comm]; omega
  have hik : ∀ i, i < k → W * i < len := fun i hi => by
    have : W * (i + 1) ≤ W * k := Nat.mul_le_mul_left _ hi
    rw [Nat.mul_succ] at this; omega
  have hkl : k ≤ len := by
    rcases Nat.eq_zero_or_pos len with h0 | h0
    · subst h0; have := hkW.2; have : k = 0 := by
        rcases Nat.eq_zero_or_pos k with h | h
        · exact h
        · have := Nat.mul_le_mul_left W h; omega
      omega
    · have : W * (k - 1) < len := hik (k - 1) (by
        rcases Nat.eq_zero_or_pos k with h | h
        · have := hkW.1; rw [h] at this; omega
        · omega)
      have : k - 1 ≤ W * (k - 1) := Nat.le_mul_of_pos_left _ (by omega)
      omega
  simp only [copyFwd, Builtin.size_of, pure_bind]
  rw [← hW]
  refine Runs.bind (loop_runs _ _ (fun i => (bytes, Int32.ofNat (s + out.size - dist + W * i),
      Int32.ofNat (s + out.size + W * i)))
    (fun i => Outs P cap s (copied out dist (W * i)) Fr) (Outs P cap s (copied out dist (W * k)) Fr) k F 0
    (bytes, Int32.ofNat (s + out.size - dist + W * k), Int32.ofNat (s + out.size + W * k)) (by simp) (by omega) ?_ ?_)
    ?_
  · intro i hi
    have hiw := hik i hi
    have hmk : W * i + W ≤ W * k := by rw [← Nat.mul_succ]; exact Nat.mul_le_mul_left _ hi
    simp (disch := omega) only [i32_lt, show s + out.size + W * i < s + out.size + len by omega, decide_true,
      Bool.not_true, Bool.false_eq_true, ↓reduceIte, hp, i32_add, bind_assoc, pure_bind]
    rw [show P + (s + out.size - dist + W * i) = P + s + (out.size - dist + W * i) by omega]
    refine Runs.bind (Yields.runs (load_blk (α := α) (P + s) (out.size - dist + W * i) (copied out dist (W * i))
      (copied out dist (W * i)).size F (by rw [copied_size, ← hW]; omega) hw) (fun mem h => h.2)) ?_
    refine Runs.bind (Runs.mono (store_blk P cap (s + out.size + W * i) _ F Fr
      (Holds (P + s) (copied out dist (W * i)) 0 (copied out dist (W * i)).size) hFr (by rw [← hW]; omega) hw)
      (fun mem h => h) (fun mem h => h)) ?_
    intro mem ⟨mem0, hh, hs, hb⟩
    refine ⟨mem, ?_, hb, ?_⟩
    · rw [show s + out.size - dist + W * i + W = s + out.size - dist + W * (i + 1) by rw [Nat.mul_succ]; omega,
        show s + out.size + W * i + W = s + out.size + W * (i + 1) by rw [Nat.mul_succ]; omega]
      rfl
    · rw [hrt _ (digits_lt 8 _ (fun k => UInt8.toNat_lt _) _), ← hW] at hs
      obtain ⟨hb1, -, hb3, -⟩ := id hb
      exact chunk_holds P s dist W i out mem0 mem (by omega) (by omega) hd2 hh hs
        (by rw [Nat.mul_succ]; omega) (by rw [Nat.mul_succ]; omega)
  · simp (disch := omega) only [i32_lt, show ¬ s + out.size + W * k < s + out.size + len by omega, decide_false,
      Bool.not_false, ↓reduceIte]
    exact Yields.runs (Yields.pure _ _ _) (fun _ h => h)
  · intro mem h
    exact ⟨mem, rfl, Outs.prefix hkW.1 h⟩

theorem rt_u8 (d : Nat) (h : d < 2 ^ (8 * Bits.width UInt8)) : Bits.toNat (Bits.ofNat d : UInt8) = d :=
  Nat.mod_eq_of_lt h

theorem rt_u64 (d : Nat) (h : d < 2 ^ (8 * Bits.width UInt64)) : Bits.toNat (Bits.ofNat d : UInt64) = d :=
  Nat.mod_eq_of_lt h

theorem rt_v128 (d : Nat) (h : d < 2 ^ (8 * Bits.width V128)) : Bits.toNat (Bits.ofNat d : V128) = d := by
  show (BitVec.ofNat 128 d).toNat = d
  rw [BitVec.toNat_ofNat]; exact Nat.mod_eq_of_lt h

/-- The spec's `copyBack`, of a distance within the output and the window,
extends the output as `copy_match` does, given room for the copy's
over-reach and a length within `max`. -/
theorem copy_match_runs (o : «core:zlib/Output») (P cap s mx len dist F : Nat) (out : ByteArray) (Fr : Mem → Prop)
    (input : ByteArray) (w pos : Nat) (hFr : BlkFramed P cap Fr)
    (hp : o.bytes.block.ptr = Int32.ofNat P) (hs : o.start = Int32.ofNat s) (hl : o.len = Int32.ofNat (s + out.size))
    (hm : o.max = Int32.ofNat mx) (hwin : o.window = Int32.ofNat w)
    (hd1 : 1 ≤ dist) (hd : dist ≤ out.size) (hdw : dist ≤ w) (hw31 : w < 2 ^ 31)
    (hmx : s + out.size + len ≤ mx) (hmx31 : mx < 2 ^ 31)
    (hroom : s + out.size + len + 16 ≤ cap) (hcap : cap < 2 ^ 31) (hF : len < F) :
    copyBack dist len ⟨input, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos, copied out dist len⟩) ∧
    Runs F («core:zlib/core:zlib/Output::copy_match» o (Int32.ofNat len) (Int32.ofNat dist))
      (.Ok, { o with len := Int32.ofNat (s + out.size + len) })
      (Outs P cap s out Fr) (Outs P cap s (copied out dist len) Fr) := by
  refine ⟨copyBack_ok dist len input w pos out hd hdw, ?_⟩
  simp (disch := omega) only [«core:zlib/core:zlib/Output::copy_match», hl, hs, hm, hwin, i32_sub, i32_lt, i32_le,
    i32_add, gt_iff_lt, ge_iff_le, show ¬ out.size < dist by omega, show ¬ w < dist by omega,
    show ¬ mx - (s + out.size) < len by omega, show s + out.size - s = out.size by omega, decide_false,
    Bool.false_eq_true, ↓reduceIte, i32_lit, copy_v128, copy_u64, copy_u8]
  have hcopy : ∀ (α : Type) [Bits α], (∀ d, d < 2 ^ (8 * Bits.width α) → Bits.toNat (Bits.ofNat d : α) = d) →
      0 < Bits.width α → Bits.width α ≤ dist → Bits.width α ≤ 16 → ∀ (o' : «core:zlib/Output»), o'.bytes = o.bytes →
      Runs F (do
          let __x ← copyFwd α o.bytes (Int32.ofNat (s + out.size - dist)) (Int32.ofNat (s + out.size))
            (Int32.ofNat (s + out.size + len))
          pure ((«core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok : «core:prelude/option.wado/Result<(),core:zlib/ZlibError>»),
            { o' with bytes := __x.snd }))
        (.Ok, o') (Outs P cap s out Fr) (Outs P cap s (copied out dist len) Fr) := by
    intro α _ hrt hw hwd hw16 o' ho'
    refine Runs.bind (copyFwd_runs α hrt hw o.bytes P cap s dist len F out Fr hFr hp hwd hd (by omega) hcap hF) ?_
    rw [← ho']
    exact Runs.pure _ _ _
  have hc := fun α [Bits α] hrt hw hwd hw16 => hcopy α hrt hw hwd hw16
    (.mk o.bytes (Int32.ofNat s) (Int32.ofNat (s + out.size + len)) (Int32.ofNat mx) (Int32.ofNat w) o.«$moved») rfl
  by_cases h16 : 16 ≤ dist
  · simp only [h16, decide_true, ↓reduceIte]
    exact hc V128 rt_v128 (by decide) h16 (by decide)
  · by_cases h8 : 8 ≤ dist
    · simp only [h16, h8, decide_true, decide_false, Bool.false_eq_true, ↓reduceIte]
      exact hc UInt64 rt_u64 (by decide) h8 (by decide)
    · simp only [h16, h8, decide_false, Bool.false_eq_true, ↓reduceIte]
      exact hc UInt8 rt_u8 (by decide) hd1 (by decide)

/-- A distance past the output's start or past the window is an error in both. -/
theorem copy_match_far (o : «core:zlib/Output») (s len dist F : Nat) (out input : ByteArray) (w pos : Nat)
    (H : Mem → Prop) (hs : o.start = Int32.ofNat s) (hl : o.len = Int32.ofNat (s + out.size))
    (hwin : o.window = Int32.ofNat w) (hd31 : dist < 2 ^ 31) (hw31 : w < 2 ^ 31) (hsz : s + out.size < 2 ^ 31)
    (h : out.size < dist ∨ w < dist) :
    copyBack dist len ⟨input, w⟩ ⟨pos, out⟩ = .error .distanceTooFar ∧
    Yields F («core:zlib/core:zlib/Output::copy_match» o (Int32.ofNat len) (Int32.ofNat dist))
      (.Err .InvalidDeflateData, o) H := by
  refine ⟨copyBack_far dist len input w pos out h, ?_⟩
  rcases h with h | h
  · simp (disch := omega) only [«core:zlib/core:zlib/Output::copy_match», hl, hs, i32_sub, i32_lt, gt_iff_lt,
      show s + out.size - s = out.size by omega, h, decide_true, ↓reduceIte]
    exact Yields.pure _ _ _
  · simp (disch := omega) only [«core:zlib/core:zlib/Output::copy_match», hl, hs, hwin, i32_sub, i32_lt, gt_iff_lt,
      show s + out.size - s = out.size by omega, h, decide_true, ↓reduceIte, ite_self]
    exact Yields.pure _ _ _

/-- A match the output has no room for under `max` fails; the spec has no
`max`. -/
theorem copy_match_full (o : «core:zlib/Output») (s mx len dist F : Nat) (out : ByteArray) (w : Nat)
    (H : Mem → Prop) (hs : o.start = Int32.ofNat s) (hl : o.len = Int32.ofNat (s + out.size))
    (hm : o.max = Int32.ofNat mx) (hwin : o.window = Int32.ofNat w)
    (hd : dist ≤ out.size) (hdw : dist ≤ w) (hw31 : w < 2 ^ 31) (hmx : s + out.size ≤ mx) (hmx31 : mx < 2 ^ 31)
    (hlen : mx - (s + out.size) < len) (hl31 : len < 2 ^ 31) :
    Yields F («core:zlib/core:zlib/Output::copy_match» o (Int32.ofNat len) (Int32.ofNat dist))
      (.Err .OutputExceedsMax, o) H := by
  simp (disch := omega) only [«core:zlib/core:zlib/Output::copy_match», hl, hs, hm, hwin, i32_sub, i32_lt,
    gt_iff_lt, show s + out.size - s = out.size by omega, show ¬ out.size < dist by omega,
    show ¬ w < dist by omega, hlen, decide_true, decide_false, Bool.false_eq_true, ↓reduceIte]
  exact Yields.pure _ _ _

/-- A literal at `max` fails, and changes nothing. -/
theorem literal_full (o : «core:zlib/Output») (c F mx : Nat) (H : Mem → Prop)
    (hl : o.len = Int32.ofNat mx) (hm : o.max = Int32.ofNat mx) :
    Yields F («core:zlib/core:zlib/Output::literal» o (Int32.ofNat c)) (.Err .OutputExceedsMax, o) H := by
  simp only [«core:zlib/core:zlib/Output::literal», hl, hm, beq_self_eq_true, ↓reduceIte]
  exact Yields.pure _ _ _

/-- info: 'TranslatedInflateOutput.literal_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms literal_runs
/-- info: 'TranslatedInflateOutput.literal_full' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms literal_full
/-- info: 'TranslatedInflateOutput.copy_match_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms copy_match_runs
/-- info: 'TranslatedInflateOutput.copy_match_far' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms copy_match_far
/-- info: 'TranslatedInflateOutput.copy_match_full' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms copy_match_full

end TranslatedInflateOutput
