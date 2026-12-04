import Translated.Zlib
import Zlib.Checksum
import Wado.Lemmas
import TranslatedAdler32

/-!
# `core:zlib`'s `adler32_combine`, as `wado lean` translates it
-/

open Wado Translated TranslatedAdler32

namespace TranslatedAdler32Combine

theorem if_yes {c : Prop} [Decidable c] (h : c) (a b : α) : (if decide c = true then a else b) = a := by
  simp [h]

theorem if_no {c : Prop} [Decidable c] (h : ¬ c) (a b : α) : (if decide c = true then a else b) = b := by
  simp [h]

set_option maxHeartbeats 1000000 in
/-- What the translation computes from the sums of two checksums and the
second input's length `n`. Its twelve cases, one for each way the two
reductions can go, each run `omega` over the sums. -/
theorem combine_yields (a1 b1 a2 b2 n F : Nat) (ha1 : a1 < 65521) (hb1 : b1 < 65521)
    (ha2 : a2 < 65521) (hb2 : b2 < 65521) (hn : n < 2 ^ 31) (H : Mem → Prop) :
    Yields F (adler32_combine (UInt32.ofNat (b1 * 65536 + a1)) (UInt32.ofNat (b2 * 65536 + a2))
        (Int32.ofNat n))
      (UInt32.ofNat (((n % 65521) * a1 % 65521 + b1 + b2 + 65521 - n % 65521) % 65521 * 65536
        + (a1 + a2 + 65520) % 65521)) H := by
  have hr := Nat.mod_lt n (show 65521 > 0 by decide)
  have hra : n % 65521 * a1 < 65521 * 65521 := Nat.mul_lt_mul'' hr ha1
  simp (disch := omega) only [adler32_combine, low_half, high_half]
  simp (disch := omega) only [i32_lit, i32_rem, pure_bind, cast_i32_u32, u32_lit, u32_mul, u32_rem,
    u32_add]
  generalize n % 65521 = r at hr hra ⊢
  have hm := Nat.mod_lt (r * a1) (show 65521 > 0 by decide)
  generalize r * a1 % 65521 = m at hm ⊢
  rw [show (UInt32.ofNat 16) = 16 from rfl]
  simp (disch := omega) only [u32_sub, u32_add, GE.ge, u32_le, Nat.reduceMul]
  have hA : a1 + a2 + 65520 < 65521 ∨ (65521 ≤ a1 + a2 + 65520 ∧ a1 + a2 + 65520 < 131042)
      ∨ 131042 ≤ a1 + a2 + 65520 := by omega
  generalize hX : m + b1 + b2 + 65521 - r = x
  have hx : x < 65521 ∨ (65521 ≤ x ∧ x < 131042) ∨ (131042 ≤ x ∧ x < 196563) ∨ 196563 ≤ x := by
    omega
  rcases hA with hA | hA | hA <;> rcases hx with hx | hx | hx | hx <;>
  · simp (disch := omega) only [if_yes, if_no, u32_sub, u32_le]
    refine Yields.pure_of_eq ?_
    rw [halves32 _ _ (by omega) (by omega)]
    exact congrArg UInt32.ofNat (by omega)

/-! ## The sums of a concatenation -/

theorem go_congr {β} (f : β → UInt8 → β) (d e : ByteArray) (n q r : Nat) (s : β)
    (h : ∀ i < n, d[q + i]! = e[r + i]!) : go f d n q s = go f e n r s := by
  induction n generalizing q r s with
  | zero => rfl
  | succ n ih =>
    have h0 := h 0 (by omega)
    rw [Nat.add_zero, Nat.add_zero] at h0
    rw [go, go, h0, ih (q + 1) (r + 1) _ fun i hi => by
      rw [Nat.add_assoc, Nat.add_assoc, Nat.add_comm 1 i]; exact h (i + 1) (by omega)]

/-- From `(a, b)`, `n` raw steps add what they add from `(0, 0)`, plus `a` to
the second sum once per byte. -/
theorem go_raw_shift (data : ByteArray) (n q a b : Nat) :
    go rawStep data n q (a, b)
      = ((go rawStep data n q (0, 0)).1 + a, (go rawStep data n q (0, 0)).2 + n * a + b) := by
  induction n with
  | zero => simp [go]
  | succ n ih =>
    rw [go_succ, go_succ, ih]
    simp only [rawStep, Nat.add_mul, Nat.one_mul]
    ext <;> simp only <;> omega

theorem go_mod_shift (data : ByteArray) (n q a b : Nat) (ha : a < 65521) (hb : b < 65521) :
    go modStep data n q (a, b)
      = (((go rawStep data n q (0, 0)).1 + a) % 65521,
        ((go rawStep data n q (0, 0)).2 + n * a + b) % 65521) := by
  conv => lhs; rw [← Nat.mod_eq_of_lt ha, ← Nat.mod_eq_of_lt hb]
  rw [go_mod, go_raw_shift]

theorem G_append (x y : ByteArray) :
    G (x ++ y) 1 0 0 (x ++ y).size
      = G y (G x 1 0 0 x.size).1 (G x 1 0 0 x.size).2 0 y.size := by
  have get_left : ∀ i < x.size, (x ++ y)[0 + i]! = x[0 + i]! := fun i hi => by
    rw [getElem!_pos (x ++ y) _ (by simp; omega), getElem!_pos x _ (by omega)]
    simp only [Nat.zero_add]; exact ByteArray.getElem_append_left hi
  have get_right : ∀ i < y.size, (x ++ y)[x.size + i]! = y[0 + i]! := fun i hi => by
    rw [getElem!_pos (x ++ y) _ (by simp; omega), getElem!_pos y _ (by omega)]
    rw [ByteArray.getElem_append_right (by omega)]; simp
  simp only [G, ByteArray.size_append, go_add, Nat.zero_add]
  rw [go_congr _ _ x _ 0 0 _ get_left]
  exact go_congr _ _ y _ _ 0 _ (fun i hi => by simpa only [Nat.zero_add] using get_right i hi)

/-- The translated `adler32_combine`, given the checksums of `x` and `y` and
`y`'s length, returns the checksum of `x ++ y`, and leaves memory as it was. -/
theorem adler32_combine_eq (x y : ByteArray) (hy : y.size < 2 ^ 31) (mem : Mem) (F : Nat) :
    adler32_combine (Zlib.adler32 x) (Zlib.adler32 y) (Int32.ofNat y.size) mem F
      = .ok (Zlib.adler32 (x ++ y), mem) := by
  have hx := go_mod_lt x x.size 0 1 0 (by decide) (by decide)
  have hy2 := go_mod_lt y y.size 0 1 0 (by decide) (by decide)
  simp only [spec_eq_G, G_append]
  refine (combine_yields _ _ _ _ y.size F hx.1 hx.2 hy2.1 hy2.2 hy (fun _ => True) mem trivial).trans
    (congrArg (fun v => Except.ok (v, mem)) ?_)
  simp only [G]
  generalize go modStep x x.size 0 (1, 0) = s at hx ⊢
  obtain ⟨a1, b1⟩ := s
  simp only at hx ⊢
  rw [go_mod_shift y _ _ _ _ hx.1 hx.2, go_mod_shift y _ _ 1 0 (by decide) (by decide),
    Nat.mod_mul_mod]
  generalize go rawStep y y.size 0 (0, 0) = r
  generalize y.size * a1 = p
  exact congrArg UInt32.ofNat (by omega)

/-- info: 'TranslatedAdler32Combine.adler32_combine_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adler32_combine_eq

end TranslatedAdler32Combine
