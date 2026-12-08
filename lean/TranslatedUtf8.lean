import TranslatedStep

/-!
# `String::from_utf8_lossy`, as `wado lean` translates it, never traps

On every slice of an array, whatever its bytes. A gzip header's FNAME and
FCOMMENT go through it, so `gzip_parse_header` returns on every input only if
it does.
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

/-- A scalar read from `avail` bytes moves past at least one and at most those,
and one byte is ASCII. -/
structure ScalarOk (avail : Nat) (sc : Scalar) : Prop where
  adv : ∃ k, sc.advance = Int32.ofNat k ∧ 1 ≤ k ∧ k ≤ avail
  ascii : sc.valid = true → sc.advance = Int32.ofNat 1 → sc.code < 128

/-- A continuation byte, as `is_char_start` tests it. -/
@[wado_step]
theorem u8_continuation (x : UInt8) : ((x &&& 192).toNat = 128) = (128 ≤ x.toNat ∧ x.toNat < 192) := by
  apply propext; revert x; decide

/-- The loop that folds the continuation bytes of an `N`-byte scalar into its
code, reading `N - 1` bytes after `i`. -/
theorem code_loop_ok (F N : Nat) (r : Array UInt8) (a b i : Nat) (c : UInt32) (hb : b ≤ r.size) (h31 : b < 2 ^ 31)
    (hN : N ≤ 4) (hav : i + N ≤ b - a) (hF : 4 < F) :
    Keeps F (Wado.loop (c, Int32.ofNat 1) fun (x : UInt32 × Int32) =>
      if (!decide (x.snd < Int32.ofNat N)) = true then pure (Step.done 0 (x.fst, x.snd))
      else do
        let d ← «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»
          (sl r a b) (Int32.ofNat i + x.snd)
        pure (Step.next (x.fst <<< UInt32.ofNat 6 ||| Wado.cast d &&& UInt32.ofNat 63, x.snd + Int32.ofNat 1)))
      fun _ => True := by
  refine Keeps.loop (fun m (s : UInt32 × Int32) => ∃ j, s.2 = Int32.ofNat j ∧ 1 ≤ j ∧ j ≤ max N 1 ∧ m = N - j)
    (fun _ => True) ?_ ⟨1, rfl, Nat.le_refl _, by omega, rfl⟩ (by omega)
  rintro m ⟨c, _⟩ ⟨j, rfl, hj, hjN', rfl⟩
  by_cases hjN : j < N
  · wado_step [hjN]
    exact Keeps.pure ⟨N - (j + 1), by omega, j + 1, rfl, by omega, by omega, rfl⟩
  · wado_step [hjN]
    apply Keeps.pure
    trivial

/-- Close a leaf of `decode_utf8_scalar`: a scalar, or the loop that folds
its continuation bytes before one. -/
local macro "scalar_leaf" : tactic => `(tactic| first
  | refine Keeps.pure ⟨⟨_, rfl, by omega, by omega⟩, fun hv _ => ?_⟩
    first
    | (simp at hv; done)
    | show (Wado.cast _ : UInt32) < 128
      rw [cast_u8_u32, UInt32.lt_iff_toNat_lt]
      simpa
  | exact Keeps.bind (code_loop_ok _ _ _ _ _ _ _ (by assumption) (by assumption) (by omega) (by omega) (by omega))
      fun _ _ => Keeps.pure ⟨⟨_, rfl, by omega, by omega⟩, fun _ ha => by simp at ha⟩)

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

theorem push_ok (F : Nat) (s : Str) (u : Nat) (c : UInt32) (h : StrOk s u) (hu : u + 4 < 2 ^ 29) :
    Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::push» s c)
      (fun r => StrOk r.2 (u + width c)) := by
  obtain ⟨repr, used⟩ := s
  obtain ⟨hused, hle, hcap⟩ := h
  simp only at hused hle hcap
  subst hused
  have := c.toNat_lt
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
