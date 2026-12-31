import Translated.Deflate
import Wado.Lemmas

/-!
# Reading a translated `ListView<u8>`
-/

open Wado Translated

namespace TranslatedListView

/-- Byte `k` of a view over memory that holds `data[k]` at the view's address
plus `k`. -/
theorem at_returns (data : ByteArray) (buf : «core:linear/ListView<u8>») (P k lo hi F : Nat)
    (hp : buf.ptr = Int32.ofNat P) (hlo : lo ≤ k) (hhi : k < hi) :
    Returns F («core:linear/core:linear/ListView<u8>::at$unchecked» buf (Int32.ofNat k)) data[k]!
      (Holds P data lo hi) := by
  simp only [«core:linear/core:linear/ListView<u8>::at$unchecked», hp, Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, i32_mul, Nat.mul_one, pure_bind]
  exact load_u8_returns P k data lo hi F hlo hhi

end TranslatedListView
