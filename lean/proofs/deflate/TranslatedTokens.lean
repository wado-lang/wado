import TranslatedMatcher
import Zlib.BlockWrite

/-!
# `deflate_lowered`'s LZ77 tokens, as `wado lean` translates them, explain the input
-/

open Wado Translated TranslatedStep TranslatedMatcher TranslatedLinear Zlib.Lz77

namespace TranslatedTokens

/-! ## Tokens as `token_pack` packs them -/

abbrev Ints := «core:prelude/list.wado/List<i32>»

/-- A token as `token_pack` packs it: a literal its byte, a copy of `len`
bytes its length code `257 + len - 3` and its distance above. -/
def pack : Token → Nat
  | .lit b => b.toNat
  | .copy len dist => len + 254 + 65536 * dist

/-- `l` holds `vs`, in an array short enough that doubling it stays in `i32`. -/
structure IntsHold (l : Ints) (vs : List Nat) : Prop where
  used : l.used = Int32.ofNat vs.length
  size : vs.length ≤ l.repr.size
  cap : l.repr.size < 2 ^ 30
  get : ∀ k, (hk : k < vs.length) → l.repr[k]! = Int32.ofNat vs[k]

theorem with_capacity_ok (cap : Nat) (hcap : cap < 2 ^ 30) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>::with_capacity» (Int32.ofNat cap) =
      pure ⟨Array.replicate cap default, 0⟩ ∧ IntsHold ⟨Array.replicate cap default, 0⟩ [] :=
  ⟨by wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<i32>::with_capacity»],
    ⟨rfl, Nat.zero_le _, by simp; omega, fun _ h => absurd h (Nat.not_lt_zero _)⟩⟩

theorem holds_set (repr : Array Int32) (vs : List Nat) (v : Nat) (hd : ∀ k, (hk : k < vs.length) →
    repr[k]! = Int32.ofNat vs[k]) (hg : vs.length < repr.size) (hcap : repr.size < 2 ^ 30) :
    IntsHold ⟨repr.set! vs.length (Int32.ofNat v), Int32.ofNat (vs.length + 1)⟩ (vs ++ [v]) := by
  refine ⟨by simp, by simp; omega, by simp; omega, fun k hk => ?_⟩
  simp only [List.length_append, List.length_singleton] at hk
  simp only [Array.set!_eq_setIfInBounds]
  rw [getElem!_pos _ k (by simp; omega), Array.getElem_setIfInBounds (by omega)]
  by_cases hk' : k < vs.length
  · simp only [show vs.length ≠ k by omega, ↓reduceIte, ← getElem!_pos repr k (by omega), hd k hk',
      List.getElem_append_left hk']
  · obtain rfl : k = vs.length := by omega
    simp

theorem push_ok (l : Ints) (vs : List Nat) (v : Nat) (h : IntsHold l vs) (hs : vs.length < 2 ^ 28) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<i32>::push» l (Int32.ofNat v) = pure ((), l') ∧
      IntsHold l' (vs ++ [v]) := by
  obtain ⟨hu, hsz, hcap, hd⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hsz hcap hd
  subst hu
  by_cases hg : vs.length < repr.size
  · refine ⟨⟨repr.set! vs.length (Int32.ofNat v), Int32.ofNat (vs.length + 1)⟩, ?_, holds_set repr vs v hd hg hcap⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<i32>::push»,
      «core:prelude/array.wado/Array<i32>::len», Builtin.array_len,
      «core:prelude/array.wado/Array<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg]
  · refine ⟨⟨(copied (Array.replicate (max (repr.size * 2) 4) default) 0 repr 0 vs.length).set! vs.length
      (Int32.ofNat v), Int32.ofNat (vs.length + 1)⟩, ?_, ?_⟩
    · wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<i32>::push»,
        «core:prelude/list.wado/core:prelude/list.wado/List<i32>::grow»,
        «core:prelude/array.wado/Array<i32>::len», Builtin.array_len, Builtin.array_move,
        «core:prelude/array.wado/Array<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg]
    · refine holds_set _ vs v (fun k hk => ?_) (by simp; omega) (by simp; omega)
      rw [copied_get _ _ _ _ _ _ (by simp; omega)]
      simp only [Nat.zero_le, Nat.zero_add, Nat.sub_zero, hk, show k < repr.size by omega, and_self, ↓reduceIte]
      exact hd k hk

theorem token_pack_ok (s d : Nat) (hs : s < 2 ^ 16) (hd : d < 2 ^ 16) :
    «core:deflate/token_pack» (Int32.ofNat s) (Int32.ofNat d) = pure (Int32.ofNat (s + 65536 * d)) := by
  simp only [«core:deflate/token_pack», i32_lit]
  congr 1
  rw [show (65535 : Nat) = 2 ^ 16 - 1 from rfl, i32_and_low s 16 (by omega), i32_and_low d 16 (by omega),
    Nat.mod_eq_of_lt hs, Nat.mod_eq_of_lt (by omega : d < 2 ^ 16)]
  apply Int32.toBitVec_inj.mp
  apply BitVec.eq_of_toNat_eq
  have h16 : (Int32.ofNat 16).toBitVec.smod 32 = 16#32 := by decide
  simp only [Int32.toBitVec_or, Int32.toBitVec_shiftLeft, h16, BitVec.toNat_or, BitVec.shiftLeft_eq',
    BitVec.toNat_shiftLeft]
  rw [toNat_ofNat s (by omega), toNat_ofNat d (by omega), toNat_ofNat _ (by omega)]
  simp only [BitVec.toNat_ofNat, Nat.shiftLeft_eq]
  rw [Nat.mod_eq_of_lt (by omega : d * 2 ^ 16 < 2 ^ 32), Nat.or_comm,
    ← Nat.shiftLeft_eq, ← Nat.shiftLeft_add_eq_or_of_lt hs, Nat.shiftLeft_eq]
  omega

theorem push_tok (l : Ints) (ts : List Token) (t : Token) (h : IntsHold l (ts.map pack))
    (hs : ts.length < 2 ^ 28) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<i32>::push» l (Int32.ofNat (pack t)) =
      pure ((), l') ∧ IntsHold l' ((ts ++ [t]).map pack) := by
  obtain ⟨l', e, h'⟩ := push_ok l _ (pack t) h (by simpa using hs)
  exact ⟨l', e, by simpa using h'⟩

/-! ## Explaining the input from the start -/

/-- The first `n` bytes of `data`. -/
def input (data : ByteArray) (n : Nat) : List UInt8 := (List.range n).map fun i => data[i]!

theorem input_length (data : ByteArray) (n : Nat) : (input data n).length = n := by simp [input]

theorem input_get (data : ByteArray) (n i : Nat) (hi : i < (input data n).length) :
    (input data n)[i] = data[i]! := by simp [input]

/-- `ts` explains `x`, in tokens a block can carry: a copy's length is 3 to 258
and its distance at most the window's 32768 bytes. -/
def Explained (x : List UInt8) (ts : List Token) : Prop :=
  Explains x 0 ts ∧ ∀ t ∈ ts, Zlib.BlockWrite.FixedOk 32768 t

/-- `ts` explains `x` up to `p`, in tokens a block can carry: followed by tokens
that explain the rest, it explains all of `x`. -/
def Prefix (x : List UInt8) (p : Nat) (ts : List Token) : Prop :=
  (∀ t ∈ ts, Zlib.BlockWrite.FixedOk 32768 t) ∧ ∀ rest, Explains x p rest → Explains x 0 (ts ++ rest)

theorem Prefix.nil (x : List UInt8) : Prefix x 0 [] := ⟨by simp, fun _ h => h⟩

theorem Prefix.push {x : List UInt8} {p p' : Nat} {ts : List Token} {t : Token} (h : Prefix x p ts)
    (ht : Zlib.BlockWrite.FixedOk 32768 t) (hr : ∀ rest, Explains x p' rest → Explains x p (t :: rest)) :
    Prefix x p' (ts ++ [t]) :=
  ⟨fun t' h' => by
    rcases List.mem_append.mp h' with h' | h'
    · exact h.1 t' h'
    · rw [List.mem_singleton.mp h']; exact ht,
   fun rest hrest => by simpa using h.2 _ (hr rest hrest)⟩

theorem Prefix.lit {x : List UInt8} {p : Nat} {ts : List Token} (h : Prefix x p ts) (hp : p < x.length) :
    Prefix x (p + 1) (ts ++ [.lit x[p]]) :=
  h.push trivial fun _ hr => .lit hp hr

theorem Prefix.copy {x : List UInt8} {p len dist : Nat} {ts : List Token} (h : Prefix x p ts)
    (h3 : 3 ≤ len) (h258 : len ≤ 258) (hdist : 0 < dist) (hwin : dist ≤ 32768) (hreach : dist ≤ p)
    (hlen : p + len ≤ x.length)
    (hmatch : ∀ i (hi : i < len), x[p + i]'(by omega) = x[p + i - dist]'(by omega)) :
    Prefix x (p + len) (ts ++ [.copy len dist]) :=
  h.push ⟨h3, h258, hdist, hwin, hwin⟩ fun _ hr => .copy hdist hreach hlen hmatch hr

theorem Prefix.done {x : List UInt8} {ts : List Token} (h : Prefix x x.length ts) : Explained x ts :=
  ⟨by simpa using h.2 [] .done, h.1⟩

/-! ## `literal_tokens` -/

theorem at_ok (lowered : «core:linear/LinearArray<u8>») (P : Nat) (data : ByteArray) (k F : Nat)
    (hp : lowered.block.ptr = Int32.ofNat P) (hlen : lowered.len = Int32.ofNat data.size)
    (hs : data.size < 2 ^ 31) (hk : k < data.size) :
    Yields F («core:linear/core:linear/LinearArray<u8>::at» lowered (Int32.ofNat k)) data[k]!
      (Holds P data 0 data.size) := by
  simp only [«core:linear/core:linear/LinearArray<u8>::at», «core:linear/core:linear/LinearArray<u8>::len», hlen]
  wado_step
  exact input_at_yields data lowered P k F hp hk

theorem literal_tokens_ok (lowered : «core:linear/LinearArray<u8>») (P : Nat) (data : ByteArray) (n F : Nat)
    (hp : lowered.block.ptr = Int32.ofNat P) (hlen : lowered.len = Int32.ofNat data.size)
    (hn : n ≤ data.size) (hs : data.size < 2 ^ 28) (hF : n < F) :
    ∃ l, (∃ ts, IntsHold l (ts.map pack) ∧ Explained (input data n) ts) ∧
      Yields F («core:deflate/literal_tokens» lowered (Int32.ofNat 0) (Int32.ofNat n)) l
        (Holds P data 0 data.size) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok n (by omega)
  simp only [«core:deflate/literal_tokens», «core:deflate/literal_tokens$loop_1».eq_unfold, i32_sub n 0 (Nat.zero_le _),
    Nat.sub_zero, hw, pure_bind]
  refine loop_bind_ex _ _ _ (fun i s => ∃ l ts, s = (l, Int32.ofNat i) ∧ IntsHold l (ts.map pack) ∧
      ts.length = i ∧ Prefix (input data n) i ts) n F hF ?_ ?_ ⟨_, [], rfl, h0, rfl, Prefix.nil _⟩ _ ?_
  · rintro i _ hi ⟨l, ts, rfl, hl, hlen', hpre⟩
    obtain ⟨l', e, hl'⟩ := push_tok l ts (.lit data[i]!) hl (by omega)
    refine ⟨_, ⟨l', ts ++ [.lit data[i]!], rfl, hl', by simp [hlen'], ?_⟩, ?_⟩
    · have := hpre.lit (by rw [input_length]; omega)
      rwa [input_get] at this
    · wado_step
      refine Yields.bind (at_ok lowered P data i F hp hlen (by omega) (by omega)) ?_
      simp only [TranslatedInflateCopy.cast_u8_i32]
      rw [token_pack_ok _ 0 (by have := data[i]!.toNat_lt; omega) (by omega)]
      simp only [Nat.mul_zero, Nat.add_zero, pure_bind]
      rw [show Int32.ofNat data[i]!.toNat = Int32.ofNat (pack (.lit data[i]!)) from rfl, e]
      wado_step
      exact Yields.pure _ _ _
  · rintro _ ⟨l, ts, rfl, -, -, -⟩
    wado_step
    exact Yields.pure _ _ _
  · rintro _ ⟨l, ts, rfl, hl, -, hpre⟩
    refine ⟨l, ⟨ts, hl, ?_⟩, by simp only; exact Yields.pure _ _ _⟩
    exact Prefix.done (by rw [input_length]; exact hpre)

/-! ## `rle_tokens` -/

/-- `rle_tokens`' count of the run at `pos`: `r` bytes of `b` from `pos`, at
most 259 and within the first `n` bytes. -/
def RunOf (data : ByteArray) (n pos : Nat) (b : UInt8) (r : Nat) : Prop :=
  1 ≤ r ∧ r ≤ 259 ∧ pos + r ≤ n ∧ ∀ j, j < r → data[pos + j]! = b

theorem rle_tokens_ok (lowered : «core:linear/LinearArray<u8>») (P : Nat) (data : ByteArray) (n F : Nat)
    (hp : lowered.block.ptr = Int32.ofNat P) (hlen : lowered.len = Int32.ofNat data.size)
    (hn : n ≤ data.size) (hs : data.size < 2 ^ 28) (hF : n < F) (hF259 : 259 < F) :
    ∃ l, (∃ ts, IntsHold l (ts.map pack) ∧ Explained (input data n) ts) ∧
      Yields F («core:deflate/rle_tokens» lowered (Int32.ofNat 0) (Int32.ofNat n)) l (Holds P data 0 data.size) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok n (by omega)
  simp only [«core:deflate/rle_tokens», «core:deflate/rle_tokens$loop_1».eq_unfold, «core:deflate/rle_tokens$loop_2».eq_unfold,
    i32_sub n 0 (Nat.zero_le _), Nat.sub_zero, hw, pure_bind]
  let x := input data n
  have hx : x.length = n := input_length data n
  let I : Ints × Int32 → Prop := fun s => ∃ l ts p, s = (l, Int32.ofNat p) ∧ IntsHold l (ts.map pack) ∧
    ts.length ≤ p ∧ p ≤ n ∧ Prefix x p ts
  let μ : Ints × Int32 → Nat := fun s => n - s.2.toBitVec.toNat
  let Q : Nat × (Ints × Int32) → Prop := fun r => ∃ ts, IntsHold r.2.1 (ts.map pack) ∧ Explained x ts
  refine loop_bind_measure _ _ _ I μ Q F ?_ ⟨_, [], 0, rfl, h0, Nat.le_refl _, Nat.zero_le _, Prefix.nil _⟩
    (Nat.lt_of_le_of_lt (Nat.sub_le _ _) hF) _ ?_
  · rintro _ ⟨l, ts, p, rfl, hl, htp, hpn, hpre⟩
    by_cases hpn' : p < n
    · simp only
      wado_step
      refine bind_ex (at_ok lowered P data p F hp hlen (by omega) (by omega)) ?_
      have hpb : ∀ j, j = 0 → data[p + j]! = data[p]! := fun j hj => by rw [hj, Nat.add_zero]
      generalize data[p]! = b at *
      let I' : Int32 → Prop := fun run => ∃ r, run = Int32.ofNat r ∧ RunOf data n p b r
      let μ' : Int32 → Nat := fun run => 259 - run.toBitVec.toNat
      let Q' : Nat × Int32 → Prop := fun z => ∃ r, z.2 = Int32.ofNat r ∧ RunOf data n p b r
      refine loop_bind_measure _ _ _ I' μ' Q' F ?_ ⟨1, rfl, Nat.le_refl _, by omega, by omega,
        fun j hj => hpb j (by omega)⟩
        (Nat.lt_of_le_of_lt (Nat.sub_le _ _) hF259) _ ?_
      · rintro _ ⟨r, rfl, hr1, hr259, hrn, hrb⟩
        have hdone : ∃ st, Passes I' μ' Q' (Int32.ofNat r) st ∧
            Yields F (pure (Step.done 0 (Int32.ofNat r))) st (Holds P data 0 data.size) :=
          ⟨_, Or.inr ⟨0, _, rfl, r, rfl, hr1, hr259, hrn, hrb⟩, Yields.pure _ _ _⟩
        by_cases hpr : p + r < n
        · wado_step
          refine bind_ex (at_ok lowered P data (p + r) F hp hlen (by omega) (by omega)) ?_
          by_cases hb : data[p + r]!.toNat = b.toNat ∧ r < 259
          · have hb' : data[p + r]! = b := UInt8.toNat_inj.mp hb.1
            refine ⟨_, Or.inl ⟨Int32.ofNat (r + 1), rfl, ⟨r + 1, rfl, by omega, by omega, by omega,
              fun j hj => ?_⟩, ?_⟩, ?_⟩
            · by_cases hjr : j < r
              · exact hrb j hjr
              · rw [show j = r by omega]; exact hb'
            · simp only [μ']; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
            · wado_step [hb.1, hb.2]
              exact Yields.pure _ _ _
          · rcases (show ¬ data[p + r]!.toNat = b.toNat ∨ ¬ r < 259 by omega) with h | h <;>
              wado_step [h] <;> exact hdone
        · wado_step
          exact hdone
      · rintro ⟨e, _⟩ ⟨r, rfl, hr1, hr259, hrn, hrb⟩
        simp only
        rw [TranslatedInflateCopy.cast_u8_i32, token_pack_ok _ 0 (by have := b.toNat_lt; omega) (by omega)]
        simp only [Nat.mul_zero, Nat.add_zero, pure_bind]
        obtain ⟨l1, e1, hl1⟩ := push_tok l ts (.lit b) hl (by omega)
        rw [show Int32.ofNat b.toNat = Int32.ofNat (pack (.lit b)) from rfl, e1]
        have hxp : x[p]'(by omega) = b := by
          simp only [x]; rw [input_get]; simpa using hrb 0 (by omega)
        have hpre1 := hpre.lit (by omega)
        rw [hxp] at hpre1
        by_cases h4 : 4 ≤ r
        · wado_step
          rw [token_pack_ok _ 1 (by omega) (by omega),
            show Int32.ofNat (257 + r - 1 - 3 + 65536 * 1) = Int32.ofNat (pack (.copy (r - 1) 1)) by
              simp only [pack]; congr 1; omega]
          obtain ⟨l2, e2, hl2⟩ := push_tok l1 _ (.copy (r - 1) 1) hl1 (by simp; omega)
          rw [pure_bind, e2]
          refine ⟨_, Or.inl ⟨_, rfl, ⟨l2, _, p + r, rfl, hl2, by simp; omega, by omega, ?_⟩, ?_⟩,
            by wado_step; exact Yields.pure _ _ _⟩
          · have := hpre1.copy (len := r - 1) (dist := 1) (by omega) (by omega) (by omega) (by omega)
              (by omega) (by omega) fun i hi => by
              simp only [x, input_get]
              rw [show p + 1 + i = p + (1 + i) by omega, hrb (1 + i) (by omega),
                show p + (1 + i) - 1 = p + i by omega, hrb i (by omega)]
            rwa [show p + 1 + (r - 1) = p + r by omega] at this
          · simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · wado_step
          refine ⟨_, Or.inl ⟨_, rfl, ⟨l1, _, p + 1, rfl, hl1, by simp; omega, by omega, hpre1⟩, ?_⟩,
            Yields.pure _ _ _⟩
          simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
    · have hpe : p = n := by omega
      subst hpe
      refine ⟨_, Or.inr ⟨0, (l, Int32.ofNat p), rfl, ts, hl, Prefix.done (by rw [hx]; exact hpre)⟩, ?_⟩
      wado_step
      exact Yields.pure _ _ _
  · rintro ⟨e, l, p⟩ hq
    exact ⟨l, hq, by simp only; exact Yields.pure _ _ _⟩

/-! ## The matcher's memory -/

/-- `f` holds a word for each of the window's 32768 slots, and for no other index. -/
def Full (f : Nat → Option Nat) : Prop :=
  (∀ k, k < 32768 → ∃ v, f k = some v) ∧ ∀ k v, f k = some v → k < 32768

/-- The matcher's bytes at `P`, and its two tables of 32768 words at `Qh` and
`Qp`, lie apart in memory. -/
def Apart (P S Qh Qp : Nat) : Prop :=
  (P + S ≤ Qh ∨ Qh + 131072 ≤ P) ∧ (P + S ≤ Qp ∨ Qp + 131072 ≤ P) ∧ (Qh + 131072 ≤ Qp ∨ Qp + 131072 ≤ Qh) ∧
    Qh + 131072 ≤ 2 ^ 32 ∧ Qp + 131072 ≤ 2 ^ 32

/-- The heap has handed out the matcher's bytes at `P` and its two tables, holds
no other block but the blocks `E`, and has the upper half of the address space
left for what runs after it. -/
def InHeap (P S Qh Qp : Nat) (E : List (Nat × Nat)) (mem : Mem) : Prop :=
  ∃ bs bins fr, TranslatedAllocator.Heap bs bins fr mem ∧ (P, S) ∈ mem.blocks ∧ (Qh, 131072) ∈ mem.blocks ∧
    (Qp, 131072) ∈ mem.blocks ∧ fr < 2 ^ 31 ∧ ∀ x ∈ mem.blocks, x.1 = P ∨ x.1 = Qh ∨ x.1 = Qp ∨ x ∈ E

variable {E : List (Nat × Nat)}

/-- Memory holding a matcher's bytes, and in its tables a word in each slot,
whatever word that is, all in blocks the heap has handed out. -/
def MT (P Qh Qp : Nat) (data : ByteArray) (E : List (Nat × Nat)) (mem : Mem) : Prop :=
  ∃ fh fp, Tables P Qh Qp data fh fp mem ∧ Full fh ∧ Full fp ∧ InHeap P data.size Qh Qp E mem ∧
    Qh + 131072 ≤ mem.bytes.size ∧ Qh + 131072 ≤ mem.written.size ∧
    Qp + 131072 ≤ mem.bytes.size ∧ Qp + 131072 ≤ mem.written.size

theorem set_runs (t : «core:linear/LinearArray<i32>») (Q k : Nat) (v : Int32) (F : Nat) (A : Mem → Prop)
    (hp : t.block.ptr = Int32.ofNat Q) (hk : Q + 4 * k + 4 ≤ 2 ^ 32)
    (hin : ∀ mem, A mem → Q + 4 * k + 4 ≤ mem.bytes.size ∧ Q + 4 * k + 4 ≤ mem.written.size) :
    Runs F («core:linear/core:linear/LinearArray<i32>::set$unchecked» t (Int32.ofNat k) v) ((), t) A
      (fun mem' => ∃ mem, A mem ∧ Stored (Q + 4 * k) 4 (Bits.toNat v) mem mem') := by
  have ha : address (Int32.ofNat Q + Int32.ofNat (k * 4)) = Q + 4 * k := by
    rw [address_add Q (k * 4) (by omega)]; omega
  simp only [«core:linear/core:linear/LinearArray<i32>::set$unchecked», hp, Builtin.size_of,
    show Bits.width Int32 = 4 from rfl, i32_mul, pure_bind]
  have h := store_runs (Int32.ofNat Q + Int32.ofNat (k * 4)) v F A (fun mem hm => by
    rw [ha, show Bits.width Int32 = 4 from rfl]; exact hin mem hm)
  rw [ha, show Bits.width Int32 = 4 from rfl] at h
  exact Runs.bind h (Runs.pure _ _ _)

theorem and_window (x : Int32) : ∃ k, k < 32768 ∧ x &&& Int32.ofNat 32767 = Int32.ofNat k := by
  have e : x = Int32.ofNat x.toBitVec.toNat := by
    apply Int32.toBitVec_inj.mp
    show x.toBitVec = BitVec.ofNat 32 x.toBitVec.toNat
    simp
  rw [e, show (32767 : Nat) = 2 ^ 15 - 1 from rfl, i32_and_low _ 15 (by omega)]
  exact ⟨_, Nat.mod_lt _ (by decide), rfl⟩

/-- A store of a word into a slot of one of the tables leaves memory as `MT` says. -/
theorem MT_stored {P Qh Qp : Nat} {data : ByteArray} {fh fp : Nat → Option Nat} {mem mem' : Mem}
    (hap : Apart P data.size Qh Qp) (ht : Tables P Qh Qp data fh fp mem) (hfh : Full fh) (hfp : Full fp)
    (hih : InHeap P data.size Qh Qp E mem)
    (hsz : Qh + 131072 ≤ mem.bytes.size ∧ Qh + 131072 ≤ mem.written.size ∧
      Qp + 131072 ≤ mem.bytes.size ∧ Qp + 131072 ≤ mem.written.size)
    (which : Bool) (k v : Nat) (hk : k < 32768)
    (hs : Stored ((if which then Qh else Qp) + 4 * k) 4 v mem mem') : MT P Qh Qp data E mem' := by
  obtain ⟨hb, wh, wp⟩ := ht
  have ⟨s1, s2, s3, _⟩ := hs
  obtain ⟨d1, d2, d3, d4, d5⟩ := hap
  have hih' : InHeap P data.size Qh Qp E mem' := by
    obtain ⟨bs, bins, fr, hheap, i1, i2, i3, i4, i5⟩ := hih
    refine ⟨bs, bins, fr, ?_, s3 ▸ i1, s3 ▸ i2, s3 ▸ i3, i4, s3 ▸ i5⟩
    cases which
    · simp only [Bool.false_eq_true, ↓reduceIte] at hs
      exact hheap.touched (Stored.touched hs) i3 (by omega) (by omega)
    · simp only [↓reduceIte] at hs
      exact hheap.touched (Stored.touched hs) i2 (by omega) (by omega)
  have hsz' : Qh + 131072 ≤ mem'.bytes.size ∧ Qh + 131072 ≤ mem'.written.size ∧
      Qp + 131072 ≤ mem'.bytes.size ∧ Qp + 131072 ≤ mem'.written.size := by omega
  have hb' : Holds P data 0 data.size mem' := Holds.touched (Stored.touched hs) (by
    cases which <;> simp only [Bool.false_eq_true, ↓reduceIte] <;> omega) hb
  have full' : ∀ f : Nat → Option Nat, Full f → Full (fun j => if j = k then some v else f j) := fun f hf =>
    ⟨fun j hj => by by_cases e : j = k <;> simp [e, hf.1 j hj], fun j u hu => by
      by_cases e : j = k
      · omega
      · simp only [e, ↓reduceIte] at hu; exact hf.2 j u hu⟩
  have other : ∀ (Q Q' : Nat) (f : Nat → Option Nat), Full f → (Q + 131072 ≤ Q' ∨ Q' + 131072 ≤ Q) →
      ∀ j u, f j = some u → Q' + 4 * k + 4 ≤ Q + 4 * j ∨ Q + 4 * j + 4 ≤ Q' + 4 * k := fun Q Q' f hf hd j u hu => by
    have := hf.2 j u hu; omega
  cases which
  · simp only [Bool.false_eq_true, ↓reduceIte] at hs
    exact ⟨fh, _, ⟨hb', Words.stored_other hs (other Qh Qp fh hfh (by omega)) wh,
      Words.stored hs (by omega) (by omega) wp⟩, hfh, full' fp hfp, hih', hsz'⟩
  · simp only [↓reduceIte] at hs
    exact ⟨_, fp, ⟨hb', Words.stored hs (by omega) (by omega) wh,
      Words.stored_other hs (other Qp Qh fp hfp (by omega)) wp⟩, full' fh hfh, hfp, hih', hsz'⟩

theorem insert_runs (m : Matcher) (P Qh Qp : Nat) (data : ByteArray) (pos h F : Nat) (mem : Mem)
    (hph : m.head.block.ptr = Int32.ofNat Qh) (hpp : m.prev.block.ptr = Int32.ofNat Qp)
<<<<<<< HEAD
    (hap : Apart P data.size Qh Qp) (hh : h < 32768) (hm : MT P Qh Qp data E mem) :
    Runs F («core:zlib/core:zlib/Matcher::insert» m (Int32.ofNat pos) (Int32.ofNat h)) ((), m)
      (fun x => x = mem) (MT P Qh Qp data E) := by
||||||| 4d0464ba83c
    (hap : Apart P data.size Qh Qp) (hh : h < 32768) (hm : MT P Qh Qp data mem) :
    Runs F («core:zlib/core:zlib/Matcher::insert» m (Int32.ofNat pos) (Int32.ofNat h)) ((), m)
      (fun x => x = mem) (MT P Qh Qp data) := by
=======
    (hw : m.window = Int32.ofNat 32768) (hap : Apart P data.size Qh Qp) (hh : h < 32768) (hm : MT P Qh Qp data mem) :
    Runs F («core:deflate/core:deflate/Matcher::insert» m (Int32.ofNat pos) (Int32.ofNat h)) ((), m)
      (fun x => x = mem) (MT P Qh Qp data) := by
>>>>>>> origin/main
  obtain ⟨fh, fp, ht, hfh, hfp, hih, hsz⟩ := hm
  obtain ⟨v, hv⟩ := hfh.1 h hh
  have d := hap
  obtain ⟨-, -, -, d4, d5⟩ := d
  simp only [«core:deflate/core:deflate/Matcher::insert», hw, i32_lit, bucket h hh]
  wado_step
  rw [show (32768 - 1 : Nat) = 2 ^ 15 - 1 from rfl, i32_and_low pos 15 (by omega)]
  refine Runs.bind ((at_yields m.head Qh h v F fh hph hv).runs
    fun x hx => by subst hx; exact ht.2.1) ?_
  refine Runs.bind (set_runs m.prev Qp (pos % 2 ^ 15) _ F _ hpp (by omega)
    fun x hx => by subst hx; omega) ?_
  refine Runs.bind (set_runs m.head Qh h _ F _ hph (by omega)
    fun x ⟨x0, hx0, hs⟩ => by subst hx0; obtain ⟨s1, s2, -⟩ := hs; omega) ?_
  rw [← hw]
  refine (Runs.pure F _ _).mono (fun _ h => h) ?_
  rintro m2 ⟨m1, ⟨m0, rfl, hs1⟩, hs2⟩
  have hm1 := MT_stored hap ht hfh hfp hih hsz false _ _ (Nat.mod_lt _ (by decide)) hs1
  obtain ⟨fh', fp', ht', hfh', hfp', hih', hsz'⟩ := hm1
  exact MT_stored hap ht' hfh' hfp' hih' hsz' true _ _ hh hs2

theorem reaches_of {F : Nat} {m : M α} {P : Mem → Prop} {Q : α → Mem → Prop}
    (h : ∀ mem, P mem → Reaches F m (fun x => x = mem) Q) : Reaches F m P Q :=
  fun mem hm => h mem hm mem rfl

theorem insert_reaches (m : Matcher) (P Qh Qp : Nat) (data : ByteArray) (pos h F : Nat)
    (hph : m.head.block.ptr = Int32.ofNat Qh) (hpp : m.prev.block.ptr = Int32.ofNat Qp)
<<<<<<< HEAD
    (hap : Apart P data.size Qh Qp) (hh : h < 32768) :
    Reaches F («core:zlib/core:zlib/Matcher::insert» m (Int32.ofNat pos) (Int32.ofNat h))
      (MT P Qh Qp data E) (fun r mem => r = ((), m) ∧ MT P Qh Qp data E mem) :=
  reaches_of fun mem hm => Reaches.of_runs (insert_runs m P Qh Qp data pos h F mem hph hpp hap hh hm)
||||||| 4d0464ba83c
    (hap : Apart P data.size Qh Qp) (hh : h < 32768) :
    Reaches F («core:zlib/core:zlib/Matcher::insert» m (Int32.ofNat pos) (Int32.ofNat h))
      (MT P Qh Qp data) (fun r mem => r = ((), m) ∧ MT P Qh Qp data mem) :=
  reaches_of fun mem hm => Reaches.of_runs (insert_runs m P Qh Qp data pos h F mem hph hpp hap hh hm)
=======
    (hw : m.window = Int32.ofNat 32768) (hap : Apart P data.size Qh Qp) (hh : h < 32768) :
    Reaches F («core:deflate/core:deflate/Matcher::insert» m (Int32.ofNat pos) (Int32.ofNat h))
      (MT P Qh Qp data) (fun r mem => r = ((), m) ∧ MT P Qh Qp data mem) :=
  reaches_of fun mem hm => Reaches.of_runs (insert_runs m P Qh Qp data pos h F mem hph hpp hw hap hh hm)
>>>>>>> origin/main
    fun _ h => ⟨rfl, h⟩

theorem MT.holds {P Qh Qp : Nat} {data : ByteArray} {mem : Mem} (h : MT P Qh Qp data E mem) :
    Holds P data 0 data.size mem := by
  obtain ⟨_, _, ⟨hb, -⟩, -⟩ := h
  exact hb

theorem byte_yields (m : Matcher) (P : Nat) (data : ByteArray) (k F : Nat)
    (hp : m.bytes.block.ptr = Int32.ofNat P) (hk : k < data.size) :
    Yields F («core:deflate/core:deflate/Matcher::byte» m (Int32.ofNat k)) data[k]! (Holds P data 0 data.size) := by
  simp only [«core:deflate/core:deflate/Matcher::byte»]
  exact input_at_yields data m.bytes P k F hp hk

/-- `insert_run`'s limit where fewer than 3 bytes remain: no index from 1 is below it. -/
theorem limit_short (run L pos : Nat) (hr : run < 2 ^ 31) (hL : L < 2 ^ 31) (hp : pos ≤ L) (h : L < pos + 2) :
    ∃ y : Int32, «core:prelude/numeric.wado/i32::min» (Int32.ofNat run)
      (Int32.ofNat L - Int32.ofNat pos - Int32.ofNat 2) = pure y ∧ ¬ (Int32.ofNat 1 < y) := by
  have hy : (Int32.ofNat L - Int32.ofNat pos - Int32.ofNat 2).toInt = (L : Int) - pos - 2 := by
    rw [Int32.toInt_sub, Int32.toInt_sub, Int32.toInt_ofNat_of_lt hL, Int32.toInt_ofNat_of_lt (by omega),
      Int32.toInt_ofNat_of_lt (show 2 < 2 ^ 31 by omega),
      Int.bmod_eq_of_le (n := (L : Int) - pos) (by omega) (by omega),
      Int.bmod_eq_of_le (by omega) (by omega)]
    simp
  refine ⟨Int32.ofNat L - Int32.ofNat pos - Int32.ofNat 2, ?_, fun h1 => ?_⟩
  · simp only [«core:prelude/numeric.wado/i32::min», Builtin.select]
    have : ¬ (Int32.ofNat run < Int32.ofNat L - Int32.ofNat pos - Int32.ofNat 2) := fun hl => by
      rw [Int32.lt_iff_toInt_lt, hy, Int32.toInt_ofNat_of_lt hr] at hl; omega
    simp only [this, decide_false, Bool.false_eq_true, ↓reduceIte]
  · rw [Int32.lt_iff_toInt_lt, hy, Int32.toInt_ofNat_of_lt (show 1 < 2 ^ 31 by omega)] at h1; omega

theorem insert_run_reaches (m : Matcher) (P Qh Qp : Nat) (data : ByteArray) (L pos run F : Nat) (h : Int32)
    (hp : m.bytes.block.ptr = Int32.ofNat P) (hph : m.head.block.ptr = Int32.ofNat Qh)
    (hpp : m.prev.block.ptr = Int32.ofNat Qp) (hw : Whole m L) (hap : Apart P data.size Qh Qp)
    (hsz : data.size = L + 16) (hL : L + 16 < 2 ^ 31) (hpos : pos ≤ L) (hrun : run ≤ 258) (hF : 258 < F) :
<<<<<<< HEAD
    Reaches F («core:zlib/core:zlib/Matcher::insert_run» m (Int32.ofNat pos) h (Int32.ofNat run))
      (MT P Qh Qp data E) (fun r mem => r = ((), m) ∧ MT P Qh Qp data E mem) := by
  simp only [«core:zlib/core:zlib/Matcher::insert_run», «core:zlib/core:zlib/Matcher::insert_run$loop_1».eq_unfold,
    hlen]
  let Q : Nat × (Matcher × Int32 × Int32) → Mem → Prop := fun r mem => r.2.1 = m ∧ MT P Qh Qp data E mem
  have hk : ∀ r, Reaches F (pure ((), r.2.1)) (Q r) (fun r mem => r = ((), m) ∧ MT P Qh Qp data E mem) :=
||||||| 4d0464ba83c
    Reaches F («core:zlib/core:zlib/Matcher::insert_run» m (Int32.ofNat pos) h (Int32.ofNat run))
      (MT P Qh Qp data) (fun r mem => r = ((), m) ∧ MT P Qh Qp data mem) := by
  simp only [«core:zlib/core:zlib/Matcher::insert_run», «core:zlib/core:zlib/Matcher::insert_run$loop_1».eq_unfold,
    hlen]
  let Q : Nat × (Matcher × Int32 × Int32) → Mem → Prop := fun r mem => r.2.1 = m ∧ MT P Qh Qp data mem
  have hk : ∀ r, Reaches F (pure ((), r.2.1)) (Q r) (fun r mem => r = ((), m) ∧ MT P Qh Qp data mem) :=
=======
    Reaches F («core:deflate/core:deflate/Matcher::insert_run» m (Int32.ofNat pos) h (Int32.ofNat run))
      (MT P Qh Qp data) (fun r mem => r = ((), m) ∧ MT P Qh Qp data mem) := by
  simp only [«core:deflate/core:deflate/Matcher::insert_run», «core:deflate/core:deflate/Matcher::insert_run$loop_1».eq_unfold,
    hw.len]
  let Q : Nat × (Matcher × Int32 × Int32) → Mem → Prop := fun r mem => r.2.1 = m ∧ MT P Qh Qp data mem
  have hk : ∀ r, Reaches F (pure ((), r.2.1)) (Q r) (fun r mem => r = ((), m) ∧ MT P Qh Qp data mem) :=
>>>>>>> origin/main
    fun r mem ⟨e, hm⟩ => ⟨_, mem, rfl, by rw [e], hm⟩
  by_cases hs : pos + 2 ≤ L
  · wado_step
    generalize hK : min run (L - pos - 2) = K
    let I : Nat → Matcher × Int32 × Int32 → Mem → Prop := fun n s mem => ∃ i mh, s = (m, mh, Int32.ofNat i) ∧
      1 ≤ i ∧ i ≤ K + 1 ∧ n = K - i ∧ MT P Qh Qp data E mem
    refine Reaches.bind ((loop_measure _ I Q F ?_ (K - 1) (m, h, Int32.ofNat 1) (by omega)).mono
      (fun mem hm => ⟨1, h, rfl, Nat.le_refl _, by omega, rfl, hm⟩) (fun _ _ h => h)) hk
    intro n s
    refine reaches_of fun mem ⟨i, mh, hs', hi1, hiK, hn, hm⟩ => ?_
    subst hs' hn
    by_cases hiK' : i < K
    · wado_step
      refine Reaches.bind_yields (byte_yields m P data (pos + i + 2) F hp (by omega))
        (fun _ e => by subst e; exact hm.holds) ?_
      obtain ⟨k, hk', ek⟩ := and_window ((mh <<< Int32.ofNat 5) ^^^ Wado.cast data[pos + i + 2]!)
      simp only [«core:deflate/hash3_roll», i32_lit, ek, pure_bind]
      refine Reaches.bind ((insert_reaches m P Qh Qp data (pos + i) k F hph hpp hw.window hap hk').mono
        (fun _ e => by subst e; exact hm) (fun _ _ h => h)) ?_
      rintro _ mem' ⟨rfl, hm'⟩
      exact ⟨_, mem', rfl, K - (i + 1), by omega, i + 1, Int32.ofNat k, rfl, by omega, by omega,
        rfl, hm'⟩
    · wado_step
      exact fun _ e => by subst e; exact ⟨_, _, rfl, rfl, hm⟩
  · obtain ⟨y, ey, hy⟩ := limit_short run L pos (by omega) (by omega) hpos (by omega)
    simp only [i32_lit, ey, pure_bind]
    refine Reaches.bind ((loop_measure _ (fun _ s mem => s = (m, h, Int32.ofNat 1) ∧ MT P Qh Qp data E mem) Q F
      ?_ 0 (m, h, Int32.ofNat 1) (by omega)).mono (fun mem hm => ⟨rfl, hm⟩) (fun _ _ h => h)) hk
    intro n s
    refine reaches_of fun mem ⟨hs', hm⟩ => ?_
    subst hs'
    simp only [hy, decide_false, Bool.not_false, ↓reduceIte]
    exact fun _ e => by subst e; exact ⟨_, _, rfl, rfl, hm⟩

theorem hash_yields (m : Matcher) (P : Nat) (data : ByteArray) (L pos F : Nat)
    (hp : m.bytes.block.ptr = Int32.ofNat P) (hlen : m.len = Int32.ofNat L) (hsz : data.size = L + 16)
    (hL : L < 2 ^ 31) (hpos : pos + 2 < L) :
    ∃ k, k < 32768 ∧ Yields F («core:deflate/core:deflate/Matcher::hash» m (Int32.ofNat pos)) (Int32.ofNat k)
      (Holds P data 0 data.size) := by
  obtain ⟨k, hk, ek⟩ := and_window (((Wado.cast data[pos]! : Int32) <<< Int32.ofNat 10 ^^^
    (Wado.cast data[pos + 1]! : Int32) <<< Int32.ofNat 5) ^^^ (Wado.cast data[pos + 2]! : Int32))
  refine ⟨k, hk, ?_⟩
  simp only [«core:deflate/core:deflate/Matcher::hash», «core:deflate/core:deflate/Matcher::hash$unchecked», hlen]
  wado_step
  refine Yields.bind (byte_yields m P data pos F hp (by omega)) ?_
  refine Yields.bind (byte_yields m P data (pos + 1) F hp (by omega)) ?_
  refine Yields.bind (byte_yields m P data (pos + 2) F hp (by omega)) ?_
  simp only [«core:deflate/hash3», i32_lit, ek]
  exact Yields.pure _ _ _

/-! ## `fast_tokens` and `lazy_tokens` -/

abbrev Config := «core:deflate/DeflateConfig»

/-- What a token loop over the matcher's first `L` bytes leaves: tokens that
explain them, the matcher as it was, and its memory as `MT` says. -/
def Emitted (m : Matcher) (P Qh Qp : Nat) (data : ByteArray) (L : Nat) (E : List (Nat × Nat))
    (r : Ints × Matcher) (mem : Mem) : Prop :=
  (∃ ts, IntsHold r.1 (ts.map pack) ∧ Explained (input data L) ts) ∧ r.2 = m ∧ MT P Qh Qp data E mem

/-- A token loop's search at `p`: `hash`, then `longest_match` from `best`, then
`insert`; the pass goes on with what `longest_match` returned, `best` again or a
genuine longer match (`Found`). -/
theorem search_reaches {α : Type} (m : Matcher) (P Qh Qp : Nat) (data : ByteArray) (L p best mc nice F : Nat)
    (hp : m.bytes.block.ptr = Int32.ofNat P) (hph : m.head.block.ptr = Int32.ofNat Qh)
    (hpp : m.prev.block.ptr = Int32.ofNat Qp) (hw : Whole m L) (hap : Apart P data.size Qh Qp)
    (hsz : data.size = L + 16) (hL : L < 2 ^ 28) (hp2 : p + 2 < L) (hbest : best < 2 ^ 31)
    (hmc : mc < 2 ^ 31) (hnice : nice < 2 ^ 31) (hFmc : mc < F) (hF : 258 < F)
    (cont : Int32 → Int32 × Int32 → Unit × Matcher → M α) (R : α → Mem → Prop)
    (hc : ∀ k bL bD, k < 32768 → Found data p best (min (L - p) 258) bL bD → ∀ mem, MT P Qh Qp data E mem →
      Reaches F (cont (Int32.ofNat k) (Int32.ofNat bL, Int32.ofNat bD) ((), m)) (fun x => x = mem) R) :
    Reaches F (do
        let h ← «core:deflate/core:deflate/Matcher::hash» m (Int32.ofNat p)
        let lm ← «core:deflate/core:deflate/Matcher::longest_match» m (Int32.ofNat p) h (Int32.ofNat best)
          (Int32.ofNat mc) (Int32.ofNat nice)
        let r ← «core:deflate/core:deflate/Matcher::insert» m (Int32.ofNat p) h
        cont h lm r)
      (MT P Qh Qp data E) R := by
  refine reaches_of fun mem hm => ?_
  obtain ⟨k, hk, hhash⟩ := hash_yields m P data L p F hp hw.len hsz (by omega) hp2
  have hm0 := hm
  obtain ⟨fh, fp, ht, hfh, hfp, -⟩ := hm0
  obtain ⟨v, hv⟩ := hfh.1 k hk
  obtain ⟨bL, bD, hfound, hy⟩ := longest_match_ok m P Qh Qp data fh fp L p k v best mc nice F hp hph hpp hw
    hsz (by omega) (by omega) hv hk hfp.1 hbest hmc hnice hFmc hF
  refine Reaches.bind_yields hhash (fun _ e => by subst e; exact hm.holds) ?_
  refine Reaches.bind_yields hy (fun _ e => by subst e; exact ht) ?_
  refine Reaches.bind ((insert_reaches m P Qh Qp data p k F hph hpp hw.window hap hk).mono
    (fun _ e => by subst e; exact hm) (fun _ _ h => h)) ?_
  intro r
  refine reaches_of fun mem1 ⟨er, hm1⟩ => ?_
  subst er
  exact hc k bL bD hk hfound mem1 hm1

theorem Found.le {data : ByteArray} {p best L n d : Nat} (h : Found data p best (min (L - p) 258) n d)
    (hb : best ≤ 258) : n ≤ 258 := by
  have := Nat.min_le_right (L - p) 258
  rcases h with ⟨e, -⟩ | ⟨-, -, h2, -⟩ <;> omega

theorem Found.back {data : ByteArray} {p best max_len n d : Nat} (h : Found data p best max_len n d)
    (hn : best < n) : 3 ≤ n ∧ n ≤ max_len ∧ BackRef data p n d := by
  rcases h with ⟨rfl, -⟩ | ⟨h3, -, h2, hb⟩
  · omega
  · exact ⟨h3, h2, hb⟩

/-- A token loop's literal step: the byte at `p` is pushed, and the pass goes on with
what `k` makes of the tokens. -/
theorem lit_reaches {σ : Type} (m : Matcher) (P Qh Qp : Nat) (data : ByteArray) (L p F : Nat) (l : Ints)
    (ts : List Token) (hp : m.bytes.block.ptr = Int32.ofNat P) (hsz : data.size = L + 16)
    (hl : IntsHold l (ts.map pack)) (htp : ts.length ≤ p) (hpL : p < L) (hL : L < 2 ^ 28)
    (hpre : Prefix (input data L) p ts) (k : Ints → σ) (R : Step σ → Mem → Prop)
    (hR : ∀ l' mem, IntsHold l' ((ts ++ [Token.lit data[p]!]).map pack) →
      Prefix (input data L) (p + 1) (ts ++ [Token.lit data[p]!]) → MT P Qh Qp data E mem → R (.next (k l')) mem) :
    Reaches F (do
        let b ← «core:deflate/core:deflate/Matcher::byte» m (Int32.ofNat p)
        let t ← «core:deflate/token_pack» (Wado.cast b) (Int32.ofNat 0)
        let r ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>::push» l t
        pure (Step.next (k r.snd)))
      (MT P Qh Qp data E) R := by
  refine reaches_of fun mem hm => ?_
  refine Reaches.bind_yields (byte_yields m P data p F hp (by omega)) (fun _ e => by subst e; exact hm.holds) ?_
  rw [TranslatedInflateCopy.cast_u8_i32, token_pack_ok _ 0 (by have := data[p]!.toNat_lt; omega) (by omega)]
  obtain ⟨l1, e1, hl1⟩ := push_tok l ts (.lit data[p]!) hl (by omega)
  simp only [Nat.mul_zero, Nat.add_zero, pure_bind]
  rw [show Int32.ofNat data[p]!.toNat = Int32.ofNat (pack (.lit data[p]!)) from rfl, e1, pure_bind]
  have hpre1 := hpre.lit (by rw [input_length]; omega)
  rw [show (input data L)[p]'(by rw [input_length]; omega) = data[p]! by rw [input_get]] at hpre1
  exact fun _ e => ⟨_, _, rfl, hR l1 _ hl1 hpre1 (by subst e; exact hm)⟩

/-- A token loop's copy step: the back-reference `len, dist` at `q` is pushed, `insert_run`
hashes from `pos`, and the pass goes on with what `k` makes of the matcher and the tokens. -/
theorem copy_reaches {σ : Type} (m : Matcher) (P Qh Qp : Nat) (data : ByteArray) (L q len dist pos run F : Nat)
    (h : Int32) (l : Ints) (ts : List Token) (hp : m.bytes.block.ptr = Int32.ofNat P)
    (hph : m.head.block.ptr = Int32.ofNat Qh) (hpp : m.prev.block.ptr = Int32.ofNat Qp)
    (hw : Whole m L) (hap : Apart P data.size Qh Qp) (hsz : data.size = L + 16) (hL : L < 2 ^ 28)
    (hl : IntsHold l (ts.map pack)) (htq : ts.length ≤ q) (hpre : Prefix (input data L) q ts)
    (h3 : 3 ≤ len) (hle : len ≤ min (L - q) 258) (hb : BackRef data q len dist) (hpos : pos ≤ L)
    (hrun : run ≤ 258) (hF : 258 < F) (k : Matcher → Ints → σ) (R : Step σ → Mem → Prop)
    (hR : ∀ l' mem, IntsHold l' ((ts ++ [Token.copy len dist]).map pack) →
      Prefix (input data L) (q + len) (ts ++ [Token.copy len dist]) → MT P Qh Qp data E mem → R (.next (k m l')) mem) :
    Reaches F (do
        let t ← «core:deflate/token_pack» (Int32.ofNat (257 + len - 3)) (Int32.ofNat dist)
        let r ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>::push» l t
        let r2 ← «core:deflate/core:deflate/Matcher::insert_run» m (Int32.ofNat pos) h (Int32.ofNat run)
        pure (Step.next (k r2.snd r.snd)))
      (MT P Qh Qp data E) R := by
  obtain ⟨hd0, hd1, hd2, hdm⟩ := hb
  have hmin := Nat.min_le_left (L - q) 258
  have hmin' := Nat.min_le_right (L - q) 258
  rw [token_pack_ok _ _ (by omega) (by omega),
    show Int32.ofNat (257 + len - 3 + 65536 * dist) = Int32.ofNat (pack (.copy len dist)) by
      simp only [pack]; congr 1; omega]
  obtain ⟨l1, e1, hl1⟩ := push_tok l ts (.copy len dist) hl (by omega)
  rw [pure_bind, e1, pure_bind]
  refine Reaches.bind (insert_run_reaches m P Qh Qp data L pos run F h hp hph hpp hw hap hsz (by omega) hpos
    hrun hF) ?_
  intro r
  refine reaches_of fun mem ⟨er, hm⟩ => ?_
  subst er
  refine fun _ e => ⟨_, _, rfl, hR l1 _ hl1 (hpre.copy h3 (by omega) hd0 hd1 hd2 (by rw [input_length]; omega)
    fun i hi => ?_)
    (by subst e; exact hm)⟩
  simp only [input_get]
  rw [show q + i - dist = q - dist + i by omega, hdm i (by omega)]

theorem fast_tokens_ok (m : Matcher) (config : Config) (P Qh Qp : Nat) (data : ByteArray) (L mc nice F : Nat)
    (hp : m.bytes.block.ptr = Int32.ofNat P) (hph : m.head.block.ptr = Int32.ofNat Qh)
    (hpp : m.prev.block.ptr = Int32.ofNat Qp) (hw : Whole m L) (hap : Apart P data.size Qh Qp)
    (hsz : data.size = L + 16) (hL : L + 16 < 2 ^ 28)
    (hmc : config.max_chain = Int32.ofNat mc) (hmc' : mc < 2 ^ 31)
    (hnice : config.nice_length = Int32.ofNat nice) (hnice' : nice < 2 ^ 31)
    (hF : L < F) (hFmc : mc < F) (hF258 : 258 < F) :
<<<<<<< HEAD
    Reaches F («core:zlib/fast_tokens» m config) (MT P Qh Qp data E) (Emitted m P Qh Qp data L E) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok L (by omega)
  simp only [«core:zlib/fast_tokens», «core:zlib/fast_tokens$loop_1».eq_unfold, hlen, hw, pure_bind]
||||||| 4d0464ba83c
    Reaches F («core:zlib/fast_tokens» m config) (MT P Qh Qp data) (Emitted m P Qh Qp data L) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok L (by omega)
  simp only [«core:zlib/fast_tokens», «core:zlib/fast_tokens$loop_1».eq_unfold, hlen, hw, pure_bind]
=======
    Reaches F («core:deflate/fast_tokens» m (Int32.ofNat 0) config) (MT P Qh Qp data) (Emitted m P Qh Qp data L) := by
  obtain ⟨hcap, h0⟩ := with_capacity_ok L (by omega)
  simp only [«core:deflate/fast_tokens», «core:deflate/fast_tokens$loop_1».eq_unfold, hw.len,
    i32_sub L 0 (Nat.zero_le _), Nat.sub_zero, hcap, pure_bind]
>>>>>>> origin/main
  let x := input data L
  have hx : x.length = L := input_length data L
  let I : Nat → Matcher × Ints × Int32 → Mem → Prop := fun n s mem => ∃ l ts p, s = (m, l, Int32.ofNat p) ∧
    IntsHold l (ts.map pack) ∧ ts.length ≤ p ∧ p ≤ L ∧ Prefix x p ts ∧ n = L - p ∧ MT P Qh Qp data E mem
  let Q : Nat × (Matcher × Ints × Int32) → Mem → Prop := fun r mem =>
    Emitted m P Qh Qp data L E (r.2.2.1, r.2.1) mem
  refine Reaches.bind ((loop_measure _ I Q F ?_ L (m, _, Int32.ofNat 0) hF).mono
    (fun mem hm => ⟨_, [], 0, rfl, h0, Nat.le_refl _, Nat.zero_le _, Prefix.nil _, rfl, hm⟩) (fun _ _ h => h))
    fun r mem h => ⟨_, mem, rfl, h⟩
  intro n s
  refine reaches_of fun mem ⟨l, ts, p, hs, hl, htp, hpL, hpre, hn, hm⟩ => ?_
  subst hs hn
  by_cases hpL' : p < L
  · have hlit := lit_reaches m P Qh Qp data L p F l ts hp hsz hl htp hpL' (by omega) hpre
      (fun l' => (m, l', Int32.ofNat (p + 1))) (fun r mem => ∃ s', r = .next s' ∧ ∃ n', n' < L - p ∧ I n' s' mem)
      fun l' _ hl' hpre' hm' => ⟨_, rfl, L - (p + 1), by omega, l', _, p + 1, rfl, hl', by simp; omega, by omega,
        hpre', rfl, hm'⟩
    wado_step
    by_cases hp2 : p + 2 < L
    · simp only [hp2, decide_true, ↓reduceIte, hmc, hnice]
      refine (search_reaches m P Qh Qp data L p 0 mc nice F hp hph hpp hw hap hsz (by omega) hp2 (by omega) hmc'
        hnice' hFmc hF258 _ _ fun k bL bD hk hfound mem1 hm1 => ?_).mono (fun _ e => by subst e; exact hm)
        fun _ _ h => h
      have hbL := Found.le hfound (by omega)
      by_cases h3 : 3 ≤ bL
      · obtain ⟨-, hle, hb⟩ := Found.back hfound (by omega)
        simp only [i32_le 3 bL (by omega) (by omega), h3, decide_true, ↓reduceIte, i32_add,
          i32_sub (257 + bL) 3 (by omega)]
        refine (copy_reaches m P Qh Qp data L p bL bD p bL F _ l ts hp hph hpp hw hap hsz (by omega) hl htp hpre
          h3 hle hb (by omega) hbL hF258 (fun m' l' => (m', l', Int32.ofNat (p + bL))) _
          fun l' _ hl' hpre' hm' => ⟨L - (p + bL), by omega, l', _, p + bL, rfl, hl', by simp; omega, by omega,
            hpre', rfl, hm'⟩).mono (fun _ e => by subst e; exact hm1) fun _ _ h => h
      · simp only [i32_le 3 bL (by omega) (by omega), h3, decide_false, Bool.false_eq_true, ↓reduceIte]
        refine hlit.mono (fun _ e => by subst e; exact hm1) ?_
        rintro _ _ ⟨_, rfl, h⟩
        exact h
    · simp only [hp2, decide_false, Bool.false_eq_true, ↓reduceIte]
      refine hlit.mono (fun _ e => by subst e; exact hm) ?_
      rintro _ _ ⟨_, rfl, h⟩
      exact h
  · have hpe : p = L := by omega
    subst hpe
    wado_step
    exact fun _ e => by subst e; exact ⟨_, _, rfl, ⟨ts, hl, Prefix.done (by rw [hx]; exact hpre)⟩, rfl, hm⟩

/-- The state `lazy_tokens` carries between passes: the tokens so far explain the input
before `p`, or, while a match is held, before `p - 1`, where the held match starts. -/
def LazyAt (data : ByteArray) (L : Nat) (x : List UInt8) (ts : List Token) (p pl : Nat) (pd : Int32) :
    Bool → Prop
  | false => pl = 0 ∧ ts.length ≤ p ∧ Prefix x p ts
  | true => ∃ q d, p = q + 1 ∧ pd = Int32.ofNat d ∧ ts.length ≤ q ∧ Prefix x q ts ∧ 3 ≤ pl ∧
      pl ≤ min (L - q) 258 ∧ BackRef data q pl d

theorem lazy_tokens_ok (m : Matcher) (config : Config) (P Qh Qp : Nat) (data : ByteArray) (L mc nice F : Nat)
    (hp : m.bytes.block.ptr = Int32.ofNat P) (hph : m.head.block.ptr = Int32.ofNat Qh)
    (hpp : m.prev.block.ptr = Int32.ofNat Qp) (hw : Whole m L) (hap : Apart P data.size Qh Qp)
    (hsz : data.size = L + 16) (hL : L + 16 < 2 ^ 28)
    (hmc : config.max_chain = Int32.ofNat mc) (hmc' : mc < 2 ^ 31)
    (hnice : config.nice_length = Int32.ofNat nice) (hnice' : nice < 2 ^ 31)
    (hF : L < F) (hFmc : mc < F) (hF258 : 258 < F) :
<<<<<<< HEAD
    Reaches F («core:zlib/lazy_tokens» m config) (MT P Qh Qp data E) (Emitted m P Qh Qp data L E) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok L (by omega)
  simp only [«core:zlib/lazy_tokens», «core:zlib/lazy_tokens$loop_1».eq_unfold, hlen, hw, pure_bind]
||||||| 4d0464ba83c
    Reaches F («core:zlib/lazy_tokens» m config) (MT P Qh Qp data) (Emitted m P Qh Qp data L) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok L (by omega)
  simp only [«core:zlib/lazy_tokens», «core:zlib/lazy_tokens$loop_1».eq_unfold, hlen, hw, pure_bind]
=======
    Reaches F («core:deflate/lazy_tokens» m (Int32.ofNat 0) config) (MT P Qh Qp data) (Emitted m P Qh Qp data L) := by
  obtain ⟨hcap, h0⟩ := with_capacity_ok L (by omega)
  simp only [«core:deflate/lazy_tokens», «core:deflate/lazy_tokens$loop_1».eq_unfold, hw.len,
    i32_sub L 0 (Nat.zero_le _), Nat.sub_zero, hcap, pure_bind]
>>>>>>> origin/main
  let x := input data L
  have hx : x.length = L := input_length data L
  let I : Nat → Matcher × Ints × Int32 × Int32 × Int32 × Bool → Mem → Prop := fun n s mem =>
    ∃ l ts p pl pd a, s = (m, l, Int32.ofNat p, Int32.ofNat pl, pd, a) ∧ IntsHold l (ts.map pack) ∧
      p ≤ L ∧ n = L - p ∧ LazyAt data L x ts p pl pd a ∧ MT P Qh Qp data E mem
  let Q : Nat × (Matcher × Ints × Int32 × Int32 × Int32 × Bool) → Mem → Prop := fun r mem =>
    r.2.2.2.2.2.2 = false ∧ Emitted m P Qh Qp data L E (r.2.2.1, r.2.1) mem
  refine Reaches.bind ((loop_measure _ I Q F ?_ L (m, _, Int32.ofNat 0, Int32.ofNat 0, Int32.ofNat 0, false) hF).mono
    (fun mem hm => ⟨_, [], 0, 0, _, false, rfl, h0, Nat.zero_le _, rfl, ⟨rfl, Nat.le_refl _, Prefix.nil _⟩, hm⟩)
    (fun _ _ h => h)) ?_
  · intro n s
    refine reaches_of fun mem ⟨l, ts, p, pl, pd, a, hs, hl, hpL, hn, hat, hm⟩ => ?_
    subst hs hn
    by_cases hpL' : p < L
    · cases a with
      | false =>
        obtain ⟨rfl, htp, hpre⟩ := hat
        have hlit := lit_reaches m P Qh Qp data L p F l ts hp hsz hl htp hpL' (by omega) hpre
          (fun l' => (m, l', Int32.ofNat (p + 1), Int32.ofNat 0, pd, false))
          (fun r mem => ∃ s', r = .next s' ∧ ∃ n', n' < L - p ∧ I n' s' mem)
          fun l' _ hl' hpre' hm' => ⟨_, rfl, L - (p + 1), by omega, l', _, p + 1, 0, pd, false, rfl, hl', by omega,
            rfl, ⟨rfl, by simp; omega, hpre'⟩, hm'⟩
        wado_step
        by_cases hp2 : p + 2 < L
        · simp only [hp2, decide_true, ↓reduceIte, hmc, hnice]
          refine (search_reaches m P Qh Qp data L p 0 mc nice F hp hph hpp hw hap hsz (by omega) hp2 (by omega)
            hmc' hnice' hFmc hF258 _ _ fun k bL bD hk hfound mem1 hm1 => ?_).mono (fun _ e => by subst e; exact hm)
            fun _ _ h => h
          have hbL := Found.le hfound (by omega)
          by_cases h3 : 3 ≤ bL
          · obtain ⟨-, hle, hb⟩ := Found.back hfound (by omega)
            simp only [i32_le 3 bL (by omega) (by omega), h3, decide_true, ↓reduceIte]
            by_cases hlz : Int32.ofNat bL ≤ config.max_lazy
            · simp only [hlz, decide_true, ↓reduceIte]
              exact fun _ e => ⟨_, _, rfl, L - (p + 1), by omega, l, _, p + 1, bL, _, true, rfl, hl, by omega, rfl,
                ⟨p, bD, rfl, rfl, htp, hpre, h3, hle, hb⟩, by subst e; exact hm1⟩
            · simp only [hlz, decide_false, Bool.false_eq_true, ↓reduceIte, i32_add, i32_sub (257 + bL) 3 (by omega)]
              refine (copy_reaches m P Qh Qp data L p bL bD p bL F _ l ts hp hph hpp hw hap hsz (by omega) hl htp
                hpre h3 hle hb (by omega) hbL hF258 (fun m' l' => (m', l', Int32.ofNat (p + bL), Int32.ofNat 0, pd,
                  false)) _
                fun l' _ hl' hpre' hm' => ⟨L - (p + bL), by omega, l', _, p + bL, 0, pd, false, rfl, hl', by omega, rfl,
                  ⟨rfl, by simp; omega, hpre'⟩, hm'⟩).mono (fun _ e => by subst e; exact hm1) fun _ _ h => h
          · simp only [i32_le 3 bL (by omega) (by omega), h3, decide_false, Bool.false_eq_true, ↓reduceIte]
            refine hlit.mono (fun _ e => by subst e; exact hm1) ?_
            rintro _ _ ⟨_, rfl, h⟩
            exact h
        · simp only [hp2, decide_false, Bool.false_eq_true, ↓reduceIte]
          refine hlit.mono (fun _ e => by subst e; exact hm) ?_
          rintro _ _ ⟨_, rfl, h⟩
          exact h
      | true =>
        obtain ⟨q, d, rfl, rfl, htq, hpre, h3, hle, hb⟩ := hat
        have hpl := Nat.min_le_right (L - q) 258
        have hpl' := Nat.min_le_left (L - q) 258
        have hB := fun h => copy_reaches m P Qh Qp data L q pl d (q + 1) (pl - 1) F h l ts hp hph hpp hw hap hsz
          (by omega) hl htq hpre h3 hle hb (by omega) (by omega) hF258
          (fun m' l' => (m', l', Int32.ofNat (q + 1 + (pl - 1)), Int32.ofNat 0, Int32.ofNat 0, false))
          (fun r mem => ∃ s', r = .next s' ∧ ∃ n', n' < L - (q + 1) ∧ I n' s' mem)
          fun l' _ hl' hpre' hm' => ⟨_, rfl, L - (q + pl), by omega, l', _, q + pl, 0, _, false,
            by rw [show q + 1 + (pl - 1) = q + pl by omega], hl', by omega, rfl, ⟨rfl, by simp; omega, hpre'⟩, hm'⟩
        wado_step
        by_cases hp2 : q + 1 + 2 < L
        · obtain ⟨mc', hmc1, hmx⟩ : ∃ mc', mc' ≤ mc ∧ (if decide (config.good_length ≤ Int32.ofNat pl) = true
              then config.max_chain >>> Int32.ofNat 2 else config.max_chain) = Int32.ofNat mc' := by
            by_cases hg : config.good_length ≤ Int32.ofNat pl
            · simp only [hg, decide_true, ↓reduceIte, hmc]
              exact ⟨mc / 2 ^ 2, Nat.div_le_self _ _, i32_shr mc 2 hmc' (by omega)⟩
            · simp only [hg, decide_false, Bool.false_eq_true, ↓reduceIte, hmc]
              exact ⟨mc, Nat.le_refl _, rfl⟩
          simp only [hp2, decide_true, ↓reduceIte, hmx, hnice]
          refine (search_reaches m P Qh Qp data L (q + 1) pl mc' nice F hp hph hpp hw hap hsz (by omega) hp2
            (by omega) (by omega) hnice' (by omega) hF258 _ _ fun k bL bD hk hfound mem1 hm1 => ?_).mono
            (fun _ e => by subst e; exact hm) fun _ _ h => h
          have hbL := Found.le hfound (by omega)
          by_cases hlt : pl < bL
          · obtain ⟨h3', hle', hb'⟩ := Found.back hfound hlt
            simp only [i32_lt pl bL (by omega) (by omega), hlt, decide_true, ↓reduceIte, Nat.add_sub_cancel]
            refine (lit_reaches m P Qh Qp data L q F l ts hp hsz hl htq (by omega) (by omega) hpre
              (fun l' => (m, l', Int32.ofNat (q + 1 + 1), Int32.ofNat bL, Int32.ofNat bD, true)) _
              fun l' _ hl' hpre' hm' => ⟨L - (q + 1 + 1), by omega, l', _, q + 1 + 1, bL, _, true, rfl, hl', by omega,
                rfl, ⟨q + 1, bD, rfl, rfl, by simp; omega, hpre', h3', hle', hb'⟩, hm'⟩).mono
              (fun _ e => by subst e; exact hm1) fun _ _ h => h
          · simp only [i32_lt pl bL (by omega) (by omega), hlt, decide_false, Bool.false_eq_true, ↓reduceIte]
            refine (hB (Int32.ofNat k)).mono (fun _ e => by subst e; exact hm1) ?_
            rintro _ _ ⟨_, rfl, h⟩
            exact h
        · simp only [hp2, decide_false, Bool.false_eq_true, ↓reduceIte]
          refine (hB (Int32.ofNat 0)).mono (fun _ e => by subst e; exact hm) ?_
          rintro _ _ ⟨_, rfl, h⟩
          exact h
    · have hpe : p = L := by omega
      subst hpe
      wado_step
      exact fun _ e => by
        subst e
        cases a with
        | false => exact ⟨_, _, rfl, rfl, ⟨ts, hl, Prefix.done (by rw [hx]; exact hat.2.2)⟩, rfl, hm⟩
        | true => obtain ⟨q, d, hq, -, -, -, h3, hle, -⟩ := hat; omega
  · rintro ⟨e, z⟩ mem ⟨ha, hz⟩
    have hc : (!!(e, z).2.2.2.2.2.snd) = false := by simpa using ha
    simp only [hc, Bool.false_eq_true, ↓reduceIte]
    exact ⟨_, mem, rfl, hz⟩

end TranslatedTokens
