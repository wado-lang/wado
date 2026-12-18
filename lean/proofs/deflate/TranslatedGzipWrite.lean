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
  refine ⟨⟨⟨by rw [hsz], by simp only [hsz, Array.size_set!]; omega, fun k hk => ?_⟩, by omega⟩,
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
  obtain ⟨⟨⟨hu, hsz, hd⟩, -⟩, hcap⟩ := h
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
  obtain ⟨⟨⟨hu, hsz, hd⟩, h30⟩, hcap⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hd hsz hcap
  subst hu
  by_cases hg : d.size + w ≤ repr.size
  · refine ⟨⟨repr, Int32.ofNat d.size⟩, ?_, ⟨⟨⟨rfl, hsz, hd⟩, h30⟩, hcap⟩, hg⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::reserve»,
      «core:prelude/array.wado/Array<u8>::len», Builtin.array_len, hg]
  · refine ⟨⟨copied (Array.replicate (max (repr.size * 2) (max (d.size + w) 4)) default) 0 repr 0 d.size,
      Int32.ofNat d.size⟩, ?_, ⟨⟨⟨rfl, by simp; omega, fun k hk => ?_⟩, h30⟩, by simp; omega⟩, by simp; omega⟩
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

/-- Bytes `f 0`, …, `f (i - 1)`. -/
def byteRun (f : Nat → UInt8) (i : Nat) : ByteArray := ⟨((List.range i).map f).toArray⟩

theorem byteRun_size (f : Nat → UInt8) (i : Nat) : (byteRun f i).size = i := by simp [byteRun, ByteArray.size]

theorem byteRun_succ (f : Nat → UInt8) (i : Nat) : byteRun f (i + 1) = byteRun f i ++ ⟨#[f i]⟩ := by
  apply ByteArray.ext
  simp [byteRun, List.range_succ, ByteArray.data_append]

/-- The first `i` bytes of `x`, least significant first. -/
abbrev leBytes (x : Nat) (i : Nat) : ByteArray := byteRun (leByte x) i

theorem leBytes_size (x i : Nat) : (leBytes x i).size = i := byteRun_size _ _

/-- The list after `push_within_capacity` wrote `f 0`, …, `f (i - 1)` after `n`. -/
def pushes (l : Bytes) (n : Nat) (f : Nat → UInt8) : Nat → Bytes
  | 0 => l
  | i + 1 => ⟨(pushes l n f i).repr.set! (n + i) (f i), Int32.ofNat (n + i + 1)⟩

theorem pushes_holds (l : Bytes) (d : ByteArray) (f : Nat → UInt8) (h : Filled l d) :
    ∀ i, d.size + i ≤ l.repr.size → Filled (pushes l d.size f i) (d ++ byteRun f i) ∧
      (pushes l d.size f i).repr.size = l.repr.size := by
  intro i
  induction i with
  | zero =>
    intro _
    refine ⟨?_, rfl⟩
    have e : d ++ byteRun f 0 = d := by apply ByteArray.ext; simp [byteRun, ByteArray.data_append]
    rw [e]; exact h
  | succ i ih =>
    intro hi
    obtain ⟨⟨⟨⟨hu, hsz, hd⟩, -⟩, hcap⟩, hrs⟩ := ih (by omega)
    have hds : (d ++ byteRun f i).size = d.size + i := by simp [ByteArray.size_append, byteRun_size]
    rw [hds] at hd hsz
    have := holds_set (pushes l d.size f i).repr (d ++ byteRun f i) (f i)
      (by rw [hds]; exact hd) (by rw [hds]; omega) hcap
    rw [hds, ByteArray.append_assoc, ← byteRun_succ] at this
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
    Yields F (Wado.loop (l, Int32.ofNat 0)
      («core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u32>$loop_1» x (Int32.ofNat w)))
      (0, (pushes l d.size (leByte x.toNat) w, Int32.ofNat w)) := by
  have hc := h.cap
  refine loop_yields _ _ (fun i => (pushes l d.size (leByte x.toNat) i, Int32.ofNat i)) w F rfl hF ?_ ?_
  · intro i hi
    obtain ⟨⟨⟨⟨hu, hsz, -⟩, -⟩, -⟩, hrs⟩ := pushes_holds l d (leByte x.toNat) h i (by omega)
    simp only [ByteArray.size_append, leBytes_size] at hu hsz
    wado_step [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u32>$loop_1»,
      push_within_ok _ _ _ hu (by omega), hi, le_byte x i (by omega)]
    exact Yields.pure_of_eq rfl
  · wado_step [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u32>$loop_1»]
    exact Yields.pure_of_eq rfl

/-- `push_le<u16>`'s loop is `push_le<u32>`'s: both shift a `UInt64`. -/
theorem le_loop_u16 :
    «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>$loop_1» =
      «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u32>$loop_1» := rfl

theorem push_le16_ok (F : Nat) (hF : 2 < F) (l : Bytes) (d : ByteArray) (v : UInt16) (h : Filled l d)
    (hs : d.size + 2 < 2 ^ 28) :
    ∃ l', Yields F («core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>» l v) ((), l') ∧
      Filled l' (d ++ leBytes v.toNat 2) := by
  obtain ⟨l1, e1, h1, hr1⟩ := reserve_ok l d 2 h (by omega)
  have hv : (Wado.cast v : UInt64).toNat = v.toNat := by
    have := v.toNat_lt
    simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt]; omega
  refine ⟨pushes l1 d.size (leByte v.toNat) 2, ?_, (pushes_holds l1 d _ h1 2 hr1).1⟩
  rw [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>»]
  have hdiv : (WDiv.div (Int32.ofNat 16) (Int32.ofNat 8) : M Int32) = pure (Int32.ofNat 2) := rfl
  wado_step [«core:prelude/bytes.wado/u16^core:prelude/bytes.wado/ToBytes::to_bits_u64»,
    «core:prelude/bytes.wado/u16^core:prelude/bytes.wado/FromLeBytes::bits», e1, hdiv]
  have := le_loop F 2 (by omega) hF (Wado.cast v) l1 d h1 hr1
  rw [hv, ← le_loop_u16] at this
  exact Yields.bind this (Yields.pure F _ _)

theorem push_le32_ok (F : Nat) (hF : 4 < F) (l : Bytes) (d : ByteArray) (v : UInt32) (h : Filled l d)
    (hs : d.size + 4 < 2 ^ 28) :
    ∃ l', Yields F («core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u32>» l v) ((), l') ∧
      Filled l' (d ++ leBytes v.toNat 4) := by
  obtain ⟨l1, e1, h1, hr1⟩ := reserve_ok l d 4 h (by omega)
  have hv : (Wado.cast v : UInt64).toNat = v.toNat := by
    have := v.toNat_lt
    simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt]; omega
  refine ⟨pushes l1 d.size (leByte v.toNat) 4, ?_, (pushes_holds l1 d _ h1 4 hr1).1⟩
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
  refine ⟨⟨⟨by rw [hsz], by simp only [hsz, copied_size]; omega, fun k hk => ?_⟩, by omega⟩,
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
  obtain ⟨⟨⟨hu, hsz, hd⟩, h30⟩, hcap⟩ := h
  obtain ⟨repr, used⟩ := l
  simp only at hu hd hsz hcap
  subst hu
  by_cases h0 : e.size = 0
  · refine ⟨⟨repr, Int32.ofNat d.size⟩, ?_, by rw [append_empty d e h0]; exact ⟨⟨⟨rfl, hsz, hd⟩, h30⟩, hcap⟩⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice», h0]
  by_cases hg : d.size + e.size ≤ repr.size
  · refine ⟨_, ?_, holds_copy repr d e r a hd hg hcap he hr⟩
    wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice», h0, hg,
      «core:prelude/array.wado/Array<u8>::len», Builtin.array_len,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start», Nat.add_sub_cancel_left]
  · refine ⟨_, ?_, holds_copy (copied (Array.replicate (max (repr.size * 2) (max (d.size + e.size) 4)) default)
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
  simp [byteRun, le16, leByte, List.range_succ]

theorem leBytes_le32 (v : UInt32) : leBytes v.toNat 4 = le32 v := by
  have := v.toNat_lt
  apply ByteArray.ext
  simp [byteRun, le32, le16, leByte, ByteArray.data_append, List.range_succ]
  exact ⟨congrArg UInt8.ofNat (by omega), congrArg UInt8.ofNat (by omega)⟩

theorem with_capacity_ok (cap : Nat) (hcap : cap < 2 ^ 30) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::with_capacity» (Int32.ofNat cap) =
      pure ⟨Array.replicate cap default, 0⟩ ∧ Filled ⟨Array.replicate cap default, 0⟩ .empty :=
  ⟨by wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::with_capacity»],
    ⟨⟨⟨rfl, Nat.zero_le _, fun _ h => absurd h (Nat.not_lt_zero _)⟩, by decide⟩, by simp; omega⟩⟩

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

/-- The bytes `gzip_header_bytes` pushes one at a time are `fieldsBytes`'. -/
theorem fields_layout (f o : UInt8) (t : UInt32) (X Y Z : ByteArray) :
    ByteArray.empty ++ ⟨#[31]⟩ ++ ⟨#[139]⟩ ++ ⟨#[8]⟩ ++ ⟨#[f]⟩ ++ leBytes t.toNat 4 ++ ⟨#[0]⟩ ++ ⟨#[o]⟩ ++ X ++ Y ++ Z =
      ⟨#[31, 139, 8, f]⟩ ++ le32 t ++ ⟨#[0, o]⟩ ++ X ++ Y ++ Z := by
  rw [leBytes_le32]
  apply ByteArray.ext
  simp [ByteArray.data_append, -Array.append_singleton]

/-! ## FHCRC: the CRC-32 of the header so far, through linear memory -/

open TranslatedAllocator TranslatedInflateCopy

/-- `pack_ptr_len` keeps the pointer in its low 32 bits. -/
theorem cast_pack (p len : Nat) :
    (Wado.cast ((Wado.cast (Wado.cast (Int32.ofNat p) : UInt32) : Int64) |||
      ((Wado.cast (Int32.ofNat len) : Int64) <<< (32 : Int64))) : Int32) = Int32.ofNat p := by
  apply Int32.toBitVec_inj.mp
  simp only [Wado.cast, WInt.ofInt, WInt.toInt, Int32.ofInt_int64ToInt, Int64.toInt32_or, Int64.toInt32_ofInt,
    Int32.toBitVec_or, Int32.toBitVec_ofInt, Int64.toBitVec_toInt32, Int64.toBitVec_shiftLeft, Int64.toBitVec_ofInt]
  have hs : (Int64.toBitVec 32).smod 64 = 32#64 := rfl
  have hhi : ∀ y : BitVec 64, BitVec.signExtend 32 (y <<< 32) = 0#32 := fun y => by
    rw [BitVec.signExtend_eq_setWidth_of_le _ (by decide)]
    apply BitVec.eq_of_toNat_eq
    simp only [BitVec.toNat_setWidth, BitVec.toNat_shiftLeft, Nat.shiftLeft_eq, BitVec.toNat_ofNat]
    rw [Nat.mod_mod_of_dvd _ (by decide : 2 ^ 32 ∣ 2 ^ 64), Nat.mul_mod_left]
  rw [hs, BitVec.shiftLeft_eq', show (32#64).toNat = 32 from rfl, hhi, BitVec.or_zero]
  apply BitVec.eq_of_toNat_eq
  rw [BitVec.toNat_ofInt]
  have h1 : (Int32.ofNat p).toBitVec.toNat = p % 2 ^ 32 := rfl
  have h2 : (Int32.ofNat p).toInt = ((Int32.ofNat p).toBitVec.toNat : Int).bmod (2 ^ 32) :=
    BitVec.toInt_eq_toNat_bmod _
  have h3 := @Int.bmod_emod ((Int32.ofNat p).toBitVec.toNat : Int) (2 ^ 32)
  rw [h1] at h2 h3
  rw [h1, h2]
  simp only [UInt32.ofInt, UInt32.toNat_ofNat']
  omega

/-- The heap's records read no cell. -/
theorem heap_recell {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {mem : Mem} (h : Heap bs bins fr mem)
    (c : Array Int) : Heap bs bins fr { mem with cells := c } :=
  ⟨h.core, h.hoff, h.hfr, h.hsz, h.hpage, h.hwsz, h.req, h.live⟩

/-- `lowered` copies the list's bytes into a block `realloc` hands out, and
views them through a new live cell. -/
theorem lowered_list_ok (l : Bytes) (D : ByteArray) (h : Filled l D) (h0 : 0 < D.size) {bs : List Blk}
    {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (hh : Heap bs bins fr mem) (hF : bs.length + 33 < F)
    (hFd : D.size < F) (hroom : fr + wide D.size < 2 ^ 32) :
    ∃ p mem1 bs1 bins1 fr1, «core:linear/core:prelude/list.wado/List<u8>^core:linear/ListArg<u8>::lowered» l mem F =
        .ok (⟨Int32.ofNat p, Int32.ofNat D.size, Int32.ofNat D.size, ⟨mem.cells.size⟩, .None, false⟩, mem1) ∧
      Heap bs1 bins1 fr1 mem1 ∧ fr1 ≤ fr + wide D.size ∧ mem1.blocks = (p, D.size) :: mem.blocks ∧
      (∀ q m, (q, m) ∈ mem.blocks → q ≠ p) ∧ Viewed p D 0 D.size ⟨mem.cells.size⟩ mem1 := by
  obtain ⟨⟨⟨hu, hsz, hd⟩, h30⟩, -⟩ := h
  obtain ⟨mem', p, bs', bins', fr', hr, hh', hfr', hbl, hpb, hsz', hap, -, hce, -, -⟩ :=
    realloc_alloc_ok mem F D.size hh 0 1 h0 (by omega) hF hroom
  have hblk := hh'.block (p := p) (m := D.size) (by rw [hbl]; exact List.mem_cons_self ..)
  obtain ⟨mem2, h2, hc⟩ := to_memory_runs l.repr D 0 p F mem' (by simpa using hd) (by omega) (by omega)
    (by omega) hFd mem' ⟨⟨by omega, by omega, fun k _ hk => absurd hk (Nat.not_lt_zero _)⟩,
      ⟨rfl, rfl, rfl, rfl, rfl, fun _ _ => ⟨rfl, rfl⟩⟩, by omega, by rw [hh'.hwsz]; omega⟩
  obtain ⟨hcopy, ht, -, -⟩ := hc
  have hh2 := hh'.touched ht (by rw [hbl]; exact List.mem_cons_self ..) (Nat.le_refl _) (Nat.le_refl _)
  refine ⟨p, { mem2 with cells := mem2.cells.push 0 }, bs', bins', fr', ?_, heap_recell hh2 _, hfr', ?_,
    fun q m hq e => ?_, ⟨hcopy, ?_⟩⟩
  · simp only [«core:linear/core:prelude/list.wado/List<u8>^core:linear/ListArg<u8>::lowered»,
      «core:linear/core:prelude/slice.wado/Slice<u8>^core:linear/ListArg<u8>::lowered»,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/slice.wado/AsSlice::as_slice»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_new»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start», «core:rt/cm_lower_list_u8»,
      «core:rt/pack_ptr_len», «core:linear/core:linear/view_of<u8>», «core:prelude/shared.wado/Shared<bool>::new»,
      hu, Int32.sub_zero, pure_bind, bind_assoc]
    rw [bind_ok _ _ _ _ _ _ hr]
    simp only [cast_u32_i32, i32_lit] at h2 ⊢
    rw [bind_ok _ _ _ _ _ _ h2]
    simp only [cast_pack, shared_new, bind, StateT.bind, ReaderT.bind, Except.bind, get, getThe,
      MonadStateOf.get, StateT.get, set, MonadStateOf.set, StateT.set, pure, StateT.pure, ReaderT.pure, Except.pure,
      ht.2.2.2.2.1, hce]
    rfl
  · show mem2.blocks = _
    rw [ht.2.2.1, hbl]
  · have := hap q m hq
    have := hh.block hq
    omega
  · simp [ht.2.2.2.2.1, hce]

/-- Dropping a view that owns its block releases its cell and frees the block. -/
theorem drop_owned_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F p n : Nat)
    (h : Heap bs bins fr mem) (hpm : (p, n) ∈ mem.blocks) (hn : 0 < n) (hn31 : n < 2 ^ 31) (c : Shared Bool)
    (hc : c.id < mem.cells.size) (o : «core:prelude/option.wado/Option<&core:linear/LinearArray<u8>>») :
    ∃ mem' bs' bins', «$drop$core:linear/ListView<u8>» ⟨Int32.ofNat p, Int32.ofNat n, Int32.ofNat n, c, o, false⟩
        mem F = .ok ((), mem') ∧ Heap bs' bins' fr mem' ∧ mem'.blocks = mem.blocks.filter (·.1 != p) := by
  obtain ⟨mem', bs', bins', hr, hh', hbl, -⟩ :=
    realloc_free_ok { mem with cells := mem.cells.set! c.id 1 } F p n (heap_recell h _) hpm (Int32.ofNat n)
      (Int32.ofNat 1)
  refine ⟨mem', bs', bins', ?_, hh', hbl⟩
  have hpos : decide (Int32.ofNat n > 0) = true := by
    simp only [gt_iff_lt, decide_eq_true_eq]
    rw [Int32.lt_iff_toInt_lt, Int32.toInt_ofNat_of_lt hn31]
    simp; omega
  simp only [«$drop$core:linear/ListView<u8>», «core:linear/core:linear/ListView<u8>^core:prelude/traits.wado/Drop::drop»,
    shared_set, hc, hpos, ↓reduceIte, Builtin.size_of, bind, StateT.bind, ReaderT.bind, Except.bind, get, getThe,
    MonadStateOf.get, StateT.get, set, MonadStateOf.set, StateT.set, pure, StateT.pure, ReaderT.pure, Except.pure]
  simp only [CellValue.toInt, ↓reduceIte, show Bits.width UInt8 = 1 from rfl]
  rw [hr]

/-! ## The header -/

theorem fieldsBytes_size (h : GzipHeader) :
    (fieldsBytes h).size = 10 + (extraBytes h.extra).size + (termBytes h.name).size + (termBytes h.comment).size := by
  simp only [fieldsBytes, ByteArray.size_append, le32, le16_size]
  have : (⟨#[31, 139, 8, (flagByte h).toUInt8]⟩ : ByteArray).size = 4 := rfl
  have : (⟨#[0, h.os.toUInt8]⟩ : ByteArray).size = 2 := rfl
  omega

theorem extraBytes_size (e : ByteArray) : (extraBytes (opt e)).size ≤ e.size + 2 := by
  unfold opt; split <;> simp [extraBytes, ByteArray.size_append, le16_size]; omega

theorem termBytes_size (n : ByteArray) : (termBytes (opt n)).size ≤ n.size + 1 := by
  unfold opt; split <;> simp [termBytes, ByteArray.size_append, one_size]

/-- `gzip_header_bytes` writes `headerBytes` of the spec's header for `w`, and
leaves the heap with the blocks it found. -/
theorem gzip_header_bytes_ok (w : «core:zlib/GzipHeader») (os : Nat) (e n c : ByteArray) (cap : Nat)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hsz : e.size + n.size + c.size < 2 ^ 27) (hcap : cap < 2 ^ 30)
    {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (hh : Heap bs bins fr mem)
    (hF : 2 ^ 28 < F) (hroom : fr + wide (fieldsBytes (specOf w os e n c)).size < 2 ^ 32) :
    ∃ out mem' bs' bins' fr', «core:zlib/gzip_header_bytes» w (Int32.ofNat cap) mem F = .ok (out, mem') ∧
      Filled out (headerBytes (specOf w os e n c)) ∧ Heap bs' bins' fr' mem' ∧ mem'.blocks = mem.blocks ∧
      fr' ≤ fr + wide (fieldsBytes (specOf w os e n c)).size := by
  have hbl := hh.length
  have hxs := extraBytes_size e
  have hns := termBytes_size n
  have hcs := termBytes_size c
  obtain ⟨e0, h0⟩ := with_capacity_ok cap hcap
  obtain ⟨l1, e1, h1⟩ := push_ok _ _ 31 h0 (by simp)
  obtain ⟨l2, e2, h2⟩ := push_ok l1 _ 139 h1 (by simp [one_size])
  obtain ⟨l3, e3, h3⟩ := push_ok l2 _ 8 h2 (by simp [ByteArray.size_append, one_size])
  obtain ⟨l4, e4, h4⟩ := push_ok l3 _ (flagByte (specOf w os e n c)).toUInt8 h3
    (by simp [ByteArray.size_append, one_size])
  obtain ⟨l5, y5, h5⟩ := push_le32_ok F (by omega) l4 _ w.time h4 (by simp [ByteArray.size_append, one_size])
  obtain ⟨l6, e6, h6⟩ := push_ok l5 _ 0 h5 (by simp [ByteArray.size_append, one_size, leBytes_size])
  obtain ⟨l7, e7, h7⟩ := push_ok l6 _ os.toUInt8 h6 (by simp [ByteArray.size_append, one_size, leBytes_size])
  obtain ⟨l8, y8, h8⟩ := push_extra_field_ok F (by omega) l7 w.extra _ e h7 he he16
    (by simp [ByteArray.size_append, one_size, leBytes_size]; omega)
  obtain ⟨l9, e9, h9⟩ := push_zero_terminated_ok l8 w.name _ n h8 hn
    (by simp [ByteArray.size_append, one_size, leBytes_size]; omega)
  obtain ⟨l10, e10, h10⟩ := push_zero_terminated_ok l9 w.comment _ c h9 hc
    (by simp [ByteArray.size_append, one_size, leBytes_size]; omega)
  rw [fields_layout] at h10
  have hfl := gzip_flags_eq w os e n c he.1 hn.1 hc.1 (by omega) (by omega) (by omega)
  have hcast : (Wado.cast w.os : UInt8) = os.toUInt8 := by rw [hos, cast_i32_u8 os hos8]
  change Filled l10 (fieldsBytes (specOf w os e n c)) at h10
  have hds : (fieldsBytes (specOf w os e n c)).size =
      10 + (extraBytes (opt e)).size + (termBytes (opt n)).size + (termBytes (opt c)).size :=
    fieldsBytes_size _
  rw [«core:zlib/gzip_header_bytes»]
  simp only [e0, e1, e2, e3, e4, hfl, «core:zlib/GZIP_MAGIC1», «core:zlib/GZIP_MAGIC2», pure_bind]
  have hsh : (specOf w os e n c).hcrc = w.hcrc := rfl
  rw [bind_ok _ _ _ _ _ _ (y5 mem trivial)]
  simp only [e6, hcast, e7, pure_bind]
  rw [bind_ok _ _ _ _ _ _ (y8 mem trivial)]
  simp only [e9, e10, pure_bind]
  cases hb : w.hcrc
  · refine ⟨l10, mem, bs, bins, fr, ?_, ?_, hh, rfl, by omega⟩
    · simp only [Bool.false_eq_true, ↓reduceIte]
      rfl
    · rw [headerBytes, hsh, hb]
      exact h10
  · generalize hD : fieldsBytes (specOf w os e n c) = D at h10 hds hroom ⊢
    obtain ⟨p, mem1, bs1, bins1, fr1, eL, hh1, hfr1, hbl1, hne, hv⟩ :=
      lowered_list_ok l10 D h10 (by omega) mem F hh (by omega) (by omega) hroom
    have hcrc := TranslatedCrc32.crc32_eq D ⟨Int32.ofNat p, Int32.ofNat D.size, Int32.ofNat D.size,
      ⟨mem.cells.size⟩, .None, false⟩ p F rfl rfl (by omega) (by omega) mem1 hv
    obtain ⟨mem2, bs2, bins2, ed, hh2, hbl2⟩ := drop_owned_ok mem1 F p D.size hh1 (by rw [hbl1]; simp)
      (by omega) (by omega) ⟨mem.cells.size⟩ (by
        have hc0 := hv.2
        rcases Nat.lt_or_ge mem.cells.size mem1.cells.size with h' | h'
        · exact h'
        · rw [Array.getElem?_eq_none h'] at hc0; cases hc0)
      .None
    obtain ⟨l11, y11, h11⟩ := push_le16_ok F (by omega) l10 D (Wado.cast (crc32 D)) h10 (by omega)
    refine ⟨l11, mem2, bs2, bins2, fr1, ?_, ?_, hh2, ?_, hfr1⟩
    · simp only [↓reduceIte, «core:zlib/crc32_init», «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len»,
        h10.rep.hu, pure_bind]
      rw [bind_ok _ _ _ _ _ _ eL, bind_ok _ _ _ _ _ _ hcrc]
      simp only [Bool.not_false, ↓reduceIte]
      rw [bind_ok _ _ _ _ _ _ ed, bind_ok _ _ _ _ _ _ (y11 mem2 trivial)]
      rfl
    · have hv16 : (Wado.cast (crc32 D) : UInt16).toNat = (crc32 D).toNat % 65536 := by
        simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt16.ofInt]
        omega
      rw [headerBytes, hsh, hb, hD]
      simp only [↓reduceIte, ← leBytes_le16, ← hv16]
      exact h11
    · rw [hbl2, hbl1, List.filter_cons, bne_self_eq_false]
      simp only [Bool.false_eq_true, ↓reduceIte]
      rw [List.filter_eq_self]
      intro x hx
      simpa using hne x.1 x.2 hx

/-- info: 'TranslatedGzipWrite.gzip_header_bytes_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms gzip_header_bytes_ok

theorem opt_some {b s : ByteArray} (h : opt b = some s) : s = b := by
  unfold opt at h; split at h <;> cases h; rfl

/-- `gzip_header_bytes` writes a header from which the spec reads back the
`GzipHeader` it was given, where OS fits its byte, the extra field fits XLEN,
and FNAME and FCOMMENT hold no zero byte. The spec reads `specOf`'s fields,
whose optional ones hold Wado's bytes, and stops where the header ends. -/
theorem gzip_header_bytes_reads_back (w : «core:zlib/GzipHeader») (os : Nat) (e n c : ByteArray) (cap : Nat)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hn0 : ∀ k < n.size, n[k]! ≠ 0) (hc0 : ∀ k < c.size, c[k]! ≠ 0)
    (hsz : e.size + n.size + c.size < 2 ^ 27) (hcap : cap < 2 ^ 30)
    {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (hh : Heap bs bins fr mem)
    (hF : 2 ^ 28 < F) (hroom : fr + wide (e.size + n.size + c.size + 14) < 2 ^ 32) :
    ∃ out mem' bs' bins' fr', «core:zlib/gzip_header_bytes» w (Int32.ofNat cap) mem F = .ok (out, mem') ∧
      Heap bs' bins' fr' mem' ∧ mem'.blocks = mem.blocks ∧ ∃ d, HoldsBytes out.repr out.used d ∧
        (∀ rest, gzipHeader (d ++ rest) 0 = .ok (specOf w os e n c, d.size)) ∧
          HeaderAgrees w (specOf w os e n c) := by
  have hds := fieldsBytes_size (specOf w os e n c)
  have := extraBytes_size e
  have := termBytes_size n
  have := termBytes_size c
  simp only [specOf] at hds
  have hw : wide (fieldsBytes (specOf w os e n c)).size ≤ wide (e.size + n.size + c.size + 14) := by
    unfold wide; rw [specOf, hds]; omega
  obtain ⟨out, mem', bs', bins', fr', ev, hout, hh', hbl, -⟩ := gzip_header_bytes_ok w os e n c cap hos hos8 he hn hc
    he16 hsz hcap mem F hh hF (by omega)
  obtain ⟨⟨⟨hu, hs, hd⟩, -⟩, -⟩ := hout
  refine ⟨out, mem', bs', bins', fr', ev, hh', hbl, _, ⟨hu, hs, hd⟩, fun rest => ?_, ?_⟩
  · refine gzipHeader_headerBytes _ ⟨hos8, fun x hx => ?_, fun x hx => ?_, fun x hx => ?_⟩ rest
    · rw [opt_some hx]; exact he16
    · rw [opt_some hx]; exact hn0
    · rw [opt_some hx]; exact hc0
  · refine ⟨rfl, rfl, rfl, hos, ?_, ?_, ?_⟩
    · simp only [specOf, opt]
      split
      · exact ⟨by rw [he.1]; simp [*], by simp, fun k hk => absurd hk (by simp)⟩
      · exact he
    · simp only [specOf, opt]
      split
      · simp only [TextAgrees, hn.1, *]; rfl
      · exact fun _ => hn
    · simp only [specOf, opt]
      split
      · simp only [TextAgrees, hc.1, *]; rfl
      · exact fun _ => hc

/-- info: 'TranslatedGzipWrite.gzip_header_bytes_reads_back' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms gzip_header_bytes_reads_back

end TranslatedGzipWrite
