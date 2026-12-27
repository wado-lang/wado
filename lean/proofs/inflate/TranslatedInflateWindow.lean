import TranslatedInflateBits

/-!
# A piece of the input reads as the input does

`InflateStream::update` decodes each piece of its input from a buffer of its
own: what was left unread before it, then the piece. That buffer holds a run of
the whole input's bytes, `data.extract a b`, so a bit position in it is the
position `8 * a` bits further on in the whole input. This file shows the bit
buffer reads the same bits either way.
-/

open Wado Translated Zlib.Canonical TranslatedInflateBits

namespace TranslatedInflateWindow

/-- A bit within the piece is the bit `8 * a` further on in the input. -/
theorem bitAt_extract (data : ByteArray) (a b pos : Nat) (h : pos / 8 < (data.extract a b).size) :
    bitAt (data.extract a b) pos = bitAt data (8 * a + pos) := by
  simp only [bitAt, Zlib.get!_eq]
  rw [extract_get! data a b _ h, show (8 * a + pos) / 8 = a + pos / 8 by omega,
    show (8 * a + pos) % 8 = pos % 8 by omega]

/-- The `n` bits from `pos` within the piece are the input's `n` bits from
`8 * a + pos`. -/
theorem lsb_extract (data : ByteArray) (a b pos : Nat) :
    ∀ n, pos + n ≤ (data.extract a b).size * 8 → lsb (data.extract a b) pos n = lsb data (8 * a + pos) n
  | 0, _ => by simp [lsb]
  | n + 1, h => by
    rw [lsb, lsb, lsb_extract data a b pos n (by omega), bitAt_extract data a b (pos + n) (by omega),
      Nat.add_assoc]

/-- The buffer over a piece holds what the buffer over the input holds, at a
position `8 * a` bits on. -/
theorem seek_extract (st : State) (data : ByteArray) (a b pos k : Nat)
    (h : pos + k ≤ (data.extract a b).size * 8) :
    (seek st (data.extract a b) pos k).hold = (seek st data (8 * a + pos) k).hold := by
  simp only [seek_hold, lsb_extract data a b pos k h]

end TranslatedInflateWindow
