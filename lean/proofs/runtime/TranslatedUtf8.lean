import TranslatedStep
import Zlib.Utf8

/-!
# `String::from_utf8_lossy`, as `wado lean` translates it

It never traps on a slice that ends at byte `b` of its array, whatever its
bytes, for `b` below `2^28 - 2` and fuel past `b + 4`. A gzip header's FNAME
and FCOMMENT that are not UTF-8 go through it, so `header_text` returns on
every input only if it does. On bytes that are UTF-8 (RFC 3629), it returns them as they are.
-/

open Wado Translated TranslatedStep

namespace TranslatedUtf8

/-- `m` leaves memory as it was and answers a value `P` holds of. -/
def Keeps (F : Nat) (m : M α) (P : α → Prop) : Prop :=
  ∀ m0, Reaches F m (· = m0) (fun a mem => mem = m0 ∧ P a)

theorem Keeps.pure {F : Nat} {P : α → Prop} {a : α} (h : P a) : Keeps F (Pure.pure a : M α) P :=
  fun m0 _ hm => ⟨a, m0, by rw [hm]; rfl, rfl, h⟩

theorem Keeps.of_eq {F : Nat} {m : M α} {P : α → Prop} {a : α} (e : m = Pure.pure a) (h : P a) : Keeps F m P :=
  e ▸ Keeps.pure h

theorem Keeps.bind {F : Nat} {m : M α} {f : α → M β} {P : α → Prop} {Q : β → Prop} (h1 : Keeps F m P)
    (h2 : ∀ a, P a → Keeps F (f a) Q) : Keeps F (m >>= f) Q := fun m0 =>
  Reaches.bind (h1 m0) fun a mem ⟨hm, ha⟩ => h2 a ha m0 mem hm

theorem Keeps.mono {F : Nat} {m : M α} {P Q : α → Prop} (h : Keeps F m P) (hq : ∀ a, P a → Q a) : Keeps F m Q :=
  fun m0 => (h m0).mono (fun _ h => h) fun _ _ ⟨hm, ha⟩ => ⟨hm, hq _ ha⟩

/-- A loop whose passes keep memory and lower a measure below the fuel. -/
theorem Keeps.loop {F : Nat} {body : σ → M (Step σ)} (I : Nat → σ → Prop) (Q : Nat × σ → Prop)
    (hstep : ∀ n s, I n s → Keeps F (body s) fun r => match r with
      | .next s' => ∃ n', n' < n ∧ I n' s'
      | .done e z => Q (e, z))
    {n : Nat} {s : σ} (hI : I n s) (hn : n < F) : Keeps F (Wado.loop s body) Q := by
  intro m0 mem hm
  refine loop_measure body (fun n s mem => mem = m0 ∧ I n s) (fun r mem => mem = m0 ∧ Q r) F ?_ n s hn mem
    ⟨hm, hI⟩
  intro n s mem ⟨hm, hi⟩
  obtain ⟨r, mem', e, rfl, hr⟩ := hstep n s hi m0 mem hm
  refine ⟨r, _, e, ?_⟩
  cases r with
  | next s' => obtain ⟨n', hn', hi'⟩ := hr; exact ⟨n', hn', rfl, hi'⟩
  | done e z => exact ⟨rfl, hr⟩

abbrev Scalar := «core:prelude/string.wado/Utf8Scalar»

/-- The slice of `r` from `a` to `b`. -/
abbrev sl (r : Array UInt8) (a b : Nat) : Slice8 := { repr := r, start := Int32.ofNat a, «end» := Int32.ofNat b }

/-- A scalar read from `avail` bytes moves past at least one and at most those. -/
def ScalarOk (avail : Nat) (sc : Scalar) : Prop :=
  ∃ k, sc.advance = Int32.ofNat k ∧ 1 ≤ k ∧ k ≤ avail

/-- A continuation byte, as `is_char_start` tests it. -/
@[wado_step]
theorem u8_continuation (x : UInt8) : ((x &&& 192).toNat = 128) = (128 ≤ x.toNat ∧ x.toNat < 192) := by
  apply propext; revert x; decide

/-- The loop that folds the continuation bytes of an `N`-byte scalar into its
code, reading `N - 1` bytes after `i`. -/
theorem code_loop_ok (F N : Nat) (r : Array UInt8) (a b i : Nat) (c : UInt32) (hb : b ≤ r.size) (h31 : b < 2 ^ 31)
    (hN : N ≤ 4) (hav : i + N ≤ b - a) (hF : 4 < F) :
    Keeps F (Wado.loop (c, Int32.ofNat 1)
      («core:prelude/string.wado/decode_utf8_scalar$loop_1» (sl r a b) (Int32.ofNat i) (Int32.ofNat N)))
      fun _ => True := by
  refine Keeps.loop (fun m (s : UInt32 × Int32) => ∃ j, s.2 = Int32.ofNat j ∧ 1 ≤ j ∧ j ≤ max N 1 ∧ m = N - j)
    (fun _ => True) ?_ ⟨1, rfl, Nat.le_refl _, by omega, rfl⟩ (by omega)
  rintro m ⟨c, _⟩ ⟨j, rfl, hj, hjN', rfl⟩
  simp only [«core:prelude/string.wado/decode_utf8_scalar$loop_1»]
  by_cases hjN : j < N
  · wado_step [hjN]
    exact Keeps.pure ⟨N - (j + 1), by omega, j + 1, rfl, by omega, by omega, rfl⟩
  · wado_step [hjN]
    apply Keeps.pure
    trivial

/-- Close a leaf of `decode_utf8_scalar`: a scalar, or the loop that folds
its continuation bytes before one. -/
local macro "scalar_leaf" : tactic => `(tactic| first
  | exact Keeps.pure ⟨_, rfl, by omega, by omega⟩
  | exact Keeps.bind (code_loop_ok _ _ _ _ _ _ _ (by assumption) (by assumption) (by omega) (by omega) (by omega))
      fun _ _ => Keeps.pure ⟨_, rfl, by omega, by omega⟩)

set_option maxHeartbeats 1000000 in
theorem decode_ok (F : Nat) (r : Array UInt8) (a b i : Nat) (hb : b ≤ r.size) (h31 : b < 2 ^ 31) (hab : a ≤ b)
    (hi : i < b - a) (hF : 4 < F) :
    Keeps F («core:prelude/string.wado/decode_utf8_scalar» (sl r a b) (Int32.ofNat i) (Int32.ofNat (b - a)))
      (ScalarOk (b - a - i)) := by
  rw [«core:prelude/string.wado/decode_utf8_scalar»]
  have := UInt8.toNat_lt r[a + i]!
  obtain h | h | h | h : b - a - i = 1 ∨ b - a - i = 2 ∨ b - a - i = 3 ∨ 4 ≤ b - a - i := by omega
  all_goals obtain h0 | h0 | h0 | h0 | h0 | h0 : r[a + i]!.toNat < 128 ∨ 128 ≤ r[a + i]!.toNat ∧ r[a + i]!.toNat < 194 ∨
    194 ≤ r[a + i]!.toNat ∧ r[a + i]!.toNat < 224 ∨ 224 ≤ r[a + i]!.toNat ∧ r[a + i]!.toNat < 240 ∨
    240 ≤ r[a + i]!.toNat ∧ r[a + i]!.toNat < 245 ∨ 245 ≤ r[a + i]!.toNat := by omega
  all_goals wado_step [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_sequence_len»,
    «core:prelude/string.wado/core:prelude/string.wado/String::utf8_invalid_len»,
    «core:prelude/string.wado/utf8_second_byte_ok», «core:prelude/string.wado/is_char_start»]
  all_goals wado_cases
  all_goals scalar_leaf

end TranslatedUtf8

namespace TranslatedUtf8

abbrev Str := «core:prelude/string.wado/String»

/-- `s` holds `u` bytes, within its array. -/
structure StrOk (s : Str) (u : Nat) : Prop where
  used : s.used = Int32.ofNat u
  le : u ≤ s.repr.size
  cap : s.repr.size < 2 ^ 31

/-- The bytes UTF-8 takes for `c`. -/
def width (c : UInt32) : Nat :=
  if c.toNat < 128 then 1 else if c.toNat < 2048 then 2 else if c.toNat < 65536 then 3 else 4

theorem width_le (c : UInt32) : width c ≤ 4 := by
  unfold width; split <;> (try split) <;> (try split) <;> omega

theorem push_ok (F : Nat) (s : Str) (u : Nat) (c : UInt32) (h : StrOk s u) (hu : u + 4 < 2 ^ 30) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::push» s c)
      (fun r => StrOk r.2 (u + width c)) := by
  obtain ⟨repr, used⟩ := s
  obtain ⟨hused, hle, hcap⟩ := h
  simp only at hused hle hcap
  subst hused
  have := c.toNat_lt
  have := TranslatedStep.grownSize_bounds repr.size (max (u + 1) 8) hcap (by omega)
  have := TranslatedStep.grownSize_bounds repr.size (max (u + 4) 8) hcap (by omega)
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::push»]
  wado_cases [«core:prelude/string.wado/core:prelude/string.wado/String::push_ascii_byte»,
    «core:prelude/string.wado/core:prelude/string.wado/String::internal_reserve_uninit»,
    «core:prelude/string.wado/core:prelude/string.wado/String::grow»,
    «core:prelude/string.wado/core:prelude/string.wado/String::realloc_to»,
    «core:prelude/string.wado/core:prelude/string.wado/String::internal_set_byte_unchecked»,
    «core:prelude/string.wado/core:prelude/string.wado/String::set_byte_at$unchecked»,
    «core:prelude/array.wado/Array<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    «core:prelude/array.wado/Array<u8>::len», «core:prelude/string.wado/encode_char», Builtin.array_len]
  all_goals refine Keeps.pure (StrOk.mk ?_ ?_ ?_) <;>
    simp only [width, Array.size_set!, copied_size, Array.size_replicate, *, ↓reduceIte] <;> omega

end TranslatedUtf8

namespace TranslatedUtf8

/-- Close a leaf of `utf8_sequence_len`. -/
local macro "seq_leaf" : tactic => `(tactic| first
  | exact Keeps.pure (Or.inl rfl)
  | exact Keeps.pure (Or.inr ⟨_, rfl, by omega, by omega⟩))

theorem seq_len_ok (F : Nat) (r : Array UInt8) (a b i : Nat) (hb : b ≤ r.size) (h31 : b < 2 ^ 31) (hab : a ≤ b)
    (hi : i < b - a) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_sequence_len» (sl r a b) (Int32.ofNat i)
      (Int32.ofNat (b - a))) fun n => n = -Int32.ofNat 1 ∨ ∃ k, n = Int32.ofNat k ∧ k ≤ 4 ∧ k ≤ b - a - i := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_sequence_len»]
  have := UInt8.toNat_lt r[a + i]!
  obtain h | h | h | h : b - a - i = 1 ∨ b - a - i = 2 ∨ b - a - i = 3 ∨ 4 ≤ b - a - i := by omega
  all_goals wado_cases [«core:prelude/string.wado/utf8_second_byte_ok», «core:prelude/string.wado/is_char_start»]
  all_goals seq_leaf

/-- The run of ASCII bytes `utf8_valid_prefix` skips in one loop. -/
theorem ascii_loop_ok (F : Nat) (r : Array UInt8) (a b j : Nat) (hb : b ≤ r.size) (h31 : b < 2 ^ 31) (hab : a ≤ b)
    (hj : j ≤ b - a) (hF : b - a < F) :
    Keeps F (Wado.loop (Int32.ofNat j)
      («core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix$loop_2» (sl r a b)
        (Int32.ofNat (b - a))))
      fun e => ∃ j', e.2 = Int32.ofNat j' ∧ j ≤ j' ∧ j' ≤ b - a := by
  refine Keeps.loop (fun m (i : Int32) => ∃ j', i = Int32.ofNat j' ∧ j ≤ j' ∧ j' ≤ b - a ∧ m = b - a - j')
    (fun e => ∃ j', e.2 = Int32.ofNat j' ∧ j ≤ j' ∧ j' ≤ b - a) ?_ ⟨j, rfl, Nat.le_refl _, hj, rfl⟩ (by omega)
  rintro m _ ⟨j', rfl, h1, h2, rfl⟩
  simp only [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix$loop_2»]
  obtain h | h : j' < b - a ∨ j' = b - a := by omega
  · wado_cases
    · exact Keeps.pure ⟨j', rfl, h1, h2⟩
    · exact Keeps.pure ⟨_, by omega, j' + 1, rfl, by omega, by omega, rfl⟩
  · wado_step
    exact Keeps.pure ⟨j', rfl, h1, h2⟩

end TranslatedUtf8

namespace TranslatedUtf8

/-- Close a pass of `utf8_valid_prefix`'s loop that ends it or moves on. -/
local macro "pass_leaf" : tactic => `(tactic| first
  | exact Keeps.pure trivial
  | exact Keeps.pure ⟨_, by omega, _, rfl, by omega, rfl⟩)

set_option maxHeartbeats 1000000 in
theorem valid_prefix_ok (F : Nat) (r : Array UInt8) (a b : Nat) (hb : b ≤ r.size) (h31 : b + 4 < 2 ^ 31) (hab : a ≤ b)
    (hF : b - a < F) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix» (sl r a b)) fun _ => True := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix»,
    «core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix$loop_1».eq_unfold]
  wado_step [slice_len]
  refine Keeps.bind (Keeps.loop (fun m (s : Int32 × Int32) => ∃ j, s.1 = Int32.ofNat j ∧ j ≤ b - a ∧ m = b - a - j)
    (fun _ => True) ?_ ⟨0, rfl, Nat.zero_le _, rfl⟩ (by omega)) fun _ _ => ?_
  · rintro m ⟨_, ret⟩ ⟨j, rfl, hj, rfl⟩
    have := UInt8.toNat_lt r[a + j]!
    obtain h | h | h | h : j = b - a ∨ j + 1 = b - a ∨ j + 2 = b - a ∨ j + 3 ≤ b - a := by omega
    all_goals wado_cases
    all_goals first
      | pass_leaf
      | refine Keeps.bind (ascii_loop_ok F r a b _ hb (by omega) hab (by omega) hF) ?_
        rintro ⟨_, _⟩ ⟨j', rfl, h1, h2⟩
        exact Keeps.pure ⟨_, by omega, j', rfl, h2, rfl⟩
      | refine Keeps.bind (seq_len_ok F r a b _ hb (by omega) hab (by omega)) ?_
        rintro n (rfl | ⟨k, rfl, hk4, hk⟩)
        all_goals wado_cases
        all_goals pass_leaf
  · wado_cases
    all_goals exact Keeps.pure trivial

end TranslatedUtf8

namespace TranslatedUtf8

set_option maxHeartbeats 1000000 in
theorem from_utf8_lossy_ok (F : Nat) (r : Array UInt8) (a b : Nat) (hb : b ≤ r.size) (hab : a ≤ b)
    (hL : 4 * b + 8 < 2 ^ 30) (hF : b + 4 < F) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::from_utf8_lossy<core:prelude/bytes.wado/ByteSlice>»
      (sl r a b)) fun _ => True := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::from_utf8_lossy<core:prelude/bytes.wado/ByteSlice>»]
  wado_step [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteSlice^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»,
    «core:prelude/string.wado/core:prelude/string.wado/String::is_valid_utf8», slice_len]
  refine Keeps.bind (valid_prefix_ok F r a b hb (by omega) hab (by omega)) fun p _ => ?_
  wado_cases [«core:prelude/string.wado/core:prelude/string.wado/String::copy_validated»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::to_array»,
    «core:prelude/string.wado/core:prelude/string.wado/String::with_capacity»,
    «core:prelude/string.wado/core:prelude/string.wado/String::from_utf8_lossy<core:prelude/bytes.wado/ByteSlice>$loop_1».eq_unfold,
    «core:prelude/primitive.wado/char::from_u32$unchecked», Builtin.i32_as_char]
  all_goals first
    | exact Keeps.pure trivial
    | refine Keeps.bind (Keeps.loop
        (fun m (s : Str × Int32) => ∃ j u, s.2 = Int32.ofNat j ∧ j ≤ b - a ∧ StrOk s.1 u ∧ u ≤ 4 * j ∧ m = b - a - j)
        (fun _ => True) ?_ ⟨0, 0, rfl, Nat.zero_le _, ⟨rfl, Nat.zero_le _, by simp; omega⟩, Nat.zero_le _, rfl⟩
        (by omega)) fun _ _ => Keeps.pure trivial
      rintro m ⟨s, _⟩ ⟨j, u, rfl, hj, hs, hu, rfl⟩
      obtain h | h : j = b - a ∨ j < b - a := by omega
      · wado_step
        exact Keeps.pure trivial
      · wado_step
        refine Keeps.bind (decode_ok F r a b j hb (by omega) hab h (by omega)) ?_
        rintro sc ⟨k, hk, hk1, hk2⟩
        rw [hk]
        split
        all_goals
          refine Keeps.bind (push_ok F s u _ hs (by omega)) fun t ht => ?_
          obtain ⟨w, hw, ht⟩ : ∃ w, w ≤ 4 ∧ StrOk t.2 (u + w) := ⟨_, width_le _, ht⟩
          exact Keeps.pure ⟨b - a - (j + k), by omega, j + k, u + w, i32_add j k, by omega, ht, by omega, rfl⟩

end TranslatedUtf8

namespace TranslatedUtf8

/-! ## Valid UTF-8 comes back as it is -/

theorem seq_len_valid (F : Nat) (r : Array UInt8) (a b i k : Nat) (hb : b ≤ r.size) (h31 : b < 2 ^ 31) (hab : a ≤ b)
    (hi : i + k ≤ b - a) (hs : Utf8.Shape (fun j => r[a + (i + j)]!.toNat) k) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_sequence_len» (sl r a b) (Int32.ofNat i)
      (Int32.ofNat (b - a))) fun n => n = Int32.ofNat k := by
  simp only [Utf8.Shape, Nat.add_zero] at hs
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_sequence_len»]
  have := UInt8.toNat_lt r[a + i]!
  obtain h | h | h | h : b - a - i = 1 ∨ b - a - i = 2 ∨ b - a - i = 3 ∨ 4 ≤ b - a - i := by omega
  all_goals wado_cases [«core:prelude/string.wado/utf8_second_byte_ok», «core:prelude/string.wado/is_char_start»]
  all_goals first | (exact Keeps.pure (by congr 1; omega)) | (simp at hc)

theorem ascii_loop_valid (F : Nat) (r : Array UInt8) (a b j : Nat) (hb : b ≤ r.size) (h31 : b < 2 ^ 31) (hab : a ≤ b)
    (hj : j ≤ b - a) (hF : b - a < F) (hv : Utf8.Valid ⟨r⟩ b (a + j)) :
    Keeps F (Wado.loop (Int32.ofNat j)
      («core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix$loop_2» (sl r a b)
        (Int32.ofNat (b - a))))
      fun e => ∃ j', e.2 = Int32.ofNat j' ∧ j ≤ j' ∧ j' ≤ b - a ∧ Utf8.Valid ⟨r⟩ b (a + j') := by
  refine Keeps.loop
    (fun m (i : Int32) => ∃ j', i = Int32.ofNat j' ∧ j ≤ j' ∧ j' ≤ b - a ∧ Utf8.Valid ⟨r⟩ b (a + j') ∧ m = b - a - j')
    (fun e => ∃ j', e.2 = Int32.ofNat j' ∧ j ≤ j' ∧ j' ≤ b - a ∧ Utf8.Valid ⟨r⟩ b (a + j')) ?_
    ⟨j, rfl, Nat.le_refl _, hj, hv, rfl⟩ (by omega)
  rintro m _ ⟨j', rfl, h1, h2, hv, rfl⟩
  simp only [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix$loop_2»]
  obtain h | h : j' < b - a ∨ j' = b - a := by omega
  · obtain ⟨k, hs, hk⟩ := hv.at (by omega)
    simp only [Utf8.Shape, Nat.add_zero] at hs
    wado_cases
    · exact Keeps.pure ⟨j', rfl, h1, h2, hv⟩
    · have : r[a + j']!.toNat < 128 := by simpa using hc
      exact Keeps.pure ⟨_, by omega, j' + 1, rfl, by omega, by omega, hk.2.2.of_eq (by omega), rfl⟩
  · wado_step
    exact Keeps.pure ⟨j', rfl, h1, h2, hv⟩

set_option maxHeartbeats 1000000 in
theorem valid_prefix_valid (F : Nat) (r : Array UInt8) (a b : Nat) (hb : b ≤ r.size) (h31 : b + 4 < 2 ^ 31)
    (hab : a ≤ b) (hF : b - a < F) (hv : Utf8.Valid ⟨r⟩ b a) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix» (sl r a b))
      fun n => n = Int32.ofNat (b - a) := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix»,
    «core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix$loop_1».eq_unfold]
  wado_step [slice_len]
  refine Keeps.bind (Keeps.loop
    (fun m (s : Int32 × Int32) => ∃ j, s.1 = Int32.ofNat j ∧ j ≤ b - a ∧ Utf8.Valid ⟨r⟩ b (a + j) ∧ m = b - a - j)
    (fun e => e.1 = 0) ?_ ⟨0, rfl, Nat.zero_le _, by simpa using hv, rfl⟩ (by omega)) fun e he => ?_
  · rintro m ⟨_, ret⟩ ⟨j, rfl, hj, hv, rfl⟩
    obtain h | h : j = b - a ∨ j < b - a := by omega
    · wado_cases
      all_goals exact Keeps.pure rfl
    · obtain ⟨k, hs0, hk1, hk, hvk⟩ := hv.at (by omega)
      have hs := hs0
      simp only [Utf8.Shape, Nat.add_zero] at hs
      have := UInt8.toNat_lt r[a + j]!
      obtain h | h | h : j + 1 = b - a ∨ j + 2 = b - a ∨ j + 3 ≤ b - a := by omega
      all_goals wado_cases
      all_goals first
        | exact Keeps.pure ⟨_, by omega, _, rfl, by omega, hvk.of_eq (by omega), rfl⟩
        | refine Keeps.bind (ascii_loop_valid F r a b _ hb (by omega) hab (by omega) hF (hvk.of_eq (by omega))) ?_
          rintro ⟨_, _⟩ ⟨j', rfl, h1, h2, hv'⟩
          exact Keeps.pure ⟨_, by omega, j', rfl, h2, hv', rfl⟩
        | refine Keeps.bind (seq_len_valid F r a b j k hb (by omega) hab (by omega) hs0) ?_
          rintro n rfl
          wado_cases
          all_goals first
            | exact Keeps.pure ⟨_, by omega, _, rfl, by omega, hvk.of_eq (by omega), rfl⟩
        | rename_i hf
          simp only [Bool.and_eq_true, decide_eq_true_eq] at hf
          exact Keeps.pure ⟨_, by omega, _, rfl, by omega, hvk.of_eq (by omega), rfl⟩
  · simp only [he]
    exact Keeps.pure rfl

set_option maxHeartbeats 1000000 in
theorem from_utf8_lossy_valid (F : Nat) (r : Array UInt8) (a b : Nat) (hb : b ≤ r.size) (hab : a ≤ b)
    (h31 : b + 4 < 2 ^ 31) (hF : b - a < F) (hv : Utf8.Valid ⟨r⟩ b a) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::from_utf8_lossy<core:prelude/bytes.wado/ByteSlice>»
      (sl r a b)) fun s => s.used = Int32.ofNat (b - a) ∧ s.repr.size = b - a ∧ ∀ t < b - a, s.repr[t]! = r[a + t]! := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::from_utf8_lossy<core:prelude/bytes.wado/ByteSlice>»]
  wado_step [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteSlice^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»,
    «core:prelude/string.wado/core:prelude/string.wado/String::is_valid_utf8», slice_len]
  refine Keeps.bind (valid_prefix_valid F r a b hb h31 hab hF hv) fun p hp => ?_
  subst hp
  wado_cases [«core:prelude/string.wado/core:prelude/string.wado/String::copy_validated»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::to_array»]
  · exact Keeps.pure ⟨rfl, by simp, fun t ht => copied_fresh_get _ _ _ _ ht (by omega)⟩
  · exact Keeps.pure ⟨rfl, by simp, fun _ h => h.elim⟩

end TranslatedUtf8

namespace TranslatedUtf8

/-! ## An invalid sequence is measured within the slice -/

/-- `utf8_invalid_len` returns on the sequence at `i`: the bytes it reads lie
in the slice. -/
def InvalidOk (F : Nat) (r : Array UInt8) (a b i : Nat) : Prop :=
  Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_invalid_len» (sl r a b) (Int32.ofNat i))
    fun n => n = 1 ∨ n = 2 ∨ n = 3

/-- Two answers of one computation are one answer. -/
theorem Keeps.and {F : Nat} {m : M α} {P Q : α → Prop} (hp : Keeps F m P) (hq : Keeps F m Q) :
    Keeps F m fun a => P a ∧ Q a := by
  intro m0 mem hm
  obtain ⟨a, mem', e, hm', ha⟩ := hp m0 mem hm
  obtain ⟨a', _, e', -, ha'⟩ := hq m0 mem hm
  rw [e] at e'
  obtain ⟨rfl, -⟩ := Prod.mk.inj (Except.ok.inj e')
  exact ⟨a, mem', e, hm', ha, ha'⟩

set_option maxHeartbeats 1000000 in
/-- Where `utf8_sequence_len` finds the sequence at `i` invalid,
`utf8_invalid_len` measures it. -/
theorem seq_len_invalid (F : Nat) (r : Array UInt8) (a b i : Nat) (hb : b ≤ r.size) (h31 : b < 2 ^ 31)
    (hab : a ≤ b) (hi : i < b - a) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_sequence_len» (sl r a b) (Int32.ofNat i)
      (Int32.ofNat (b - a))) fun n => n = 0 → InvalidOk F r a b i := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_sequence_len»]
  have := UInt8.toNat_lt r[a + i]!
  obtain h | h | h | h : b - a - i = 1 ∨ b - a - i = 2 ∨ b - a - i = 3 ∨ 4 ≤ b - a - i := by omega
  all_goals wado_cases [«core:prelude/string.wado/utf8_second_byte_ok», «core:prelude/string.wado/is_char_start»]
  all_goals first
    | exact Keeps.pure fun h => absurd h (by decide)
    | refine Keeps.pure fun _ => ?_
      rw [InvalidOk, «core:prelude/string.wado/core:prelude/string.wado/String::utf8_invalid_len»]
      wado_cases [«core:prelude/string.wado/utf8_second_byte_ok», «core:prelude/string.wado/is_char_start»]
      all_goals exact Keeps.pure (by decide)

/-- What `utf8_valid_prefix` answers: a length within the slice, or `-1 - i`
for an invalid sequence at `i`, which `utf8_invalid_len` measures. -/
def PrefixOk (F : Nat) (r : Array UInt8) (a b : Nat) (p : Int32) : Prop :=
  (∃ k, p = Int32.ofNat k ∧ k ≤ b - a) ∨ ∃ i, i < b - a ∧ p = -Int32.ofNat 1 - Int32.ofNat i ∧ InvalidOk F r a b i

set_option maxHeartbeats 1000000 in
theorem valid_prefix_err (F : Nat) (r : Array UInt8) (a b : Nat) (hb : b ≤ r.size) (h31 : b + 4 < 2 ^ 31)
    (hab : a ≤ b) (hF : b - a < F) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix» (sl r a b))
      (PrefixOk F r a b) := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix»,
    «core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix$loop_1».eq_unfold]
  wado_step [slice_len]
  refine Keeps.bind (Keeps.loop (fun m (s : Int32 × Int32) => ∃ j, s.1 = Int32.ofNat j ∧ j ≤ b - a ∧ m = b - a - j)
    (fun e => e.1 = 1 → PrefixOk F r a b e.2.2) ?_ ⟨0, rfl, Nat.zero_le _, rfl⟩ (by omega)) fun e he => ?_
  · rintro m ⟨_, ret⟩ ⟨j, rfl, hj, rfl⟩
    have := UInt8.toNat_lt r[a + j]!
    obtain h | h | h | h : j = b - a ∨ j + 1 = b - a ∨ j + 2 = b - a ∨ j + 3 ≤ b - a := by omega
    all_goals wado_cases
    all_goals first
      | exact Keeps.pure fun h => absurd h (by decide)
      | exact Keeps.pure ⟨_, by omega, _, rfl, by omega, rfl⟩
      | refine Keeps.bind (ascii_loop_ok F r a b _ hb (by omega) hab (by omega) hF) ?_
        rintro ⟨_, _⟩ ⟨j', rfl, h1, h2⟩
        exact Keeps.pure ⟨_, by omega, j', rfl, h2, rfl⟩
      | refine Keeps.bind (Keeps.and (seq_len_ok F r a b _ hb (by omega) hab (by omega))
          (seq_len_invalid F r a b _ hb (by omega) hab (by omega))) ?_
        rintro n ⟨(rfl | ⟨k, rfl, hk4, hk⟩), hinv⟩
        all_goals wado_cases
        all_goals first
          | exact Keeps.pure fun h => absurd h (by decide)
          | exact Keeps.pure ⟨_, by omega, _, rfl, by omega, rfl⟩
          | exact absurd hc (by decide)
          | exact Keeps.pure fun _ => Or.inl ⟨j, by with_reducible rfl, by omega⟩
          | exact Keeps.pure fun _ =>
              Or.inr ⟨j, by omega, by with_reducible rfl, hinv (by rw [show k = 0 by omega]; rfl)⟩
  · wado_cases
    · exact Keeps.pure (he (by simpa using hc))
    · exact Keeps.pure (.inl ⟨b - a, rfl, Nat.le_refl _⟩)

/-- `utf8_error_at` returns on what `utf8_valid_prefix` answered short of the
slice's end. -/
theorem error_at_ok (F : Nat) (r : Array UInt8) (a b : Nat) {p : Int32} (hp : PrefixOk F r a b p)
    (hne : p ≠ Int32.ofNat (b - a)) (h31 : b < 2 ^ 31) (hab : a ≤ b) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_error_at» (sl r a b) p)
      fun _ => True := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::utf8_error_at»,
    «core:prelude/string.wado/core:prelude/string.wado/String::utf8_error_at$unchecked»]
  rcases hp with ⟨k, rfl, hk⟩ | ⟨i, hi, rfl, hinv⟩
  · have hk' : k ≠ b - a := fun h => hne (by rw [h])
    wado_step [slice_len, hk', GE.ge, «core:prelude/string.wado/core:prelude/string.wado/Utf8Error::incomplete»]
    apply Keeps.pure
    trivial
  · have hb : (-Int32.ofNat 1 - Int32.ofNat i != Int32.ofNat (b - a)) = true := bne_iff_ne.mpr hne
    wado_step [slice_len, hb]
    have hneg : ¬ (Int32.ofNat 0 ≤ -Int32.ofNat 1 - Int32.ofNat i) := by
      have h1 : (-Int32.ofNat 1).toInt = -1 := by decide
      rw [Int32.le_iff_toInt_le, Int32.toInt_sub, h1, Int32.toInt_ofNat_of_lt (n := i) (by omega),
        Int32.toInt_ofNat_of_lt (n := 0) (by decide), Int.bmod_eq_of_le (by omega) (by omega)]
      omega
    have hs : -Int32.ofNat 1 - (-Int32.ofNat 1 - Int32.ofNat i) = Int32.ofNat i := by grind
    have he : (-Int32.ofNat 1 - Int32.ofNat i == Int32.ofNat (b - a)) = false := beq_eq_false_iff_ne.mpr hne
    simp only [hneg]
    rw [hs]
    simp only [he, Bool.false_eq_true, ↓reduceIte]
    refine Keeps.bind hinv fun n hn => ?_
    rcases hn with rfl | rfl | rfl <;>
      simp only [«core:prelude/string.wado/core:prelude/string.wado/Utf8Error::invalid»,
        «core:prelude/string.wado/core:prelude/string.wado/Utf8Error::invalid$unchecked»,
        show (1 : Int32) ≤ 1 ∧ (1 : Int32) ≤ 3 by decide, show (1 : Int32) ≤ 2 ∧ (2 : Int32) ≤ 3 by decide,
        show (1 : Int32) ≤ 3 ∧ (3 : Int32) ≤ 3 by decide, decide_true, Bool.and_self, Bool.not_true,
        Bool.false_eq_true, ↓reduceIte] <;>
      (apply Keeps.pure; trivial)

end TranslatedUtf8
