import TranslatedZlibCompress
import TranslatedInit

open Wado Translated Zlib Encode BlockWrite TranslatedStep TranslatedAllocator TranslatedLinear TranslatedInit
  TranslatedGzipWrite TranslatedDeflateBlock TranslatedDeflateLowered TranslatedLz77
  TranslatedZlibCompress

/-!
# `compress`, from a fresh instance, writes a stream the spec's `decodeAt` reads back whole

Each `compress_*_ok` runs `init` and then `compress` from a fresh instance, as
an export of the Wasm build does, at every level from 0 to 9 and any strategy,
over an input below `2^26` bytes.
-/

namespace TranslatedCompress

/-- `deflate_raw` writes blocks that inflate to its input, and leaves `mem0` as
it was or a `RoomyHeap` holding no block but those `mem` held. -/
theorem deflate_raw_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem0 mem : Mem) (F : Nat)
    (hfirst : ReallocsAs mem0 mem F)
    (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 26) (h : Heap bs bins fr mem)
    (hroom : fr + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 31)
<<<<<<< HEAD
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:zlib/deflate_raw» input (Int32.ofNat k) strategy mem0 F = .ok (out, mem') ∧
      Inflates out x ∧ (mem' = mem0 ∨ RoomyHeap mem' ∧ ∀ y ∈ mem'.blocks, y ∈ mem.blocks) := by
||||||| 4d0464ba83c
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:zlib/deflate_raw» input (Int32.ofNat k) strategy mem0 F = .ok (out, mem') ∧
      Inflates out x ∧ (mem' = mem0 ∨ RoomyHeap mem') := by
=======
    (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:deflate/deflate_raw» input (Int32.ofNat k) strategy mem0 F = .ok (out, mem') ∧
      Inflates out x ∧ (mem' = mem0 ∨ RoomyHeap mem') := by
>>>>>>> origin/main
  have hsz := bytesOf_size x
  by_cases hk0 : k = 0
  · subst hk0
    obtain ⟨out, hinf, hy⟩ := deflate_stored_inflates input x hin (by omega) F (by omega) (fun _ => True)
    refine ⟨out, mem0, ?_, hinf, .inl rfl⟩
    simp only [«core:deflate/deflate_raw», show (Int32.ofNat 0 == (0 : Int32)) = true from rfl, ↓reduceIte]
    exact hy mem0 trivial
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  obtain ⟨m1, P, bs1, bins1, fr1, e1, h1, hfr1, hbl, -, hd⟩ :=
    lower_padded_ok mem0 mem F hfirst input (bytesOf x) hin h (by omega) (by omega) (by rw [hsz]; omega)
  rw [padded_size, hsz] at hd
  rw [hsz] at e1 hbl hfr1
  obtain ⟨out, m3, e3, hinf, ⟨bs3, bins3, fr3, h3, hfr3⟩, hk3⟩ := deflate_lowered_ok m1 F input x hin hx P h1
    (by rw [hbl]; exact List.mem_cons_self ..) hd k hk strategy (by omega) hF
  have hl0 : (Int32.ofNat k == Int32.ofNat 0) = false := by rw [i32_beq k 0 (by omega) (by omega)]; simpa using hk0
<<<<<<< HEAD
  refine ⟨out, m3, ?_, hinf, .inr ⟨⟨bs3, bins3, fr3, h3, by omega⟩, fun y hy => ?_⟩⟩
  · simp only [«core:zlib/deflate_raw», i32_lit, hl0, Bool.false_eq_true, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ e1]
    exact e3
  obtain ⟨hy1, hyP⟩ := hk3 y hy
  exact mem_of_cons_ne (hbl ▸ hy1) hyP
||||||| 4d0464ba83c
  refine ⟨out, m3, ?_, hinf, .inr ⟨bs3, bins3, fr3, h3, by omega⟩⟩
  simp only [«core:zlib/deflate_raw», i32_lit, hl0, Bool.false_eq_true, ↓reduceIte]
  rw [bind_ok _ _ _ _ _ _ e1]
  exact e3
=======
  refine ⟨out, m3, ?_, hinf, .inr ⟨bs3, bins3, fr3, h3, by omega⟩⟩
  simp only [«core:deflate/deflate_raw», i32_lit, hl0, Bool.false_eq_true, ↓reduceIte]
  rw [bind_ok _ _ _ _ _ _ e1]
  exact e3
>>>>>>> origin/main

/-- `init` leaves a fresh instance as it found it. -/
theorem after_init {α : Type} (f : M α) (F : Nat) (hF : 650 ≤ F) : (init *> f) default F = f default F := by
  show (init >>= fun _ => _) default F = _
  rw [bind_ok _ _ _ _ _ _ (init_yields F hF default trivial)]

/-- A level from 0 to 9 meets `compress`'s contract. -/
theorem compress_checked (input : «core:prelude/list.wado/List<u8>») (format : «core:deflate/Format») (k : Nat)
    (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (w : «core:deflate/GzipHeader») (mem : Mem) (F : Nat) :
    «core:deflate/compress» input format (Int32.ofNat k) strategy w mem F =
      «core:deflate/compress$unchecked» input format (Int32.ofNat k) strategy w mem F := by
  simp (disch := omega) only [«core:deflate/compress», i32_lit, i32_le, Nat.zero_le, decide_true, Bool.true_and,
    show k ≤ 9 from hk, Bool.not_true, Bool.false_eq_true, ↓reduceIte]

/-- The input fits in what `started` leaves free. -/
theorem started_room (x : List UInt8) (hx : x.length < 2 ^ 26) :
    152 + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 31 := by
  unfold wide; omega

/-- `compress` to a raw DEFLATE stream writes one stream, the whole of its
output, that holds the input, leaving no block in the heap. -/
theorem compress_raw_ok (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (w : «core:deflate/GzipHeader»)
    (F : Nat) (hF : 2 ^ 28 < F) :
<<<<<<< HEAD
    ∃ out mem', (init *> «core:zlib/compress» input .Raw (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .raw D 0 = .ok (bytesOf x, D.size)) ∧ (mem' = default ∨ RoomyHeap mem') ∧
      mem'.blocks = [] := by
||||||| 4d0464ba83c
    ∃ out mem', (init *> «core:zlib/compress» input .Raw (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .raw D 0 = .ok (bytesOf x, D.size)) ∧ (mem' = default ∨ RoomyHeap mem') := by
=======
    ∃ out mem', (init *> «core:deflate/compress» input .Raw (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .raw D 0 = .ok (bytesOf x, D.size)) ∧ (mem' = default ∨ RoomyHeap mem') := by
>>>>>>> origin/main
  obtain ⟨out, mem', e, ⟨bs, hfill, -, hne, hok, hex⟩, hm⟩ :=
    deflate_raw_ok default started F (realloc_first F) input x hin hx started_heap (started_room x hx) k hk
      strategy hF
  refine ⟨out, mem', ?_, ⟨_, hfill, Zlib.ContainerWrite.rawAt_whole bs hne hok x hex⟩, hm.imp_right (·.1), ?_⟩
  · rw [after_init _ F (by omega), compress_checked _ _ k hk]
    exact e
  rcases hm with rfl | ⟨-, hl⟩
  · rfl
  · exact nil_of_within (started_heap.nil_blocks ▸ hl)

/-- `compress` to a zlib stream writes one stream, the whole of its output,
that holds the input, leaving no block in the heap. -/
theorem compress_zlib_ok (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (w : «core:deflate/GzipHeader»)
    (F : Nat) (hF : 2 ^ 28 < F) :
<<<<<<< HEAD
    ∃ out mem', (init *> «core:zlib/compress» input .Zlib (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .zlib D 0 = .ok (bytesOf x, D.size)) ∧ RoomyHeap mem' ∧
      mem'.blocks = [] := by
  obtain ⟨out, mem', e, hD, hm, hl⟩ :=
||||||| 4d0464ba83c
    ∃ out mem', (init *> «core:zlib/compress» input .Zlib (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .zlib D 0 = .ok (bytesOf x, D.size)) ∧ RoomyHeap mem' := by
  obtain ⟨out, mem', e, hD, hm⟩ :=
=======
    ∃ out mem', (init *> «core:deflate/compress» input .Zlib (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decodeAt .zlib D 0 = .ok (bytesOf x, D.size)) ∧ RoomyHeap mem' := by
  obtain ⟨out, mem', e, hD, hm⟩ :=
>>>>>>> origin/main
    zlib_compress_ok default started F (realloc_first F) input x hin hx started_heap (started_room x hx) k hk
      strategy hF
  refine ⟨out, mem', ?_, hD, hm, nil_of_within (started_heap.nil_blocks ▸ hl)⟩
  rw [after_init _ F (by omega), compress_checked _ _ k hk]
  exact e

/-- `compress` to a gzip member writes one member, the whole of its output,
that holds the input, under a header that reads back as the fields `w` holds,
leaving no block in the heap. -/
theorem compress_gzip_ok (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy») (F : Nat) (hF : 2 ^ 28 < F)
    (w : «core:deflate/GzipHeader») (os : Nat) (e n c : ByteArray)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hn0 : ∀ k < n.size, n[k]! ≠ 0) (hc0 : ∀ k < c.size, c[k]! ≠ 0)
    (hsz : e.size + n.size + c.size < 2 ^ 26) :
    ∃ out mem', (init *> «core:deflate/compress» input .Gzip (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ D.size < 2 ^ 28 - 2 ^ 24 ∧ decodeAt .gzip D 0 = .ok (bytesOf x, D.size) ∧
        (∃ rest, D = headerBytes (specOf w os e n c) ++ rest) ∧
        Zlib.gzipHeader D 0 = .ok (specOf w os e n c, (headerBytes (specOf w os e n c)).size)) ∧
      RoomyHeap mem' ∧ mem'.blocks = [] := by
  obtain ⟨out, mem', ec, hD, hm, hl⟩ :=
    gzip_compress_ok default started F (realloc_first F) input x hin hx started_heap (started_room x hx) k hk
      strategy hF w os e n c hos hos8 he hn hc he16 hn0 hc0 hsz
  refine ⟨out, mem', ?_, hD, hm, nil_of_within (started_heap.nil_blocks ▸ hl)⟩
  rw [after_init _ F (by omega), compress_checked _ _ k hk]
  exact ec

end TranslatedCompress
