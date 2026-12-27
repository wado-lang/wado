import TranslatedInflateBits

/-!
# A piece of the input reads as the input does

`InflateStream::update` decodes each piece of its input from a buffer of its
own, `data.extract a e`: what was left unread before it, then the piece. The bit
buffer keeps the bits it held across pieces, and a rewind to a symbol's start
keeps bits pulled from bytes before `a`. So the buffer's position is one in
the whole input, and only `next` counts from the piece. This file shows that
pulling the piece's bytes extends the buffer as pulling the input's does.
-/

open Wado Translated Zlib.Canonical TranslatedInflateBits

namespace TranslatedInflateWindow

/-- The piece's next byte, pulled into a buffer that ends on its boundary, is
the input's next eight bits, whether or not the bits held come from the piece. -/
theorem pull_hold_extract (data : ByteArray) (a e pos c : Nat) (hc : c ≤ 56) (ha : (pos + c) % 8 = 0)
    (hlo : a ≤ (pos + c) / 8) (hi : (pos + c) / 8 - a < (data.extract a e).size) :
    UInt64.ofNat (lsb data pos c) ||| (Wado.cast (data.extract a e)[(pos + c) / 8 - a]! : UInt64) <<<
        (Wado.cast (Int32.ofNat c) : UInt64) = UInt64.ofNat (lsb data pos (c + 8)) := by
  rw [extract_get! data a e _ hi, show a + ((pos + c) / 8 - a) = (pos + c) / 8 by omega]
  exact pull_hold data pos c hc ha

end TranslatedInflateWindow
