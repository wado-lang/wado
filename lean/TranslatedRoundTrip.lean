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
    (fmt : «core:zlib/Format») (M : Except Error (ByteArray × Nat)) (res : ByteArray) (hM : M = .ok (res, D.size))
    (hres : res.size < 2 ^ 23) (hnone : D.size = 0 → ∀ r, M ≠ .ok r) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hF : 2 ^ 34 < F) (Q : TranslatedInflateCodes.Output → Prop) {Hd : HdrOpt → Prop}
    (hreach : FirstReaches out D fmt M mx F 0 (peakOf M D) Q Hd) :
    ∃ r mem', «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out fmt (Int32.ofNat mx) mem F =
      .ok (r, mem') ∧ Decodes out D mx Hd (.ok (res, .empty)) r := by
  have h30 := hr.h30
  have hpos : 0 < D.size := Nat.pos_of_ne_zero (fun h0 => hnone h0 _ hM)
  subst hM
  have hS : (.ok (res, .empty) : Except Error (ByteArray × ByteArray)) = .ok (res, D.extract D.size D.size) := by
    have := Zlib.ContainerWrite.extract_rest D .empty
    rw [ByteArray.append_empty, ByteArray.size_empty, Nat.add_zero] at this
    rw [this]
  have hL : ∀ r, (.ok (res, D.size) : Except Error (ByteArray × Nat)) = .ok r →
      r.1.size ≤ peakOf (.ok (res, D.size)) D := fun r hz => by cases hz; exact Nat.le_refl _
  have hF' : 2 ^ 30 + D.size * 8 < F := by omega
  rcases hm with rfl | ⟨bs, bins, fr, h, hfr⟩
  · obtain ⟨-, fr1, hfr1, hst⟩ := fresh_started out D hr mx F hmx (by omega)
    have hmem : D.size + 0 + 8 * min mx (peakOf (.ok (res, D.size)) D) + 2 ^ 16 < 2 ^ 32 := by
      show D.size + 0 + 8 * min mx res.size + 2 ^ 16 < 2 ^ 32; omega
    have hroom := fresh_room (fr := fr1) hfr1 hmem
    rw [Nat.add_zero] at hroom
    exact decode_started out D hr fmt _ _ mx F _ hmx hF' hS hL hnone (fun h0 => absurd h0 (by omega)) Q hreach
      default fr1 hst hroom
  · exact decode_from mem mem F (fun _ _ _ _ => rfl) h out D hr hpos fmt _ _ mx (peakOf (.ok (res, D.size)) D) hmx
      (by show fr + D.size + 8 * min mx res.size + 2 ^ 16 < 2 ^ 32; omega) hF' hS hL
      Q hreach

theorem reads_back_of {out : Bytes} {D : ByteArray} (hr : Rep out D) {x : List UInt8} {mx : Nat}
    (hxm : x.length ≤ mx) {Hd : HdrOpt → Prop} {r : DecRes}
    (h : Decodes out D mx Hd (.ok (Zlib.BlockWrite.bytesOf x, .empty)) r) : ReadsBack x Hd r := by
  simp only [Decodes, Zlib.BlockWrite.bytesOf_size, hxm, ↓reduceIte] at h
  obtain ⟨hdr, rfl, hH⟩ := h
  exact ⟨_, rfl, rfl, by simp [hr.hu], hH⟩

/-- Run after `init`, `compress` and then `decode` on its output return
`f out` from what `compress` returned to `decode`. -/
theorem run_both {α : Type} (c : M Bytes) (f : Bytes → M α) (F : Nat) (hF : 256 < F) (out : Bytes) (m1 : Mem)
    (e : (init *> c) default F = .ok (out, m1)) (r : α) (m2 : Mem) (ed : f out m1 F = .ok (r, m2)) :
    (init *> (c >>= f)) default F = .ok (r, m2) := by
  rw [after_init _ F hF] at e ⊢
  rw [bind_ok _ _ _ _ _ _ e]
  exact ed

/-- `decode` of the raw DEFLATE stream `compress` writes returns the input,
with nothing after it and no header. -/
theorem round_trip_raw (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 22) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Raw (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Raw (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm⟩ := compress_raw_ok input x hin hx k hk strategy w F (by omega)
  obtain ⟨r, m2, ed, hdec⟩ := decode_left m1 hm out D hfill.rep .Raw (rawAt D 0) _ hD
    (by rw [Zlib.BlockWrite.bytesOf_size]; omega) (TranslatedInflateRaw.raw_none D) mx F hmx hF _
    (TranslatedInflateRaw.raw_first out D hfill.rep mx F 0 (by have := hfill.rep.h30; omega))
  exact ⟨r, m2, run_both _ _ F (by omega) out m1 e r m2 ed, reads_back_of hfill.rep hxm hdec⟩

/-- `decode` of the zlib stream `compress` writes returns the input, with
nothing after it and no header. -/
theorem round_trip_zlib (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 22) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
    (w : «core:zlib/GzipHeader») (mx : Nat) (hxm : x.length ≤ mx) (hmx : mx < 2 ^ 31) (F : Nat) (hF : 2 ^ 34 < F) :
    ∃ r mem', (init *> («core:zlib/compress» input .Zlib (Int32.ofNat k) strategy w >>= fun out =>
        «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» out .Zlib (Int32.ofNat mx))) default F =
      .ok (r, mem') ∧ ReadsBack x (· = .None) r := by
  obtain ⟨out, m1, e, ⟨D, hfill, hD⟩, hm⟩ := compress_zlib_ok input x hin hx k hk strategy w F (by omega)
  obtain ⟨r, m2, ed, hdec⟩ := decode_left m1 (.inr hm) out D hfill.rep .Zlib (zlibAt D 0) _ hD
    (by rw [Zlib.BlockWrite.bytesOf_size]; omega)
    (fun h0 r hz => by have := zlibAt_bounds D r.1 r.2 hz; omega) mx F hmx hF _
    (zlib_first out D hfill.rep mx F 0 (by have := hfill.rep.h30; omega))
  exact ⟨r, m2, run_both _ _ F (by omega) out m1 e r m2 ed, reads_back_of hfill.rep hxm hdec⟩

/-- `decode` of the gzip member `compress` writes returns the input, with
nothing after it, and a header whose fields are those `w` holds. -/
theorem round_trip_gzip (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : Rep input (Zlib.BlockWrite.bytesOf x)) (hx : x.length < 2 ^ 22) (k : Nat) (hk : k ≤ 9) (strategy : Int32)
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
  obtain ⟨r, m2, ed, hdec⟩ := decode_left m1 (.inr hm) out D hfill.rep .Gzip (gzipAt D 0) _ hD
    (by rw [Zlib.BlockWrite.bytesOf_size]; omega) (gzip_none D) mx F hmx hF _
    (gzip_first out D hfill.rep mx F 0 _ (Nat.le_refl _) (by omega) (by omega))
  obtain ⟨d, rfl, hout, hrest, w', hw', hall⟩ := reads_back_of hfill.rep hxm hdec
  exact ⟨_, m2, run_both _ _ F (by omega) out m1 ec _ m2 ed, d, rfl, hout, hrest, w', hw', hall _ _ hgz⟩

/-- info: 'TranslatedRoundTrip.decode_left' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_left

/-- info: 'TranslatedRoundTrip.round_trip_raw' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms round_trip_raw

/-- info: 'TranslatedRoundTrip.round_trip_zlib' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms round_trip_zlib

/-- info: 'TranslatedRoundTrip.round_trip_gzip' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms round_trip_gzip

end TranslatedRoundTrip
