import TranslatedMatcher
import Zlib.Lz77

/-!
# `deflate_lowered`'s LZ77 tokens, as `wado lean` translates them, explain the input
-/

open Wado Translated TranslatedStep TranslatedMatcher Zlib.Lz77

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

theorem token_pack_ok (s d : Nat) (hs : s < 2 ^ 16) (hd : d < 2 ^ 15) :
    «core:zlib/token_pack» (Int32.ofNat s) (Int32.ofNat d) = pure (Int32.ofNat (s + 65536 * d)) := by
  simp only [«core:zlib/token_pack», i32_lit]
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

/-- `ts` explains `x` up to `p`: followed by tokens that explain the rest, it
explains all of `x`. -/
def Prefix (x : List UInt8) (p : Nat) (ts : List Token) : Prop :=
  ∀ rest, Explains x p rest → Explains x 0 (ts ++ rest)

theorem Prefix.nil (x : List UInt8) : Prefix x 0 [] := fun _ h => h

theorem Prefix.lit {x : List UInt8} {p : Nat} {ts : List Token} (h : Prefix x p ts) (hp : p < x.length) :
    Prefix x (p + 1) (ts ++ [.lit x[p]]) := fun rest hr => by
  simpa using h _ (.lit hp hr)

theorem Prefix.copy {x : List UInt8} {p len dist : Nat} {ts : List Token} (h : Prefix x p ts)
    (hdist : 0 < dist) (hreach : dist ≤ p) (hlen : p + len ≤ x.length)
    (hmatch : ∀ i (hi : i < len), x[p + i]'(by omega) = x[p + i - dist]'(by omega)) :
    Prefix x (p + len) (ts ++ [.copy len dist]) := fun rest hr => by
  simpa using h _ (.copy hdist hreach hlen hmatch hr)

theorem Prefix.done {x : List UInt8} {ts : List Token} (h : Prefix x x.length ts) : Explains x 0 ts := by
  simpa using h [] .done

/-! ## `literal_tokens` -/

theorem at_ok (lowered : «core:linear/LinearArray<u8>») (P : Nat) (data : ByteArray) (k F : Nat)
    (hp : lowered.block.ptr = Int32.ofNat P) (hlen : lowered.len = Int32.ofNat data.size)
    (hs : data.size < 2 ^ 31) (hk : k < data.size) :
    Yields F («core:linear/core:linear/LinearArray<u8>::at» lowered (Int32.ofNat k)) data[k]!
      (Holds P data 0 data.size) := by
  simp only [«core:linear/core:linear/LinearArray<u8>::at», «core:linear/core:linear/LinearArray<u8>::len», hlen]
  wado_step
  exact TranslatedInflateBits.input_at_yields data lowered P k F hp hk

theorem literal_tokens_ok (lowered : «core:linear/LinearArray<u8>») (P : Nat) (data : ByteArray) (n F : Nat)
    (hp : lowered.block.ptr = Int32.ofNat P) (hlen : lowered.len = Int32.ofNat data.size)
    (hn : n ≤ data.size) (hs : data.size < 2 ^ 28) (hF : n < F) :
    ∃ l, (∃ ts, IntsHold l (ts.map pack) ∧ Explains (input data n) 0 ts) ∧
      Yields F («core:zlib/literal_tokens» lowered (Int32.ofNat n)) l (Holds P data 0 data.size) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok n (by omega)
  simp only [«core:zlib/literal_tokens», hw, pure_bind]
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
    ∃ l, (∃ ts, IntsHold l (ts.map pack) ∧ Explains (input data n) 0 ts) ∧
      Yields F («core:zlib/rle_tokens» lowered (Int32.ofNat n)) l (Holds P data 0 data.size) := by
  obtain ⟨hw, h0⟩ := with_capacity_ok n (by omega)
  simp only [«core:zlib/rle_tokens», hw, pure_bind]
  let x := input data n
  have hx : x.length = n := input_length data n
  let I : Ints × Int32 → Prop := fun s => ∃ l ts p, s = (l, Int32.ofNat p) ∧ IntsHold l (ts.map pack) ∧
    ts.length ≤ p ∧ p ≤ n ∧ Prefix x p ts
  let μ : Ints × Int32 → Nat := fun s => n - s.2.toBitVec.toNat
  let Q : Nat × (Ints × Int32) → Prop := fun r => ∃ ts, IntsHold r.2.1 (ts.map pack) ∧ Explains x 0 ts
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
          · have := hpre1.copy (len := r - 1) (dist := 1) (by omega) (by omega) (by omega) fun i hi => by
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

/-- info: 'TranslatedTokens.literal_tokens_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms literal_tokens_ok
/-- info: 'TranslatedTokens.rle_tokens_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms rle_tokens_ok

end TranslatedTokens
