import TranslatedGzip
import Zlib.GzipWrite

/-!
# `gzip_header_bytes`, as `wado lean` translates it, writes the spec's header
-/

open Wado Translated Zlib TranslatedInflateZlib TranslatedStep TranslatedGzip

namespace TranslatedGzipWrite

/-- `l` holds `d`, in an array short enough that doubling it stays in `i32`. -/
structure Filled (l : Bytes) (d : ByteArray) : Prop where
  rep : Rep l d
  cap : l.repr.size < 2 ^ 30

theorem append_get! (a b : ByteArray) (k : Nat) (hk : k < a.size + b.size) :
    (a ++ b)[k]! = if k < a.size then a[k]! else b[k - a.size]! := by
  rw [getElem!_pos (a ++ b) k (by simp [ByteArray.size_append]; omega)]
  split
  · rw [getElem!_pos a k (by omega), ByteArray.getElem_append_left]
  · rw [getElem!_pos b (k - a.size) (by omega), ByteArray.getElem_append_right (by omega)]

theorem one_size (v : UInt8) : (⟨#[v]⟩ : ByteArray).size = 1 := rfl

theorem holds_set (repr : Array UInt8) (d : ByteArray) (v : UInt8) (hd : ∀ k < d.size, repr[k]! = d[k]!)
    (hg : d.size < repr.size) (hcap : repr.size < 2 ^ 30) :
    Filled ⟨repr.set! d.size v, Int32.ofNat (d.size + 1)⟩ (d ++ ⟨#[v]⟩) := by
  have hsz : (d ++ ⟨#[v]⟩).size = d.size + 1 := by rw [ByteArray.size_append, one_size]
  refine ⟨⟨by rw [hsz], fun k hk => ?_, by simp only [hsz, Array.size_set!]; omega, by omega⟩,
    by simp only [Array.size_set!]; omega⟩
  rw [hsz] at hk
  rw [append_get! d _ k (by rw [one_size]; omega), Array.set!_eq_setIfInBounds,
    getElem!_pos _ k (by simp; omega), Array.getElem_setIfInBounds (by omega)]
  by_cases hk' : k < d.size
  · simp only [show d.size ≠ k by omega, hk', ↓reduceIte, ← getElem!_pos repr k (by omega), hd k hk']
  · obtain rfl : k = d.size := by omega
    simp only [Nat.lt_irrefl, ↓reduceIte, Nat.sub_self]
    rfl

theorem push_ok (l : Bytes) (d : ByteArray) (v : UInt8) (h : Filled l d) (hs : d.size < 2 ^ 28) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<u8>::push» l v = pure ((), l') ∧
      Filled l' (d ++ ⟨#[v]⟩) := by
  obtain ⟨⟨hu, hd, hsz, -⟩, hcap⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hd hsz hcap
  subst hu
  by_cases hg : d.size < repr.size
  · refine ⟨⟨repr.set! d.size v, Int32.ofNat (d.size + 1)⟩, ?_, ?_⟩
    · wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::push»,
        «core:prelude/array.wado/Array<u8>::len», Builtin.array_len,
        «core:prelude/array.wado/Array<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg]
    · exact holds_set repr d v hd hg hcap
  · have he : repr.size = d.size := by omega
    refine ⟨⟨(copied (Array.replicate (max (repr.size * 2) 4) default) 0 repr 0 d.size).set! d.size v,
      Int32.ofNat (d.size + 1)⟩, ?_, ?_⟩
    · wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::push»,
        «core:prelude/list.wado/core:prelude/list.wado/List<u8>::grow»,
        «core:prelude/array.wado/Array<u8>::len», Builtin.array_len, Builtin.array_move,
        «core:prelude/array.wado/Array<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hg]
    · refine holds_set _ d v (fun k hk => ?_) (by simp; omega) (by simp; omega)
      rw [copied_get _ _ _ _ _ _ (by simp; omega)]
      simp only [Nat.zero_le, Nat.zero_add, Nat.sub_zero, hk, show k < repr.size by omega, and_self, ↓reduceIte]
      exact hd k hk

theorem reserve_ok (l : Bytes) (d : ByteArray) (w : Nat) (h : Filled l d) (hs : d.size + w < 2 ^ 28) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<u8>::reserve» l (Int32.ofNat w) = pure ((), l') ∧
      Filled l' d ∧ d.size + w ≤ l'.repr.size := by
  obtain ⟨⟨hu, hd, hsz, h30⟩, hcap⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hd hsz hcap
  subst hu
  by_cases hg : d.size + w ≤ repr.size
  · refine ⟨⟨repr, Int32.ofNat d.size⟩, ?_, ⟨⟨rfl, hd, hsz, h30⟩, hcap⟩, hg⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::reserve»,
      «core:prelude/array.wado/Array<u8>::len», Builtin.array_len, hg]
  · refine ⟨⟨copied (Array.replicate (max (max (repr.size * 2) (d.size + w)) 4) default) 0 repr 0 d.size,
      Int32.ofNat d.size⟩, ?_, ⟨⟨rfl, fun k hk => ?_, by simp; omega, h30⟩, by simp; omega⟩, by simp; omega⟩
    · wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::reserve»,
        «core:prelude/list.wado/core:prelude/list.wado/List<u8>::grow_to»,
        «core:prelude/array.wado/Array<u8>::len», Builtin.array_len, Builtin.array_move, hg]
    · rw [copied_get _ _ _ _ _ _ (by simp; omega)]
      simp only [Nat.zero_le, Nat.zero_add, Nat.sub_zero, hk, show k < repr.size by omega, and_self, ↓reduceIte]
      exact hd k hk

/-! ## `push_le`: a number's bytes, least significant first -/

/-- Byte `k` of `x`, least significant first. -/
def leByte (x : Nat) (k : Nat) : UInt8 := (x / 256 ^ k % 256).toUInt8

theorem le_byte (x : UInt64) (i : Nat) (hi : i < 4) :
    (Wado.cast (x >>> UInt64.ofNat (i * 8)) : UInt8) = leByte x.toNat i := by
  apply UInt8.toNat_inj.mp
  unfold leByte
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.toNat_shiftRight, Nat.shiftRight_eq_div_pow,
    UInt64.toNat_ofNat', UInt8.ofInt, Nat.toUInt8_eq, UInt8.toNat_ofNat']
  rw [show i * 8 % 2 ^ 64 % 64 = 8 * i by omega, Nat.pow_mul]
  generalize x.toNat / (2 ^ 8) ^ i = m
  omega

/-- The first `i` bytes of `x`, least significant first. -/
def leBytes (x : Nat) (i : Nat) : ByteArray := ⟨((List.range i).map (leByte x)).toArray⟩

theorem leBytes_size (x i : Nat) : (leBytes x i).size = i := by simp [leBytes, ByteArray.size]

theorem leBytes_succ (x i : Nat) : leBytes x (i + 1) = leBytes x i ++ ⟨#[leByte x i]⟩ := by
  apply ByteArray.ext
  simp [leBytes, List.range_succ, ByteArray.data_append]

/-- The list after `push_within_capacity` wrote `i` bytes of `x` after `n`. -/
def pushes (l : Bytes) (n x : Nat) : Nat → Bytes
  | 0 => l
  | i + 1 => ⟨(pushes l n x i).repr.set! (n + i) (leByte x i), Int32.ofNat (n + i + 1)⟩

theorem pushes_holds (l : Bytes) (d : ByteArray) (x : Nat) (h : Filled l d) :
    ∀ i, d.size + i ≤ l.repr.size → Filled (pushes l d.size x i) (d ++ leBytes x i) ∧
      (pushes l d.size x i).repr.size = l.repr.size := by
  intro i
  induction i with
  | zero =>
    intro _
    refine ⟨?_, rfl⟩
    have e : d ++ leBytes x 0 = d := by apply ByteArray.ext; simp [leBytes, ByteArray.data_append]
    rw [e]; exact h
  | succ i ih =>
    intro hi
    obtain ⟨⟨⟨hu, hd, hsz, -⟩, hcap⟩, hrs⟩ := ih (by omega)
    have hds : (d ++ leBytes x i).size = d.size + i := by simp [ByteArray.size_append, leBytes_size]
    rw [hds] at hd hsz
    have := holds_set (pushes l d.size x i).repr (d ++ leBytes x i) (leByte x i)
      (by rw [hds]; exact hd) (by rw [hds]; omega) hcap
    rw [hds, ByteArray.append_assoc, ← leBytes_succ] at this
    refine ⟨?_, by simp [pushes, hrs]⟩
    simp only [pushes]
    rw [show d.size + i + 1 = d.size + (i + 1) by omega] at this
    exact this

theorem push_within_ok (l : Bytes) (n : Nat) (b : UInt8) (hu : l.used = Int32.ofNat n) (hn : n < l.repr.size)
    (h31 : n + 1 < 2 ^ 31) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::push_within_capacity$unchecked» l b =
      pure ((), ⟨l.repr.set! n b, Int32.ofNat (n + 1)⟩) := by
  wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::push_within_capacity$unchecked»,
    «core:prelude/array.wado/Array<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign», hu]

/-- `push_le`'s loop, writing the `w` low bytes of `x` into the room `reserve`
made. -/
theorem le_loop (F w : Nat) (hw : w ≤ 4) (hF : w < F) (x : UInt64) (l : Bytes) (d : ByteArray) (h : Filled l d)
    (hr : d.size + w ≤ l.repr.size) :
    Yields F (Wado.loop (l, Int32.ofNat 0) fun s =>
      if (!decide (s.snd < Int32.ofNat w)) = true then pure (Step.done 0 (s.fst, s.snd))
      else do
        let r ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>::push_within_capacity$unchecked» s.fst
          (Wado.cast (x >>> Wado.cast (s.snd * Int32.ofNat 8)))
        pure (Step.next (r.snd, s.snd + Int32.ofNat 1)))
      (0, (pushes l d.size x.toNat w, Int32.ofNat w)) := by
  have hc := h.cap
  refine loop_yields _ _ (fun i => (pushes l d.size x.toNat i, Int32.ofNat i)) w F rfl hF ?_ ?_
  · intro i hi
    obtain ⟨⟨⟨hu, -, hsz, -⟩, -⟩, hrs⟩ := pushes_holds l d x.toNat h i (by omega)
    simp only [ByteArray.size_append, leBytes_size] at hu hsz
    wado_step [push_within_ok _ _ _ hu (by omega), hi, le_byte x i (by omega)]
    exact Yields.pure_of_eq rfl
  · wado_step
    exact Yields.pure_of_eq rfl

theorem push_le16_ok (F : Nat) (hF : 2 < F) (l : Bytes) (d : ByteArray) (v : UInt16) (h : Filled l d)
    (hs : d.size + 2 < 2 ^ 28) :
    ∃ l', Yields F («core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>» l v) ((), l') ∧
      Filled l' (d ++ leBytes v.toNat 2) := by
  obtain ⟨l1, e1, h1, hr1⟩ := reserve_ok l d 2 h (by omega)
  have hv : (Wado.cast v : UInt64).toNat = v.toNat := by
    have := v.toNat_lt
    simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt]; omega
  refine ⟨pushes l1 d.size v.toNat 2, ?_, (pushes_holds l1 d v.toNat h1 2 hr1).1⟩
  rw [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>»]
  have hdiv : (WDiv.div (Int32.ofNat 16) (Int32.ofNat 8) : M Int32) = pure (Int32.ofNat 2) := rfl
  wado_step [«core:prelude/bytes.wado/u16^core:prelude/bytes.wado/ToBytes::to_bits_u64»,
    «core:prelude/bytes.wado/u16^core:prelude/bytes.wado/FromLeBytes::bits», e1, hdiv]
  have := le_loop F 2 (by omega) hF (Wado.cast v) l1 d h1 hr1
  rw [hv] at this
  exact Yields.bind this (Yields.pure F _ _)

theorem push_le32_ok (F : Nat) (hF : 4 < F) (l : Bytes) (d : ByteArray) (v : UInt32) (h : Filled l d)
    (hs : d.size + 4 < 2 ^ 28) :
    ∃ l', Yields F («core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u32>» l v) ((), l') ∧
      Filled l' (d ++ leBytes v.toNat 4) := by
  obtain ⟨l1, e1, h1, hr1⟩ := reserve_ok l d 4 h (by omega)
  have hv : (Wado.cast v : UInt64).toNat = v.toNat := by
    have := v.toNat_lt
    simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt]; omega
  refine ⟨pushes l1 d.size v.toNat 4, ?_, (pushes_holds l1 d v.toNat h1 4 hr1).1⟩
  rw [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u32>»]
  have hdiv : (WDiv.div (Int32.ofNat 32) (Int32.ofNat 8) : M Int32) = pure (Int32.ofNat 4) := rfl
  wado_step [«core:prelude/bytes.wado/u32^core:prelude/bytes.wado/ToBytes::to_bits_u64»,
    «core:prelude/bytes.wado/u32^core:prelude/bytes.wado/FromLeBytes::bits», e1, hdiv]
  have := le_loop F 4 (by omega) hF (Wado.cast v) l1 d h1 hr1
  rw [hv] at this
  exact Yields.bind this (Yields.pure F _ _)

/-! ## Appending bytes -/

theorem holds_copy (dst : Array UInt8) (d e : ByteArray) (r : Array UInt8) (a : Nat)
    (hd : ∀ k < d.size, dst[k]! = d[k]!) (hroom : d.size + e.size ≤ dst.size) (hcap : dst.size < 2 ^ 30)
    (he : a + e.size ≤ r.size) (hr : ∀ k < e.size, r[a + k]! = e[k]!) :
    Filled ⟨copied dst d.size r a e.size, Int32.ofNat (d.size + e.size)⟩ (d ++ e) := by
  have hsz : (d ++ e).size = d.size + e.size := ByteArray.size_append
  refine ⟨⟨by rw [hsz], fun k hk => ?_, by simp only [hsz, copied_size]; omega, by omega⟩,
    by simp only [copied_size]; omega⟩
  rw [hsz] at hk
  rw [copied_get _ _ _ _ _ _ (by omega), append_get! d e k (by omega)]
  by_cases hk' : k < d.size
  · simp only [show ¬d.size ≤ k by omega, false_and, ↓reduceIte, hk', hd k hk']
  · simp only [show d.size ≤ k by omega, show k < d.size + e.size by omega,
      show a + (k - d.size) < r.size by omega, and_self, ↓reduceIte, hk', hr _ (by omega : k - d.size < e.size)]

theorem append_empty (d e : ByteArray) (h : e.size = 0) : d ++ e = d := by
  apply ByteArray.ext_getElem (by rw [ByteArray.size_append]; omega)
  intro k hk _
  rw [ByteArray.getElem_append_left]

theorem extend_from_slice_ok (l : Bytes) (d e : ByteArray) (r : Array UInt8) (a : Nat) (h : Filled l d)
    (he : a + e.size ≤ r.size) (hr : ∀ k < e.size, r[a + k]! = e[k]!) (h31 : a + e.size < 2 ^ 31)
    (hs : d.size + e.size < 2 ^ 28) :
    ∃ l', «core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice» l
        ⟨r, Int32.ofNat a, Int32.ofNat (a + e.size)⟩ = pure ((), l') ∧ Filled l' (d ++ e) := by
  obtain ⟨⟨hu, hd, hsz, h30⟩, hcap⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hd hsz hcap
  subst hu
  by_cases h0 : e.size = 0
  · refine ⟨⟨repr, Int32.ofNat d.size⟩, ?_, by rw [append_empty d e h0]; exact ⟨⟨rfl, hd, hsz, h30⟩, hcap⟩⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice», h0]
  by_cases hg : d.size + e.size ≤ repr.size
  · refine ⟨_, ?_, holds_copy repr d e r a hd hg hcap he hr⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice», h0, hg,
      «core:prelude/array.wado/Array<u8>::len», Builtin.array_len,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start», Nat.add_sub_cancel_left]
  · refine ⟨_, ?_, holds_copy (copied (Array.replicate (max (max (repr.size * 2) (d.size + e.size)) 4) default)
      0 repr 0 d.size) d e r a (fun k hk => ?_) (by simp; omega) (by simp; omega) he hr⟩
    · wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice», h0, hg,
        «core:prelude/list.wado/core:prelude/list.wado/List<u8>::grow_to»,
        «core:prelude/array.wado/Array<u8>::len», Builtin.array_len, Builtin.array_move,
        «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
        «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start», Nat.add_sub_cancel_left]
    · rw [copied_get _ _ _ _ _ _ (by simp; omega)]
      simp only [Nat.zero_le, Nat.zero_add, Nat.sub_zero, hk, show k < repr.size by omega, and_self, ↓reduceIte]
      exact hd k hk

theorem extend_eq (l o : Bytes) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend» l o =
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice» l ⟨o.repr, 0, o.used⟩ := by
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start», Int32.sub_zero, pure_bind]

theorem leBytes_le16 (v : Nat) : leBytes v 2 = le16 v := by
  apply ByteArray.ext
  simp [leBytes, le16, leByte, List.range_succ]

theorem leBytes_le32 (v : UInt32) : leBytes v.toNat 4 = le32 v := by
  have := v.toNat_lt
  apply ByteArray.ext
  simp [leBytes, le32, le16, leByte, ByteArray.data_append, List.range_succ]
  exact ⟨congrArg UInt8.ofNat (by omega), congrArg UInt8.ofNat (by omega)⟩

/-! ## The header's fields -/

/-- An optional field as the spec holds it: absent where Wado's is empty. -/
def opt (b : ByteArray) : Option ByteArray := if b.size = 0 then none else some b

/-- The spec's header for Wado's `w`, whose optional fields hold `e`, `n` and `c`. -/
def specOf (w : «core:zlib/GzipHeader») (os : Nat) (e n c : ByteArray) : GzipHeader :=
  { text := w.text, hcrc := w.hcrc, mtime := w.time, os := os, extra := opt e, name := opt n, comment := opt c }

theorem gzip_flags_eq (w : «core:zlib/GzipHeader») (os : Nat) (e n c : ByteArray)
    (he : w.extra.used = Int32.ofNat e.size) (hn : w.name.used = Int32.ofNat n.size)
    (hc : w.comment.used = Int32.ofNat c.size) (he31 : e.size < 2 ^ 31) (hn31 : n.size < 2 ^ 31)
    (hc31 : c.size < 2 ^ 31) :
    «core:zlib/gzip_flags» w = pure (flagByte (specOf w os e n c)).toUInt8 := by
  obtain ⟨text, time, wos, extra, name, comment, hcrc⟩ := w
  simp only at he hn hc
  by_cases e0 : e.size = 0 <;> by_cases n0 : n.size = 0 <;> by_cases c0 : c.size = 0 <;> cases text <;>
    cases hcrc <;>
    wado_step [«core:zlib/gzip_flags», «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len»,
      «core:prelude/string.wado/core:prelude/string.wado/String::len», he, hn, hc, e0, n0, c0, specOf, flagByte, opt,
      Option.isSome_none, Option.isSome_some] <;>
    rfl

theorem yields_of_eq {F : Nat} {m : M α} {a : α} (e : m = pure a) : Yields F m a := e ▸ Yields.pure F a _

theorem push_extra_field_ok (F : Nat) (hF : 2 < F) (l x : Bytes) (d e : ByteArray) (h : Filled l d)
    (hx : HoldsBytes x.repr x.used e) (he : e.size < 65536) (hs : d.size + e.size + 2 < 2 ^ 28) :
    ∃ l', Yields F («core:zlib/push_extra_field» l x) ((), l') ∧ Filled l' (d ++ extraBytes (opt e)) := by
  obtain ⟨hu, hle, hel⟩ := hx
  by_cases h0 : e.size = 0
  · refine ⟨l, yields_of_eq ?_, by
      simp only [opt, h0, ↓reduceIte, extraBytes, append_empty d ByteArray.empty rfl]; exact h⟩
    wado_step [«core:zlib/push_extra_field», «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, h0]
  have hv : (Wado.cast (Int32.ofNat e.size) : UInt16) = UInt16.ofNat e.size := by
    apply UInt16.toNat_inj.mp
    simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt16.ofInt, Int32.toInt_ofNat_of_lt (show e.size < 2 ^ 31 by omega)]
    omega
  have hvn : (UInt16.ofNat e.size).toNat = e.size := by simp; omega
  obtain ⟨l1, y1, h1⟩ := push_le16_ok F hF l d (UInt16.ofNat e.size) h (by omega)
  rw [hvn] at h1
  obtain ⟨l2, e2, h2⟩ := extend_from_slice_ok l1 (d ++ leBytes e.size 2) e x.repr 0 h1 (by omega)
    (fun k hk => by rw [Nat.zero_add]; exact hel k hk) (by omega) (by rw [ByteArray.size_append, leBytes_size]; omega)
  refine ⟨l2, ?_, by
    simp only [opt, h0, ↓reduceIte, extraBytes, ← leBytes_le16, ← ByteArray.append_assoc]; exact h2⟩
  rw [«core:zlib/push_extra_field»]
  wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, h0, hv, extend_eq]
  rw [Nat.zero_add] at e2
  exact Yields.bind y1 (yields_of_eq (by simp only [e2, pure_bind]))

theorem push_zero_terminated_ok (l : Bytes) (s : TranslatedUtf8.Str) (d n : ByteArray) (h : Filled l d)
    (hn : HoldsBytes s.repr s.used n) (hs : d.size + n.size + 1 < 2 ^ 28) :
    ∃ l', «core:zlib/push_zero_terminated» l s = pure ((), l') ∧ Filled l' (d ++ termBytes (opt n)) := by
  obtain ⟨hu, hle, hel⟩ := hn
  by_cases h0 : n.size = 0
  · refine ⟨l, ?_, by simp only [opt, h0, ↓reduceIte, termBytes, append_empty d ByteArray.empty rfl]; exact h⟩
    wado_step [«core:zlib/push_zero_terminated», «core:prelude/string.wado/core:prelude/string.wado/String::len», hu,
      h0]
  obtain ⟨l1, e1, h1⟩ := extend_from_slice_ok l d n s.repr 0 h (by omega)
    (fun k hk => by rw [Nat.zero_add]; exact hel k hk) (by omega) (by omega)
  obtain ⟨l2, e2, h2⟩ := push_ok l1 (d ++ n) 0 h1 (by rw [ByteArray.size_append]; omega)
  refine ⟨l2, ?_, by simp only [opt, h0, ↓reduceIte, termBytes, ← ByteArray.append_assoc]; exact h2⟩
  rw [Nat.zero_add] at e1
  wado_step [«core:zlib/push_zero_terminated», «core:prelude/string.wado/core:prelude/string.wado/String::len»,
    «core:prelude/string.wado/core:prelude/string.wado/String::as_bytes»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_new», hu, h0, e1, e2]

end TranslatedGzipWrite
