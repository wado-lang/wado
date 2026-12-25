import TranslatedDeflateLowered
import TranslatedZlibWrap
import TranslatedAdler32

open Wado Translated Zlib Encode BlockWrite TranslatedStep TranslatedAllocator TranslatedLinear
  TranslatedGzipWrite TranslatedDeflateBlock TranslatedDeflateLowered TranslatedLz77 TranslatedZlibWrap

/-!
# `zlib_compress` and `gzip_compress` write a stream the spec's `decodeAt` reads back whole
-/

namespace TranslatedZlibCompress

theorem holds_unpadded {P : Nat} {d : ByteArray} {mem : Mem} (h : Holds P (padded d) 0 (d.size + 16) mem) :
    Holds P d 0 d.size mem :=
  have h' := h.sub (Nat.le_refl 0) (Nat.le_add_right _ 16)
  ⟨h'.1, h'.2.1, fun k h1 h2 => by
    have := h'.2.2 k h1 h2
    rwa [padded, append_zeros_get!] at this⟩

/-- A heap whose frontier stays below `2^31 + 2^28`, so `decode_from` has room
for an input of `D` bytes and an output of `L` while `D + 8 * L` stays below
`2^31 - 2^28 - 2^16`. -/
def RoomyHeap (mem : Mem) : Prop := ∃ bs bins fr, Heap bs bins fr mem ∧ fr < 2 ^ 31 + 2 ^ 28

/-- What both containers do before their checksum and after it: `lower_padded`
hands out a block whose view holds the input, and once the view is dropped,
`deflate_lowered` writes blocks that inflate to the input and leaves a heap with
the upper half of the address space free and no block but those `mem` held. -/
theorem lowered_deflated {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem0 mem : Mem) (F : Nat)
    (hfirst : ReallocsAs mem0 mem F)
    (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 26) (h : Heap bs bins fr mem)
    (hroom : fr + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 31)
<<<<<<< HEAD
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (hF : 2 ^ 28 < F) :
    ∃ m1 P, «core:zlib/lower_padded» input mem0 F = .ok (linAt P (x.length + 16), m1) ∧
      ∃ view m2, «core:linear/&core:linear/LinearArray<u8>^core:linear/ListArg<u8>::lowered»
||||||| 4d0464ba83c
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (hF : 2 ^ 28 < F) :
    ∃ m1 P, «core:zlib/lower_padded» input mem0 F = .ok (linAt P (x.length + 16), m1) ∧
      ∃ view m2, «core:linear/&core:linear/LinearArray<u8>^core:linear/ListArg<T#core:linear/463>::lowered»
=======
    (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (hF : 2 ^ 28 < F) :
    ∃ m1 P, «core:deflate/lower_padded» input mem0 F = .ok (linAt P (x.length + 16), m1) ∧
      ∃ view m2, «core:linear/&core:linear/LinearArray<u8>^core:linear/ListArg<T#core:linear/469>::lowered»
>>>>>>> origin/main
          (linAt P (x.length + 16)) m1 F = .ok (view, m2) ∧
        view.ptr = Int32.ofNat P ∧ view.len = Int32.ofNat (x.length + 16) ∧ view.«$moved» = false ∧
        Viewed P (bytesOf x) 0 x.length view.released m2 ∧
        «$drop$core:linear/ListView<u8>» view m2 F = .ok ((), { m2 with cells := m2.cells.set! view.released.id 1 }) ∧
        ∃ out m3, «core:deflate/deflate_lowered» input (linAt P (x.length + 16)) (Int32.ofNat k) strategy
            { m2 with cells := m2.cells.set! view.released.id 1 } F = .ok (out, m3) ∧ Inflates out x ∧
          (∃ bs' bins' fr', Heap bs' bins' fr' m3 ∧ fr' < 2 ^ 31) ∧ ∀ y ∈ m3.blocks, y ∈ mem.blocks := by
  have hsz := bytesOf_size x
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  obtain ⟨m1, P, bs1, bins1, fr1, e1, h1, hfr1, hbl, -, hd⟩ :=
    lower_padded_ok mem0 mem F hfirst input (bytesOf x) hin h (by omega) (by omega) (by rw [hsz]; omega)
  rw [padded_size, hsz] at hd
  rw [hsz] at e1 hbl hfr1
  refine ⟨m1, P, e1, _, _, lowered_eq _ m1 F, rfl, rfl, rfl,
    ⟨by rw [← hsz]; exact holds_unpadded (hsz ▸ hd), by simp⟩, ?_, ?_⟩
  · exact drop_view_eq _ _ F rfl (by simp)
  obtain ⟨out, m3, e3, hi, hh3, hk3⟩ := deflate_lowered_ok _ F input x hin hx P
    (heap_recell h1 ((m1.cells.push 0).set! m1.cells.size 1)) (by rw [hbl]; exact List.mem_cons_self ..) hd k
    hk strategy (by omega) hF
  refine ⟨out, m3, e3, hi, hh3, fun y hy => ?_⟩
  obtain ⟨hy1, hyP⟩ := hk3 y hy
  have hy1' : y ∈ m1.blocks := hy1
  exact mem_of_cons_ne (hbl ▸ hy1') hyP

theorem zlib_compress_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem0 mem : Mem) (F : Nat)
    (hfirst : ReallocsAs mem0 mem F)
    (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 26) (h : Heap bs bins fr mem)
    (hroom : fr + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 31)
<<<<<<< HEAD
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:zlib/zlib_compress» input (Int32.ofNat k) strategy mem0 F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .zlib D 0 = .ok (bytesOf x, D.size)) ∧ RoomyHeap mem' ∧
      ∀ y ∈ mem'.blocks, y ∈ mem.blocks := by
||||||| 4d0464ba83c
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:zlib/zlib_compress» input (Int32.ofNat k) strategy mem0 F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .zlib D 0 = .ok (bytesOf x, D.size)) ∧ RoomyHeap mem' := by
=======
    (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:deflate/zlib_compress» input (Int32.ofNat k) strategy mem0 F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .zlib D 0 = .ok (bytesOf x, D.size)) ∧ RoomyHeap mem' := by
>>>>>>> origin/main
  have hsz := bytesOf_size x
  have hu := hin.hu
  rw [hsz] at hu
  obtain ⟨m1, P, e1, view, m2, ev, hp, hl, hmv, hv, ed, out, m3, e3, ⟨bks, hfill, hlen, hne, hok, hex⟩,
<<<<<<< HEAD
    ⟨bs3, bins3, fr3, h3, hfr3⟩, hl3⟩ := lowered_deflated mem0 mem F hfirst input x hin hx h hroom k hk strategy hF
  have hadl : «core:zlib/adler32» 1 view 0 (Int32.ofNat x.length) m2 F = .ok (Zlib.adler32 (bytesOf x), m2) := by
||||||| 4d0464ba83c
    bs3, bins3, fr3, h3, hfr3⟩ := lowered_deflated mem0 mem F hfirst input x hin hx h hroom k hk strategy hF
  have hadl : «core:zlib/adler32» 1 view 0 (Int32.ofNat x.length) m2 F = .ok (Zlib.adler32 (bytesOf x), m2) := by
=======
    bs3, bins3, fr3, h3, hfr3⟩ := lowered_deflated mem0 mem F hfirst input x hin hx h hroom k hk strategy hF
  have hadl : «core:deflate/adler32» 1 view 0 (Int32.ofNat x.length) m2 F = .ok (Zlib.adler32 (bytesOf x), m2) := by
>>>>>>> origin/main
    rw [TranslatedAdler32.spec_eq_G, hsz]
    exact TranslatedAdler32.checked_yields (bytesOf x) view P 1 0 0 x.length (x.length + 16) F hp hl
      (by omega) (by omega) (by decide) (by decide) (by omega) m2 (by rwa [Nat.zero_add])
  simp only [«core:deflate/zlib_compress», «core:deflate/adler32_init», pure_bind,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu]
  rw [bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ ev, bind_ok _ _ _ _ _ _ hadl]
  simp only [hmv, Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte, bind_pure]
  rw [bind_ok _ _ _ _ _ _ ed, bind_ok _ _ _ _ _ _ e3]
  have hD : (packBits (stream 0 bks)).size + 6 < 2 ^ 28 := by rw [packBits_size]; omega
  obtain ⟨flg, hh, -, w, ew, hw⟩ := zlib_wrap_ok F (by omega) out _ hfill hD (Int32.ofNat k) (Zlib.adler32 (bytesOf x))
  refine ⟨w, m3, ew _ trivial, ⟨_, hw, ?_⟩, ⟨bs3, bins3, fr3, h3, by omega⟩, hl3⟩
  have := Zlib.ContainerWrite.zlibAt_whole 120 flg hh bks hne hok x hex
  rwa [Zlib.ContainerWrite.zlibBytes] at this

theorem gzip_compress_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem0 mem : Mem) (F : Nat)
    (hfirst : ReallocsAs mem0 mem F) (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 26) (h : Heap bs bins fr mem)
    (hroom : fr + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 31)
    (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (hF : 2 ^ 28 < F)
    (w : «core:deflate/GzipHeader») (os : Nat) (e n c : ByteArray)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hn0 : ∀ k < n.size, n[k]! ≠ 0) (hc0 : ∀ k < c.size, c[k]! ≠ 0)
    (hsz : e.size + n.size + c.size < 2 ^ 26) :
    ∃ out mem', «core:deflate/gzip_compress» input (Int32.ofNat k) strategy w mem0 F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ D.size < 2 ^ 28 - 2 ^ 24 ∧ decodeAt .gzip D 0 = .ok (bytesOf x, D.size) ∧
        (∃ rest, D = headerBytes (specOf w os e n c) ++ rest) ∧
        Zlib.gzipHeader D 0 = .ok (specOf w os e n c, (headerBytes (specOf w os e n c)).size)) ∧
      RoomyHeap mem' ∧ ∀ y ∈ mem'.blocks, y ∈ mem.blocks := by
  have hbs := bytesOf_size x
  have hu := hin.hu
  rw [hbs] at hu
  obtain ⟨m1, P, e1, view, m2, ev, hp, hl, hmv, hv, ed, out, m3, e3, ⟨bks, hfill, hlen, hne, hok, hex⟩,
<<<<<<< HEAD
    ⟨bs3, bins3, fr3, h3, hfr3⟩, hl3⟩ := lowered_deflated mem0 mem F hfirst input x hin hx h hroom k hk strategy hF
  have hcrc : «core:zlib/crc32» 0 view 0 (Int32.ofNat x.length) m2 F = .ok (Zlib.crc32 (bytesOf x), m2) := by
||||||| 4d0464ba83c
    bs3, bins3, fr3, h3, hfr3⟩ := lowered_deflated mem0 mem F hfirst input x hin hx h hroom k hk strategy hF
  have hcrc : «core:zlib/crc32» 0 view 0 (Int32.ofNat x.length) m2 F = .ok (Zlib.crc32 (bytesOf x), m2) := by
=======
    bs3, bins3, fr3, h3, hfr3⟩ := lowered_deflated mem0 mem F hfirst input x hin hx h hroom k hk strategy hF
  have hcrc : «core:deflate/crc32» 0 view 0 (Int32.ofNat x.length) m2 F = .ok (Zlib.crc32 (bytesOf x), m2) := by
>>>>>>> origin/main
    rw [Zlib.crc32, foldl_go, show (0xFFFFFFFF : UInt32) = 0 ^^^ 0xFFFFFFFF from rfl, hbs]
    exact TranslatedCrc32.checked_yields (bytesOf x) view P 0 x.length (x.length + 16) F 0 hp hl
      (by omega) (by omega) (by omega) m2 (by rwa [Nat.zero_add])
  simp only [«core:deflate/gzip_compress», «core:deflate/crc32_init», pure_bind,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu]
  rw [bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ ev, bind_ok _ _ _ _ _ _ hcrc]
  simp only [hmv, Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  rw [bind_ok _ _ _ _ _ _ ed, bind_ok _ _ _ _ _ _ e3]
  have hdr := hfill.rep
  have hds := fieldsBytes_size (specOf w os e n c)
  have := extraBytes_size e
  have := termBytes_size n
  have := termBytes_size c
  simp only [specOf] at hds
  have hhs : (headerBytes (specOf w os e n c)).size ≤ e.size + n.size + c.size + 16 := by
    unfold headerBytes; split <;> simp only [ByteArray.size_append, le16_size, specOf, hds] <;> omega
  have hD := packBits_size (stream 0 bks)
  rw [hdr.hu, show (64 : Int32) = Int32.ofNat 64 from rfl, i32_add]
  obtain ⟨hb, m4, bs4, bins4, fr4, eh, hhf, h4', hbl4, hfr4⟩ := gzip_header_bytes_ok w os e n c
    ((packBits (stream 0 bks)).size + 64) hos hos8 he hn hc he16 (by omega) (by omega) m3 F h3 hF
    (by unfold wide; rw [specOf, hds]; omega)
  rw [bind_ok _ _ _ _ _ _ eh]
  obtain ⟨l1, e1', h1'⟩ := extend_from_slice_ok hb _ _ out.repr 0 hhf (by simpa using hdr.hsz)
    (fun k hk => by simpa using hdr.hd k hk) (by omega) (by omega)
  obtain ⟨l2, y2, h2⟩ := push_le32_ok F (by omega) l1 _ (Zlib.crc32 (bytesOf x)) h1'
    (by rw [ByteArray.size_append]; omega)
  obtain ⟨l3, y3, h3'⟩ := push_le32_ok F (by omega) l2 _ (Wado.cast (Int32.ofNat x.length)) h2
    (by simp only [ByteArray.size_append, leBytes, byteRun_size]; omega)
  have hw : Zlib.WellFormed (specOf w os e n c) :=
    ⟨hos8, fun x hx => by rw [opt_some hx]; exact he16, fun x hx => by rw [opt_some hx]; exact hn0,
      fun x hx => by rw [opt_some hx]; exact hc0⟩
  have hwf : wide (fieldsBytes (specOf w os e n c)).size < 2 ^ 27 := by unfold wide; rw [specOf, hds]; omega
  refine ⟨l3, m4, ?_, ⟨_, h3', ?_, ?_, ⟨_, by simp only [ByteArray.append_assoc]; exact rfl⟩, ?_⟩,
    ⟨bs4, bins4, fr4, h4', by omega⟩, fun y hy => hl3 y (hbl4 ▸ hy)⟩
  · simp only [extend_eq, hdr.hu]
    simp only [Nat.zero_add] at e1'
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, e1']
    simp only [pure_bind]
    refine Yields.bind (H := fun _ => True) y2 ?_ m4 trivial
    exact Yields.bind y3 (Yields.pure F _ _)
  · simp only [ByteArray.size_append, leBytes, byteRun_size]
    omega
  · have := Zlib.ContainerWrite.gzipAt_whole _ hw bks hne hok x hex
    rw [Zlib.ContainerWrite.gzipBytes, ← ByteArray.append_assoc, hbs] at this
    rw [leBytes_le32, leBytes_le32, cast_i32_u32_bits]
    exact this
  · simp only [ByteArray.append_assoc]
    exact gzipHeader_headerBytes _ hw _

end TranslatedZlibCompress
