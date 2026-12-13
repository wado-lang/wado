import Zlib.Container

/-!
# Writing a gzip header (RFC 1952 section 2.3)

`headerBytes` writes the header `gzipHeader` reads, and `gzipHeader_headerBytes`
states that the reader reads it back, whatever follows it.
-/

namespace Zlib

/-- `v` in two bytes, least significant first, as RFC 1952 stores numbers. -/
def le16 (v : Nat) : ByteArray := ⟨#[(v % 256).toUInt8, (v / 256 % 256).toUInt8]⟩

/-- `v` in four bytes, least significant first. -/
def le32 (v : UInt32) : ByteArray := le16 (v.toNat % 65536) ++ le16 (v.toNat / 65536)

/-- FLG for the fields `h` holds. -/
def flagByte (h : GzipHeader) : Nat :=
  (if h.text then 1 else 0) + (if h.hcrc then 2 else 0) + (if h.extra.isSome then 4 else 0) +
    (if h.name.isSome then 8 else 0) + (if h.comment.isSome then 16 else 0)

/-- FEXTRA: XLEN, then its bytes. -/
def extraBytes : Option ByteArray → ByteArray
  | some e => le16 e.size ++ e
  | none => .empty

/-- FNAME or FCOMMENT: "terminated by a zero byte". -/
def termBytes : Option ByteArray → ByteArray
  | some s => s ++ ⟨#[0]⟩
  | none => .empty

/-- The header up to FHCRC's CRC16. XFL is 0: section 2.3.1.2 lets a compressor
"set all the other fields in the fixed-length part of the header to default
values (255 for OS, 0 for all others)". -/
def fieldsBytes (h : GzipHeader) : ByteArray :=
  ⟨#[31, 139, 8, (flagByte h).toUInt8]⟩ ++ le32 h.mtime ++ ⟨#[0, h.os.toUInt8]⟩ ++ extraBytes h.extra ++
    termBytes h.name ++ termBytes h.comment

/-- The header `h`. FHCRC's "CRC16 consists of the two least significant bytes
of the CRC32 for all bytes of the gzip header up to and not including the
CRC16". -/
def headerBytes (h : GzipHeader) : ByteArray :=
  if h.hcrc then fieldsBytes h ++ le16 ((crc32 (fieldsBytes h)).toNat % 65536) else fieldsBytes h

/-- A header `headerBytes` can write: OS in its byte, the extra field's length
in XLEN's 16 bits, and no zero byte in FNAME or FCOMMENT, which "is terminated
by a zero byte". -/
structure WellFormed (h : GzipHeader) : Prop where
  os : h.os < 256
  extra : ∀ e, h.extra = some e → e.size < 65536
  name : ∀ n, h.name = some n → ∀ k < n.size, n[k]! ≠ 0
  comment : ∀ c, h.comment = some c → ∀ k < c.size, c[k]! ≠ 0

/-! ## Reading bytes known to lie at an index -/

/-- `x` holds the bytes `b` from `i`. -/
def At (x : ByteArray) (i : Nat) (b : ByteArray) : Prop :=
  i + b.size ≤ x.size ∧ ∀ k < b.size, x[i + k]! = b[k]!

theorem at_self (d r : ByteArray) : At (d ++ r) 0 d := by
  refine ⟨by simp [ByteArray.size_append], fun k hk => ?_⟩
  rw [Nat.zero_add, getElem!_pos (d ++ r) k (by simp [ByteArray.size_append]; omega), getElem!_pos d k hk,
    ByteArray.getElem_append_left hk]

theorem At.left {x a b : ByteArray} {i : Nat} (h : At x i (a ++ b)) : At x i a := by
  obtain ⟨hs, hk⟩ := h
  rw [ByteArray.size_append] at hs hk
  refine ⟨by omega, fun k hk' => ?_⟩
  rw [hk k (by omega), getElem!_pos (a ++ b) k (by simp [ByteArray.size_append]; omega), getElem!_pos a k hk',
    ByteArray.getElem_append_left hk']

theorem At.right {x a b : ByteArray} {i : Nat} (h : At x i (a ++ b)) : At x (i + a.size) b := by
  obtain ⟨hs, hk⟩ := h
  rw [ByteArray.size_append] at hs hk
  refine ⟨by omega, fun k hk' => ?_⟩
  rw [Nat.add_assoc, hk (a.size + k) (by omega), getElem!_pos (a ++ b) _ (by simp [ByteArray.size_append]; omega),
    getElem!_pos b k hk', ByteArray.getElem_append_right (by omega)]
  simp only [Nat.add_sub_cancel_left]

theorem At.byte {x b : ByteArray} {i k : Nat} (h : At x i b) (hk : k < b.size) (w : String) :
    byteAt x (i + k) w = .ok b[k]!.toNat := by
  have hlt : i + k < x.size := by have := h.1; omega
  simp only [byteAt, hlt, ↓reduceDIte, ← h.2 k hk, getElem!_pos x (i + k) hlt]

theorem At.extract {x b : ByteArray} {i : Nat} (h : At x i b) : x.extract i (i + b.size) = b := by
  apply ByteArray.ext_getElem (by simp [ByteArray.size_extract]; have := h.1; omega)
  intro k hk hk'
  rw [ByteArray.getElem_extract, ← getElem!_pos x _ (by have := h.1; omega), h.2 k hk', getElem!_pos b k hk']

theorem le16_get (v : Nat) (hv : v < 65536) : (le16 v)[0]!.toNat + (le16 v)[1]!.toNat * 256 = v := by
  simp only [le16]
  have h0 : (⟨#[(v % 256).toUInt8, (v / 256 % 256).toUInt8]⟩ : ByteArray)[0]! = (v % 256).toUInt8 := rfl
  have h1 : (⟨#[(v % 256).toUInt8, (v / 256 % 256).toUInt8]⟩ : ByteArray)[1]! = (v / 256 % 256).toUInt8 := rfl
  rw [h0, h1]
  simp only [Nat.toUInt8_eq, UInt8.toNat_ofNat', Nat.reducePow, Nat.dvd_refl, Nat.mod_mod_of_dvd]
  omega

theorem le16_size (v : Nat) : (le16 v).size = 2 := rfl

theorem toNat_toUInt8 {v : Nat} (h : v < 256) : v.toUInt8.toNat = v := by
  simp only [Nat.toUInt8_eq, UInt8.toNat_ofNat', Nat.reducePow]
  omega

/-! ## Reading each field back -/

theorem flag_bits (a b c d e : Bool) :
    let f := (if a then 1 else 0) + (if b then 2 else 0) + (if c then 4 else 0) + (if d then 8 else 0) +
      (if e then 16 else 0)
    f < 32 ∧ (f &&& 0xE0 != 0) = false ∧ (f &&& 0x01 != 0) = a ∧ (f &&& 0x02 != 0) = b ∧
      (f &&& 0x04 != 0) = c ∧ (f &&& 0x08 != 0) = d ∧ (f &&& 0x10 != 0) = e := by
  cases a <;> cases b <;> cases c <;> cases d <;> cases e <;> decide

theorem gzipFlags_at {x : ByteArray} {f : Nat} (hf : f < 32) (h : At x 0 ⟨#[31, 139, 8, f.toUInt8]⟩)
    (hr : (f &&& 0xE0 != 0) = false) : gzipFlags x 0 = .ok f := by
  have b0 := h.byte (k := 0) (by simp [ByteArray.size]) "truncated header"
  have b1 := h.byte (k := 1) (by simp [ByteArray.size]) "truncated header"
  have b2 := h.byte (k := 2) (by simp [ByteArray.size]) "truncated header"
  have b3 := h.byte (k := 3) (by simp [ByteArray.size]) "truncated header"
  have e3 : (⟨#[31, 139, 8, f.toUInt8]⟩ : ByteArray)[3]!.toNat = f := toNat_toUInt8 (by omega)
  rw [e3] at b3
  simp only [Nat.zero_add] at b0 b1 b2 b3
  simp only [gzipFlags, b0, b1, b2, b3, hr, bind, Except.bind, pure, Except.pure]
  rfl

theorem le32At_at {x : ByteArray} {i : Nat} {v : UInt32} (h : At x i (le32 v)) : le32At x i = v := by
  have hl := h.left
  have hr := h.right
  rw [le16_size] at hr
  have g0 := hl.2 0 (by simp [le16_size])
  have g1 := hl.2 1 (by simp [le16_size])
  have g2 := hr.2 0 (by simp [le16_size])
  have g3 := hr.2 1 (by simp [le16_size])
  have lo := le16_get (v.toNat % 65536) (by omega)
  have hi := le16_get (v.toNat / 65536) (by have := v.toNat_lt; omega)
  simp only [Nat.add_zero] at g0 g2
  rw [Nat.add_assoc] at g3
  simp only [le32At, get!_eq, g0, g1, g2, g3]
  have := v.toNat_lt
  apply UInt32.toNat_inj.mp
  simp only [Nat.toUInt32_eq, UInt32.toNat_ofNat', Nat.reducePow]
  omega

theorem extraField_at {x : ByteArray} {i : Nat} {o : Option ByteArray}
    (ho : ∀ e, o = some e → e.size < 65536) (h : At x i (extraBytes o)) :
    extraField x o.isSome i = .ok (o, i + (extraBytes o).size) := by
  cases o with
  | none => simp [extraField, extraBytes, pure, Except.pure]
  | some e =>
    simp only [extraBytes] at h ⊢
    have hl := h.left
    have b0 := hl.byte (k := 0) (by simp [le16_size]) "extra field"
    have b1 := hl.byte (k := 1) (by simp [le16_size]) "extra field"
    have hx := h.right.extract
    rw [le16_size] at hx
    simp only [Nat.add_zero] at b0
    rw [Nat.add_assoc] at hx
    simp only [extraField, Option.isSome_some, ↓reduceIte, b0, b1, le16_get e.size (ho e rfl), bind,
      Except.bind, pure, Except.pure, ByteArray.size_append, le16_size, Nat.add_assoc, hx]

theorem zeroTerminated_at {x : ByteArray} {i : Nat} {o : Option ByteArray}
    (ho : ∀ s, o = some s → ∀ k < s.size, s[k]! ≠ 0) (h : At x i (termBytes o)) :
    zeroTerminated x o.isSome i = .ok (o, i + (termBytes o).size) := by
  cases o with
  | none => simp [zeroTerminated, termBytes, pure, Except.pure]
  | some s =>
    simp only [termBytes] at h ⊢
    have hone : (⟨#[0]⟩ : ByteArray).size = 1 := rfl
    have hs := h.left
    have hend := h.right.2 0 (by rw [hone]; decide)
    have hsz := h.1
    rw [ByteArray.size_append, hone] at hsz
    have hskip := (skip_eq x i (i + s.size) (by omega) (by omega) (fun t h1 h2 => by
      have e := hs.2 (t - i) (by omega)
      rw [show i + (t - i) = t by omega] at e
      rw [e]
      intro h0
      exact ho s rfl (t - i) (by omega) (UInt8.toNat_inj.mp h0))
      (fun _ => by rw [Nat.add_zero] at hend; rw [hend]; rfl)).1 (by omega)
    simp only [zeroTerminated, Option.isSome_some, ↓reduceIte, hskip, Nat.add_sub_cancel, hs.extract, bind,
      Except.bind, pure, Except.pure, ByteArray.size_append, hone]
    rw [Nat.add_assoc]

/-! ## The header -/

/-- The reader reads back every field of a well-formed header, and stops where
the header ends. -/
theorem gzipHeader_headerBytes (h : GzipHeader) (hw : WellFormed h) (rest : ByteArray) :
    gzipHeader (headerBytes h ++ rest) 0 = .ok (h, (headerBytes h).size) := by
  have hF : At (headerBytes h ++ rest) 0 (fieldsBytes h) := by
    unfold headerBytes
    split
    · exact (at_self _ rest).left
    · exact at_self _ rest
  generalize headerBytes h ++ rest = x at hF ⊢
  have hP4 : (⟨#[31, 139, 8, (flagByte h).toUInt8]⟩ : ByteArray).size = 4 := rfl
  have hL4 : (le32 h.mtime).size = 4 := by simp [le32, ByteArray.size_append, le16_size]
  have hQ2 : (⟨#[0, h.os.toUInt8]⟩ : ByteArray).size = 2 := rfl
  unfold fieldsBytes at hF
  have hC := hF.right
  have hN := hF.left.right
  have hE := hF.left.left.right
  have hQ := hF.left.left.left.right
  have hL := hF.left.left.left.left.right
  have hP := hF.left.left.left.left.left
  simp only [ByteArray.size_append, hP4, hL4, hQ2, Nat.zero_add] at hC hN hE hQ hL
  have fb := flag_bits h.text h.hcrc h.extra.isSome h.name.isSome h.comment.isSome
  simp only at fb
  obtain ⟨hlt, hres, f1, f2, f4, f8, f16⟩ := fb
  have os := hQ.2 1 (by rw [hQ2]; decide)
  simp only [gzipHeader, gzipFlags_at (f := flagByte h) hlt hP hres, bind, Except.bind]
  unfold flagByte
  rw [f4, extraField_at hw.extra hE]
  simp only
  rw [f8, zeroTerminated_at hw.name hN]
  simp only
  rw [f16, zeroTerminated_at hw.comment hC]
  have hos : (⟨#[0, h.os.toUInt8]⟩ : ByteArray)[1]!.toNat = h.os := toNat_toUInt8 hw.os
  simp only [pure, Except.pure, f1, f2, le32At_at hL, get!_eq, os, hos]
  refine congrArg Except.ok (Prod.ext rfl ?_)
  simp only [headerBytes, fieldsBytes]
  split <;> simp [ByteArray.size_append, hP4, hL4, hQ2, le16_size] <;> omega

/-- info: 'Zlib.gzipHeader_headerBytes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms gzipHeader_headerBytes

end Zlib
