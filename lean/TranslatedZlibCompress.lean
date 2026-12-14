import TranslatedDeflateLowered
import TranslatedZlibWrap

open Wado Translated Zlib Encode BlockWrite TranslatedStep TranslatedAllocator TranslatedInflateZlib
  TranslatedGzipWrite TranslatedDeflateBlock TranslatedDeflateLowered TranslatedLz77 TranslatedZlibWrap

/-!
# `zlib_compress` writes a zlib stream that `decompress` reads back
-/

namespace TranslatedZlibCompress

theorem holds_unpadded {P : Nat} {d : ByteArray} {mem : Mem} (h : Holds P (padded d) 0 (d.size + 16) mem) :
    Holds P d 0 d.size mem :=
  have h' := h.sub (Nat.le_refl 0) (Nat.le_add_right _ 16)
  ⟨h'.1, h'.2.1, fun k h1 h2 => by
    have := h'.2.2 k h1 h2
    rwa [padded, append_zeros_get!] at this⟩

theorem zlib_compress_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 22) (h : Heap bs bins fr mem)
    (hroom : fr + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 32)
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (h4 : strategy ≠ 4) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:zlib/zlib_compress» input (Int32.ofNat k) strategy mem F = .ok (out, mem') ∧
      ∃ D, Filled out D ∧ decompress .zlib D = .ok (bytesOf x) := by
  have hsz := bytesOf_size x
  have hu := hin.hu
  rw [hsz] at hu
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  obtain ⟨m1, P, bs1, bins1, fr1, e1, h1, hfr1, hbl, -, hd⟩ :=
    lower_padded_ok mem F input (bytesOf x) hin h (by omega) (by omega) (by rw [hsz]; omega)
  rw [padded_size, hsz] at hd
  rw [hsz] at e1 hbl
  simp only [«core:zlib/zlib_compress», «core:zlib/adler32_init», pure_bind]
  rw [bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ (lowered_eq _ m1 F)]
  generalize hv : («core:linear/ListView<u8>».mk (linAt P (x.length + 16)).block.ptr
    (linAt P (x.length + 16)).len 0 ⟨m1.cells.size⟩ (.Some (linAt P (x.length + 16))) false) = view
  have hadl : «core:zlib/adler32» 1 view 0 (Int32.ofNat x.length) { m1 with cells := m1.cells.push 0 } F =
      .ok (Zlib.adler32 (bytesOf x), { m1 with cells := m1.cells.push 0 }) := by
    rw [TranslatedAdler32.spec_eq_G, hsz]
    exact TranslatedAdler32.checked_yields (bytesOf x) view P 1 0 0 x.length (x.length + 16) F (by rw [← hv])
      (by rw [← hv]) (by omega) (by omega) (by decide) (by decide) (by omega) _
      ⟨by rw [Nat.zero_add, ← hsz]; exact holds_unpadded (hsz ▸ hd), by rw [← hv]; simp⟩
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, pure_bind]
  rw [bind_ok _ _ _ _ _ _ hadl]
  have hmv : view.«$moved» = false := by rw [← hv]
  have hdrop := drop_view_eq view { m1 with cells := m1.cells.push 0 } F (by rw [← hv]) (by rw [← hv]; simp)
  simp only [hmv, Bool.not_false, ↓reduceIte, Bool.not_true, Bool.false_eq_true, bind_pure]
  rw [bind_ok _ _ _ _ _ _ hdrop]
  dsimp only
  rw [hsz] at hfr1
  obtain ⟨out, m3, e3, ⟨bks, hfill, hlen, hne, hok, hex⟩, -⟩ :=
    deflate_lowered_ok { m1 with cells := (m1.cells.push 0).set! view.released.id 1 } F input x hin hx P
      (heap_recell h1 _) (by rw [hbl]; exact List.mem_cons_self ..) hd k hk strategy h4 (by omega) hF
  rw [bind_ok _ _ _ _ _ _ e3]
  have hD : (packBits (stream 0 bks)).size + 6 < 2 ^ 28 := by rw [packBits_size]; omega
  obtain ⟨flg, hh, w, ew, hw⟩ := zlib_wrap_ok F (by omega) out _ hfill hD (Int32.ofNat k) (Zlib.adler32 (bytesOf x))
  refine ⟨w, m3, ew _ trivial, _, hw, ?_⟩
  have := Zlib.ContainerWrite.decompress_zlibBytes 120 flg hh bks hne hok x hex
  rwa [Zlib.ContainerWrite.zlibBytes] at this

/-- info: 'TranslatedZlibCompress.holds_unpadded' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms holds_unpadded

/-- info: 'TranslatedZlibCompress.zlib_compress_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms zlib_compress_ok

end TranslatedZlibCompress
