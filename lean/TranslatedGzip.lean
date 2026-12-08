import TranslatedUtf8
import TranslatedInflateZlib

/-!
# gzip members, as `wado lean` translates them, are the spec's `gzipAt`
-/

open Wado Translated Zlib TranslatedInflateZlib TranslatedStep TranslatedUtf8

namespace TranslatedGzip

theorem starts_eq {input : Bytes} {data : ByteArray} (hr : Rep input data) (i : Nat) (hi : i + 2 < 2 ^ 31) :
    «core:zlib/starts_gzip_member» (sliceOf input) (Int32.ofNat i) = pure (startsGzipMember data i) := by
  have := hr.hsz
  have := hr.h30
  by_cases h : i + 1 < data.size
  · wado_step [«core:zlib/starts_gzip_member», sliceOf, hr.hu, hr.hd, Nat.zero_add, startsGzipMember, h,
      TranslatedInflateBits.get!_eq]
  · wado_step [«core:zlib/starts_gzip_member», sliceOf, hr.hu, startsGzipMember, h]

/-! ## A zero-terminated header field -/

theorem skip_go (data : ByteArray) :
    ∀ n i fuel, (∀ t, i ≤ t → t < i + n → data[t]!.toNat ≠ 0) → i + n ≤ data.size → n < fuel →
      skipZeroTerminated.go data i fuel = skipZeroTerminated.go data (i + n) (fuel - n) := by
  intro n
  induction n with
  | zero => intro i fuel _ _ _; rfl
  | succ n ih =>
    intro i fuel hz hs hf
    obtain ⟨f, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by omega⟩
    have hi : i < data.size := by omega
    have h0 := hz i (Nat.le_refl _) (by omega)
    rw [getElem!_pos data i hi] at h0
    simp only [skipZeroTerminated.go, byteAt, hi, dite_true, bind, Except.bind, beq_iff_eq, h0, ↓reduceIte]
    rw [ih (i + 1) f (fun t h1 h2 => hz t (by omega) (by omega)) (by omega) (by omega)]
    congr 1 <;> omega

/-- Where the field at `i` ends, as the spec reads it: past its zero byte, or
an error where it has none. -/
theorem skip_eq (data : ByteArray) (i k : Nat) (hik : i ≤ k) (hk : k ≤ data.size)
    (hz : ∀ t, i ≤ t → t < k → data[t]!.toNat ≠ 0) (hend : k < data.size → data[k]!.toNat = 0) :
    (k < data.size → skipZeroTerminated data i = .ok (k + 1)) ∧
      (k = data.size → ∃ e, skipZeroTerminated data i = .error e) := by
  unfold skipZeroTerminated
  rw [skip_go data (k - i) i _ (fun t h1 h2 => hz t h1 (by omega)) (by omega) (by omega),
    show i + (k - i) = k by omega, show data.size - i + 1 - (k - i) = (data.size - k) + 1 by omega]
  refine ⟨fun hlt => ?_, fun heq => ?_⟩
  · have h0 := hend hlt
    rw [getElem!_pos data k hlt] at h0
    simp [skipZeroTerminated.go, byteAt, hlt, bind, Except.bind, pure, Except.pure, h0]
  · subst heq
    exact ⟨.header "unterminated string", by simp [skipZeroTerminated.go, byteAt, bind, Except.bind]⟩

/-- Where `read_header_string` leaves the reader: where the spec's
`skipZeroTerminated` does, or at the end where the spec finds no zero byte. -/
def FieldEnd (data : ByteArray) (pos q : Nat) : Prop :=
  skipZeroTerminated data pos = .ok q ∨ q = data.size ∧ ∃ e, skipZeroTerminated data pos = .error e

theorem read_field_ok (F : Nat) {input : Bytes} {data : ByteArray} (hr : Rep input data) (pos : Nat)
    (hpos : pos ≤ data.size) (hd : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) :
    Keeps F («core:zlib/read_header_string» (sliceOf input) (Int32.ofNat pos))
      fun res => ∃ q, res.2 = Int32.ofNat q ∧ FieldEnd data pos q := by
  have := hr.hsz
  rw [«core:zlib/read_header_string»]
  wado_step [sliceOf, hr.hu]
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
    refine Keeps.bind (from_utf8_lossy_ok F input.repr pos k (by omega) h1 (by omega) (by omega)) fun _ _ => ?_
    obtain ⟨hok, herr⟩ := skip_eq data pos k h1 h2 hz hend
    obtain h | h : k < data.size ∨ k = data.size := by omega
    · wado_step
      exact Keeps.pure ⟨k + 1, rfl, .inl (hok h)⟩
    · subst h
      wado_step
      exact Keeps.pure ⟨_, rfl, .inr ⟨rfl, herr rfl⟩⟩

end TranslatedGzip
