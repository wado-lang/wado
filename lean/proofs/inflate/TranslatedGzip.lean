import TranslatedUtf8
import TranslatedInflateZlib

/-!
# gzip members, as `wado lean` translates them, are the spec's `gzipAt`
-/

open Wado Translated Zlib TranslatedInflateZlib TranslatedStep TranslatedUtf8 TranslatedLinear

namespace TranslatedGzip

theorem starts_eq {input : Bytes} {data : ByteArray} (hr : Rep input data) (i : Nat) (hi : i + 2 < 2 ^ 31) :
    «core:deflate/starts_gzip_member» (sliceOf input) (Int32.ofNat i) = pure (startsGzipMember data i) := by
  have := hr.hsz
  have := hr.h30
  by_cases h : i + 1 < data.size
  · wado_step [«core:deflate/starts_gzip_member», sliceOf, hr.hu, hr.hd, Nat.zero_add, startsGzipMember, h,
      Zlib.get!_eq]
  · wado_step [«core:deflate/starts_gzip_member», sliceOf, hr.hu, startsGzipMember, h]

/-! ## A zero-terminated header field -/

/-- Where `read_header_string` leaves the reader: where the spec's
`skipZeroTerminated` does, or at the end where the spec finds no zero byte. -/
def FieldEnd (data : ByteArray) (pos q : Nat) : Prop :=
  skipZeroTerminated data pos = .ok q ∨ q = data.size ∧ ∃ e, skipZeroTerminated data pos = .error e

/-- The bytes Wado copied out of `data` from `a`, up to `b` or the end. -/
theorem holds_extract {input : Bytes} {data : ByteArray} (hr : Rep input data) {a b : Nat}
    {repr : Array UInt8} {used : Int32} (hu : used = Int32.ofNat (min b data.size - a))
    (hsz : repr.size = min b data.size - a)
    (he : ∀ t < min b data.size - a, repr[t]! = input.repr[a + t]!) : HoldsBytes repr used (data.extract a b) := by
  have hs : (data.extract a b).size = min b data.size - a := by simp
  refine ⟨hs ▸ hu, by omega, fun k hk => ?_⟩
  rw [he k (by omega), extract_get! _ _ _ _ hk, hr.hd _ (by omega)]

theorem valid_of_extract {input : Bytes} {data : ByteArray} (hr : Rep input data) {a b : Nat} (hab : a ≤ b)
    (hb : b ≤ data.size) (hv : Utf8.ValidAll (data.extract a b)) : Utf8.Valid ⟨input.repr⟩ b a := by
  have hs : (data.extract a b).size = b - a := by simp; omega
  have := hr.hsz
  refine (Utf8.Valid.shift (s := a) (by omega) (fun x => ?_) hv).of_eq (Nat.zero_add a)
  simp only [Utf8.byte, hs, Utf8.mk_get!]
  by_cases hx : x < b - a
  · simp only [hx, show x + a < b by omega, ↓reduceIte]
    rw [extract_get! _ _ _ _ (by omega), ← hr.hd _ (by omega), Nat.add_comm]
  · simp only [hx, show ¬x + a < b by omega, ↓reduceIte]

/-- A string Wado read for the zero-terminated field at `p`: the field's bytes,
where the spec finds the zero byte and the bytes are UTF-8. -/
def FieldText (data : ByteArray) (p : Nat) (s : Str) : Prop :=
  ∀ j, skipZeroTerminated data p = .ok j →
    Utf8.ValidAll (data.extract p (j - 1)) → HoldsBytes s.repr s.used (data.extract p (j - 1))

/-- Where the field ends, and its text. -/
theorem read_field_ok (F : Nat) {input : Bytes} {data : ByteArray} (hr : Rep input data) (pos : Nat)
    (hpos : pos ≤ data.size) (hd : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) :
    Keeps F («core:deflate/read_header_string» (sl input.repr 0 data.size) (Int32.ofNat pos))
      fun res => ∃ q, res.2 = Int32.ofNat q ∧ FieldEnd data pos q ∧ FieldText data pos res.1 := by
  have := hr.hsz
  rw [«core:deflate/read_header_string»]
  wado_step [«core:deflate/read_header_string$loop_1».eq_unfold]
  refine Keeps.bind (Keeps.loop (fun m (e : Int32) => ∃ k, e = Int32.ofNat k ∧ pos ≤ k ∧ k ≤ data.size ∧
      (∀ t, pos ≤ t → t < k → data[t]!.toNat ≠ 0) ∧ m = data.size - k)
    (fun r => ∃ k, r.2 = Int32.ofNat k ∧ pos ≤ k ∧ k ≤ data.size ∧ (∀ t, pos ≤ t → t < k → data[t]!.toNat ≠ 0) ∧
      (k < data.size → data[k]!.toNat = 0)) ?_
    ⟨pos, rfl, Nat.le_refl _, hpos, fun t h1 h2 => absurd h2 (by omega), rfl⟩ (by omega)) ?_
  · rintro m _ ⟨k, rfl, h1, h2, hz, rfl⟩
    obtain h | h : k = data.size ∨ k < data.size := by omega
    · wado_step
      exact Keeps.pure ⟨k, rfl, h1, h2, hz, fun h' => absurd h' (by omega)⟩
    · wado_cases [hr.hd]
      · exact Keeps.pure ⟨k, rfl, h1, h2, hz, fun _ => by assumption⟩
      · exact Keeps.pure ⟨data.size - (k + 1), by omega, k + 1, rfl, by omega, by omega,
          fun t ht1 ht2 => if htk : t = k then htk ▸ by assumption else hz t ht1 (by omega), rfl⟩
  · rintro ⟨_, _⟩ ⟨k, rfl, h1, h2, hz, hend⟩
    wado_step
    obtain ⟨hok, herr⟩ := skip_eq data pos k h1 h2 hz hend
    refine Keeps.bind (P := fun s => Utf8.ValidAll (data.extract pos k) →
        s.used = Int32.ofNat (k - pos) ∧ s.repr.size = k - pos ∧ ∀ t < k - pos, s.repr[t]! = input.repr[pos + t]!) ?_
      fun s hs => ?_
    · by_cases hv : Utf8.ValidAll (data.extract pos k)
      · exact (from_utf8_lossy_valid F input.repr pos k (by omega) h1 (by omega) (by omega)
          (valid_of_extract hr h1 h2 hv)).mono fun s h _ => h
      · exact (from_utf8_lossy_ok F input.repr pos k (by omega) h1 (by omega) (by omega)).mono
          fun _ _ h => absurd h hv
    have hj : FieldText data pos s := by
      intro j hj hv
      obtain h | h : k < data.size ∨ k = data.size := by omega
      · obtain rfl : j = k + 1 := Except.ok.inj (hj.symm.trans (hok h))
        simp only [Nat.add_sub_cancel] at hv ⊢
        obtain ⟨hu, hsz, he⟩ := hs hv
        exact holds_extract hr (by rwa [Nat.min_eq_left h2]) (by rwa [Nat.min_eq_left h2])
          (by rwa [Nat.min_eq_left h2])
      · obtain ⟨e, he⟩ := herr h
        rw [he] at hj; cases hj
    obtain h | h : k < data.size ∨ k = data.size := by omega
    · wado_step
      exact Keeps.pure ⟨k + 1, rfl, .inl (hok h), hj⟩
    · subst h
      wado_step
      exact Keeps.pure ⟨_, rfl, .inr ⟨rfl, herr rfl⟩, hj⟩

theorem skip_le (data : ByteArray) : ∀ fuel i j, skipZeroTerminated.go data i fuel = .ok j → j ≤ data.size
  | 0, _, _, h => by cases h
  | fuel + 1, i, j, h => by
    rw [skipZeroTerminated.go] at h
    by_cases hi : i < data.size
    · simp only [byteAt, hi, dite_true, bind, Except.bind] at h
      split at h
      · obtain rfl := Except.ok.inj h; omega
      · exact skip_le data fuel (i + 1) j h
    · simp [byteAt, hi, bind, Except.bind] at h

theorem FieldEnd.le {data : ByteArray} {p q : Nat} (h : FieldEnd data p q) : q ≤ data.size := by
  rcases h with h | ⟨rfl, _⟩
  · exact skip_le data _ p q h
  · exact Nat.le_refl _

theorem i32_or_byte (a b : Nat) (ha : a < 2 ^ 8) :
    Int32.ofNat a ||| Int32.ofNat (b * 256) = Int32.ofNat (a + b * 256) :=
  i32_or_add a b 8 ha

/-! ## The spec's header end, piece by piece -/

def extraEnd (data : ByteArray) (flg i : Nat) : Except Error Nat :=
  if flg &&& 0x04 != 0 then do
    let xlen := (← byteAt data i "extra field") + (← byteAt data (i + 1) "extra field") * 256
    return i + 2 + xlen
  else pure i

def fieldEnd (data : ByteArray) (on : Bool) (i : Nat) : Except Error Nat :=
  if on then skipZeroTerminated data i else pure i

theorem header_eq (data : ByteArray) (start : Nat) : gzipHeaderEnd data start =
    gzipFlags data start >>= fun flg => extraEnd data flg (start + 10) >>= fieldEnd data (flg &&& 0x08 != 0) >>=
      fieldEnd data (flg &&& 0x10 != 0) >>= fun i => pure (if flg &&& 0x02 != 0 then i + 2 else i) := by
  have he (flg i : Nat) : extraEnd data flg i = extraField data (flg &&& 0x04 != 0) i >>= fun r => pure r.2 := by
    unfold extraEnd extraField
    split <;> simp only [bind_assoc, pure_bind]
  have hf (on : Bool) (i : Nat) : fieldEnd data on i = zeroTerminated data on i >>= fun r => pure r.2 := by
    unfold fieldEnd zeroTerminated
    split <;> simp only [bind_assoc, pure_bind, bind_pure]
  rw [gzipHeaderEnd_eq]
  unfold gzipHeader
  simp only [bind_assoc, pure_bind, he, hf]

/-- Where Wado's reader ends against the spec's: at the same place, or both
past the input, where the spec has failed or will. -/
def Tracks (data : ByteArray) (x : Except Error Nat) (p : Nat) : Prop :=
  x = .ok p ∨ data.size ≤ p ∧ ∀ i, x = .ok i → data.size ≤ i

theorem byteAt_ok (data : ByteArray) (k : Nat) (w : String) (h : k < data.size) :
    byteAt data k w = .ok data[k]!.toNat := by
  simp [byteAt, h]

theorem skip_past (data : ByteArray) (i : Nat) (h : data.size ≤ i) : ∃ e, skipZeroTerminated data i = .error e := by
  unfold skipZeroTerminated
  rw [show data.size - i + 1 = 0 + 1 by omega]
  exact ⟨.header "unterminated string", by simp [skipZeroTerminated.go, byteAt, Nat.not_lt.mpr h, bind, Except.bind]⟩

theorem bind_ok {x : Except Error Nat} {f : Nat → Except Error Nat} {i : Nat} (h : (x >>= f) = .ok i) :
    ∃ j, x = .ok j ∧ f j = .ok i := by
  cases x with
  | error e => cases h
  | ok j => exact ⟨j, rfl, h⟩

theorem bind_ok' {x : Except Error α} {f : α → Except Error β} {i : β} (h : (x >>= f) = .ok i) :
    ∃ j, x = .ok j ∧ f j = .ok i := by
  cases x with
  | error e => cases h
  | ok j => exact ⟨j, rfl, h⟩

theorem Tracks.field {data : ByteArray} {x : Except Error Nat} {p q : Nat} (on : Bool) (ht : Tracks data x p)
    (hq : if on then FieldEnd data p q else q = p) : Tracks data (x >>= fieldEnd data on) q := by
  cases on
  · simp only [Bool.false_eq_true, ↓reduceIte] at hq
    subst hq
    rcases ht with h | ⟨h1, h2⟩
    · exact .inl (by rw [h]; rfl)
    · refine .inr ⟨h1, fun i hi => ?_⟩
      obtain ⟨j, hj, hf⟩ := bind_ok hi
      obtain rfl : j = i := Except.ok.inj hf
      exact h2 j hj
  · simp only [↓reduceIte] at hq
    rcases ht with h | ⟨h1, h2⟩
    · rw [h]
      rcases hq with hq | ⟨rfl, e, he⟩
      · exact .inl hq
      · refine .inr ⟨Nat.le_refl _, fun i hi => ?_⟩
        change skipZeroTerminated data p = _ at hi
        rw [he] at hi; cases hi
    · obtain ⟨e, he⟩ := skip_past data p h1
      have hq : q = data.size := by
        rcases hq with hq | ⟨hq, _⟩
        · rw [he] at hq; cases hq
        · exact hq
      refine .inr ⟨by omega, fun i hi => ?_⟩
      obtain ⟨j, hj, hf⟩ := bind_ok hi
      obtain ⟨e', he'⟩ := skip_past data j (h2 j hj)
      change skipZeroTerminated data j = _ at hf
      rw [he'] at hf; cases hf

theorem header_tracks (data : ByteArray) (start flg p1 p2 p3 q : Nat) (hfix : gzipFlags data start = .ok flg)
    (h1 : Tracks data (extraEnd data flg (start + 10)) p1)
    (hq : q = if flg &&& 0x02 != 0 then p3 + 2 else p3)
    (h3 : if flg &&& 0x10 != 0 then FieldEnd data p2 p3 else p3 = p2)
    (h2 : if flg &&& 0x08 != 0 then FieldEnd data p1 p2 else p2 = p1) :
    Tracks data (gzipHeaderEnd data start) q := by
  subst hq
  rw [header_eq, hfix]
  have h := (h1.field _ h2).field _ h3
  change Tracks data ((extraEnd data flg (start + 10) >>= fieldEnd data (flg &&& 8 != 0) >>=
    fieldEnd data (flg &&& 16 != 0)) >>= fun i => pure (if (flg &&& 2 != 0) = true then i + 2 else i)) _
  generalize (extraEnd data flg (start + 10) >>= fieldEnd data (flg &&& 8 != 0) >>= fieldEnd data (flg &&& 16 != 0)) = x
    at h ⊢
  rcases h with h | ⟨h1, h2⟩
  · exact .inl (by rw [h]; rfl)
  · refine .inr ⟨by split <;> omega, fun i hi => ?_⟩
    obtain ⟨j, hj, hf⟩ := bind_ok hi
    have := h2 j hj
    obtain rfl := Except.ok.inj hf
    split <;> omega

theorem fixed_ok (data : ByteArray) (start : Nat) (h : start + 3 < data.size) (h0 : data[start]!.toNat = 31)
    (h1 : data[start + 1]!.toNat = 139) (h2 : data[start + 2]!.toNat = 8) (h3 : data[start + 3]!.toNat &&& 224 = 0) :
    gzipFlags data start = .ok data[start + 3]!.toNat := by
  simp [gzipFlags, byteAt_ok data _ _ (show start < data.size by omega), byteAt_ok data _ _ (show start + 1 < data.size by omega),
    byteAt_ok data _ _ (show start + 2 < data.size by omega), byteAt_ok data _ _ h, h0, h1, h2, h3, bind, Except.bind, pure,
    Except.pure]

theorem fixed_err (data : ByteArray) (start : Nat) (h : start + 3 < data.size)
    (hbad : ¬(data[start]!.toNat = 31 ∧ data[start + 1]!.toNat = 139 ∧ data[start + 2]!.toNat = 8 ∧
      data[start + 3]!.toNat &&& 224 = 0)) :
    ∀ i, gzipHeaderEnd data start = .ok i → data.size ≤ i := by
  intro i hi
  rw [header_eq] at hi
  obtain ⟨flg, hf, -⟩ := bind_ok' hi
  simp only [gzipFlags, byteAt_ok data _ _ (show start < data.size by omega),
    byteAt_ok data _ _ (show start + 1 < data.size by omega), byteAt_ok data _ _ (show start + 2 < data.size by omega),
    byteAt_ok data _ _ h, bind, Except.bind, pure, Except.pure, throw, throwThe, MonadExceptOf.throw] at hf
  repeat' split at hf
  all_goals first | (cases hf; done) | simp_all [bne_iff_ne]

theorem extra_none (data : ByteArray) (flg i : Nat) (h : flg &&& 4 = 0) : Tracks data (extraEnd data flg i) i :=
  .inl (by simp [extraEnd, h]; rfl)

theorem extra_some (data : ByteArray) (flg i : Nat) (h : ¬flg &&& 4 = 0) (hi : i + 2 ≤ data.size) :
    Tracks data (extraEnd data flg i) (min (i + 2 + (data[i]!.toNat + data[i + 1]!.toNat * 256)) data.size) := by
  have e : extraEnd data flg i = .ok (i + 2 + (data[i]!.toNat + data[i + 1]!.toNat * 256)) := by
    simp [extraEnd, h, byteAt_ok data _ _ (show i < data.size by omega), byteAt_ok data _ _ (show i + 1 < data.size by omega),
      bind, Except.bind, pure, Except.pure]
  rw [e]
  by_cases hm : i + 2 + (data[i]!.toNat + data[i + 1]!.toNat * 256) ≤ data.size
  · exact .inl (by rw [Nat.min_eq_left hm])
  · refine .inr ⟨by omega, fun j hj => ?_⟩
    obtain rfl := Except.ok.inj hj
    omega

theorem extra_short (data : ByteArray) (start : Nat) (h3 : start + 3 < data.size)
    (hfix : gzipFlags data start = .ok data[start + 3]!.toNat) (h : ¬data[start + 3]!.toNat &&& 4 = 0)
    (hi : data.size < start + 10 + 2) : ∀ i, gzipHeaderEnd data start = .ok i → data.size ≤ i := by
  intro i hi'
  rw [header_eq, hfix] at hi'
  obtain ⟨j, hj, -⟩ := bind_ok' (show ((extraEnd data _ (start + 10) >>= _) >>= _) >>= _ = _ from hi')
  obtain ⟨k, hk, -⟩ := bind_ok' hj
  obtain ⟨l, hl, -⟩ := bind_ok' hk
  have he : extraEnd data data[start + 3]!.toNat (start + 10) = .error (.header "extra field") := by
    by_cases h10 : start + 10 < data.size
    · simp [extraEnd, h, byteAt, h10, show ¬start + 10 + 1 < data.size by omega, bind, Except.bind]
    · simp [extraEnd, h, byteAt, h10, bind, Except.bind]
  rw [he] at hl
  cases hl

/-! ## The fixed header -/

theorem div_32_8 : Wado.WDiv.div (32 : Int32) (8 : Int32) = (pure 4 : M Int32) := rfl

theorem zero_sub_one : Int32.ofNat 0 - Int32.ofNat 1 = -Int32.ofNat 1 := by decide

/-- The bytes `k + m` to `k + 3` of `data`, least significant first: what
`le_bits` holds once it has read them. -/
def leTail (data : ByteArray) (k m : Nat) : Nat :=
  if 4 ≤ m then 0 else data[k + m]!.toNat + 256 * leTail data k (m + 1)
termination_by 4 - m

theorem leTail_lt (data : ByteArray) (k : Nat) : ∀ m, m ≤ 4 → leTail data k m < 2 ^ (8 * (4 - m))
  | m, hm => by
    rw [leTail]
    split
    · exact Nat.two_pow_pos _
    · have := leTail_lt data k (m + 1) (by omega)
      have := (data[k + m]!).toNat_lt
      rw [show 8 * (4 - m) = 8 * (4 - (m + 1)) + 8 by omega, Nat.pow_add]
      omega
termination_by m => 4 - m

/-- MTIME. -/
theorem from_le_at_ok (F : Nat) {input : Bytes} {data : ByteArray} (hr : Rep input data) (k : Nat)
    (hk : k + 4 ≤ data.size) (hF : 4 < F) :
    Keeps F («core:prelude/bytes.wado/u32^core:prelude/bytes.wado/FromLeBytes::from_le_at» (sliceOf input)
      (Int32.ofNat k)) fun v => v = le32At data k := by
  have := hr.h30
  have := hr.hsz
  rw [«core:prelude/bytes.wado/u32^core:prelude/bytes.wado/FromLeBytes::from_le_at», div_32_8]
  wado_step [«core:prelude/bytes.wado/le_bits», «core:prelude/bytes.wado/le_bits$unchecked»,
    «core:prelude/bytes.wado/le_bits$unchecked$loop_1».eq_unfold, TranslatedInflateZlib.sliceOf_len hr, Nat.reduceSub]
  refine Keeps.bind (Keeps.loop (fun m (s : UInt64 × Int32) =>
      m ≤ 4 ∧ s.2 = Int32.ofNat m - Int32.ofNat 1 ∧ s.1 = UInt64.ofNat (leTail data k m))
    (fun e => e.2.1 = UInt64.ofNat (leTail data k 0)) ?_ (n := 4) ⟨Nat.le_refl _, by decide, by simp [leTail]⟩ hF) ?_
  · rintro m ⟨bits, _⟩ ⟨hm, rfl, rfl⟩
    obtain rfl | ⟨j, rfl⟩ : m = 0 ∨ ∃ j, m = j + 1 := by cases m <;> simp
    · wado_step [zero_sub_one]
      exact Keeps.pure rfl
    · wado_step [sliceOf, hr.hu, TranslatedStep.slice_at_unchecked, Nat.add_sub_cancel]
      have hb := (data[k + j]!).toNat_lt
      have ht := leTail_lt data k (j + 1) hm
      have hp : 2 ^ (8 * (4 - (j + 1))) * 2 ^ 8 ≤ 2 ^ 32 := by
        rw [← Nat.pow_add]; exact Nat.pow_le_pow_right (by decide) (by omega)
      rw [cast_u8_u64, hr.hd _ (by omega), UInt64.or_comm,
        u64_or_shl _ _ 8 hb (by decide) (by have := Nat.mul_le_mul_right (2 ^ 8) (Nat.le_of_lt ht); omega)]
      refine Keeps.pure ⟨j, by omega, by omega, rfl, ?_⟩
      congr 1
      conv => rhs; rw [leTail]
      simp only [show ¬4 ≤ j by omega, ↓reduceIte, Nat.reducePow]
      congr 1
      omega
  · rintro ⟨_, bits, _⟩ hb
    simp only at hb
    subst hb
    rw [cast_u64_u32]
    refine Keeps.pure ?_
    have e : leTail data k 0 = data[k]!.toNat + data[k + 1]!.toNat * 256 + data[k + 2]!.toNat * 65536 +
        data[k + 3]!.toNat * 16777216 := by
      rw [leTail, leTail, leTail, leTail, leTail]
      simp
      omega
    simp only [le32At, Zlib.get!_eq, e]

/-- FEXTRA's bytes. -/
theorem to_list_ok (F : Nat) (r : Array UInt8) (a b : Nat) (hab : a ≤ b) (hb : b ≤ r.size) (h31 : b < 2 ^ 31) :
    Keeps F («core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::to_list» (sl r a b))
      fun l => l.used = Int32.ofNat (b - a) ∧ l.repr.size = b - a ∧ ∀ t < b - a, l.repr[t]! = r[a + t]! := by
  wado_cases [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::to_list»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::to_array»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::internal_from_raw»]
  · exact Keeps.pure ⟨rfl, by simp [copied_size], fun t ht => copied_fresh_get _ _ _ _ ht (by omega)⟩
  · exact Keeps.pure ⟨rfl, by simp, fun _ h => h.elim⟩

/-! ## The header's fields -/

/-- What Wado reads for FEXTRA at `i`, `on` or off, and where it leaves the
reader: as far as XLEN says or to the end, where the spec reads XLEN bytes. -/
def ExtraReads (data : ByteArray) (on : Bool) (i : Nat) (l : «core:prelude/list.wado/List<u8>») (p : Nat) : Prop :=
  if on then
    let xlen := data[i]!.toNat + data[i + 1]!.toNat * 256
    i + 2 ≤ data.size ∧ p = min (i + 2 + xlen) data.size ∧ HoldsBytes l.repr l.used (data.extract (i + 2) (i + 2 + xlen))
  else l.used = 0 ∧ p = i

/-- What Wado reads for FNAME or FCOMMENT at `p`, `on` or off, and where it
leaves the reader. -/
def FieldReads (data : ByteArray) (on : Bool) (p : Nat) (s : Str) (q : Nat) : Prop :=
  if on then FieldEnd data p q ∧ FieldText data p s else s.used = 0 ∧ q = p

/-- A field Wado reads as text, against the spec's bytes: the same bytes
where they are UTF-8, and nothing where the field is absent. -/
def TextAgrees (s : Str) : Option ByteArray → Prop
  | none => s.used = 0
  | some n => Utf8.ValidAll n → HoldsBytes s.repr s.used n

/-- Wado's header against the spec's, field by field. -/
def HeaderAgrees (w : «core:deflate/GzipHeader») (h : GzipHeader) : Prop :=
  w.text = h.text ∧ w.hcrc = h.hcrc ∧ w.time = h.mtime ∧ w.os = Int32.ofNat h.os ∧ HoldsBytes w.extra.repr w.extra.used (h.extra.getD .empty) ∧
    TextAgrees w.name h.name ∧ TextAgrees w.comment h.comment

theorem skip_lt {data : ByteArray} {i j : Nat} (h : skipZeroTerminated data i = .ok j) : i < data.size := by
  refine Nat.lt_of_not_le fun hle => ?_
  obtain ⟨e, he⟩ := skip_past data i hle
  rw [he] at h; cases h

theorem extra_agree {data : ByteArray} {on : Bool} {i p : Nat} {l : «core:prelude/list.wado/List<u8>»}
    {ex : Option ByteArray × Nat} (he : extraField data on i = .ok ex) (hx : ExtraReads data on i l p) :
    HoldsBytes l.repr l.used (ex.1.getD .empty) ∧ (ex.2 < data.size → p = ex.2) := by
  cases on
  · simp only [ExtraReads, Bool.false_eq_true, ↓reduceIte] at hx
    simp only [extraField, Bool.false_eq_true, ↓reduceIte] at he
    obtain rfl := (Except.ok.inj he).symm
    exact ⟨⟨hx.1, by simp, fun k hk => by simp at hk⟩, fun _ => hx.2⟩
  · simp only [ExtraReads, ↓reduceIte] at hx
    obtain ⟨hi, rfl, hh⟩ := hx
    simp only [extraField, ↓reduceIte, byteAt_ok data i _ (by omega), byteAt_ok data (i + 1) _ (by omega)] at he
    obtain rfl := (Except.ok.inj he).symm
    exact ⟨hh, fun h => by omega⟩

/-- Where the reader starts at the spec's field, wherever the spec's field
lies in the input, Wado reads the field the spec does and ends where it does. -/
theorem field_agree {data : ByteArray} {on : Bool} {i p q : Nat} {s : Str} {nm : Option ByteArray × Nat}
    (hz : zeroTerminated data on i = .ok nm) (hp : i < data.size → p = i) (hf : FieldReads data on p s q) :
    TextAgrees s nm.1 ∧ (nm.2 < data.size → q = nm.2) := by
  cases on
  · simp only [FieldReads, Bool.false_eq_true, ↓reduceIte] at hf
    simp only [zeroTerminated, Bool.false_eq_true, ↓reduceIte] at hz
    obtain rfl := (Except.ok.inj hz).symm
    exact ⟨hf.1, fun h => hf.2.trans (hp h)⟩
  · simp only [FieldReads, ↓reduceIte] at hf
    simp only [zeroTerminated, ↓reduceIte] at hz
    obtain ⟨j, hj, hz⟩ := bind_ok' hz
    obtain rfl := (Except.ok.inj hz).symm
    obtain rfl := hp (skip_lt hj)
    obtain ⟨hfe, hn⟩ := hf
    refine ⟨hn j hj, fun _ => ?_⟩
    rcases hfe with hq | ⟨_, e, he⟩
    · exact Except.ok.inj (hq.symm.trans hj)
    · rw [he] at hj; cases hj

theorem header_agrees (data : ByteArray) (start flg p1 p2 p3 : Nat) (w : «core:deflate/GzipHeader»)
    (hfix : gzipFlags data start = .ok flg) (htext : w.text = (flg &&& 1 != 0)) (hhcrc : w.hcrc = (flg &&& 2 != 0))
    (htime : w.time = le32At data (start + 4)) (hos : w.os = Int32.ofNat data[start + 9]!.toNat)
    (hx : ExtraReads data (flg &&& 4 != 0) (start + 10) w.extra p1)
    (hn : FieldReads data (flg &&& 8 != 0) p1 w.name p2) (hc : FieldReads data (flg &&& 16 != 0) p2 w.comment p3) :
    ∀ h q, gzipHeader data start = .ok (h, q) → HeaderAgrees w h := by
  intro h q hh
  unfold gzipHeader at hh
  obtain ⟨_, hf, hh⟩ := bind_ok' hh
  obtain rfl := Except.ok.inj (hf.symm.trans hfix)
  obtain ⟨ex, hex, hh⟩ := bind_ok' hh
  obtain ⟨nm, hnm, hh⟩ := bind_ok' hh
  obtain ⟨cm, hcm, hh⟩ := bind_ok' hh
  obtain rfl := congrArg Prod.fst (Except.ok.inj hh)
  obtain ⟨hxe, hxp⟩ := extra_agree hex hx
  obtain ⟨hna, hnp⟩ := field_agree hnm hxp hn
  obtain ⟨hca, -⟩ := field_agree hcm hnp hc
  exact ⟨htext, hhcrc, htime, by simp only [hos, Zlib.get!_eq], hxe, hna, hca⟩

theorem not_decide_eq (x : Nat) : (!decide (x = 0)) = (x != 0) := by by_cases h : x = 0 <;> simp [h]

theorem bne_on {x : Nat} (h : ¬x = 0) : true = (x != 0) := by simp [h]

theorem bne_off {x : Nat} (h : x = 0) : false = (x != 0) := by simp [h]

theorem extra_on {input : Bytes} {data : ByteArray} (hr : Rep input data) {flg i : Nat} (h : ¬flg &&& 4 = 0)
    (hi : i + 2 ≤ data.size) {l : «core:prelude/list.wado/List<u8>»}
    (hl : l.used = Int32.ofNat (min (i + 2 + (data[i]!.toNat + data[i + 1]!.toNat * 256)) data.size - (i + 2)) ∧
      l.repr.size = min (i + 2 + (data[i]!.toNat + data[i + 1]!.toNat * 256)) data.size - (i + 2) ∧
      ∀ t < min (i + 2 + (data[i]!.toNat + data[i + 1]!.toNat * 256)) data.size - (i + 2),
        l.repr[t]! = input.repr[i + 2 + t]!) :
    ExtraReads data (flg &&& 4 != 0) i l (min (i + 2 + (data[i]!.toNat + data[i + 1]!.toNat * 256)) data.size) := by
  simp only [ExtraReads, ← bne_on h, ↓reduceIte]
  exact ⟨hi, trivial, holds_extract hr hl.1 hl.2.1 hl.2.2⟩

theorem extra_off {data : ByteArray} {flg i : Nat} (h : flg &&& 4 = 0) {l : «core:prelude/list.wado/List<u8>»}
    (hl : l.used = 0) : ExtraReads data (flg &&& 4 != 0) i l i := by
  simp only [ExtraReads, ← bne_off h, Bool.false_eq_true, ↓reduceIte]
  exact ⟨hl, trivial⟩

theorem field_on {data : ByteArray} {flg m p q : Nat} (h : ¬flg &&& m = 0) {s : Str} (hf : FieldEnd data p q)
    (hn : FieldText data p s) : FieldReads data (flg &&& m != 0) p s q := by
  simp only [FieldReads, ← bne_on h, ↓reduceIte]
  exact ⟨hf, hn⟩

theorem field_off {data : ByteArray} {flg m p : Nat} (h : flg &&& m = 0) {s : Str} (hs : s.used = 0) :
    FieldReads data (flg &&& m != 0) p s p := by
  simp only [FieldReads, ← bne_off h, Bool.false_eq_true, ↓reduceIte]
  exact ⟨hs, trivial⟩

abbrev HeaderResult := «core:prelude/option.wado/Result<[core:deflate/GzipHeader,i32],core:deflate/DeflateError>»

/-- What `gzip_parse_header` answers, against the spec: an end that tracks
`gzipHeaderEnd`, and the fields of `gzipHeader` wherever the spec reads a
header; or an error where the spec fails or ends past the input. -/
def HeaderRes (data : ByteArray) (start : Nat) : HeaderResult → Prop
  | .Ok (w, p) => (∃ q, p = Int32.ofNat q ∧ q ≤ data.size + 2 ∧ Tracks data (gzipHeaderEnd data start) q) ∧
    ∀ h q, gzipHeader data start = .ok (h, q) → HeaderAgrees w h
  | .Err _ => ∀ i, gzipHeaderEnd data start = .ok i → data.size ≤ i

set_option maxHeartbeats 4000000 in
theorem parse_header_ok (F : Nat) {input : Bytes} {data : ByteArray} (hr : Rep input data) (start : Nat)
    (hs : start ≤ data.size) (hd : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) :
    Keeps F («core:deflate/gzip_parse_header» (sliceOf input) (Int32.ofNat start)) (HeaderRes data start) := by
  have := hr.h30
  have := hr.hsz
  rw [«core:deflate/gzip_parse_header»]
  wado_cases [TranslatedInflateZlib.sliceOf_len hr, TranslatedInflateZlib.sliceOf_at hr, UInt8.toNat_and,
    «core:deflate/core:deflate/GzipHeader::new»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2503>>::from»,
    Builtin.array_len]
  all_goals first
    | exact Keeps.pure (fun i hi => by have := Zlib.Fuel.header_ge data start i hi; omega)
    | exact Keeps.pure (fixed_err data start (by omega) (by simp_all))
    | refine Keeps.bind (from_le_at_ok F hr (start + 4) (by omega) (by omega)) fun tm htm => ?_
  all_goals have b10 := (data[start + 10]!).toNat_lt
  all_goals have b11 := (data[start + 10 + 1]!).toNat_lt
  all_goals try wado_step [sliceOf, hr.hu, TranslatedInflateCopy.cast_u8_i32, i32_shl, i32_or_byte, Nat.reducePow]
  all_goals simp only [Bool.not_eq_eq_eq_not, Bool.not_true, decide_eq_false_iff_not, Decidable.not_not] at *
  -- Each step below is tried on every case; at reducible transparency a
  -- mismatch fails at once instead of unfolding the program to compare.
  all_goals try (with_reducible apply Keeps.pure
                 exact extra_short data start (by omega) (fixed_ok data start (by omega) ‹_› ‹_› ‹_› ‹_›) ‹_› (by omega))
  all_goals try with_reducible
    refine Keeps.bind (to_list_ok F input.repr _ _ (by omega) (by omega) (by omega)) fun ex hex => ?_
  all_goals try (with_reducible refine Keeps.bind (read_field_ok F hr _ (by omega) hd hF) fun r1 ⟨q1, hq1, hf1, hn1⟩ => ?_
                 have := hf1.le
                 simp only [hq1, i32_add])
  all_goals try (with_reducible refine Keeps.bind (read_field_ok F hr _ (by omega) hd hF) fun r2 ⟨q2, hq2, hf2, hn2⟩ => ?_
                 have := hf2.le
                 simp only [hq2, i32_add])
  all_goals
    apply Keeps.pure
    simp only [HeaderRes]
    refine ⟨⟨_, rfl, ?_, header_tracks data start _ ?_ ?_ ?_ _
      (fixed_ok data start (by omega) ‹_› ‹_› ‹_› ‹_›) ?_ ?_ ?_ ?_⟩, ?_⟩
    rotate_left 4
    · first | exact extra_none data _ _ ‹_› | exact extra_some data _ (start + 10) ‹_› (by omega)
    iterate 3
      split <;> rename_i hb <;> simp only [bne_iff_ne, ne_eq, Decidable.not_not] at hb <;>
        first | exact absurd hb ‹_› | exact absurd ‹_› hb | rfl | assumption
    · -- `apply` leaves the reader's positions as goals the field steps assign.
      apply header_agrees data start _ _ _ _ _ (fixed_ok data start (by omega) ‹_› ‹_› ‹_› ‹_›)
        (not_decide_eq _) _ htm rfl
      all_goals first
        | exact bne_on ‹_› | exact bne_off ‹_›
        | exact extra_on hr ‹_› (by omega) hex | exact extra_off ‹_› rfl
        | exact field_on ‹_› hf2 hn2 | exact field_on ‹_› hf1 hn1 | exact field_off ‹_› rfl
        | skip
    · omega

/-! ## The spec's member -/

theorem rawAt_past (data : ByteArray) (i w : Nat) (h : data.size ≤ i) : ∃ e, rawAt data i w = .error e := by
  obtain ⟨e, st, he⟩ := TranslatedInflateBlocks.blocks_short data w (i * 8) (data.size * 8) .empty (by omega)
  exact ⟨e, by simp only [rawAt, inflateAt, inflateRun, he, bind, Except.bind]⟩

/-- Where the spec's header ends at all, the member ends past the input. -/
theorem gzipAt_past (data : ByteArray) (start : Nat) (h : ∀ i, gzipHeaderEnd data start = .ok i → data.size ≤ i) (r) :
    gzipAt data start ≠ .ok r := by
  intro hg
  simp only [gzipAt, bind, Except.bind] at hg
  rcases hh : gzipHeaderEnd data start with e | i <;> rw [hh] at hg
  · cases hg
  · have := h i hh
    by_cases hgt : i > data.size
    · simp [hgt, throw, throwThe, MonadExceptOf.throw] at hg
    · obtain ⟨e, he⟩ := rawAt_past data i 32768 this
      simp only [hgt, ↓reduceIte, he] at hg
      cases hg

/-- The spec's member past a header that ends inside the input: the blocks
from there, then the trailer. -/
theorem gzipAt_run (data : ByteArray) (start p : Nat) (hh : gzipHeaderEnd data start = .ok p) (hp : p < data.size) :
    gzipAt data start = match inflateRun data p with
      | .ok () st => do
        if (← u32le data ((st.pos + 7) / 8)) != crc32 st.out then throw .checksumMismatch
        if (← u32le data ((st.pos + 7) / 8 + 4)) != st.out.size.toUInt32 then throw .sizeMismatch
        return (st.out, (st.pos + 7) / 8 + 8)
      | .error e _ => .error e := by
  simp only [gzipAt, hh, rawAt, inflateAt, bind, Except.bind, pure, Except.pure, show ¬p > data.size by omega,
    ↓reduceIte]
  rcases inflateRun data p with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> rfl

/-- What `gzipAt` returns is what its blocks decode. -/
theorem gzipAt_blocks (data : ByteArray) (start p : Nat) (hh : gzipHeaderEnd data start = .ok p) (hp : p < data.size)
    (r : ByteArray × Nat) (hz : gzipAt data start = .ok r) : ∃ st, inflateRun data p = .ok () st ∧ st.out = r.1 := by
  rw [gzipAt_run data start p hh hp] at hz
  rcases hR : inflateRun data p with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> rw [hR] at hz
  · simp only [bind, Except.bind] at hz
    repeat' split at hz
    all_goals first | (cases hz; done) | (cases hz; exact ⟨st, rfl, rfl⟩)
  · cases hz

/-- What decoding the gzip member at `start` writes before it ends or fails:
the blocks' output where its header ends inside the input. -/
def memberPeak (data : ByteArray) (start : Nat) : Nat :=
  match gzipHeaderEnd data start with
  | .ok p => if p < data.size then (inflateRun data p).state.out.size else 0
  | .error _ => 0

theorem memberPeak_run {data : ByteArray} {start p : Nat} (hh : gzipHeaderEnd data start = .ok p)
    (hp : p < data.size) : memberPeak data start = (inflateRun data p).state.out.size := by
  simp only [memberPeak, hh, hp, ↓reduceIte]

/-! ## The trailer -/

/-- The number RFC 1952 stores at `t`, least significant byte first. -/
abbrev u32lev (data : ByteArray) (t : Nat) : Nat := digits 8 (fun k => data[t + k]!.toNat) 4

theorem u32le_ok (data : ByteArray) (t : Nat) (h : t + 4 ≤ data.size) :
    u32le data t = .ok (UInt32.ofNat (u32lev data t)) := by
  simp only [u32le, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons, List.forIn_nil, Nat.zero_add, Nat.add_zero,
    show t < data.size by omega, show t + 1 < data.size by omega, show t + (1 + 1) < data.size by omega,
    show t + (1 + 1 + 1) < data.size by omega, dite_true]
  simp only [bind, Except.bind, pure, Except.pure, u32lev, digits_succ, Nat.reducePow, Nat.reduceMul, Nat.reduceAdd,
    Nat.add_zero, getElem!_pos data t (by omega), getElem!_pos data (t + 1) (by omega),
    getElem!_pos data (t + 2) (by omega), getElem!_pos data (t + 3) (by omega),
    show digits 8 (fun k => data[t + k]!.toNat) 0 = 0 from rfl, Nat.zero_add]

theorem u32le_short (data : ByteArray) (t : Nat) (h : data.size < t + 4) (v) : u32le data t ≠ .ok v := by
  have : ¬ t < data.size ∨ (t < data.size ∧ ¬ t + 1 < data.size) ∨ (t + 1 < data.size ∧ ¬ t + (1 + 1) < data.size) ∨
      (t + (1 + 1) < data.size ∧ ¬ t + (1 + 1 + 1) < data.size) := by omega
  simp only [u32le, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons]
  rcases this with h0 | ⟨h0, h1⟩ | ⟨h0, h1⟩ | ⟨h0, h1⟩
  · simp [h0, bind, Except.bind]
  · simp [h0, h1, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, show t + 1 < data.size by omega, bind, Except.bind, pure, Except.pure]

/-- A member the spec accepts ends within the input. -/
theorem gzipAt_end (data : ByteArray) (start : Nat) (r : ByteArray × Nat) (hz : gzipAt data start = .ok r) :
    r.2 ≤ data.size := by
  rcases hh : gzipHeaderEnd data start with e | p
  · simp [gzipAt, hh, bind, Except.bind] at hz
  by_cases hp : p < data.size
  · rw [gzipAt_run data start p hh hp] at hz
    rcases hR : inflateRun data p with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> rw [hR] at hz
    rotate_left
    · cases hz
    · simp only [bind, Except.bind] at hz
      repeat' split at hz
      all_goals first
        | (cases hz; done)
        | (cases hz
           by_cases ht : (st.pos + 7) / 8 + 4 + 4 ≤ data.size
           · exact ht
           · exact absurd ‹u32le data ((st.pos + 7) / 8 + 4) = _› (u32le_short data _ (by omega) _))
  · exact absurd hz (gzipAt_past data start (fun i hi => by rw [hh] at hi; cases hi; omega) r)

/-- A member the spec accepts writes what it returns and no more. -/
theorem gzipAt_peak (data : ByteArray) (start : Nat) (r : ByteArray × Nat) (hz : gzipAt data start = .ok r) :
    memberPeak data start = r.1.size := by
  rcases hh : gzipHeaderEnd data start with e | p
  · simp [gzipAt, hh, bind, Except.bind] at hz
  by_cases hp : p < data.size
  · obtain ⟨st, hst, heq⟩ := gzipAt_blocks data start p hh hp r hz
    rw [memberPeak_run hh hp, hst, ← heq]
    rfl
  · exact absurd hz (gzipAt_past data start (fun i hi => by rw [hh] at hi; cases hi; omega) r)

/-- A trailer word, read from the input's linear copy. -/
theorem load_at_yields (linear : Lin) (data : ByteArray) (Pi t F : Nat) (hlb : linear.block.ptr = Int32.ofNat Pi)
    (hll : linear.len = Int32.ofNat data.size) (h : t + 4 ≤ data.size) (hd : data.size < 2 ^ 31) :
    Yields F («core:linear/core:linear/LinearArray<u8>::load_at<u32>» linear (Int32.ofNat t))
      (UInt32.ofNat (u32lev data t)) (Holds Pi data 0 data.size) := by
  have e : «core:linear/core:linear/LinearArray<u8>::load_at<u32>» linear (Int32.ofNat t) =
      Builtin.load (Int32.ofNat Pi + Int32.ofNat t) := by
    wado_step [«core:linear/core:linear/LinearArray<u8>::load_at<u32>»,
      «core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u32>», «core:linear/core:linear/LinearArray<u8>::len»,
      Builtin.size_of, hll, hlb, show Bits.width UInt32 = 4 from rfl]
  rw [e]
  exact load_yields (α := UInt32) Pi t data 0 data.size F (Nat.zero_le _) h (by decide)

/-! ## The spec's members -/

/-- The most output `decompress.members` holds while it decodes a member,
reading from `i` with `fuel` and `acc` bytes of output ahead. -/
def gzRun (data : ByteArray) (acc i : Nat) : Nat → Nat
  | 0 => acc
  | f + 1 =>
    if startsGzipMember data i then
      match gzipAt data i with
      | .ok (more, next) => gzRun data (acc + more.size) next f
      | .error _ => acc + memberPeak data i
    else acc

theorem gzRun_ge (data : ByteArray) : ∀ f acc i, acc ≤ gzRun data acc i f
  | 0, _, _ => Nat.le_refl _
  | f + 1, acc, i => by
    simp only [gzRun]
    split
    · split
      · exact Nat.le_trans (Nat.le_add_right _ _) (gzRun_ge data f _ _)
      · exact Nat.le_add_right _ _
    · exact Nat.le_refl _

theorem gzRun_ok (data : ByteArray) (acc i f : Nat) {more : ByteArray} {next : Nat}
    (hs : startsGzipMember data i = true) (hg : gzipAt data i = .ok (more, next)) :
    gzRun data acc i (f + 1) = gzRun data (acc + more.size) next f := by
  simp only [gzRun, hs, ↓reduceIte, hg]

/-- A member ahead holds what came before it and what it decodes. -/
theorem gzRun_starts (data : ByteArray) (acc i f : Nat) (hs : startsGzipMember data i = true) :
    acc + memberPeak data i ≤ gzRun data acc i (f + 1) := by
  rcases hg : gzipAt data i with e | ⟨more, next⟩
  · simp only [gzRun, hs, ↓reduceIte, hg]
    exact Nat.le_refl _
  · rw [gzRun_ok data acc i f hs hg, gzipAt_peak data i _ hg]
    exact gzRun_ge data f _ _

/-- What `decompress.members` returns holds the output it started from, and
is as long as `gzRun` says. -/
theorem members_grow (data : ByteArray) : ∀ f (acc : ByteArray) i out n,
    Zlib.decompress.members data acc i f = .ok (out, n) → acc.size ≤ out.size ∧ gzRun data acc.size i f = out.size
  | 0, acc, i, out, n, h => by
    simp only [Zlib.decompress.members, Except.ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    exact ⟨Nat.le_refl _, rfl⟩
  | f + 1, acc, i, out, n, h => by
    rcases hs : startsGzipMember data i with _ | _
    · simp only [Zlib.decompress.members, hs, Bool.false_eq_true, ↓reduceIte, Except.ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      refine ⟨Nat.le_refl _, ?_⟩
      simp only [gzRun, hs, Bool.false_eq_true, ↓reduceIte]
    · simp only [Zlib.decompress.members, hs, ↓reduceIte] at h
      rcases hg : gzipAt data i with e | ⟨more, next⟩ <;> rw [hg] at h
      · cases h
      · simp only [bind, Except.bind] at h
        obtain ⟨h1, h2⟩ := members_grow data f _ next out n h
        rw [ByteArray.size_append] at h1 h2
        rw [gzRun_ok data _ i f hs hg]
        exact ⟨by omega, h2⟩

/-- The members `decompress .gzip` decodes, before its check for trailing data. -/
abbrev gzWhole (data : ByteArray) : Except Error (ByteArray × Nat) :=
  gzipAt data 0 >>= fun (out, t) => Zlib.decompress.members data out t data.size

/-- The most output there is while a member decodes. -/
def gzTail (data : ByteArray) : Nat :=
  match gzipAt data 0 with
  | .ok (out, t) => gzRun data out.size t data.size
  | .error _ => memberPeak data 0

theorem gzTail_peak (data : ByteArray) : memberPeak data 0 ≤ gzTail data := by
  rcases hg : gzipAt data 0 with e | ⟨out, t⟩
  · simp only [gzTail, hg, Nat.le_refl]
  · simp only [gzTail, hg, gzipAt_peak data 0 _ hg]
    exact gzRun_ge data _ _ _

theorem gzWhole_peak (data : ByteArray) (r : ByteArray × Nat) (hW : gzWhole data = .ok r) :
    r.1.size ≤ gzTail data := by
  rcases hg : gzipAt data 0 with e | ⟨out, t⟩ <;> simp only [gzWhole, hg, bind, Except.bind] at hW
  · cases hW
  · simp only [gzTail, hg]
    rw [(members_grow data _ out t r.1 r.2 hW).2]
    exact Nat.le_refl _

theorem decompress_gzip (data : ByteArray) :
    Zlib.decompress .gzip data = match gzWhole data with
      | .ok (out, t) => if t != data.size then .error .trailingData else .ok out
      | .error e => .error e := by
  simp only [Zlib.decompress, decodeAt, gzWhole, bind, Except.bind, show (Format.gzip == Format.gzip) = true from rfl,
    ↓reduceIte]
  rcases gzipAt data 0 with e | ⟨out, t⟩
  · rfl
  · dsimp only
    rcases Zlib.decompress.members data out t data.size with e | ⟨out', t'⟩
    · rfl
    · by_cases h : t' = data.size
      · simp [h, pure, Except.pure]
      · simp [h, throw, throwThe, MonadExceptOf.throw]

section Member

open TranslatedInflateBits TranslatedInflateCodes TranslatedAllocator TranslatedInflateReserve TranslatedInflateGrow
  TranslatedInflateBlocks TranslatedInflateCopy Zlib.Fuel TranslatedInflateFast

abbrev GRes := HeaderResult × Output

/-- What `gzip_member_at` returns for the gzip member at `start` in `data`,
decoded onto the output `o` that holds `pre`, `s` bytes: the spec's output past
`pre`, the index past the trailer, within `max`, the header's fields, and a
free block the next member's table block fits in. On an error the output's
moved flag is `o`'s. -/
def GPost (data : ByteArray) (start Pi mx base s : Nat) (pre : ByteArray) (E : List (Nat × Nat)) (o : Output) :
    GRes → Mem → Prop
  | (.Ok (w, k), o'), mem => ∃ out t bytes, gzipAt data start = .ok (out, t) ∧ k = Int32.ofNat t ∧
      s + out.size ≤ mx ∧ o' = outWith { o with start := o.len } bytes (s + out.size) ∧
      OutG base s pre [(Pi, data.size)] E (Holds Pi data 0 data.size) bytes out mem ∧
      (∀ h q, gzipHeader data start = .ok (h, q) → HeaderAgrees w h) ∧ Spare 5800 mem
  | (.Err e, o'), mem => (∀ r, gzipAt data start = .ok r → mx < s + r.1.size ∧ e = .OutputExceedsMax) ∧
      o'.«$moved» = o.«$moved» ∧
      ∃ out, OutG base s pre [(Pi, data.size)] E (Holds Pi data 0 data.size) o'.bytes out mem

/-- `gzip_member_at` decodes the gzip member at `start` as `gzipAt` does, onto
an output that holds `pre`, its table block taking `tab` bytes past `base`. -/
theorem gzip_member_reaches (inp : Bytes) (data : ByteArray) (hr : Rep inp data) (linear : Lin)
    (Pi mx base tab F start s : Nat) (pre : ByteArray) (o : Output)
    (hlb : linear.block.ptr = Int32.ofNat Pi) (hll : linear.len = Int32.ofNat data.size) (hs : start ≤ data.size)
    (hPi : Pi + data.size < 2 ^ 32) (hmx : mx + 273 < 2 ^ 31)
    (ho : o.len = Int32.ofNat s ∧ o.max = Int32.ofNat mx ∧ o.window = 32768) (hpre : pre.size = s) (hsmx : s ≤ mx)
    (hmem : base + wide 5800 + 8 * (min mx (s + memberPeak data start) + 273) + 1024 < 2 ^ 32)
    (hd : 4 * data.size + 8 < 2 ^ 30) (hF : 2 ^ 28 < F) (hFd : data.size * 8 + 2 ^ 16 < F) (hFo : max mx 256 < F) :
<<<<<<< HEAD
    Reaches F («core:deflate/gzip_member_at» (sliceOf inp) linear (Int32.ofNat start) o)
      (OutG base s pre [(Pi, data.size)] (Holds Pi data 0 data.size) o.bytes .empty)
      (GPost data start Pi mx (base + wide 5800) s pre o) := by
  intro mem hO
||||||| 3ff3fb7d3
    Reaches F («core:zlib/gzip_member_at» (sliceOf inp) linear (Int32.ofNat start) o)
      (OutG base s pre [(Pi, data.size)] (Holds Pi data 0 data.size) o.bytes .empty)
      (GPost data start Pi mx (base + wide 5800) s pre o) := by
  intro mem hO
=======
    Reaches F («core:zlib/gzip_member_at» (sliceOf inp) linear (Int32.ofNat start) o)
      (fun m => OutG base s pre [(Pi, data.size)] E (Holds Pi data 0 data.size) o.bytes .empty m ∧ TabRoom tab m)
      (GPost data start Pi mx (base + tab) s pre E o) := by
  intro mem ⟨hO, htab⟩
>>>>>>> origin/main
  have := hr.h30
  have hO' := OutG.mono (Nat.le_add_right base tab) hO
  obtain ⟨res, _, hrun, rfl, hres⟩ := parse_header_ok F hr start hs hd (by omega) mem mem rfl
  simp only [«core:deflate/gzip_member_at»]
  rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hrun]
  rcases res with ⟨h, p⟩ | e
  · obtain ⟨⟨q, rfl, hq2, ht⟩, hagree⟩ := hres
    wado_step [TranslatedInflateZlib.sliceOf_len hr]
    by_cases hq : data.size ≤ q
    · simp only [hq, decide_true, ↓reduceIte]
      refine ⟨_, _, rfl, fun r hz => absurd hz (gzipAt_past data start ?_ r), rfl, _, hO'⟩
      rcases ht with h1 | ⟨_, h2⟩
      · intro i hi; rw [h1] at hi; obtain rfl := Except.ok.inj hi; exact hq
      · exact h2
    have hspec : gzipHeaderEnd data start = .ok q := by
      rcases ht with h1 | ⟨h1, _⟩
      · exact h1
      · omega
    have hz := gzipAt_run data start q hspec (by omega)
    simp only [hq, decide_false, Bool.false_eq_true, ↓reduceIte]
    rw [i32_sub _ _ (by omega)]
    have oq : Outq { o with start := o.len } pre s mx 32768 :=
      ⟨ho.1, Nat.le_of_eq hpre, ho.2.1, ho.2.2, by decide, hmx⟩
    obtain ⟨P0, B0, cap0, hb0, -, -, -, -, hB04, -⟩ := id hO
    rw [ByteArray.size_empty, Nat.add_zero] at hB04
    have hmin : s ≤ min mx (s + memberPeak data start) := Nat.le_min.mpr ⟨hsmx, Nat.le_add_right _ _⟩
    -- `omega` exceeds the recursion depth on these.
    have hds : data.size < 2 ^ 31 := Nat.lt_trans this (by decide)
    have hroom : base + 2 * B0 + 1024 + wide 5800 < 2 ^ 32 := Nat.lt_of_le_of_lt (by omega) hmem
    have hF' : 2 ^ 27 + 33 < F := Nat.lt_of_le_of_lt (by decide) hF
    have hzb := gzipAt_blocks data start q hspec (by omega)
    have hc : CapOk (inflateRun data q) s (s + memberPeak data start) := by
      rw [memberPeak_run hspec (by omega)]; exact CapOk.run _ s
    unfold inflateRun at hz hzb hc
    have hraw := raw_runs (E := E) linear data Pi data.size q o o.bytes base tab s mx _ 32768 F B0 pre hlb hll
      (Nat.le_refl _) hPi hds (Nat.le_of_lt (Nat.lt_of_not_le hq)) ho.1 rfl oq hsmx (by rw [hb0]) hroom hmem hF' hFd hc
    refine (?_ : Reaches F _ (fun m => OutG base s pre [(Pi, data.size)] E (Holds Pi data 0 data.size) o.bytes .empty m ∧
      TabRoom tab m) _) _ ⟨hO, htab⟩
    refine Reaches.bind hraw ?_
    rintro ⟨r, o2⟩
    rcases r with k | e
    · intro m hD
      obtain ⟨pos, out, bytes, hR, hpos, hs, rfl, rfl, hO2, hsp⟩ := hD
      have h16 := (blocks_within (data.size * 8 + 1) ⟨data, 32768⟩ ⟨q * 8, .empty⟩
        (by unfold left; dsimp only; omega)).2.2 () ⟨pos, out⟩ hR
      dsimp only at h16
      have hk : Int32.ofNat q + Int32.ofNat ((pos + 7) / 8 - q) = Int32.ofNat ((pos + 7) / 8) := by
        rw [i32_add]; congr 1; omega
      have hzo := hz
      rw [hR] at hzo
      dsimp only at hzo
      simp only [bind, Except.bind] at hzo
      dsimp only
      rw [hk]
      have htn : (pos + 7) / 8 ≤ data.size := by omega
      generalize (pos + 7) / 8 = t at htn hzo ⊢
      wado_step [outWith, ho.1, Nat.add_sub_cancel_left]
      by_cases h8 : data.size < t + 8
      · simp only [h8, decide_true, ↓reduceIte]
        refine ⟨_, m, rfl, fun r hzr => ?_, rfl, out, hO2⟩
        rw [hzo] at hzr
        exfalso
        repeat' split at hzr
        all_goals first
          | (cases hzr; done)
          | exact absurd ‹u32le data (t + 4) = _› (u32le_short data (t + 4) (by omega) _)
<<<<<<< HEAD
      simp only [h8, decide_false, Bool.false_eq_true, ↓reduceIte, «core:deflate/crc32_init», pure_bind]
      obtain ⟨P, B, cap, hb1, hb2, hb3, hb4, hb5, -, ⟨-, -, -, hHm, hpr, -⟩, hhold⟩ := id hO2
||||||| 3ff3fb7d3
      simp only [h8, decide_false, Bool.false_eq_true, ↓reduceIte, «core:zlib/crc32_init», pure_bind]
      obtain ⟨P, B, cap, hb1, hb2, hb3, hb4, hb5, -, ⟨-, -, -, hHm, hpr, -⟩, hhold⟩ := id hO2
=======
      simp only [h8, decide_false, Bool.false_eq_true, ↓reduceIte, «core:zlib/crc32_init», pure_bind]
      obtain ⟨P, B, cap, hb1, hb2, hb3, hb4, hb5, -, -, ⟨-, -, -, hHm, hpr, -⟩, hhold⟩ := id hO2
>>>>>>> origin/main
      have hall := Holds.append (b := out) hpr (by rw [hpre]; exact hhold)
      rw [ByteArray.size_append, hpre] at hall
      rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (lowered_eq bytes m F)]
      generalize hv : («core:linear/ListView<u8>».mk bytes.block.ptr bytes.len 0 ⟨m.cells.size⟩ (.Some bytes)
        false) = view
      have hcrc := TranslatedCrc32.checked_yields (pre ++ out) view P s out.size cap F 0 (by rw [← hv, hb1])
        (by rw [← hv, hb2]) (by omega) (by omega) (by omega) { m with cells := m.cells.push 0 }
        ⟨hall.sub (Nat.zero_le _) (Nat.le_refl _), by rw [← hv]; simp⟩
      rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hcrc]
      have hmv : view.«$moved» = false := by rw [← hv]
      have hdrop := drop_view_eq view { m with cells := m.cells.push 0 } F (by rw [← hv]) (by rw [← hv]; simp)
      simp only [hmv, Bool.not_false, ↓reduceIte]
      let m4 : Mem := { { m with cells := m.cells.push 0 } with cells := (m.cells.push 0).set! view.released.id 1 }
      rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hdrop,
        TranslatedAllocator.bind_ok _ _ _ _ _ _ (load_at_yields linear data Pi t F hlb hll (by omega) hds m4 hHm)]
      have hcv : go crcByte (pre ++ out) out.size s (0 ^^^ 4294967295) ^^^ 4294967295 = crc32 out := by
        rw [go_congr _ _ out _ s 0 _ fun i hi => by
          rw [TranslatedInflateStored.append_get! pre out (s + i) (by omega)]
          simp only [hpre, show ¬ s + i < s by omega, ↓reduceIte, Nat.zero_add, Nat.add_sub_cancel_left],
          Zlib.crc32, foldl_go]
        rfl
      rw [hcv]
      rw [u32le_ok data t (by omega)] at hzo
      have hO3 := OutG.recell (OutG.recell hO2 (m.cells.push 0)) ((m.cells.push 0).set! view.released.id 1)
      by_cases hc1 : crc32 out = UInt32.ofNat (u32lev data t)
      · simp only [hc1, bne_self_eq_false, beq_self_eq_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte] at hzo ⊢
        rw [TranslatedAllocator.bind_ok _ _ _ _ _ _
          (load_at_yields linear data Pi (t + 4) F hlb hll (by omega) hds m4 hHm)]
        rw [u32le_ok data (t + 4) (by omega)] at hzo
        by_cases hc2 : UInt32.ofNat (u32lev data (t + 4)) = UInt32.ofNat out.size
        · simp only [hc2, bne_self_eq_false, beq_self_eq_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte] at hzo ⊢
          exact ⟨_, _, rfl, out, t + 8, bytes, by rw [hzo]; rfl, rfl, hs, by simp only [outWith, ho.1], hO3, hagree,
            (hsp.recell _).recell _⟩
        · have hne := bne_iff_ne.mpr hc2
          simp only [Nat.toUInt32, hne, ne_eq, hc2, not_false_eq_true, ↓reduceIte, Bool.not_eq_true',
            beq_eq_false_iff_ne] at hzo ⊢
          refine ⟨_, _, rfl, ?_⟩
          exact ⟨fun r hzr => (by rw [hzo] at hzr; cases hzr), rfl, out, hO3⟩
      · have hc1' := Ne.symm hc1
        simp only [bne_iff_ne, ne_eq, hc1, hc1', not_false_eq_true, ↓reduceIte, Bool.not_eq_true',
          beq_eq_false_iff_ne] at hzo ⊢
        refine ⟨_, _, rfl, ?_⟩
        exact ⟨fun r hzr => (by rw [hzo] at hzr; cases hzr), rfl, out, hO3⟩
    · intro m hD
      obtain ⟨hE, bytes, out, rfl, hO2⟩ := hD
      refine ⟨_, m, rfl, ?_⟩
      refine ⟨fun r hzr => ?_, rfl, out, hO2⟩
      obtain ⟨st, hst, heq⟩ := hzb r hzr
      rw [hst] at hE
      obtain ⟨hlt, rfl⟩ := hE
      exact ⟨by rw [← heq]; exact hlt, rfl⟩
  · refine ⟨_, _, rfl, ?_⟩
    exact ⟨fun r hz => absurd hz (gzipAt_past data start hres r), rfl, _, hO'⟩

/-- The output's bytes after `pre` become part of what it holds before them. -/
theorem OutG.shift {base s : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (hpre : pre.size = s) (h : OutG base s pre S E Fr bytes out mem) :
    OutG base (s + out.size) (pre ++ out) S E Fr bytes .empty mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hA⟩, hH⟩ := h
  have hall := Holds.append (b := out) hpr (by rw [hpre]; exact hH)
  have hz : ByteArray.empty.size = 0 := ByteArray.size_empty
  exact ⟨P, B, cap, e1, e2, by rw [hz]; exact e3, e4, e5, by rw [hz]; exact e6, e7, ⟨b1, b2, b3, hF0, hall, hA⟩,
    by rw [hz]; omega, by rw [hz]; omega, fun k _ hk => absurd hk (by rw [hz]; exact Nat.not_lt_zero _)⟩

/-- An output that holds `pre` and nothing past it holds `pre` from its start. -/
theorem OutG.unshift {base s : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {mem : Mem} (hpre : pre.size = s) (h : OutG base s pre S E Fr bytes .empty mem) :
    OutG base 0 .empty S E Fr bytes pre mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hA⟩, -⟩ := h
  have hz : ByteArray.empty.size = 0 := ByteArray.size_empty
  rw [hz, Nat.add_zero] at e3 e6
  exact ⟨P, B, cap, e1, e2, by rw [Nat.zero_add, hpre]; exact e3, e4, e5, by rw [Nat.zero_add, hpre]; exact e6, e7,
    ⟨b1, b2, b3, hF0, ⟨by rw [hz]; omega, by rw [hz]; omega, fun k _ hk => absurd hk (by rw [hz]; exact Nat.not_lt_zero _)⟩,
      hA⟩, by rw [Nat.add_zero]; exact hpr⟩

theorem min_mono {mx x L : Nat} (hx : x ≤ L) : min mx x ≤ min mx L :=
  Nat.le_min.mpr ⟨Nat.min_le_left _ _, Nat.le_trans (Nat.min_le_right _ _) hx⟩

theorem room_head {b K mx L x : Nat} (hx : x ≤ L) (h : b + K + wide 5800 + 8 * (min mx L + 273) + 1024 < 2 ^ 32) :
    b + wide 5800 + 8 * (min mx x + 273) + 1024 < 2 ^ 32 :=
  Nat.lt_of_le_of_lt (Nat.add_le_add_right (Nat.add_le_add (Nat.add_le_add_right (Nat.le_add_right b _) _)
    (Nat.mul_le_mul_left 8 (Nat.add_le_add_right (min_mono hx) 273))) 1024) h

/-- Where `decompress`'s loop over the gzip members after the first stands,
for the spec's result `W`: `acc` decoded, the next member at `t`, the heap
below `base`, and the `tab` bytes past it the next table block takes, with room
for what a member ahead takes. -/
def MInv (data : ByteArray) (p mx L : Nat) (E : List (Nat × Nat)) (W : Except Error (ByteArray × Nat)) :
    Nat → LoopSt → Mem → Prop
  | n, (lin, o, k, _), mem => lin = linAt p data.size ∧ ∃ acc t f base tab, k = Int32.ofNat t ∧ n = data.size - t ∧
      t ≤ data.size ∧ data.size ≤ t + f ∧ Zlib.decompress.members data acc t f = W ∧ acc.size ≤ mx ∧
      gzRun data acc.size t f ≤ L ∧ TabRoom tab mem ∧
      base + tab + wide 5800 + 8 * (min mx L + 273) + 1024 < 2 ^ 32 ∧
      o.len = Int32.ofNat acc.size ∧ o.max = Int32.ofNat mx ∧ o.window = 32768 ∧ o.«$moved» = false ∧
      OutG base acc.size acc [(p, data.size)] E (Holds p data 0 data.size) o.bytes .empty mem

/-- A pass of the loop decodes the member at `t` as the spec does, or leaves:
where no member starts, or on an error. -/
theorem member_step (inp : Bytes) (data : ByteArray) (hr : Rep inp data) (p mx L F : Nat) (E : List (Nat × Nat))
    (W : Except Error (ByteArray × Nat)) (hPi : p + data.size < 2 ^ 32) (hmx : mx + 273 < 2 ^ 31)
    (hd : 4 * data.size + 8 < 2 ^ 30) (hF : 2 ^ 28 < F) (hFd : data.size * 8 + 2 ^ 16 < F) (hFo : max mx 256 < F)
    (n : Nat) (st : LoopSt) :
    Reaches F (memberPass (sliceOf inp) .Gzip st) (MInv data p mx L E W n st) (fun r mem => match r with
      | .next s' => ∃ n', n' < n ∧ MInv data p mx L E W n' s' mem
      | .done e z => LPost W data p mx E (e, z) mem) := by
  obtain ⟨lin, o, k, ret⟩ := st
  intro mem hI
  obtain ⟨rfl, acc, t, f, base, tab, rfl, rfl, ht, hf, hW, hacc, hL, htab, hroom, hol, hom, how, hmv, hO⟩ := hI
  have h30 := hr.h30
  simp only [memberPass, show («core:deflate/Format».Gzip == «core:deflate/Format».Gzip) = true from rfl, ↓reduceIte,
    starts_eq hr t (by omega), pure_bind]
  rcases hs : startsGzipMember data t with _ | _
  · simp only [Bool.not_false, ↓reduceIte]
    refine ⟨_, mem, rfl, rfl, acc, t, base, ?_, rfl, ht, hacc, hol, hmv, OutG.unshift rfl hO⟩
    rw [← hW]
    cases f <;> simp only [Zlib.decompress.members, hs, Bool.false_eq_true, ↓reduceIte]
  have ht1 : t + 1 < data.size := by simp only [startsGzipMember, Bool.and_eq_true, decide_eq_true_eq] at hs; omega
  obtain ⟨g, rfl⟩ : ∃ g, f = g + 1 := ⟨f - 1, by omega⟩
<<<<<<< HEAD
  simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte, «core:deflate/decode_at», bind_assoc]
  obtain ⟨hc1, hpk⟩ := gzRun_starts data acc.size t g hs
  have hmem := room_first hc1 (Nat.le_trans hpk hL) hroom
  refine (?_ : Reaches F _ (OutG base acc.size acc [(p, data.size)] (Holds p data 0 data.size) o.bytes .empty) _)
    mem hO
  refine Reaches.bind (gzip_member_reaches inp data hr (linAt p data.size) p mx base F t acc.size acc o rfl rfl ht hPi
    hmx ⟨hol, hom, how⟩ rfl hacc hmem hd hF hFd hFo) ?_
||||||| 3ff3fb7d3
  simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte, «core:zlib/decode_at», bind_assoc]
  obtain ⟨hc1, hpk⟩ := gzRun_starts data acc.size t g hs
  have hmem := room_first hc1 (Nat.le_trans hpk hL) hroom
  refine (?_ : Reaches F _ (OutG base acc.size acc [(p, data.size)] (Holds p data 0 data.size) o.bytes .empty) _)
    mem hO
  refine Reaches.bind (gzip_member_reaches inp data hr (linAt p data.size) p mx base F t acc.size acc o rfl rfl ht hPi
    hmx ⟨hol, hom, how⟩ rfl hacc hmem hd hF hFd hFo) ?_
=======
  simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte, «core:zlib/decode_at», bind_assoc]
  have hmem := room_head (Nat.le_trans (gzRun_starts data acc.size t g hs) hL) hroom
  refine (?_ : Reaches F _ (fun m => OutG base acc.size acc [(p, data.size)] E (Holds p data 0 data.size) o.bytes .empty m
    ∧ TabRoom tab m) _) mem ⟨hO, htab⟩
  refine Reaches.bind (gzip_member_reaches inp data hr (linAt p data.size) p mx base tab F t acc.size acc o rfl rfl ht
    hPi hmx ⟨hol, hom, how⟩ rfl hacc hmem hd hF hFd hFo) ?_
>>>>>>> origin/main
  rintro ⟨r, o2⟩
  rcases r with ⟨h, k'⟩ | e
  · rintro m ⟨out, t', bytes, hz, rfl, hsm, rfl, hOG, -, hsp⟩
    have hte := gzipAt_end data t _ hz
    have hta := gzipAt_after data t out t' hz
    dsimp only at hte
    rw [gzRun_ok data acc.size t g hs hz] at hL
    -- The next table block fits the free block this one left, so `tab` is 0.
    refine ⟨_, m, rfl, data.size - t', by omega, rfl, acc ++ out, t', g, base + tab, 0, rfl, rfl, hte, by omega,
      ?_, ?_, ?_, .inr ⟨rfl, hsp⟩, by rw [Nat.add_zero]; exact hroom, ?_, hom, how, hmv, ?_⟩
    · rw [← hW]
      simp only [Zlib.decompress.members, hs, ↓reduceIte, hz, bind, Except.bind]
    · rw [ByteArray.size_append]; exact hsm
    · rw [ByteArray.size_append]; exact hL
    · simp only [outWith, ByteArray.size_append]
    · rw [ByteArray.size_append]; exact OutG.shift rfl hOG
  · rintro m ⟨hE, hmv2, out, hOG⟩
    have hE': ∀ r, W = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax := by
      rintro ⟨r1, r2⟩ hWr
      rw [← hW] at hWr
      simp only [Zlib.decompress.members, hs, ↓reduceIte] at hWr
      rcases hg : gzipAt data t with e' | ⟨more, next⟩ <;> rw [hg] at hWr
      · cases hWr
      · simp only [bind, Except.bind] at hWr
        have h1 := (members_grow data g _ next r1 r2 hWr).1
        rw [ByteArray.size_append] at h1
        obtain ⟨hlt, he⟩ := hE _ hg
        exact ⟨by dsimp only at hlt ⊢; omega, he⟩
    obtain ⟨P, B, hb1, hbmv, hd⟩ := outG_drops hOG F
    simp only [pure_bind]
    rw [hb1]
    simp only [hmv2, hmv, hbmv, Bool.not_false, ↓reduceIte]
    exact ⟨_, _, (hd _).choose_spec.1, ⟨e, rfl, hE'⟩, (hd _).choose_spec.2⟩

theorem gzip_none (data : ByteArray) (h0 : data.size = 0) (r : ByteArray × Nat) : gzipAt data 0 ≠ .ok r :=
  gzipAt_past data 0 (fun i _ => by omega) r

theorem gzip_empty_fails (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat)
    (hd : 4 * data.size + 8 < 2 ^ 30) (hF : 2 ^ 31 + data.size * 8 < F) : EmptyFails input data .Gzip mx F := by
  intro h0 mem ⟨bins, fr, hh, _⟩
  suffices h : ∃ e, «core:deflate/decode_at» (sliceOf input) (linAt 0 0) 0 .Gzip (newOut (clampMax mx)) mem F =
      .ok ((.Err e, newOut (clampMax mx)), mem) by
    obtain ⟨e, h⟩ := h
    exact ⟨_, mem, h, e, rfl, ⟨_, bins, fr, hh⟩, hh.nil_blocks⟩
  obtain ⟨res, _, hrun, rfl, hres⟩ := parse_header_ok F hr 0 (by omega) hd (by omega) mem mem rfl
  simp only [«core:deflate/decode_at», «core:deflate/gzip_member_at», bind_assoc]
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl, TranslatedAllocator.bind_ok _ _ _ _ _ _ hrun]
  rcases res with ⟨h, q⟩ | e
  · obtain ⟨⟨q, rfl, hq, -⟩, -⟩ := hres
    wado_step [TranslatedInflateZlib.sliceOf_len hr, h0]
    exact ⟨_, rfl⟩
  · exact ⟨e, rfl⟩

/-- A header the spec's of the member at the start of `data` agrees with. -/
def GzipHeaderOf (data : ByteArray) (hdr : HdrOpt) : Prop :=
  ∃ w, hdr = .Some w ∧ ∀ h q, gzipHeader data 0 = .ok (h, q) → HeaderAgrees w h

/-- `decode_at` decodes the first gzip member as `gzipAt` does, into an output
whose `max` and window the loop over the members after it reads. -/
theorem gzip_first (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F K L : Nat)
    (hL : memberPeak data 0 ≤ L) (hd : 4 * data.size + 8 < 2 ^ 30) (hF : 2 ^ 31 + data.size * 8 < F) :
    FirstReaches input data .Gzip (gzipAt data 0) mx F K L
      (fun o => o.max = Int32.ofNat (clampMax mx) ∧ o.window = 32768) (GzipHeaderOf data) := by
  intro E p fr _ hp32 hroom
  have hcm : clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  -- `omega` exceeds the recursion depth on these.
  have hF1 : 2 ^ 28 < F := Nat.lt_of_le_of_lt (show 2 ^ 28 ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF2 : data.size * 8 + 2 ^ 16 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF3 : max (clampMax mx) 256 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by
    unfold clampMax; omega) hF
<<<<<<< HEAD
  simp only [«core:deflate/decode_at»]
  refine Reaches.bind (gzip_member_reaches input data hr (linAt p data.size) p (clampMax mx) fr F 0 0 .empty
    (newOut (clampMax mx)) rfl rfl (Nat.zero_le _) hp32 hcm ⟨rfl, rfl, rfl⟩ rfl (Nat.zero_le _)
    (room_head (by rw [Nat.zero_add]; exact hL) hroom) hd hF1 hF2 hF3) ?_
||||||| 3ff3fb7d3
  simp only [«core:zlib/decode_at»]
  refine Reaches.bind (gzip_member_reaches input data hr (linAt p data.size) p (clampMax mx) fr F 0 0 .empty
    (newOut (clampMax mx)) rfl rfl (Nat.zero_le _) hp32 hcm ⟨rfl, rfl, rfl⟩ rfl (Nat.zero_le _)
    (room_head (by rw [Nat.zero_add]; exact hL) hroom) hd hF1 hF2 hF3) ?_
=======
  simp only [«core:zlib/decode_at»]
  refine Reaches.bind ((gzip_member_reaches (E := E) input data hr (linAt p data.size) p (clampMax mx) fr (wide 5800) F 0 0
    .empty (newOut (clampMax mx)) rfl rfl (Nat.zero_le _) hp32 hcm ⟨rfl, rfl, rfl⟩ rfl (Nat.zero_le _)
    (room_head (by rw [Nat.zero_add]; exact hL) hroom) hd hF1 hF2 hF3).mono (fun _ h => ⟨h, .inl rfl⟩)
    (fun _ _ h => h)) ?_
>>>>>>> origin/main
  rintro ⟨r, o⟩
  rcases r with ⟨h, k⟩ | e
  · rintro m ⟨out, t, bytes, hz, rfl, hsm, rfl, hOG, hagree, -⟩
    exact ⟨_, m, rfl, out, t, hz, rfl, gzipAt_end data 0 _ hz, by simpa using hsm,
      by simp only [outWith, Nat.zero_add], rfl, hOG, ⟨rfl, rfl⟩, h, rfl, hagree⟩
  · exact fun m ⟨hE, hrest⟩ => ⟨_, m, rfl, fun r hz => by simpa using hE r hz, hrest⟩

/-- `decompress` of a gzip input, run from a fresh instance after `init`,
returns what `Zlib.decompress .gzip` does, an output past `max` as
`OutputExceedsMax`, and an error where the spec errs, leaving no block in the
heap. -/
theorem decompress_gzip_eq (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hd : 4 * data.size + 8 < 2 ^ 30)
    (hmem : data.size + 8 * min mx (gzTail data) + 2 ^ 16 < 2 ^ 32)
    (hF : 2 ^ 31 + data.size * 8 < F) :
<<<<<<< HEAD
    ∃ r mem', (init *> «core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>» input .Gzip
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧
||||||| 3ff3fb7d3
    ∃ r mem', (init *> «core:zlib/core:zlib/decompress<&core:prelude/bytes.wado/ByteList>» input .Gzip
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧
=======
    ∃ r mem', (init *> «core:zlib/core:zlib/decompress<&core:prelude/bytes.wado/ByteList>» input .Gzip
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧ mem'.blocks = [] ∧
>>>>>>> origin/main
      match Zlib.decompress .gzip data with
      | .ok out => r = if out.size ≤ mx then .Ok { repr := out.data, used := Int32.ofNat out.size }
          else .Err .OutputExceedsMax
      | .error _ => ∃ e, r = .Err e := by
  have hcm : clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  -- `omega` exceeds the recursion depth on these.
  have hF1 : 2 ^ 28 < F := Nat.lt_of_le_of_lt (show 2 ^ 28 ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF2 : data.size * 8 + 2 ^ 16 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF3 : max (clampMax mx) 256 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by
    unfold clampMax; omega) hF
  -- `2 * wide 5800`: the room `MInv` asks for past the first member's blocks.
  refine decompress_of input data hr .Gzip (gzipAt data 0) (gzWhole data) _ mx F (2 * wide 5800)
    (gzTail data) hmx (by decide) hmem (Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by omega) hF)
    (decompress_gzip data) (gzWhole_peak data) (fun h0 r hW => ?_) (gzip_empty_fails input data hr mx F hd hF)
    _ (gzip_first input data hr mx F _ _ (gzTail_peak data) hd hF) (fun E p fr _ hp32 hroom => ?_)
  · rcases hg : gzipAt data 0 with e | r0 <;> simp only [gzWhole, hg, bind, Except.bind] at hW
    · cases hW
    · exact gzip_none data h0 r0 hg
  rintro ⟨r, o⟩ m
  rcases r with ⟨k, h⟩ | e
  · rintro ⟨out, t, hz, rfl, hte, hsm, hol, hmv, hOG, ⟨hmx', hwin⟩, -⟩
    have hT : gzTail data = gzRun data out.size t data.size := by simp only [gzTail, hz]
    have hO' := OutG.shift ByteArray.size_empty hOG
    rw [Nat.zero_add, ByteArray.empty_append] at hO'
    exact loop_measure (memberPass (sliceOf input) .Gzip) (MInv data p (clampMax mx) (gzTail data) E (gzWhole data))
      (LPost (gzWhole data) data p (clampMax mx) E) F
      (fun n s => (member_step input data hr p (clampMax mx) (gzTail data) F E (gzWhole data) hp32 hcm hd hF1 hF2
        hF3 n s).mono (fun _ h => h) (fun r _ h => by cases r <;> exact h))
      (data.size - t) _ (by omega) m
      ⟨rfl, out, t, data.size, fr + wide 5800, wide 5800, rfl, rfl, hte, Nat.le_add_left _ _,
        by simp only [gzWhole, hz, bind, Except.bind], hsm, by rw [hT]; exact Nat.le_refl _, .inl rfl,
        by rw [show wide 5800 = 5824 from rfl] at hroom ⊢; omega, hol, hmx', hwin, hmv, hO'⟩
  · rintro ⟨hE, hrest⟩
    refine ⟨fun r hW => ?_, hrest.1, _, hrest.2⟩
    rcases hg : gzipAt data 0 with e' | ⟨out, t⟩ <;> simp only [gzWhole, hg, bind, Except.bind] at hW
    · cases hW
    · have h1 := (members_grow data _ out t r.1 r.2 hW).1
      obtain ⟨hlt, he⟩ := hE _ hg
      exact ⟨by dsimp only at hlt; omega, he⟩

/-- `decode` of a gzip member, run from a fresh instance after `init`, returns
what `Zlib.decode .gzip` does, as `Decodes` says, with a header whose fields
are the spec's `gzipHeader`'s. -/
theorem decode_gzip_eq (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hd : 4 * data.size + 8 < 2 ^ 30)
    (hmem : data.size + 8 * min mx (memberPeak data 0) + 2 ^ 16 < 2 ^ 32)
    (hF : 2 ^ 31 + data.size * 8 < F) :
    ∃ r mem', (init *> «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» input .Gzip
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧
      Decodes input data mx (GzipHeaderOf data) (Zlib.decode .gzip data) r :=
  decode_of input data hr .Gzip (gzipAt data 0) _ mx F (memberPeak data 0) hmx hmem
    (Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by omega) hF) (decode_spec .gzip data)
    (fun r hz => Nat.le_of_eq (gzipAt_peak data 0 r hz).symm) (gzip_none data)
    (gzip_empty_fails input data hr mx F hd hF) _ (gzip_first input data hr mx F 0 _ (Nat.le_refl _) hd hF)

end Member

end TranslatedGzip
