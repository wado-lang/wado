/-!
# UTF-8 (RFC 3629)

The text is `wado-compiler/ref/rfc3629.txt`. `core:zlib` reads a gzip header's
FNAME and FCOMMENT as UTF-8, where RFC 1952 names ISO 8859-1; these say which
bytes are UTF-8.
-/

namespace Utf8

/-- "UTF8-tail = %x80-BF" -/
def tail (b : Nat) : Bool := 0x80 ≤ b && b ≤ 0xBF

/-- The length of the UTF8-char whose bytes `b` reads from 0, or `none` where
no UTF8-char starts. Section 4:

```
UTF8-char   = UTF8-1 / UTF8-2 / UTF8-3 / UTF8-4
UTF8-1      = %x00-7F
UTF8-2      = %xC2-DF UTF8-tail
UTF8-3      = %xE0 %xA0-BF UTF8-tail / %xE1-EC 2( UTF8-tail ) /
              %xED %x80-9F UTF8-tail / %xEE-EF 2( UTF8-tail )
UTF8-4      = %xF0 %x90-BF 2( UTF8-tail ) / %xF1-F3 3( UTF8-tail ) /
              %xF4 %x80-8F 2( UTF8-tail )
```
-/
def charLen (b : Nat → Nat) : Option Nat :=
  let b0 := b 0
  let b1 := b 1
  if b0 ≤ 0x7F then some 1
  else if 0xC2 ≤ b0 && b0 ≤ 0xDF && tail b1 then some 2
  else if b0 == 0xE0 && 0xA0 ≤ b1 && b1 ≤ 0xBF && tail (b 2) then some 3
  else if 0xE1 ≤ b0 && b0 ≤ 0xEC && tail b1 && tail (b 2) then some 3
  else if b0 == 0xED && 0x80 ≤ b1 && b1 ≤ 0x9F && tail (b 2) then some 3
  else if 0xEE ≤ b0 && b0 ≤ 0xEF && tail b1 && tail (b 2) then some 3
  else if b0 == 0xF0 && 0x90 ≤ b1 && b1 ≤ 0xBF && tail (b 2) && tail (b 3) then some 4
  else if 0xF1 ≤ b0 && b0 ≤ 0xF3 && tail b1 && tail (b 2) && tail (b 3) then some 4
  else if b0 == 0xF4 && 0x80 ≤ b1 && b1 ≤ 0x8F && tail (b 2) && tail (b 3) then some 4
  else none

/-- The byte of `d` at `k`, below `e`, and past it a value no UTF8-char holds. -/
def byte (d : ByteArray) (e k : Nat) : Nat := if k < e then d[k]!.toNat else 256

/-- "UTF8-octets = *( UTF8-char )": the bytes of `d` from `i` to `e` are
UTF8-chars, one after another. -/
inductive Valid (d : ByteArray) (e : Nat) : Nat → Prop
  | done : Valid d e e
  | char {i k : Nat} : charLen (fun j => byte d e (i + j)) = some k → Valid d e (i + k) → Valid d e i

/-- All of `d` is UTF-8. -/
abbrev ValidAll (d : ByteArray) : Prop := Valid d d.size 0

/-- The bytes a UTF8-char of length `k` holds, case by case. -/
def Shape (b : Nat → Nat) (k : Nat) : Prop :=
  k = 1 ∧ b 0 ≤ 0x7F ∨
  k = 2 ∧ 0xC2 ≤ b 0 ∧ b 0 ≤ 0xDF ∧ 0x80 ≤ b 1 ∧ b 1 ≤ 0xBF ∨
  k = 3 ∧ (b 0 = 0xE0 ∧ 0xA0 ≤ b 1 ∧ b 1 ≤ 0xBF ∨ 0xE1 ≤ b 0 ∧ b 0 ≤ 0xEC ∧ 0x80 ≤ b 1 ∧ b 1 ≤ 0xBF ∨
      b 0 = 0xED ∧ 0x80 ≤ b 1 ∧ b 1 ≤ 0x9F ∨ 0xEE ≤ b 0 ∧ b 0 ≤ 0xEF ∧ 0x80 ≤ b 1 ∧ b 1 ≤ 0xBF) ∧
    0x80 ≤ b 2 ∧ b 2 ≤ 0xBF ∨
  k = 4 ∧ (b 0 = 0xF0 ∧ 0x90 ≤ b 1 ∧ b 1 ≤ 0xBF ∨ 0xF1 ≤ b 0 ∧ b 0 ≤ 0xF3 ∧ 0x80 ≤ b 1 ∧ b 1 ≤ 0xBF ∨
      b 0 = 0xF4 ∧ 0x80 ≤ b 1 ∧ b 1 ≤ 0x8F) ∧ 0x80 ≤ b 2 ∧ b 2 ≤ 0xBF ∧ 0x80 ≤ b 3 ∧ b 3 ≤ 0xBF

theorem shape_of (b : Nat → Nat) (k : Nat) (h : charLen b = some k) : Shape b k := by
  unfold charLen at h
  simp only [tail, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at h
  unfold Shape
  repeat' split at h
  all_goals first | (cases h; done) | (injection h with h; subst h; omega)

/-- A UTF8-char lies within the bytes `byte` reads. -/
theorem charLen_within (d : ByteArray) (e i k : Nat) (h : charLen (fun j => byte d e (i + j)) = some k) :
    1 ≤ k ∧ k ≤ 4 ∧ i + k ≤ e := by
  have hs := shape_of _ _ h
  simp only [Shape, byte] at hs
  repeat' split at hs
  all_goals omega

theorem Valid.of_eq {d : ByteArray} {e i i' : Nat} (h : Valid d e i) (h' : i = i') : Valid d e i' := h' ▸ h

/-- Validity moves with the bytes: `d2` from `s` reads as `d1` does. -/
theorem Valid.shift {d1 d2 : ByteArray} {e1 e2 s : Nat} (he : e2 = e1 + s)
    (hb : ∀ x, byte d1 e1 x = byte d2 e2 (x + s)) {i : Nat} (h : Valid d1 e1 i) : Valid d2 e2 (i + s) := by
  induction h with
  | done => exact he ▸ .done
  | char hc _ ih =>
    refine .char (k := _) ?_ (by rwa [Nat.add_right_comm])
    rw [← hc]; congr 1; funext j; rw [hb]; congr 1; omega

theorem mk_get! (r : Array UInt8) (i : Nat) : (ByteArray.mk r)[i]! = r[i]! := by
  by_cases h : i < r.size
  · rw [getElem!_pos (ByteArray.mk r) i (show i < (ByteArray.mk r).size from h), getElem!_pos r i h]; rfl
  · rw [getElem!_neg (ByteArray.mk r) i (show ¬i < (ByteArray.mk r).size from h), getElem!_neg r i h]

/-- The UTF8-char at `a + j`, read off the array behind the bytes. -/
theorem Valid.at {r : Array UInt8} {e a j : Nat} (h : Valid ⟨r⟩ e (a + j)) (hj : a + j < e) :
    ∃ k, Shape (fun x => r[a + (j + x)]!.toNat) k ∧ 1 ≤ k ∧ a + j + k ≤ e ∧ Valid ⟨r⟩ e (a + j + k) := by
  cases h with
  | done => omega
  | char hc hv =>
    refine ⟨_, ?_, (charLen_within _ _ _ _ hc).1, (charLen_within _ _ _ _ hc).2.2, hv⟩
    have hs := shape_of _ _ hc
    have hw := charLen_within _ _ _ _ hc
    have hb : ∀ x, a + j + x < e → byte ⟨r⟩ e (a + j + x) = r[a + (j + x)]!.toNat := by
      intro x hx; rw [Nat.add_assoc] at hx; simp only [byte, Nat.add_assoc, hx, ↓reduceIte, mk_get!]
    obtain ⟨_, _, _⟩ := hw
    simp only [Shape] at hs ⊢
    rcases hs with ⟨rfl, h⟩ | ⟨rfl, h⟩ | ⟨rfl, h⟩ | ⟨rfl, h⟩
    all_goals simp (disch := omega) only [hb] at h
    · exact Or.inl ⟨rfl, h⟩
    · exact Or.inr (Or.inl ⟨rfl, h⟩)
    · exact Or.inr (Or.inr (Or.inl ⟨rfl, h⟩))
    · exact Or.inr (Or.inr (Or.inr ⟨rfl, h⟩))

end Utf8
