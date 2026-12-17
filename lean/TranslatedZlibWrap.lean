import TranslatedGzipWrite
import Zlib.ContainerWrite

/-!
# `zlib_wrap` puts the zlib header and a big-endian checksum around its input
-/

open Wado Translated Zlib TranslatedInflateZlib TranslatedStep TranslatedGzip TranslatedGzipWrite
open Zlib.ContainerWrite (be32 ZlibHeaderOk)

namespace TranslatedZlibWrap

/-- `push_be`'s loop, writing the `w` low bytes of `x`, most significant first,
into the room `reserve` made. -/
theorem be_loop (F w : Nat) (hw : w ≤ 4) (hF : w < F) (x : UInt64) (l : Bytes) (d : ByteArray) (h : Filled l d)
    (hr : d.size + w ≤ l.repr.size) :
    Yields F (Wado.loop (l, Int32.ofNat 0) fun s =>
      if (!decide (s.snd < Int32.ofNat w)) = true then pure (Step.done 0 (s.fst, s.snd))
      else do
        let r ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>::push_within_capacity$unchecked» s.fst
          (Wado.cast (x >>> Wado.cast ((Int32.ofNat w - Int32.ofNat 1 - s.snd) * Int32.ofNat 8)))
        pure (Step.next (r.snd, s.snd + Int32.ofNat 1)))
      (0, (pushes l d.size (fun i => leByte x.toNat (w - 1 - i)) w, Int32.ofNat w)) := by
  have hc := h.cap
  refine loop_yields _ _ (fun i => (pushes l d.size (fun i => leByte x.toNat (w - 1 - i)) i, Int32.ofNat i))
    w F rfl hF ?_ ?_
  · intro i hi
    obtain ⟨⟨⟨⟨hu, hsz, -⟩, -⟩, -⟩, hrs⟩ := pushes_holds l d (fun i => leByte x.toNat (w - 1 - i)) h i (by omega)
    simp only [ByteArray.size_append, byteRun_size] at hu hsz
    wado_step [push_within_ok _ _ _ hu (by omega), hi, le_byte x (w - 1 - i) (by omega)]
    exact Yields.pure_of_eq rfl
  · wado_step
    exact Yields.pure_of_eq rfl

theorem byteRun_be32 (v : UInt32) : byteRun (fun i => leByte v.toNat (4 - 1 - i)) 4 = be32 v := by
  have := v.toNat_lt
  apply ByteArray.ext
  simp [byteRun, Zlib.ContainerWrite.be32, leByte, List.range_succ]

theorem push_be32_ok (F : Nat) (hF : 4 < F) (l : Bytes) (d : ByteArray) (v : UInt32) (h : Filled l d)
    (hs : d.size + 4 < 2 ^ 28) :
    ∃ l', Yields F («core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_be<u32>» l v) ((), l') ∧
      Filled l' (d ++ be32 v) := by
  obtain ⟨l1, e1, h1, hr1⟩ := reserve_ok l d 4 h (by omega)
  have hv : (Wado.cast v : UInt64).toNat = v.toNat := by
    have := v.toNat_lt
    simp [Wado.cast, WInt.toInt, WInt.ofInt, UInt64.ofInt]; omega
  refine ⟨pushes l1 d.size (fun i => leByte v.toNat (4 - 1 - i)) 4, ?_, ?_⟩
  · rw [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_be<u32>»]
    have hdiv : (WDiv.div (Int32.ofNat 32) (Int32.ofNat 8) : M Int32) = pure (Int32.ofNat 4) := rfl
    wado_step [«core:prelude/bytes.wado/u32^core:prelude/bytes.wado/ToBytes::to_bits_u64»,
      «core:prelude/bytes.wado/u32^core:prelude/bytes.wado/FromLeBytes::bits», e1, hdiv]
    have := be_loop F 4 (by omega) hF (Wado.cast v) l1 d h1 hr1
    rw [hv] at this
    exact Yields.bind this (Yields.pure F _ _)
  · rw [← byteRun_be32]
    exact (pushes_holds l1 d _ h1 4 hr1).1

/-- `zlib_wrap` past its FLG arithmetic: the header bytes, the stream, then
the checksum. -/
theorem wrap_tail (F : Nat) (hF : 4 < F) (deflated : Bytes) (D : ByteArray) (hD : Filled deflated D)
    (hs : D.size + 6 < 2 ^ 28) (checksum : UInt32) (X Y r : Int32) (flg : Nat)
    (hr : (WDiv.rem X (Int32.ofNat 31) : M Int32) = pure r)
    (hb : (Wado.cast (Y + (Int32.ofNat 31 - r)) : UInt8) = flg.toUInt8) :
    ∃ out, Yields F (do
        let l ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>::with_capacity» (Int32.ofNat (D.size + 6))
        let r ← WDiv.rem X (Int32.ofNat 31)
        let x ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>::push» l (UInt8.ofNat 120)
        let x ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>::push» x.snd
          (Wado.cast (Y + (Int32.ofNat 31 - r)))
        let x ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend» x.snd deflated
        let x ← «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_be<u32>» x.snd checksum
        pure x.snd) out ∧
      Filled out (⟨#[(120 : Nat).toUInt8, flg.toUInt8]⟩ ++ D ++ be32 checksum) := by
  obtain ⟨ew, hw⟩ := with_capacity_ok (D.size + 6) (by omega)
  obtain ⟨l1, e1, h1⟩ := push_ok _ _ (UInt8.ofNat 120) hw (by simp)
  obtain ⟨l2, e2, h2⟩ := push_ok _ _ flg.toUInt8 h1 (by simp [one_size])
  have hd := hD.rep
  obtain ⟨l3, e3, h3⟩ := extend_from_slice_ok l2 _ D deflated.repr 0 h2 (by simpa using hd.hsz)
    (fun k hk => by simpa using hd.hd k hk) (by omega)
    (by simp [ByteArray.size_append, one_size]; omega)
  obtain ⟨l4, y4, h4⟩ := push_be32_ok F hF l3 _ checksum h3 (by simp [ByteArray.size_append, one_size]; omega)
  refine ⟨l4, ?_, ?_⟩
  · rw [ew, hr]
    simp only [pure_bind, e1, hb, e2, extend_eq, hd.hu]
    simp only [Nat.zero_add] at e3
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, e3]
    simp only [pure_bind]
    exact Yields.bind y4 (Yields.pure F _ _)
  · have : ByteArray.empty ++ ⟨#[UInt8.ofNat 120]⟩ ++ ⟨#[flg.toUInt8]⟩ =
        (⟨#[(120 : Nat).toUInt8, flg.toUInt8]⟩ : ByteArray) := by
      apply ByteArray.ext; simp [ByteArray.data_append]
    rw [← this]
    exact h4

/-- The FLEVEL of RFC 1950 section 2.2 for a compression level: 0 for the
fastest levels, 1 for fast, 2 for the default level 6, 3 for the slowest. -/
def flevel (level : Int32) : Nat :=
  if level ≤ 1 then 0 else if level ≤ 5 then 1 else if level ≤ 6 then 2 else 3

theorem zlib_wrap_ok (F : Nat) (hF : 4 < F) (deflated : Bytes) (D : ByteArray) (hD : Filled deflated D)
    (hs : D.size + 6 < 2 ^ 28) (level : Int32) (checksum : UInt32) :
    ∃ flg, ZlibHeaderOk 120 flg ∧ flg / 64 = flevel level ∧
      ∃ out, Yields F («core:zlib/zlib_wrap» deflated level checksum) out ∧
        Filled out (⟨#[(120 : Nat).toUInt8, flg.toUInt8]⟩ ++ D ++ be32 checksum) := by
  rw [«core:zlib/zlib_wrap»]
  wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hD.rep.hu]
  have e : (if decide (level ≤ Int32.ofNat 1) = true then Int32.ofNat 0
      else if decide (level ≤ Int32.ofNat 5) = true then Int32.ofNat 1
      else if decide (level ≤ Int32.ofNat 6) = true then Int32.ofNat 2 else Int32.ofNat 3) =
      Int32.ofNat (flevel level) := by
    unfold flevel
    repeat' split
    all_goals first | rfl | simp_all
  have hk : flevel level ≤ 3 := by
    unfold flevel
    repeat' split
    all_goals omega
  rw [e]
  generalize flevel level = k at hk ⊢
  rcases (show k = 0 ∨ k = 1 ∨ k = 2 ∨ k = 3 by omega) with rfl | rfl | rfl | rfl
  · exact ⟨1, by unfold ZlibHeaderOk; decide, rfl,
      wrap_tail F hF deflated D hD hs checksum _ _ _ _ rfl (by decide)⟩
  · exact ⟨94, by unfold ZlibHeaderOk; decide, rfl,
      wrap_tail F hF deflated D hD hs checksum _ _ _ _ rfl (by decide)⟩
  · exact ⟨156, by unfold ZlibHeaderOk; decide, rfl,
      wrap_tail F hF deflated D hD hs checksum _ _ _ _ rfl (by decide)⟩
  · exact ⟨218, by unfold ZlibHeaderOk; decide, rfl,
      wrap_tail F hF deflated D hD hs checksum _ _ _ _ rfl (by decide)⟩

/-- info: 'TranslatedZlibWrap.push_be32_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms push_be32_ok

/-- info: 'TranslatedZlibWrap.zlib_wrap_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms zlib_wrap_ok

end TranslatedZlibWrap
