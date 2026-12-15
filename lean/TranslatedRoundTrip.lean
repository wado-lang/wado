import TranslatedCompress
import TranslatedInflateRaw
import TranslatedGzip

open Wado Translated Zlib TranslatedAllocator TranslatedInflateZlib TranslatedGzipWrite TranslatedZlibCompress
  TranslatedCompress TranslatedGzip

/-!
# `decode` of what `compress` writes returns the input

Each theorem runs `init`, then `compress`, then `decode` on what `compress`
returned, from a fresh instance and on the memory `compress` leaves, as one
export of the Wasm build would.
-/

namespace TranslatedRoundTrip

/-- `decode` returned the bytes of `x`, nothing after the stream, and a header
`Hd` holds of. -/
def ReadsBack (x : List UInt8) (Hd : HdrOpt → Prop) (r : DecRes) : Prop :=
  ∃ d, r = .Ok d ∧ d.output = { repr := (Zlib.BlockWrite.bytesOf x).data, used := Int32.ofNat x.length } ∧
    d.rest.start = d.rest.«end» ∧ Hd d.header

/-- `decode` of an output that is one whole stream, run on the memory
`compress` leaves, returns what the stream holds and nothing after it. -/
theorem decode_left (mem : Mem) (hm : mem = default ∨ RoomyHeap mem) (out : Bytes) (D : ByteArray) (hr : Rep out D)
    (hD : D.size < 2 ^ 28) (fmt : «core:zlib/Format») (M : Except Error (ByteArray × Nat)) (res : ByteArray) (hM : M = .ok (res, D.size))
    (hres : res.size < 2 ^ 27) (hnone : D.size = 0 → ∀ r, M ≠ .ok r) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hF : 2 ^ 34 < F) (Q : TranslatedInflateCodes.Output → Prop) {Hd : HdrOpt → Prop}
    (hreach : FirstReaches out D fmt M mx F 0 (peakOf M D) Q Hd) :
    ∃ r mem', «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx) mem F =
      .ok (r, mem') ∧ Decodes out D mx Hd (.ok (res, .empty)) r := by
  have h30 := hr.h30
  have hpos : 0 < D.size := Nat.pos_of_ne_zero (fun h0 => hnone h0 _ hM)
  subst hM
  have hS : (.ok (res, .empty) : Except Error (ByteArray × ByteArray)) = .ok (res, D.extract D.size D.size) := by
    simp
  have hL : ∀ r, (.ok (res, D.size) : Except Error (ByteArray × Nat)) = .ok r →
      r.1.size ≤ peakOf (.ok (res, D.size)) D := fun r hz => by cases hz; exact Nat.le_refl _
  have hF' : 2 ^ 30 + D.size * 8 < F := by omega
  rcases hm with rfl | ⟨bs, bins, fr, h, hfr⟩
  · obtain ⟨-, fr1, hfr1, hst⟩ := fresh_started out D hr mx F hmx (by omega)
    exact decode_started out D hr fmt _ _ mx F _ hmx hF' hS hL hnone (fun h0 => absurd h0 (by omega)) Q hreach
      default _ fr1 hst hfr1 (by show D.size + 8 * min mx res.size + 2 ^ 16 < 2 ^ 32; omega)
  · exact decode_from mem mem F (fun _ _ _ _ => rfl) h out D hr hpos fmt _ _ mx (peakOf (.ok (res, D.size)) D) hmx
      (by show fr + D.size + 8 * min mx res.size + 2 ^ 16 < 2 ^ 32; omega) hF' hS hL
      Q hreach

/-- Run after `init`, `c` and then `decode` of what `c` returned give back `x`,
where `c` returns one whole stream holding `x` and leaves memory `decode_left`
takes. -/
theorem round_trip_of {c : M Bytes} {x : List UInt8} {F : Nat} {out : Bytes} {m1 : Mem} {D : ByteArray}
    (e : (init *> c) default F = .ok (out, m1)) (hm : m1 = default ∨ RoomyHeap m1) (hfill : Filled out D)
    (hDs : D.size < 2 ^ 28) (hx : x.length < 2 ^ 26) (fmt : «core:zlib/Format») (M : Except Error (ByteArray × Nat))
    (hD : M = .ok (Zlib.BlockWrite.bytesOf x, D.size)) (hnone : D.size = 0 → ∀ r, M ≠ .ok r) (mx : Nat)
    (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (hF : 2 ^ 34 < F) (Q : TranslatedInflateCodes.Output → Prop)
    {Hd : HdrOpt → Prop} (hreach : FirstReaches out D fmt M mx F 0 (peakOf M D) Q Hd) :
    ∃ r mem', (init *> (c >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x Hd r := by
  obtain ⟨r, m2, ed, h⟩ := decode_left m1 hm out D hfill.rep hDs fmt M _ hD
    (by rw [Zlib.BlockWrite.bytesOf_size]; omega) hnone mx F hmx hF Q hreach
  refine ⟨r, m2, ?_, ?_⟩
  · rw [after_init _ F (by omega)] at e ⊢
    rw [bind_ok _ _ _ _ _ _ e]
    exact ed
  · simp only [Decodes, Zlib.BlockWrite.bytesOf_size, hxm, ↓reduceIte] at h
    obtain ⟨hdr, rfl, hH⟩ := h
    exact ⟨_, rfl, rfl, by simp [hfill.rep.hu], hH⟩

/-- `decode` of the raw DEFLATE stream `compress` writes returns the input,
with nothing after it and no header. -/
theorem round_trip_raw (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Raw (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Raw (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hDs, hD⟩, hm⟩ := compress_raw_ok input x hin hx k hk strategy w F (by omega)
  exact round_trip_of e hm hfill hDs hx .Raw _ hD (TranslatedInflateRaw.raw_none D) mx hxm hmx hF _
    (TranslatedInflateRaw.raw_first out D hfill.rep mx F 0 (by have := hfill.rep.h30; omega))

/-- `decode` of the zlib stream `compress` writes returns the input, with
nothing after it and no header. -/
theorem round_trip_zlib (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Zlib (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Zlib (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hDs, hD⟩, hm⟩ := compress_zlib_ok input x hin hx k hk strategy w F (by omega)
  exact round_trip_of e (.inr hm) hfill hDs hx .Zlib _ hD
    (fun h0 r hz => by have := zlibAt_bounds D r.1 r.2 hz; omega) mx hxm hmx hF _
    (zlib_first out D hfill.rep mx F 0 (by have := hfill.rep.h30; omega))

/-- `decode` of the gzip member `compress` writes returns the input, with
nothing after it, and a header whose fields are those `w` holds. -/
theorem round_trip_gzip (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 26) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (os : Nat) (e n c : ByteArray)
    (hos : w.os = Int32.ofNat os) (hos8 : os < 256) (he : HoldsBytes w.extra.repr w.extra.used e)
    (hn : HoldsBytes w.name.repr w.name.used n) (hc : HoldsBytes w.comment.repr w.comment.used c)
    (he16 : e.size < 65536) (hn0 : ∀ k < n.size, n[k]! ≠ 0) (hc0 : ∀ k < c.size, c[k]! ≠ 0)
    (hsz : e.size + n.size + c.size < 2 ^ 26)
    (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Gzip (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Gzip (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧
      ReadsBack x (fun h => ∃ w', h = .Some w' ∧ HeaderAgrees w' (specOf w os e n c)) r := by
  obtain ⟨out, m1, ec, ⟨D, hfill, hDs, hD, hgz⟩, hm⟩ :=
    compress_gzip_ok input x hin hx k hk strategy F (by omega) w os e n c hos hos8 he hn hc he16 hn0 hc0 hsz
  obtain ⟨r, m2, er, d, rfl, hout, hrest, w', hw', hall⟩ := round_trip_of ec (.inr hm) hfill (by omega) hx .Gzip _ hD
    (gzip_none D) mx hxm hmx hF _ (gzip_first out D hfill.rep mx F 0 _ (Nat.le_refl _) (by omega) (by omega))
  exact ⟨_, m2, er, d, rfl, hout, hrest, w', hw', hall _ _ hgz⟩

/-- info: 'TranslatedRoundTrip.decode_left' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_left

/-- info: 'TranslatedRoundTrip.round_trip_raw' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms round_trip_raw

/-- info: 'TranslatedRoundTrip.round_trip_zlib' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms round_trip_zlib

/-- info: 'TranslatedRoundTrip.round_trip_gzip' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms round_trip_gzip

end TranslatedRoundTrip
