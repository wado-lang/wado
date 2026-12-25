import TranslatedCompress
import TranslatedInflateRaw
import TranslatedGzip

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateZlib TranslatedGzipWrite
  TranslatedZlibCompress TranslatedCompress TranslatedGzip

/-!
# `decode` of what `compress` writes returns the input

Each `round_trip_*` theorem runs `init`, then `compress`, then `decode` on what
`compress` returned, from a fresh instance and on the memory `compress` leaves,
as one export of the Wasm build would. `gzip_header_bytes_reads_back` is the
round trip of a gzip header alone: `gzipHeader` reads back what
`gzip_header_bytes` writes.
-/

namespace TranslatedRoundTrip

/-- `decode` returned the bytes of `x`, nothing after the stream, and a header
`Hd` holds of. -/
def ReadsBack (x : List UInt8) (Hd : HdrOpt → Prop) (r : DecRes) : Prop :=
  ∃ d, r = .Ok d ∧ d.output = { repr := (Zlib.BlockWrite.bytesOf x).data, used := Int32.ofNat x.length } ∧
    d.rest.start = d.rest.«end» ∧ Hd d.header

/-- `h` holds `w`'s flags, MTIME and OS, and the bytes `e`, `n` and `c` as its
extra field, name and comment. -/
def HeaderHolds (h w : «core:deflate/GzipHeader») (e n c : ByteArray) : Prop :=
  h.text = w.text ∧ h.hcrc = w.hcrc ∧ h.time = w.time ∧ h.os = w.os ∧ HoldsBytes h.extra.repr h.extra.used e ∧
    HoldsBytes h.name.repr h.name.used n ∧ HoldsBytes h.comment.repr h.comment.used c

theorem holds_of_size_zero {r : Array UInt8} {u : Int32} {d : ByteArray} (hu : u = Int32.ofNat 0) (hd : d.size = 0) :
    HoldsBytes r u d :=
  ⟨by rw [hu, hd], by omega, fun k hk => absurd hk (by omega)⟩

theorem holds_of_opt {r : Array UInt8} {u : Int32} {d : ByteArray} (h : HoldsBytes r u ((opt d).getD .empty)) :
    HoldsBytes r u d := by
  unfold opt at h
  split at h
  · exact holds_of_size_zero (by rw [h.1]; rfl) (by assumption)
  · exact h

theorem text_holds {s : «core:prelude/string.wado/String»} {d : ByteArray} (h : TextAgrees s (opt d))
    (hv : Utf8.ValidAll d) : HoldsBytes s.repr s.used d := by
  unfold opt at h
  split at h
  · exact holds_of_size_zero h (by assumption)
  · exact h hv

/-- A header that agrees with the spec's reading of the one written from `w`
and the bytes `e`, `n` and `c` holds those, where `n` and `c` are UTF-8.
`decode` replaces bytes that are not, so the condition is needed. -/
theorem holds_of_agrees {h w : «core:deflate/GzipHeader»} {os : Nat} {e n c : ByteArray}
    (hos : w.os = Int32.ofNat os) (ha : HeaderAgrees h (specOf w os e n c)) (hnv : Utf8.ValidAll n)
    (hcv : Utf8.ValidAll c) :
    HeaderHolds h w e n c := by
  obtain ⟨ht, hh, hm, ho, hx, hnm, hcm⟩ := ha
  exact ⟨ht, hh, hm, by rw [ho, hos]; rfl, holds_of_opt hx, text_holds hnm hnv, text_holds hcm hcv⟩

/-- `gzip_header_bytes` writes a header from which the spec reads back the
`GzipHeader` it was given, where OS fits its byte, the extra field fits XLEN,
and FNAME and FCOMMENT hold no zero byte. The spec reads `specOf`'s fields,
whose optional ones hold Wado's bytes, and stops where the header ends. -/
theorem gzip_header_bytes_reads_back (w : «core:deflate/GzipHeader») (os : Nat) (e n c : ByteArray) (cap : Nat)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hn0 : ∀ k < n.size, n[k]! ≠ 0) (hc0 : ∀ k < c.size, c[k]! ≠ 0)
    (hsz : e.size + n.size + c.size < 2 ^ 27) (hcap : cap < 2 ^ 30)
    {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (hh : Heap bs bins fr mem)
    (hF : 2 ^ 28 < F) (hroom : fr + wide (e.size + n.size + c.size + 14) < 2 ^ 32) :
    ∃ out mem' bs' bins' fr', «core:deflate/gzip_header_bytes» w (Int32.ofNat cap) mem F = .ok (out, mem') ∧
      Heap bs' bins' fr' mem' ∧ mem'.blocks = mem.blocks ∧ ∃ d, HoldsBytes out.repr out.used d ∧
        (∀ rest, gzipHeader (d ++ rest) 0 = .ok (specOf w os e n c, d.size)) ∧
          HeaderAgrees w (specOf w os e n c) := by
  have hds := fieldsBytes_size (specOf w os e n c)
  have := extraBytes_size e
  have := termBytes_size n
  have := termBytes_size c
  simp only [specOf] at hds
  have hw : wide (fieldsBytes (specOf w os e n c)).size ≤ wide (e.size + n.size + c.size + 14) := by
    unfold wide; rw [specOf, hds]; omega
  obtain ⟨out, mem', bs', bins', fr', ev, hout, hh', hbl, -⟩ := gzip_header_bytes_ok w os e n c cap hos hos8 he hn hc
    he16 hsz hcap mem F hh hF (by omega)
  obtain ⟨⟨⟨hu, hs, hd⟩, -⟩, -⟩ := hout
  refine ⟨out, mem', bs', bins', fr', ev, hh', hbl, _, ⟨hu, hs, hd⟩, fun rest => ?_, ?_⟩
  · refine gzipHeader_headerBytes _ ⟨hos8, fun x hx => ?_, fun x hx => ?_, fun x hx => ?_⟩ rest
    · rw [opt_some hx]; exact he16
    · rw [opt_some hx]; exact hn0
    · rw [opt_some hx]; exact hc0
  · refine ⟨rfl, rfl, rfl, hos, ?_, ?_, ?_⟩
    · simp only [specOf, opt]
      split
      · exact ⟨by rw [he.1]; simp [*], by simp, fun k hk => absurd hk (by simp)⟩
      · exact he
    · simp only [specOf, opt]
      split
      · simp only [TextAgrees, hn.1, *]; rfl
      · exact fun _ => hn
    · simp only [specOf, opt]
      split
      · simp only [TextAgrees, hc.1, *]; rfl
      · exact fun _ => hc

/-- `decode` of an output that is one whole stream, run on the memory
`compress` leaves, returns what the stream holds and nothing after it, leaving
no block but those `mem` held. -/
theorem decode_left (mem : Mem) (hm : mem = default ∨ RoomyHeap mem) (out : Bytes) (D : ByteArray) (hr : Rep out D)
    (fmt : «core:deflate/Format») (M : Except Error (ByteArray × Nat)) (res : ByteArray) (hM : M = .ok (res, D.size))
    (hres : res.size < 2 ^ 26) (hnone : D.size = 0 → ∀ r, M ≠ .ok r) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hF : 2 ^ 34 < F) (Q : TranslatedInflateCodes.Output → Prop) {Hd : HdrOpt → Prop}
    (hreach : FirstReaches out D fmt M mx F 0 res.size Q Hd) :
<<<<<<< HEAD
    ∃ r mem', «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx) mem F =
      .ok (r, mem') ∧ (∀ x ∈ mem'.blocks, x ∈ mem.blocks) ∧ Decodes out D mx Hd (.ok (res, .empty)) r := by
||||||| 4d0464ba83c
    ∃ r mem', «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx) mem F =
      .ok (r, mem') ∧ Decodes out D mx Hd (.ok (res, .empty)) r := by
=======
    ∃ r mem', «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx) mem F =
      .ok (r, mem') ∧ Decodes out D mx Hd (.ok (res, .empty)) r := by
>>>>>>> origin/main
  have h30 := hr.h30
  have hpos : 0 < D.size := Nat.pos_of_ne_zero (fun h0 => hnone h0 _ hM)
  subst hM
  have hS : (.ok (res, .empty) : Except Error (ByteArray × ByteArray)) = .ok (res, D.extract D.size D.size) := by
    simp
  have hL : ∀ r, (.ok (res, D.size) : Except Error (ByteArray × Nat)) = .ok r →
      r.1.size ≤ res.size := fun r hz => by cases hz; exact Nat.le_refl _
  have hF' : 2 ^ 30 + D.size * 8 < F := by omega
  rcases hm with rfl | ⟨bs, bins, fr, h, hfr⟩
  · obtain ⟨-, fr1, hfr1, hst⟩ := fresh_started out D hr mx F hmx (by omega)
    obtain ⟨r, mem', h, hbl, hd⟩ := decode_started out D hr fmt _ _ mx F _ hmx hF' hS hL hnone
      (fun h0 => absurd h0 (by omega)) Q hreach default _ fr1 _ hst hfr1
      (by show D.size + 8 * min mx res.size + 2 ^ 16 < 2 ^ 32; omega)
    exact ⟨r, mem', h, fun x hx => absurd (hbl x hx) List.not_mem_nil, hd⟩
  · exact decode_from mem mem F (fun _ _ _ _ => rfl) h out D hr hpos fmt _ _ mx res.size hmx
      (by show fr + D.size + 8 * min mx res.size + 2 ^ 16 < 2 ^ 32; omega) hF' hS hL
      Q hreach

/-- Run after `init`, `c` and then `decode` of what `c` returned give back `x`,
leaving no block in the heap, where `c` returns one whole stream holding `x`
and leaves memory `decode_left` takes, with no block in its heap. -/
theorem round_trip_of {c : M Bytes} {x : List UInt8} {F : Nat} {out : Bytes} {m1 : Mem} {D : ByteArray}
<<<<<<< HEAD
    (e : (init *> c) default F = .ok (out, m1)) (hm : m1 = default ∨ RoomyHeap m1) (hb : m1.blocks = [])
    (hfill : Filled out D)
    (hx : x.length < 2 ^ 26) (fmt : «core:zlib/Format») (M : Except Error (ByteArray × Nat))
||||||| 4d0464ba83c
    (e : (init *> c) default F = .ok (out, m1)) (hm : m1 = default ∨ RoomyHeap m1) (hfill : Filled out D)
    (hx : x.length < 2 ^ 26) (fmt : «core:zlib/Format») (M : Except Error (ByteArray × Nat))
=======
    (e : (init *> c) default F = .ok (out, m1)) (hm : m1 = default ∨ RoomyHeap m1) (hfill : Filled out D)
    (hx : x.length < 2 ^ 26) (fmt : «core:deflate/Format») (M : Except Error (ByteArray × Nat))
>>>>>>> origin/main
    (hD : M = .ok (Zlib.BlockWrite.bytesOf x, D.size)) (hnone : D.size = 0 → ∀ r, M ≠ .ok r) (mx : Nat)
    (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (hF : 2 ^ 34 < F) (Q : TranslatedInflateCodes.Output → Prop)
    {Hd : HdrOpt → Prop} (hreach : FirstReaches out D fmt M mx F 0 (Zlib.BlockWrite.bytesOf x).size Q Hd) :
    ∃ r mem', (init *> (c >>= fun out =>
<<<<<<< HEAD
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ mem'.blocks = [] ∧ ReadsBack x Hd r := by
  obtain ⟨r, m2, ed, hl, h⟩ := decode_left m1 hm out D hfill.rep fmt M _ hD
||||||| 4d0464ba83c
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x Hd r := by
  obtain ⟨r, m2, ed, h⟩ := decode_left m1 hm out D hfill.rep fmt M _ hD
=======
        «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x Hd r := by
  obtain ⟨r, m2, ed, h⟩ := decode_left m1 hm out D hfill.rep fmt M _ hD
>>>>>>> origin/main
    (by rw [Zlib.BlockWrite.bytesOf_size]; omega) hnone mx F hmx hF Q hreach
  refine ⟨r, m2, ?_, nil_of_within (hb ▸ hl), ?_⟩
  · rw [after_init _ F (by omega)] at e ⊢
    rw [bind_ok _ _ _ _ _ _ e]
    exact ed
  · simp only [Decodes, Zlib.BlockWrite.bytesOf_size, hxm, ↓reduceIte] at h
    obtain ⟨hdr, rfl, hH⟩ := h
    exact ⟨_, rfl, rfl, by simp [hfill.rep.hu], hH⟩

/-- `decode` of the raw DEFLATE stream `compress` writes returns the input,
with nothing after it and no header, leaving no block in the heap. -/
theorem round_trip_raw (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
<<<<<<< HEAD
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Raw (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Raw (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ mem'.blocks = [] ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm, hb⟩ := compress_raw_ok input x hin hx k hk strategy w F (by omega)
||||||| 4d0464ba83c
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Raw (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Raw (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm⟩ := compress_raw_ok input x hin hx k hk strategy w F (by omega)
=======
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9)
    (strategy : «core:deflate/Strategy»)
    (w : «core:deflate/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:deflate/compress» input .Raw (Int32.ofNat k) strategy w >>= fun out =>
        «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» out .Raw (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm⟩ := compress_raw_ok input x hin hx k hk strategy w F (by omega)
>>>>>>> origin/main
  have hp : TranslatedInflateRaw.rawPeak D = (Zlib.BlockWrite.bytesOf x).size :=
    TranslatedInflateRaw.rawAt_peak D _ hD
  exact round_trip_of e hm hb hfill hx .Raw _ hD (TranslatedInflateRaw.raw_none D) mx hxm hmx hF _
    (hp ▸ TranslatedInflateRaw.raw_first out D hfill.rep mx F 0 (by have := hfill.rep.h30; omega))

/-- `decode` of the zlib stream `compress` writes returns the input, with
nothing after it and no header, leaving no block in the heap. -/
theorem round_trip_zlib (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
<<<<<<< HEAD
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Zlib (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Zlib (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ mem'.blocks = [] ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm, hb⟩ := compress_zlib_ok input x hin hx k hk strategy w F (by omega)
||||||| 4d0464ba83c
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Zlib (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Zlib (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm⟩ := compress_zlib_ok input x hin hx k hk strategy w F (by omega)
=======
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9)
    (strategy : «core:deflate/Strategy»)
    (w : «core:deflate/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:deflate/compress» input .Zlib (Int32.ofNat k) strategy w >>= fun out =>
        «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» out .Zlib (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm⟩ := compress_zlib_ok input x hin hx k hk strategy w F (by omega)
>>>>>>> origin/main
  have hp : peak D = (Zlib.BlockWrite.bytesOf x).size := zlibAt_peak D _ hD
  exact round_trip_of e (.inr hm) hb hfill hx .Zlib _ hD
    (fun h0 r hz => by have := zlibAt_bounds D r.1 r.2 hz; omega) mx hxm hmx hF _
    (hp ▸ zlib_first out D hfill.rep mx F 0 (by have := hfill.rep.h30; omega))

/-- `decode` of the gzip member `compress` writes returns the input, with
nothing after it, and a header that agrees with the spec's reading of `w`'s,
leaving no block in the heap. `holds_of_agrees` turns that into `w`'s fields
where its name and comment are UTF-8. -/
theorem round_trip_gzip (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9)
    (strategy : «core:deflate/Strategy»)
    (w : «core:deflate/GzipHeader») (os : Nat) (e n c : ByteArray)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hn0 : ∀ k < n.size, n[k]! ≠ 0) (hc0 : ∀ k < c.size, c[k]! ≠ 0)
    (hsz : e.size + n.size + c.size < 2 ^ 26)
    (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
<<<<<<< HEAD
    ∃ r mem', (init *> («core:zlib/compress» input .Gzip (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Gzip (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ mem'.blocks = [] ∧
||||||| 4d0464ba83c
    ∃ r mem', (init *> («core:zlib/compress» input .Gzip (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Gzip (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧
=======
    ∃ r mem', (init *> («core:deflate/compress» input .Gzip (Int32.ofNat k) strategy w >>= fun out =>
        «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» out .Gzip (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧
>>>>>>> origin/main
      ReadsBack x (fun h => ∃ w', h = .Some w' ∧ HeaderAgrees w' (specOf w os e n c)) r := by
  obtain ⟨out, m1, ec, ⟨D, hfill, hDs, hD, -, hgz⟩, hm, hb⟩ :=
    compress_gzip_ok input x hin hx k hk strategy F (by omega) w os e n c hos hos8 he hn hc he16 hn0 hc0 hsz
  obtain ⟨r, m2, er, hbl, d, rfl, hout, hrest, w', hw', hall⟩ := round_trip_of ec (.inr hm) hb hfill hx .Gzip _
    hD (gzip_none D) mx hxm hmx hF _
    (gzip_first out D hfill.rep mx F 0 _ (Nat.le_of_eq (gzipAt_peak D 0 _ hD)) (by omega) (by omega))
  exact ⟨_, m2, er, hbl, d, rfl, hout, hrest, w', hw', hall _ _ hgz⟩

end TranslatedRoundTrip
