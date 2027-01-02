import TranslatedInflateFeedZlib

/-!
# Where a gzip header read in pieces stands

`gpass` is one pass of `InflateStream::decode_parts` over a gzip member's
header, on its bytes alone, and `gloop` runs passes until the blocks start, the
header fails, or the input runs out. Where the input runs out, the scan pauses
in a part, and goes on from there on more input as it would have gone on had
that input been there all along (`gloop_append`). Bytes before the scan's
position play no part in it (`gloop_shift`).

A scan from byte 0 reaches the blocks where the spec's header ends
(`gloop_header`), and fails only where the spec's header does (`gloop_fail`).
`grun` is the spec's run of a member, read as the scan reads its header: the
run a stream fed the member in pieces is held to.
-/

open Wado Translated Zlib TranslatedInflateStream TranslatedInflateGzip TranslatedInflatePiece
  TranslatedInflateResume TranslatedInflateFeed TranslatedInflateFeedZlib

namespace TranslatedInflateGzipScan

/-- The part of a gzip header a scan is in: the four bytes up to FLG; the
fields FLG still names; the rest of a field of known length, by its FLG bit
(none for MTIME, XFL and OS); the rest of a zero-terminated one. -/
inductive GP where
  | head
  | fields (fl : UInt8)
  | counted (f : UInt8) (len : Nat) (fl : UInt8)
  | term (f fl : UInt8)

/-- Where a scan stops: paused in a part at a byte, where the input runs out;
at the blocks; or failed. -/
inductive GR where
  | pause (gp : GP) (q : Nat)
  | body (p : Nat)
  | fail

/-- The first zero byte of `D` from `p`, or the end of `D`. -/
def zeroFrom (D : ByteArray) (p : Nat) : Nat :=
  if p < D.size then (if D[p]!.toNat = 0 then p else zeroFrom D (p + 1)) else p
termination_by D.size - p

/-- One pass from part `gp` at byte `p` of `D`: a stop, or the next part and
where it starts. -/
def gpass (D : ByteArray) : GP → Nat → GR ⊕ (GP × Nat)
  | .head, p =>
    if D.size < p + 4 then .inl (.pause .head p)
    else if MemberOk D p then .inr (.counted 0 6 D[p + 3]!, p + 4) else .inl .fail
  | .fields fl, p =>
    if fl.toNat &&& 4 ≠ 0 then
      if D.size < p + 2 then .inl (.pause (.fields fl) p) else .inr (.counted 4 (lev D p 2) (fl &&& ~~~4), p + 2)
    else if fl.toNat &&& 8 ≠ 0 then .inr (.term 8 (fl &&& ~~~8), p)
    else if fl.toNat &&& 16 ≠ 0 then .inr (.term 16 (fl &&& ~~~16), p)
    else if fl.toNat &&& 2 ≠ 0 then .inr (.counted 2 2 (fl &&& ~~~2), p)
    else .inl (.body p)
  | .counted f len fl, p =>
    if p + len ≤ D.size then .inr (.fields fl, p + len) else .inl (.pause (.counted f (p + len - D.size) fl) D.size)
  | .term f fl, p =>
    if zeroFrom D p < D.size then .inr (.fields fl, zeroFrom D p + 1) else .inl (.pause (.term f fl) D.size)

/-- Passes left at most in the fields FLG names. -/
def frank (fl : UInt8) : Nat :=
  1 + (if fl.toNat &&& 4 ≠ 0 then 2 else 0) + (if fl.toNat &&& 8 ≠ 0 then 2 else 0) +
    (if fl.toNat &&& 16 ≠ 0 then 2 else 0) + (if fl.toNat &&& 2 ≠ 0 then 2 else 0)

/-- Passes left at most from a part. -/
def rank : GP → Nat
  | .head => 11
  | .fields fl => frank fl
  | .counted _ _ fl => frank fl + 1
  | .term _ fl => frank fl + 1

theorem frank_le : ∀ fl : UInt8, frank fl ≤ 9 := by decide

theorem frank4 : ∀ fl : UInt8, fl.toNat &&& 4 ≠ 0 → frank (fl &&& ~~~4) + 2 = frank fl := by decide

theorem frank8 : ∀ fl : UInt8, fl.toNat &&& 8 ≠ 0 → frank (fl &&& ~~~8) + 2 = frank fl := by decide

theorem frank16 : ∀ fl : UInt8, fl.toNat &&& 16 ≠ 0 → frank (fl &&& ~~~16) + 2 = frank fl := by decide

theorem frank2 : ∀ fl : UInt8, fl.toNat &&& 2 ≠ 0 → frank (fl &&& ~~~2) + 2 = frank fl := by decide

/-- Each pass leaves fewer passes. -/
theorem gpass_rank {D : ByteArray} {gp gp' : GP} {p p' : Nat} (h : gpass D gp p = .inr (gp', p')) :
    rank gp' < rank gp := by
  cases gp with
  | head =>
    simp only [gpass] at h
    split at h
    · cases h
    · split at h
      · cases h; have := frank_le D[p + 3]!; simp only [rank]; omega
      · cases h
  | fields fl =>
    simp only [gpass] at h
    split at h
    · split at h
      · cases h
      · cases h; have := frank4 fl ‹_›; simp only [rank]; omega
    · split at h
      · cases h; have := frank8 fl ‹_›; simp only [rank]; omega
      · split at h
        · cases h; have := frank16 fl ‹_›; simp only [rank]; omega
        · split at h
          · cases h; have := frank2 fl ‹_›; simp only [rank]; omega
          · cases h
  | counted f len fl =>
    simp only [gpass] at h
    split at h
    · cases h; simp only [rank]; omega
    · cases h
  | term f fl =>
    simp only [gpass] at h
    split at h
    · cases h; simp only [rank]; omega
    · cases h

/-- Passes from part `gp` at byte `p` of `D` until one stops. -/
def gloop (D : ByteArray) (gp : GP) (p : Nat) : GR :=
  match _h : gpass D gp p with
  | .inl r => r
  | .inr (gp', p') => gloop D gp' p'
termination_by rank gp
decreasing_by exact gpass_rank _h

theorem gloop_eq (D : ByteArray) (gp : GP) (p : Nat) :
    gloop D gp p = match gpass D gp p with
      | .inl r => r
      | .inr (gp', p') => gloop D gp' p' := by
  rw [gloop]
  split <;> rename_i h <;> rw [h]

/-- A scan pauses fewer than four bytes short of the end of `D`: in the four
bytes up to FLG, in FEXTRA's two length bytes, or at the end. -/
theorem gloop_pause_near (D : ByteArray) : ∀ n gp p, rank gp < n → ∀ gp' q, gloop D gp p = .pause gp' q →
    D.size < q + 4
  | 0, _, _, h, _, _, _ => absurd h (Nat.not_lt_zero _)
  | n + 1, gp, p, hr, gp', q, h => by
    rw [gloop_eq] at h
    split at h
    · rename_i r hg
      subst h
      cases gp with
      | head =>
        simp only [gpass] at hg
        split at hg
        · cases hg; omega
        · split at hg <;> cases hg
      | fields fl =>
        simp only [gpass] at hg
        repeat' split at hg
        all_goals first | (cases hg; done) | (cases hg; omega)
      | counted f len fl =>
        simp only [gpass] at hg
        split at hg
        · cases hg
        · cases hg; omega
      | term f fl =>
        simp only [gpass] at hg
        split at hg
        · cases hg
        · cases hg; omega
    · rename_i gp2 p2 hg
      exact gloop_pause_near D n gp2 p2 (by have := gpass_rank hg; omega) gp' q h

/-! ## Bytes past the input, and before the scan -/

theorem get_shift (A B : ByteArray) {i : Nat} (hi : i < B.size) : (A ++ B)[i + A.size]! = B[i]! := by
  rw [TranslatedInflateStored.append_get! _ _ _ (by omega)]
  simp only [show ¬ i + A.size < A.size by omega, ↓reduceIte, Nat.add_sub_cancel]

theorem memberOk_append (D M : ByteArray) {p : Nat} (hp : p + 4 ≤ D.size) : MemberOk (D ++ M) p ↔ MemberOk D p := by
  unfold MemberOk
  rw [get_append D M (by omega), get_append D M (by omega), get_append D M (by omega), get_append D M (by omega)]

theorem memberOk_shift (A B : ByteArray) {p : Nat} (hp : p + 4 ≤ B.size) :
    MemberOk (A ++ B) (p + A.size) ↔ MemberOk B p := by
  unfold MemberOk
  rw [get_shift A B (by omega), show p + A.size + 1 = p + 1 + A.size by omega, get_shift A B (by omega),
    show p + A.size + 2 = p + 2 + A.size by omega, get_shift A B (by omega),
    show p + A.size + 3 = p + 3 + A.size by omega, get_shift A B (by omega)]

/-! ## The first zero byte -/

/-- `zeroFrom` is past only nonzero bytes, and at a zero one unless at the end. -/
theorem zeroFrom_spec (D : ByteArray) : ∀ n p, D.size - p = n → p ≤ D.size →
    p ≤ zeroFrom D p ∧ zeroFrom D p ≤ D.size ∧ (∀ i, p ≤ i → i < zeroFrom D p → D[i]!.toNat ≠ 0) ∧
      (zeroFrom D p < D.size → D[zeroFrom D p]!.toNat = 0) := by
  intro n
  induction n with
  | zero =>
    intro p hn hp
    have hz : zeroFrom D p = p := by
      rw [zeroFrom]
      simp only [show ¬ p < D.size by omega, ↓reduceIte]
    rw [hz]
    exact ⟨Nat.le_refl _, hp, fun i h1 h2 => by omega, fun h => by omega⟩
  | succ n ih =>
    intro p hn hp
    rw [zeroFrom]
    simp only [show p < D.size by omega, ↓reduceIte]
    split
    · rename_i h0
      exact ⟨Nat.le_refl _, hp, fun i h1 h2 => by omega, fun _ => h0⟩
    · rename_i h0
      obtain ⟨a, b, c, d⟩ := ih (p + 1) (by omega) (by omega)
      refine ⟨by omega, b, fun i h1 h2 => ?_, d⟩
      by_cases hi : i = p
      · exact hi ▸ h0
      · exact c i (by omega) h2

/-- The first zero byte from `p`, where `k` is one. -/
theorem zeroFrom_eq (D : ByteArray) {p k : Nat} (hpk : p ≤ k) (hk : k ≤ D.size)
    (hz : ∀ i, p ≤ i → i < k → D[i]!.toNat ≠ 0) (hend : k < D.size → D[k]!.toNat = 0) :
    zeroFrom D p = k := by
  obtain ⟨a, b, c, d⟩ := zeroFrom_spec D _ p rfl (by omega)
  rcases Nat.lt_trichotomy (zeroFrom D p) k with h | h | h
  · exact absurd (d (by omega)) (hz _ a h)
  · exact h
  · exact absurd (hend (by omega)) (c k hpk h)

theorem zeroFrom_append (D M : ByteArray) {p : Nat} (hp : p ≤ D.size) (hlt : zeroFrom D p < D.size) :
    zeroFrom (D ++ M) p = zeroFrom D p := by
  obtain ⟨a, b, c, d⟩ := zeroFrom_spec D _ p rfl hp
  refine zeroFrom_eq _ a (by rw [ByteArray.size_append]; omega) (fun i h1 h2 => ?_) fun _ => ?_
  · rw [get_append D M (by omega)]; exact c i h1 h2
  · rw [get_append D M hlt]; exact d hlt

theorem zeroFrom_append_end (D M : ByteArray) {p : Nat} (hp : p ≤ D.size) (he : zeroFrom D p = D.size) :
    zeroFrom (D ++ M) p = zeroFrom (D ++ M) D.size := by
  have hs : D.size ≤ (D ++ M).size := by rw [ByteArray.size_append]; omega
  obtain ⟨a, b, c, d⟩ := zeroFrom_spec (D ++ M) _ D.size rfl hs
  obtain ⟨-, -, c', -⟩ := zeroFrom_spec D _ p rfl hp
  refine zeroFrom_eq _ (by omega) b (fun i h1 h2 => ?_) d
  by_cases hi : i < D.size
  · rw [get_append D M hi]; exact c' i h1 (by omega)
  · exact c i (by omega) h2

theorem zeroFrom_shift (A B : ByteArray) {p : Nat} (hp : p ≤ B.size) :
    zeroFrom (A ++ B) (p + A.size) = zeroFrom B p + A.size := by
  obtain ⟨a, b, c, d⟩ := zeroFrom_spec B _ p rfl hp
  refine zeroFrom_eq _ (by omega) (by rw [ByteArray.size_append]; omega) (fun i h1 h2 => ?_) fun h => ?_
  · rw [show i = i - A.size + A.size by omega, get_shift A B (by omega)]; exact c _ (by omega) (by omega)
  · rw [get_shift A B (by rw [ByteArray.size_append] at h; omega)]
    exact d (by rw [ByteArray.size_append] at h; omega)

/-! ## A pass on more input -/

/-- A pass goes no further than the input. -/
theorem gpass_le {D : ByteArray} {gp gp' : GP} {p p' : Nat} (hp : p ≤ D.size) (h : gpass D gp p = .inr (gp', p')) :
    p' ≤ D.size := by
  cases gp <;> simp only [gpass] at h <;> repeat' (first | (cases h; done) | split at h)
  all_goals (cases h; omega)

/-- A pass that does not pause passes the same on more input. -/
theorem gpass_settled (D M : ByteArray) {gp : GP} {p : Nat} (hp : p ≤ D.size)
    (h : ∀ g q, gpass D gp p ≠ .inl (.pause g q)) : gpass (D ++ M) gp p = gpass D gp p := by
  have hs : D.size ≤ (D ++ M).size := by rw [ByteArray.size_append]; omega
  cases gp with
  | head =>
    by_cases h1 : D.size < p + 4
    · exact absurd (by simp only [gpass, h1, ↓reduceIte]) (h .head p)
    have h1' : ¬ (D ++ M).size < p + 4 := by omega
    simp only [gpass, h1, h1', ↓reduceIte, memberOk_append D M (show p + 4 ≤ D.size by omega),
      get_append D M (show p + 3 < D.size by omega)]
  | fields fl =>
    by_cases h4 : fl.toNat &&& 4 ≠ 0
    · by_cases h1 : D.size < p + 2
      · exact absurd (by simp only [gpass, h4, h1, ne_eq, not_false_eq_true, ↓reduceIte]) (h (.fields fl) p)
      have h1' : ¬ (D ++ M).size < p + 2 := by omega
      simp only [gpass, h4, h1, h1', ne_eq, not_false_eq_true, ↓reduceIte,
        lev_append D M (show p + 2 ≤ D.size by omega)]
    · simp only [gpass, h4, ↓reduceIte]
  | counted f len fl =>
    by_cases h1 : p + len ≤ D.size
    · simp only [gpass, h1, show p + len ≤ (D ++ M).size by omega, ↓reduceIte]
    · exact absurd (by simp only [gpass, h1, ↓reduceIte]) (h (.counted f (p + len - D.size) fl) D.size)
  | term f fl =>
    by_cases h1 : zeroFrom D p < D.size
    · simp only [gpass, zeroFrom_append D M hp h1, h1, show zeroFrom D p < (D ++ M).size by omega, ↓reduceIte]
    · exact absurd (by simp only [gpass, h1, ↓reduceIte]) (h (.term f fl) D.size)

/-- A pass that pauses on `D` passes on more input as a pass from where it
paused does. -/
theorem gpass_pause (D M : ByteArray) {gp gp' : GP} {p q : Nat} (hp : p ≤ D.size)
    (h : gpass D gp p = .inl (.pause gp' q)) : gpass (D ++ M) gp p = gpass (D ++ M) gp' q ∧ q ≤ D.size := by
  have hs : (D ++ M).size = D.size + M.size := ByteArray.size_append
  cases gp with
  | head =>
    simp only [gpass] at h
    repeat' (first | (cases h; done) | split at h)
    cases h; exact ⟨rfl, hp⟩
  | fields fl =>
    simp only [gpass] at h
    repeat' (first | (cases h; done) | split at h)
    cases h; exact ⟨rfl, hp⟩
  | counted f len fl =>
    simp only [gpass] at h
    by_cases h1 : p + len ≤ D.size <;> simp only [h1, ↓reduceIte] at h <;> cases h
    refine ⟨?_, Nat.le_refl _⟩
    simp only [gpass]
    by_cases h2 : p + len ≤ (D ++ M).size
    · simp only [h2, ↓reduceIte, show D.size + (p + len - D.size) = p + len by omega]
    · simp only [h2, show ¬ D.size + (p + len - D.size) ≤ (D ++ M).size by omega, ↓reduceIte,
        show D.size + (p + len - D.size) - (D ++ M).size = p + len - (D ++ M).size by omega]
  | term f fl =>
    simp only [gpass] at h
    by_cases h1 : zeroFrom D p < D.size <;> simp only [h1, ↓reduceIte] at h <;> cases h
    obtain ⟨-, hle, -, -⟩ := zeroFrom_spec D _ p rfl hp
    refine ⟨?_, Nat.le_refl _⟩
    simp only [gpass, zeroFrom_append_end D M hp (by omega)]

/-- A scan on more input stops where it stopped, unless it paused: then it goes
on as from where it paused. -/
theorem gloop_append (D M : ByteArray) (gp : GP) (p : Nat) (hp : p ≤ D.size) :
    (∀ g q, gloop D gp p = .pause g q → q ≤ D.size ∧ gloop (D ++ M) gp p = gloop (D ++ M) g q) ∧
      ((∀ g q, gloop D gp p ≠ .pause g q) → gloop (D ++ M) gp p = gloop D gp p) := by
  have hD := gloop_eq D gp p
  match h : gpass D gp p with
  | .inl (.pause g' q') =>
    rw [h] at hD
    dsimp only at hD
    obtain ⟨e, hq⟩ := gpass_pause D M hp h
    refine ⟨fun g q hg => ?_, fun hn => absurd hD (hn g' q')⟩
    rw [hD] at hg
    cases hg
    exact ⟨hq, by rw [gloop_eq (D ++ M) gp p, e, ← gloop_eq]⟩
  | .inl (.body p') =>
    rw [h] at hD
    dsimp only at hD
    refine ⟨fun g q hg => (by rw [hD] at hg; cases hg), fun _ => ?_⟩
    rw [gloop_eq (D ++ M) gp p, gpass_settled D M hp (by rw [h]; intro g q e; cases e), h, hD]
  | .inl .fail =>
    rw [h] at hD
    dsimp only at hD
    refine ⟨fun g q hg => (by rw [hD] at hg; cases hg), fun _ => ?_⟩
    rw [gloop_eq (D ++ M) gp p, gpass_settled D M hp (by rw [h]; intro g q e; cases e), h, hD]
  | .inr (g', p') =>
    rw [h] at hD
    dsimp only at hD
    have IH := gloop_append D M g' p' (gpass_le hp h)
    have hDM : gloop (D ++ M) gp p = gloop (D ++ M) g' p' := by
      rw [gloop_eq (D ++ M) gp p, gpass_settled D M hp (by rw [h]; intro g q e; cases e), h]
    refine ⟨fun g q hg => ?_, fun hn => ?_⟩
    · rw [hD] at hg
      obtain ⟨a, b⟩ := IH.1 g q hg
      exact ⟨a, by rw [hDM, b]⟩
    · rw [hDM, hD]
      exact IH.2 fun g q => by rw [← hD]; exact hn g q
termination_by rank gp
decreasing_by exact gpass_rank h

/-! ## Bytes before the scan -/

/-- Where a scan stops, counted from `k` bytes earlier. -/
def GR.shift (k : Nat) : GR → GR
  | .pause gp q => .pause gp (q + k)
  | .body p => .body (p + k)
  | .fail => .fail

theorem gpass_shift (A B : ByteArray) {gp : GP} {p : Nat} (hp : p ≤ B.size) :
    gpass (A ++ B) gp (p + A.size) = Sum.map (GR.shift A.size) (fun x => (x.1, x.2 + A.size)) (gpass B gp p) := by
  have hs : (A ++ B).size = B.size + A.size := by rw [ByteArray.size_append]; omega
  cases gp with
  | head =>
    by_cases h1 : B.size < p + 4
    · simp only [gpass, h1, show (A ++ B).size < p + A.size + 4 by omega, ↓reduceIte, Sum.map_inl, GR.shift]
    · have h3 : (A ++ B)[p + A.size + 3]! = B[p + 3]! := by
        rw [show p + A.size + 3 = p + 3 + A.size by omega]; exact get_shift A B (by omega)
      by_cases h2 : MemberOk B p
      · simp only [gpass, h1, show ¬ (A ++ B).size < p + 4 + A.size by omega, ↓reduceIte,
          (memberOk_shift A B (show p + 4 ≤ B.size by omega)).mpr h2, h2, h3, Sum.map_inr,
          show p + A.size + 4 = p + 4 + A.size by omega]
      · simp only [gpass, h1, show ¬ (A ++ B).size < p + A.size + 4 by omega, ↓reduceIte,
          memberOk_shift A B (show p + 4 ≤ B.size by omega), h2, Sum.map_inl, GR.shift]
  | fields fl =>
    by_cases h4 : fl.toNat &&& 4 ≠ 0
    · by_cases h1 : B.size < p + 2
      · simp only [gpass, h4, h1, show (A ++ B).size < p + A.size + 2 by omega, ne_eq, not_false_eq_true,
          ↓reduceIte, Sum.map_inl, GR.shift]
      · simp only [gpass, h4, h1, show ¬ (A ++ B).size < p + 2 + A.size by omega, ne_eq, not_false_eq_true,
          ↓reduceIte, Sum.map_inr, lev_shift A B (show p + 2 ≤ B.size by omega),
          show p + A.size + 2 = p + 2 + A.size by omega]
    · simp only [gpass, h4, ↓reduceIte]
      by_cases h8 : fl.toNat &&& 8 ≠ 0
      · simp only [h8, ne_eq, not_false_eq_true, ↓reduceIte, Sum.map_inr]
      by_cases h16 : fl.toNat &&& 16 ≠ 0
      · simp only [h8, h16, ne_eq, not_false_eq_true, ↓reduceIte, Sum.map_inr]
      by_cases h2 : fl.toNat &&& 2 ≠ 0
      · simp only [h8, h16, h2, ne_eq, not_false_eq_true, ↓reduceIte, Sum.map_inr]
      · simp only [h8, h16, h2, ↓reduceIte, Sum.map_inl, GR.shift]
  | counted f len fl =>
    by_cases h1 : p + len ≤ B.size
    · simp only [gpass, h1, show p + len + A.size ≤ (A ++ B).size by omega, ↓reduceIte, Sum.map_inr,
        show p + A.size + len = p + len + A.size by omega]
    · have e1 : p + A.size + len - (A ++ B).size = p + len - B.size := by omega
      simp only [gpass, h1, show ¬ p + A.size + len ≤ (A ++ B).size by omega, ↓reduceIte, Sum.map_inl, GR.shift,
        e1]
      rw [hs]
  | term f fl =>
    by_cases h1 : zeroFrom B p < B.size
    · simp only [gpass, zeroFrom_shift A B hp, h1, show zeroFrom B p + A.size < (A ++ B).size by omega,
        ↓reduceIte, Sum.map_inr, show zeroFrom B p + A.size + 1 = zeroFrom B p + 1 + A.size by omega]
    · simp only [gpass, zeroFrom_shift A B hp, h1, show ¬ zeroFrom B p + A.size < (A ++ B).size by omega,
        ↓reduceIte, Sum.map_inl, GR.shift]
      rw [hs]

/-- A scan from byte `p` of `B` stops, on `A ++ B`, where it stops on `B`,
past `A`. -/
theorem gloop_shift (A B : ByteArray) (gp : GP) (p : Nat) (hp : p ≤ B.size) :
    gloop (A ++ B) gp (p + A.size) = (gloop B gp p).shift A.size := by
  rw [gloop_eq, gloop_eq B, gpass_shift A B hp]
  match h : gpass B gp p with
  | .inl r => rfl
  | .inr (g, p') => exact gloop_shift A B g p' (gpass_le hp h)
termination_by rank gp
decreasing_by exact gpass_rank h

/-! ## Where a scan reaches the blocks, the spec's header ends -/

theorem gloop_step {D : ByteArray} {gp g : GP} {p q : Nat} (h : gpass D gp p = .inr (g, q)) :
    gloop D gp p = gloop D g q := by
  rw [gloop_eq, h]

theorem gloop_stop {D : ByteArray} {gp : GP} {p : Nat} {r : GR} (h : gpass D gp p = .inl r) : gloop D gp p = r := by
  rw [gloop_eq, h]

theorem gpass_body {D : ByteArray} {gp : GP} {p e : Nat} (h : gpass D gp p = .inl (.body e)) : e = p := by
  cases gp <;> simp only [gpass] at h <;> repeat' (first | (cases h; done) | split at h)
  all_goals (cases h; rfl)

theorem gloop_le (D : ByteArray) (gp : GP) (p : Nat) (hp : p ≤ D.size) {e : Nat} (h : gloop D gp p = .body e) :
    e ≤ D.size := by
  rw [gloop_eq] at h
  match hg : gpass D gp p with
  | .inl r =>
    rw [hg] at h
    dsimp only at h
    subst h
    rw [gpass_body hg]
    exact hp
  | .inr (g, q) =>
    rw [hg] at h
    exact gloop_le D g q (gpass_le hp hg) h
termination_by rank gp
decreasing_by exact gpass_rank hg

/-- FLG's field bits, past clearing FEXTRA. -/
theorem bits4 : ∀ fl : UInt8, (fl &&& ~~~4).toNat &&& 4 = 0 ∧ (fl &&& ~~~4).toNat &&& 8 = fl.toNat &&& 8 ∧
    (fl &&& ~~~4).toNat &&& 16 = fl.toNat &&& 16 ∧ (fl &&& ~~~4).toNat &&& 2 = fl.toNat &&& 2 := by decide

theorem bits8 : ∀ fl : UInt8, (fl &&& ~~~8).toNat &&& 4 = fl.toNat &&& 4 ∧ (fl &&& ~~~8).toNat &&& 8 = 0 ∧
    (fl &&& ~~~8).toNat &&& 16 = fl.toNat &&& 16 ∧ (fl &&& ~~~8).toNat &&& 2 = fl.toNat &&& 2 := by decide

theorem bits16 : ∀ fl : UInt8, (fl &&& ~~~16).toNat &&& 4 = fl.toNat &&& 4 ∧
    (fl &&& ~~~16).toNat &&& 8 = fl.toNat &&& 8 ∧ (fl &&& ~~~16).toNat &&& 16 = 0 ∧
    (fl &&& ~~~16).toNat &&& 2 = fl.toNat &&& 2 := by decide

theorem bits2 : ∀ fl : UInt8, (fl &&& ~~~2).toNat &&& 4 = fl.toNat &&& 4 ∧
    (fl &&& ~~~2).toNat &&& 8 = fl.toNat &&& 8 ∧ (fl &&& ~~~2).toNat &&& 16 = fl.toNat &&& 16 ∧
    (fl &&& ~~~2).toNat &&& 2 = 0 := by decide

/-- FHCRC, past the other fields. -/
theorem body_crc {D : ByteArray} {fl : UInt8} {p e : Nat} (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 = 0)
    (h16 : fl.toNat &&& 16 = 0) (h : gloop D (.fields fl) p = .body e) :
    e = if fl.toNat &&& 0x02 != 0 then p + 2 else p := by
  by_cases h2 : fl.toNat &&& 2 = 0
  · rw [gloop_stop (show gpass D (.fields fl) p = .inl (.body p) by simp [gpass, h4, h8, h16, h2])] at h
    cases h
    simp [h2]
  · obtain ⟨c4, c8, c16, c2⟩ := bits2 fl
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.counted 2 2 (fl &&& ~~~2), p) by
      simp [gpass, h4, h8, h16, h2])] at h
    by_cases hp : p + 2 ≤ D.size
    · rw [gloop_step (show gpass D (.counted 2 2 (fl &&& ~~~2)) p = .inr (.fields (fl &&& ~~~2), p + 2) by
          simp [gpass, hp]),
        gloop_stop (show gpass D (.fields (fl &&& ~~~2)) (p + 2) = .inl (.body (p + 2)) by
          simp only [gpass, c4, c8, c16, c2, h4, h8, h16, ne_eq, not_true_eq_false, ↓reduceIte])] at h
      cases h
      simp [h2]
    · rw [gloop_eq] at h
      simp [gpass, hp] at h

/-- FNAME or FCOMMENT, scanned to its zero byte. -/
theorem body_term {D : ByteArray} {f fl : UInt8} {p e : Nat} (hp : p ≤ D.size)
    (h : gloop D (.term f fl) p = .body e) :
    zeroFrom D p < D.size ∧ zeroTerminated D true p = .ok (some (D.extract p (zeroFrom D p)), zeroFrom D p + 1) ∧
      gloop D (.fields fl) (zeroFrom D p + 1) = .body e := by
  by_cases hz : zeroFrom D p < D.size
  · obtain ⟨a, b, c, d⟩ := zeroFrom_spec D _ p rfl hp
    rw [gloop_step (show gpass D (.term f fl) p = .inr (.fields fl, zeroFrom D p + 1) by simp [gpass, hz])] at h
    exact ⟨hz, (zt_on D a b c d).1 hz, h⟩
  · rw [gloop_eq] at h
    simp [gpass, hz] at h

/-- FCOMMENT, then FHCRC. -/
theorem body_comment {D : ByteArray} {fl : UInt8} {p e : Nat} (hp : p ≤ D.size) (h4 : fl.toNat &&& 4 = 0)
    (h8 : fl.toNat &&& 8 = 0) (h : gloop D (.fields fl) p = .body e) :
    ∃ v3 p3, zeroTerminated D (fl.toNat &&& 0x10 != 0) p = .ok (v3, p3) ∧
      e = if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3 := by
  by_cases h16 : fl.toNat &&& 16 = 0
  · exact ⟨none, p, by simp [zeroTerminated, h16, pure, Except.pure], body_crc h4 h8 h16 h⟩
  · obtain ⟨c4, c8, c16, c2⟩ := bits16 fl
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.term 16 (fl &&& ~~~16), p) by
      simp [gpass, h4, h8, h16])] at h
    obtain ⟨-, hzt, h⟩ := body_term hp h
    refine ⟨_, _, by rw [show (fl.toNat &&& 0x10 != 0) = true by simpa using h16]; exact hzt, ?_⟩
    rw [body_crc (by rw [c4, h4]) (by rw [c8, h8]) c16 h, c2]

/-- FNAME, then FCOMMENT and FHCRC. -/
theorem body_name {D : ByteArray} {fl : UInt8} {p e : Nat} (hp : p ≤ D.size) (h4 : fl.toNat &&& 4 = 0)
    (h : gloop D (.fields fl) p = .body e) :
    ∃ v2 p2 v3 p3, zeroTerminated D (fl.toNat &&& 0x08 != 0) p = .ok (v2, p2) ∧
      zeroTerminated D (fl.toNat &&& 0x10 != 0) p2 = .ok (v3, p3) ∧
      e = if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3 := by
  by_cases h8 : fl.toNat &&& 8 = 0
  · obtain ⟨v3, p3, h3, he⟩ := body_comment hp h4 h8 h
    exact ⟨none, p, v3, p3, by simp [zeroTerminated, h8, pure, Except.pure], h3, he⟩
  · obtain ⟨c4, c8, c16, c2⟩ := bits8 fl
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.term 8 (fl &&& ~~~8), p) by simp [gpass, h4, h8])] at h
    obtain ⟨hz, hzt, h⟩ := body_term hp h
    obtain ⟨v3, p3, h3, he⟩ := body_comment (by omega) (by rw [c4, h4]) c8 h
    rw [c16, c2] at *
    exact ⟨_, _, v3, p3, by rw [show (fl.toNat &&& 0x08 != 0) = true by simpa using h8]; exact hzt, h3, he⟩

/-- FEXTRA, then the rest. -/
theorem body_extra {D : ByteArray} {fl : UInt8} {p e : Nat} (hp : p ≤ D.size) (h : gloop D (.fields fl) p = .body e) :
    ∃ v1 p1 v2 p2 v3 p3, extraField D (fl.toNat &&& 0x04 != 0) p = .ok (v1, p1) ∧
      zeroTerminated D (fl.toNat &&& 0x08 != 0) p1 = .ok (v2, p2) ∧
      zeroTerminated D (fl.toNat &&& 0x10 != 0) p2 = .ok (v3, p3) ∧
      e = if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3 := by
  by_cases h4 : fl.toNat &&& 4 = 0
  · obtain ⟨v2, p2, v3, p3, h2, h3, he⟩ := body_name hp h4 h
    exact ⟨none, p, v2, p2, v3, p3, by simp [extraField, h4, pure, Except.pure], h2, h3, he⟩
  · obtain ⟨c4, c8, c16, c2⟩ := bits4 fl
    by_cases hs : D.size < p + 2
    · rw [gloop_eq] at h
      simp [gpass, h4, hs] at h
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.counted 4 (lev D p 2) (fl &&& ~~~4), p + 2) by
      simp [gpass, h4, hs])] at h
    by_cases hl : p + 2 + lev D p 2 ≤ D.size
    · rw [gloop_step (show gpass D (.counted 4 (lev D p 2) (fl &&& ~~~4)) (p + 2) =
        .inr (.fields (fl &&& ~~~4), p + 2 + lev D p 2) by simp [gpass, hl])] at h
      obtain ⟨v2, p2, v3, p3, h2, h3, he⟩ := body_name hl c4 h
      rw [c8, c16, c2] at *
      exact ⟨_, _, v2, p2, v3, p3, by
        rw [show (fl.toNat &&& 0x04 != 0) = true by simpa using h4]; exact extra_on D p (by omega), h2, h3, he⟩
    · rw [gloop_eq] at h
      simp [gpass, hl] at h

/-- A scan from byte 0 that reaches the blocks at `e` read the header the spec
reads, which ends at `e`. -/
theorem gloop_header {D : ByteArray} {e : Nat} (h : gloop D .head 0 = .body e) :
    ∃ hd, gzipHeader D 0 = .ok (hd, e) ∧ e ≤ D.size := by
  have hle := gloop_le D .head 0 (Nat.zero_le _) h
  by_cases hs : D.size < 0 + 4
  · rw [gloop_eq] at h
    simp [gpass, hs] at h
  by_cases hm : MemberOk D 0
  · rw [gloop_step (show gpass D .head 0 = .inr (.counted 0 6 D[0 + 3]!, 0 + 4) by simp [gpass, hs, hm])] at h
    by_cases h10 : 0 + 4 + 6 ≤ D.size
    · rw [gloop_step (show gpass D (.counted 0 6 D[0 + 3]!) (0 + 4) = .inr (.fields D[0 + 3]!, 0 + 4 + 6) by
        simp [gpass, h10])] at h
      obtain ⟨v1, p1, v2, p2, v3, p3, h1, h2, h3, he⟩ := body_extra h10 h
      rw [he] at hle ⊢
      exact ⟨_, gzipHeader_run D 0 (gzipFlags_ok D 0 (by omega) hm) h1 h2 h3, hle⟩
    · rw [gloop_eq] at h
      simp [gpass, h10] at h
  · rw [gloop_eq] at h
    simp [gpass, hs, hm] at h

/-! ## Where a scan fails, the spec's header does -/

theorem gpass_nohead {D : ByteArray} {gp : GP} {p : Nat} (hg : gp ≠ .head) :
    (∀ r, gpass D gp p = .inl r → r ≠ .fail) ∧ (∀ g q, gpass D gp p = .inr (g, q) → g ≠ .head) := by
  cases gp
  · exact absurd rfl hg
  all_goals
    refine ⟨fun r h => ?_, fun g q h => ?_⟩ <;> simp only [gpass] at h <;>
      repeat' (first | (cases h; done) | split at h)
    all_goals (cases h; nofun)

/-- Only the member's first four bytes fail a scan. -/
theorem gloop_nofail (D : ByteArray) (gp : GP) (p : Nat) (hg : gp ≠ .head) : gloop D gp p ≠ .fail := by
  rw [gloop_eq]
  match h : gpass D gp p with
  | .inl r => exact (gpass_nohead hg).1 r h
  | .inr (g, q) => exact gloop_nofail D g q ((gpass_nohead hg).2 g q h)
termination_by rank gp
decreasing_by exact gpass_rank h

/-- A scan from byte 0 fails where the spec's header does. -/
theorem gloop_fail {D : ByteArray} (h : gloop D .head 0 = .fail) (x) : gzipHeader D 0 ≠ .ok x := by
  rw [gloop_eq] at h
  by_cases hs : D.size < 0 + 4
  · simp [gpass, hs] at h
  by_cases hm : MemberOk D 0
  · simp only [gpass, hs, hm, ↓reduceIte] at h
    exact absurd h (gloop_nofail D _ _ nofun)
  · rw [gzipHeader_eq]
    rcases hf : gzipFlags D 0 with _ | f
    · simp [bind, Except.bind]
    · exact absurd hf (gzipFlags_bad D 0 (by omega) hm f)

/-! ## Where the spec's header ends within the input, a scan does -/

theorem gzipFlags_inv {D : ByteArray} {t f : Nat} (h : gzipFlags D t = .ok f) :
    t + 4 ≤ D.size ∧ MemberOk D t ∧ f = D[t + 3]!.toNat := by
  by_cases ht : t + 4 ≤ D.size
  · by_cases hm : MemberOk D t
    · rw [gzipFlags_ok D t ht hm] at h
      cases h
      exact ⟨ht, hm, rfl⟩
    · exact absurd h (gzipFlags_bad D t ht hm f)
  · have : ¬ t < D.size ∨ (t < D.size ∧ ¬ t + 1 < D.size) ∨ (t < D.size ∧ t + 1 < D.size ∧ ¬ t + 2 < D.size) ∨
        (t < D.size ∧ t + 1 < D.size ∧ t + 2 < D.size ∧ ¬ t + 3 < D.size) := by omega
    rcases this with h0 | ⟨h0, h1⟩ | ⟨h0, h1, h2⟩ | ⟨h0, h1, h2, h3⟩ <;>
      simp [gzipFlags, byteAt, bind, Except.bind, throw, throwThe, MonadExceptOf.throw, *] at h <;>
      repeat' (first | (cases h; done) | split at h)

/-- FNAME or FCOMMENT that the spec reads from `p` ends at its zero byte. -/
theorem whole_term {D : ByteArray} {p j : Nat} {v : Option ByteArray} (hp : p ≤ D.size)
    (h : zeroTerminated D true p = .ok (v, j)) : zeroFrom D p < D.size ∧ j = zeroFrom D p + 1 := by
  obtain ⟨a, b, c, d⟩ := zeroFrom_spec D _ p rfl hp
  by_cases hz : zeroFrom D p < D.size
  · rw [(zt_on D a b c d).1 hz] at h
    cases h
    exact ⟨hz, rfl⟩
  · exact absurd h ((zt_on D a b c d).2 (by omega) _)

theorem zt_off {D : ByteArray} {p j : Nat} {v : Option ByteArray} (h : zeroTerminated D false p = .ok (v, j)) :
    j = p := by
  simp only [zeroTerminated, Bool.false_eq_true, ↓reduceIte, pure, Except.pure, Except.ok.injEq, Prod.mk.injEq] at h
  exact h.2.symm

/-- FHCRC, past the other fields, where it ends within `D`. -/
theorem whole_crc {D : ByteArray} {fl : UInt8} {p : Nat} (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 = 0)
    (h16 : fl.toNat &&& 16 = 0) (hi : (if fl.toNat &&& 0x02 != 0 then p + 2 else p) ≤ D.size) :
    gloop D (.fields fl) p = .body (if fl.toNat &&& 0x02 != 0 then p + 2 else p) := by
  by_cases h2 : fl.toNat &&& 2 = 0
  · rw [gloop_stop (show gpass D (.fields fl) p = .inl (.body p) by simp [gpass, h4, h8, h16, h2])]
    simp [h2]
  · obtain ⟨c4, c8, c16, c2⟩ := bits2 fl
    have hp : p + 2 ≤ D.size := by simpa [h2] using hi
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.counted 2 2 (fl &&& ~~~2), p) by
        simp [gpass, h4, h8, h16, h2]),
      gloop_step (show gpass D (.counted 2 2 (fl &&& ~~~2)) p = .inr (.fields (fl &&& ~~~2), p + 2) by
        simp [gpass, hp]),
      gloop_stop (show gpass D (.fields (fl &&& ~~~2)) (p + 2) = .inl (.body (p + 2)) by
        simp only [gpass, c4, c8, c16, c2, h4, h8, h16, ne_eq, not_true_eq_false, ↓reduceIte])]
    simp [h2]

/-- FCOMMENT, then FHCRC, where they end within `D`. -/
theorem whole_comment {D : ByteArray} {fl : UInt8} {p p3 : Nat} {v3 : Option ByteArray} (hp : p ≤ D.size)
    (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 = 0)
    (hC : zeroTerminated D (fl.toNat &&& 0x10 != 0) p = .ok (v3, p3))
    (hi : (if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3) ≤ D.size) :
    gloop D (.fields fl) p = .body (if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3) := by
  by_cases h16 : fl.toNat &&& 16 = 0
  · rw [show (fl.toNat &&& 0x10 != 0) = false by simpa using h16] at hC
    rw [zt_off hC] at hi ⊢
    exact whole_crc h4 h8 h16 hi
  · obtain ⟨c4, c8, c16, c2⟩ := bits16 fl
    rw [show (fl.toNat &&& 0x10 != 0) = true by simpa using h16] at hC
    obtain ⟨hz, rfl⟩ := whole_term hp hC
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.term 16 (fl &&& ~~~16), p) by simp [gpass, h4, h8, h16]),
      gloop_step (show gpass D (.term 16 (fl &&& ~~~16)) p = .inr (.fields (fl &&& ~~~16), zeroFrom D p + 1) by
        simp [gpass, hz])]
    rw [← c2] at hi ⊢
    exact whole_crc (by rw [c4, h4]) (by rw [c8, h8]) c16 hi

/-- FNAME, then FCOMMENT and FHCRC, where they end within `D`. -/
theorem whole_name {D : ByteArray} {fl : UInt8} {p p2 p3 : Nat} {v2 v3 : Option ByteArray} (hp : p ≤ D.size)
    (h4 : fl.toNat &&& 4 = 0) (hN : zeroTerminated D (fl.toNat &&& 0x08 != 0) p = .ok (v2, p2))
    (hC : zeroTerminated D (fl.toNat &&& 0x10 != 0) p2 = .ok (v3, p3))
    (hi : (if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3) ≤ D.size) :
    gloop D (.fields fl) p = .body (if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3) := by
  by_cases h8 : fl.toNat &&& 8 = 0
  · rw [show (fl.toNat &&& 0x08 != 0) = false by simpa using h8] at hN
    rw [zt_off hN] at hC
    exact whole_comment hp h4 h8 hC hi
  · obtain ⟨c4, c8, c16, c2⟩ := bits8 fl
    rw [show (fl.toNat &&& 0x08 != 0) = true by simpa using h8] at hN
    obtain ⟨hz, rfl⟩ := whole_term hp hN
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.term 8 (fl &&& ~~~8), p) by simp [gpass, h4, h8]),
      gloop_step (show gpass D (.term 8 (fl &&& ~~~8)) p = .inr (.fields (fl &&& ~~~8), zeroFrom D p + 1) by
        simp [gpass, hz])]
    rw [← c16] at hC
    rw [← c2] at hi ⊢
    exact whole_comment (by omega) (by rw [c4, h4]) c8 hC hi

/-- FEXTRA, then the rest, where they end within `D`. -/
theorem whole_extra {D : ByteArray} {fl : UInt8} {p p1 p2 p3 : Nat} {v1 v2 v3 : Option ByteArray} (hp : p ≤ D.size)
    (hE : extraField D (fl.toNat &&& 0x04 != 0) p = .ok (v1, p1))
    (hN : zeroTerminated D (fl.toNat &&& 0x08 != 0) p1 = .ok (v2, p2))
    (hC : zeroTerminated D (fl.toNat &&& 0x10 != 0) p2 = .ok (v3, p3))
    (hi : (if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3) ≤ D.size) :
    gloop D (.fields fl) p = .body (if fl.toNat &&& 0x02 != 0 then p3 + 2 else p3) := by
  by_cases h4 : fl.toNat &&& 4 = 0
  · simp only [show (fl.toNat &&& 0x04 != 0) = false by simpa using h4, extraField, Bool.false_eq_true,
      ↓reduceIte, pure, Except.pure, Except.ok.injEq, Prod.mk.injEq] at hE
    rw [← hE.2] at hN
    exact whole_name hp h4 hN hC hi
  · obtain ⟨c4, c8, c16, c2⟩ := bits4 fl
    rw [show (fl.toNat &&& 0x04 != 0) = true by simpa using h4] at hE
    have hp2 : p + 2 ≤ D.size := by
      refine Nat.le_of_not_lt fun hs => ?_
      by_cases h0 : p < D.size <;>
        simp [extraField, byteAt, h0, show ¬ p + 1 < D.size by omega, bind, Except.bind] at hE
    rw [extra_on D p hp2] at hE
    cases hE
    have := zt_le _ _ _ hN
    have := zt_le _ _ _ hC
    have hl : p + 2 + lev D p 2 ≤ D.size := by split at hi <;> omega
    rw [gloop_step (show gpass D (.fields fl) p = .inr (.counted 4 (lev D p 2) (fl &&& ~~~4), p + 2) by
        simp [gpass, h4, show ¬ D.size < p + 2 by omega]),
      gloop_step (show gpass D (.counted 4 (lev D p 2) (fl &&& ~~~4)) (p + 2) =
        .inr (.fields (fl &&& ~~~4), p + 2 + lev D p 2) by simp [gpass, hl])]
    rw [← c8] at hN
    rw [← c16] at hC
    rw [← c2] at hi ⊢
    exact whole_name (by omega) c4 hN hC hi

/-- A header the spec reads from byte 0 and ends within `D`, a scan from byte 0
reads whole, reaching the blocks where it ends. -/
theorem gloop_whole {D : ByteArray} {hd : GzipHeader} {i : Nat} (h : gzipHeader D 0 = .ok (hd, i))
    (hi : i ≤ D.size) : gloop D .head 0 = .body i := by
  have h10 := TranslatedDecompress.gzipHeader_end h
  simp only [gzipHeader, bind, Except.bind] at h
  rcases hF : gzipFlags D 0 with _ | flg <;> simp only [hF, reduceCtorEq] at h
  rcases hE : extraField D (flg &&& 0x04 != 0) (0 + 10) with _ | ⟨v1, p1⟩ <;> simp only [hE, reduceCtorEq] at h
  rcases hN : zeroTerminated D (flg &&& 0x08 != 0) p1 with _ | ⟨v2, p2⟩ <;> simp only [hN, reduceCtorEq] at h
  rcases hC : zeroTerminated D (flg &&& 0x10 != 0) p2 with _ | ⟨v3, p3⟩ <;>
    simp only [hC, reduceCtorEq, pure, Except.pure, Except.ok.injEq, Prod.mk.injEq] at h
  obtain ⟨h4, hm, rfl⟩ := gzipFlags_inv hF
  rw [← h.2] at hi ⊢
  rw [gloop_step (show gpass D .head 0 = .inr (.counted 0 6 D[0 + 3]!, 0 + 4) by
      simp [gpass, show ¬ D.size < 0 + 4 by omega, hm]),
    gloop_step (show gpass D (.counted 0 6 D[0 + 3]!) (0 + 4) = .inr (.fields D[0 + 3]!, 0 + 4 + 6) by
      simp [gpass, show 0 + 4 + 6 ≤ D.size by omega])]
  exact whole_extra (by omega) hE hN hC hi

/-! ## The spec's run of a gzip member -/

/-- The spec's run of a gzip member at byte 0 of `x`, under the window `W`: the
blocks past a header the scan reads whole; an error other than running out of
input where it fails; and running out of input where it pauses. -/
def grun (W : Nat) (x : ByteArray) : Zlib.Result Unit :=
  match gloop x .head 0 with
  | .body p => Zlib.Resume.rest ⟨x, W⟩ ⟨p * 8, .empty⟩
  | .fail => .error (.header "member start") ⟨0, .empty⟩
  | .pause _ _ => .error .truncated ⟨0, .empty⟩

/-- What `grun` writes from `x`, it writes as the start of what it writes from
`x` followed by any more, however either run ends. -/
theorem grun_pre (W : Nat) (x y : ByteArray) :
    ∃ v, (Result.state (grun W (x ++ y))).out = (Result.state (grun W x)).out ++ v := by
  obtain ⟨-, hset⟩ := gloop_append x y .head 0 (Nat.zero_le _)
  unfold grun
  rcases hx : gloop x .head 0 with ⟨g, q⟩ | p | _
  · exact ⟨_, ByteArray.empty_append.symm⟩
  · rw [hset (by rw [hx]; intro g q e; cases e), hx]
    exact Zlib.Prefix.rest_pre x y W _
  · exact ⟨_, ByteArray.empty_append.symm⟩

/-- A run of `grun` that ends within `x` ends the same within `x` followed by
any more. -/
theorem grun_ext (W : Nat) (x : ByteArray) (st : Zlib.State) (h : grun W x = .ok () st) (y : ByteArray) :
    grun W (x ++ y) = .ok () st := by
  obtain ⟨-, hset⟩ := gloop_append x y .head 0 (Nat.zero_le _)
  unfold grun at h ⊢
  rcases hx : gloop x .head 0 with ⟨g, q⟩ | p | _ <;> rw [hx] at h
  · cases h
  · rw [hset (by rw [hx]; intro g q e; cases e), hx]
    exact Zlib.Resume.rest_ext.ok h
  · cases h

/-- Where `grun` ends on `x` with its trailer read as `Done` says, the spec's
gzip member at byte 0 writes what it wrote and ends past the trailer, under
any window `W` within the 32 KiB the spec reads it under. -/
theorem grun_gzipAt {W : Nat} {x : ByteArray} {st : Zlib.State} {z : TranslatedInflateBlocks.IS}
    (h : grun W x = .ok () st) (hW : W ≤ 32768)
    (hD : Done .Gzip x ((st.pos + 7) / 8) st.out (UInt32.ofNat st.out.size) z) :
    gzipAt x 0 = .ok (st.out, (st.pos + 7) / 8 + 8) := by
  unfold grun at h
  split at h
  · rename_i p hp
    obtain ⟨hd, hH, hi⟩ := gloop_header hp
    obtain ⟨-, hD | ⟨-, hq, hck⟩⟩ := hD
    · cases hD
    simp only [trLen] at hq
    rw [← Zlib.Resume.inflateRun_rest] at h
    rw [gzipAt_run x 0 hH hi, Zlib.Window.inflateRun_widens hW h]
    simp only [trRes, chkOf] at hck
    by_cases h1 : crc32 st.out = UInt32.ofNat (lev x ((st.pos + 7) / 8) 4)
    · by_cases h2 : UInt32.ofNat st.out.size = UInt32.ofNat (lev x ((st.pos + 7) / 8 + 4) 4)
      · simp [u32le_ok x _ (show (st.pos + 7) / 8 + 4 ≤ x.size by omega),
          u32le_ok x _ (show (st.pos + 7) / 8 + 4 + 4 ≤ x.size by omega), ← h1, ← h2, bind, Except.bind, pure,
          Except.pure]
      · simp [h1, h2] at hck
    · simp [h1] at hck
  all_goals cases h

/-- A run of `grun` that fails within `x` for a reason other than running out
of it fails within `x` followed by any more. -/
theorem grun_settled (W : Nat) (x y : ByteArray) (e : Error) (s : Zlib.State) (h : grun W x = .error e s)
    (ht : e ≠ .truncated) (s' : Zlib.State) : grun W (x ++ y) ≠ .ok () s' := by
  intro h'
  obtain ⟨-, hset⟩ := gloop_append x y .head 0 (Nat.zero_le _)
  unfold grun at h h'
  rcases hx : gloop x .head 0 with ⟨g, q⟩ | p | _ <;> rw [hx] at h
  · cases h
    exact ht rfl
  · rw [hset (by rw [hx]; intro g q e; cases e), hx] at h'
    dsimp only at h h'
    have hf : e ≠ .outOfFuel := fun hf => (Zlib.Fuel.inflateAt_fuel x p W).1
      (by simp [inflateAt, Zlib.Resume.inflateRun_rest, h, hf])
    rw [Zlib.Resume.rest_ext x y _ _ (by rw [h]; exact ⟨ht, hf⟩), h] at h'
    cases h'
  · rw [hset (by rw [hx]; intro g q e; cases e), hx] at h'
    cases h'

/-- Where the spec's gzip member at byte 0 of `x` decodes under a window `W`,
`grun` under `W` ends on `x` with what it wrote and the trailer past it whole and
checking. -/
theorem gzipAt_grun {x out : ByteArray} {W n : Nat} (h : gzipAt x 0 W = .ok (out, n)) :
    ∃ st, grun W x = .ok () st ∧ st.out = out ∧ TrOk .Gzip x st := by
  rcases hh : gzipHeader x 0 with e | ⟨hd, i⟩
  · simp [gzipAt, gzipHeaderEnd_eq, hh, bind, Except.bind] at h
  have hi : i ≤ x.size := Nat.le_of_not_lt fun hlt =>
    gzipAt_past x 0 (fun hd' i' h' => by rw [hh] at h'; cases h'; exact hlt) _ h
  rw [gzipAt_run x 0 hh hi] at h
  rcases hR : inflateRun x i W with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> simp only [hR, reduceCtorEq] at h
  obtain ⟨h1, h2, h3⟩ := tail_ok x st.out _ _ h
  have h8 := TranslatedDecompress.u32le_end h2
  rw [u32le_ok x _ (by omega), Except.ok.injEq] at h1 h2
  refine ⟨st, ?_, (Prod.mk.inj h3).1.symm, .inr ⟨by simp only [trLen]; omega, ?_⟩⟩
  · unfold grun
    rw [gloop_whole hh hi]
    rw [Zlib.Resume.inflateRun_rest] at hR
    exact hR
  · simp [trRes, chkOf, h1, h2]

end TranslatedInflateGzipScan
