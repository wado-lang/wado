import TranslatedZlibCompress

open Wado Translated Zlib Encode BlockWrite TranslatedStep TranslatedAllocator TranslatedInflateZlib
  TranslatedGzip TranslatedGzipWrite TranslatedDeflateBlock TranslatedDeflateLowered TranslatedLz77
  TranslatedZlibCompress

/-!
# `compress`, from a fresh instance, writes what `decompress` reads back

Each theorem runs `init` and then `compress` from a fresh instance, as an
export of the Wasm build does, at every level from 0 to 9 and any strategy,
over an input below `2^22` bytes.
-/

namespace TranslatedCompress

/-- `deflate_raw` writes blocks that inflate to its input: stored blocks at
level 0, and past `lower_padded` from `mem0` at any other level. -/
theorem deflate_raw_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem0 mem : Mem) (F : Nat)
    (hfirst : ReallocsAs mem0 mem F)
    (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 22) (h : Heap bs bins fr mem)
    (hroom : fr + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 31)
    (k : Nat) (hk : k ≤ 9) (strategy : Int32) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:zlib/deflate_raw» input (Int32.ofNat k) strategy mem0 F = .ok (out, mem') ∧
      Inflates out x ∧ (mem' = mem0 ∨ ∃ bs' bins' fr', Heap bs' bins' fr' mem') := by
  have hsz := bytesOf_size x
  by_cases hk0 : k = 0
  · subst hk0
    obtain ⟨out, hinf, hy⟩ := deflate_stored_inflates input x hin (by omega) F (by omega) (fun _ => True)
    refine ⟨out, mem0, ?_, hinf, .inl rfl⟩
    simp only [«core:zlib/deflate_raw», show (Int32.ofNat 0 == (0 : Int32)) = true from rfl, ↓reduceIte]
    exact hy mem0 trivial
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  obtain ⟨m1, P, bs1, bins1, fr1, e1, h1, hfr1, hbl, -, hd⟩ :=
    lower_padded_from mem0 mem F hfirst input (bytesOf x) hin h (by omega) (by omega) (by rw [hsz]; omega)
  rw [padded_size, hsz] at hd
  rw [hsz] at e1 hbl hfr1
  obtain ⟨out, m3, e3, hinf, bs3, bins3, fr3, h3, -⟩ := deflate_lowered_ok m1 F input x hin hx P h1
    (by rw [hbl]; exact List.mem_cons_self ..) hd k hk strategy (by omega) hF
  have hl0 : (Int32.ofNat k == Int32.ofNat 0) = false := by rw [i32_beq k 0 (by omega) (by omega)]; simpa using hk0
  refine ⟨out, m3, ?_, hinf, .inr ⟨bs3, bins3, fr3, h3⟩⟩
  simp only [«core:zlib/deflate_raw», i32_lit, hl0, Bool.false_eq_true, ↓reduceIte]
  rw [bind_ok _ _ _ _ _ _ e1]
  exact e3

/-- `init` leaves a fresh instance as it found it. -/
theorem after_init {α : Type} (f : M α) (F : Nat) (hF : 256 < F) : (init *> f) default F = f default F := by
  show (init >>= fun _ => _) default F = _
  rw [bind_ok _ _ _ _ _ _ (init_yields F hF default trivial)]

/-- The input fits in what `started` leaves free. -/
theorem started_room (x : List UInt8) (hx : x.length < 2 ^ 22) :
    152 + wide (x.length + 16) + 2 * wide 131072 < 2 ^ 31 := by
  unfold wide; omega

/-- `compress` to a raw DEFLATE stream writes what `decompress .raw` reads back
as the input. -/
theorem compress_raw_ok (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 22) (k : Nat) (hk : k ≤ 9) (strategy : Int32) (w : «core:zlib/GzipHeader»)
    (F : Nat) (hF : 2 ^ 28 < F) :
    ∃ out mem', (init *> «core:zlib/compress» input .Raw (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decompress .raw D = .ok (bytesOf x)) ∧
      (mem' = default ∨ ∃ bs' bins' fr', Heap bs' bins' fr' mem') := by
  obtain ⟨out, mem', e, ⟨bs, hfill, -, hne, hok, hex⟩, hm⟩ :=
    deflate_raw_ok default started F (realloc_first F) input x hin hx started_heap (started_room x hx) k hk
      strategy hF
  refine ⟨out, mem', ?_, ⟨_, hfill, Zlib.ContainerWrite.decompress_rawBytes bs hne hok x hex⟩, hm⟩
  rw [after_init _ F (by omega)]
  exact e

/-- `compress` to a zlib stream writes what `decompress .zlib` reads back as
the input. -/
theorem compress_zlib_ok (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 22) (k : Nat) (hk : k ≤ 9) (strategy : Int32) (w : «core:zlib/GzipHeader»)
    (F : Nat) (hF : 2 ^ 28 < F) :
    ∃ out mem', (init *> «core:zlib/compress» input .Zlib (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decompress .zlib D = .ok (bytesOf x)) ∧ ∃ bs' bins' fr', Heap bs' bins' fr' mem' := by
  obtain ⟨out, mem', e, hD, hm⟩ :=
    zlib_compress_ok default started F (realloc_first F) input x hin hx started_heap (started_room x hx) k hk
      strategy hF
  refine ⟨out, mem', ?_, hD, hm⟩
  rw [after_init _ F (by omega)]
  exact e

/-- `compress` to a gzip member writes what `decompress .gzip` reads back as the
input, under a header that reads back as the fields `w` holds. -/
theorem compress_gzip_ok (input : «core:prelude/list.wado/List<u8>») (x : List UInt8) (hin : Rep input (bytesOf x))
    (hx : x.length < 2 ^ 22) (k : Nat) (hk : k ≤ 9) (strategy : Int32) (F : Nat) (hF : 2 ^ 28 < F)
    (w : «core:zlib/GzipHeader») (os : Nat) (e n c : ByteArray)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hn0 : ∀ k < n.size, n[k]! ≠ 0) (hc0 : ∀ k < c.size, c[k]! ≠ 0)
    (hsz : e.size + n.size + c.size < 2 ^ 26) :
    ∃ out mem', (init *> «core:zlib/compress» input .Gzip (Int32.ofNat k) strategy w) default F = .ok (out, mem') ∧
      (∃ D, Filled out D ∧ decompress .gzip D = .ok (bytesOf x) ∧
        Zlib.gzipHeader D 0 = .ok (specOf w os e n c, (headerBytes (specOf w os e n c)).size)) ∧
      ∃ bs' bins' fr', Heap bs' bins' fr' mem' := by
  obtain ⟨out, mem', ec, hD, hm⟩ :=
    gzip_compress_ok default started F (realloc_first F) input x hin hx started_heap (started_room x hx) k hk
      strategy hF w os e n c hos hos8 he hn hc he16 hn0 hc0 hsz
  refine ⟨out, mem', ?_, hD, hm⟩
  rw [after_init _ F (by omega)]
  exact ec

/-- info: 'TranslatedCompress.deflate_raw_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms deflate_raw_ok

/-- info: 'TranslatedCompress.compress_raw_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms compress_raw_ok

/-- info: 'TranslatedCompress.compress_zlib_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms compress_zlib_ok

/-- info: 'TranslatedCompress.compress_gzip_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms compress_gzip_ok

end TranslatedCompress
