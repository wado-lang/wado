import TranslatedInflateDynamicLens

/-!
# `read_dynamic_tables` builds the tables of the spec's `dynamicTables`

`rdtTables` builds the literal/length and distance tables from the lengths
the loops read, and fails where the spec's checks do.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun TranslatedInflateDecode
  TranslatedInflateTableEdge TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTablePre
  TranslatedInflateSymbol TranslatedInflateTableSort
namespace TranslatedInflateDynamic

/-- `dynTail` past the code lengths: the two codes, checked. -/
def tabTail (hlit hdist : Nat) (lengths : Array Nat) : Dec (Huffman × Huffman) := do
  let litLengths := lengths.extract 0 hlit
  if litLengths[256]! == 0 then throw .missingEndOfBlock
  let lit := Huffman.ofLengths litLengths
  let dist := Huffman.ofLengths (lengths.extract hlit (hlit + hdist))
  lit.check false
  if dist.used != 0 then dist.check true
  return (lit, dist)

theorem dynTail_eq (hlit hdist : Nat) (cl : Array Nat) :
    dynTail hlit hdist cl = (do
      (Huffman.ofLengths cl).check false
      let lengths ← readLengths (Huffman.ofLengths cl) (hlit + hdist) ((← bitsLeft) + 1) #[]
      tabTail hlit hdist lengths) := rfl

theorem extract_lens (acc : Array Nat) (la : Array UInt16) (lo n : Nat) (h : lo + n ≤ acc.size)
    (hpre : ∀ k, k < acc.size → la[k]!.toNat = acc[k]!) : acc.extract lo (lo + n) = lensOf la lo n := by
  apply Array.ext
  · simp only [Array.size_extract, lensOf_size]; omega
  · intro i h1 h2
    rw [lensOf_size] at h2
    rw [← getElem!_pos _ i h1, ← getElem!_pos _ i (by rw [lensOf_size]; exact h2), lensOf_get la lo n i h2,
      hpre (lo + i) (by omega), getElem!_pos _ i h1, Array.getElem_extract, getElem!_pos acc _ (by omega)]

theorem check_cases (h : Huffman) (d : Bool) (env : Env) (s : Zlib.State) :
    h.check d env s = .ok ((), s) ∨ ∃ e, h.check d env s = .error e := by
  simp only [Huffman.check]
  split
  · exact .inr ⟨_, rfl⟩
  · split
    · exact .inl rfl
    · exact .inr ⟨_, rfl⟩

/-- The distance table as `inflate_table` left it at `dts`, by the three
outcomes that leave a status of 0. -/
def DistTab (la wd : Array UInt16) (nlen ndist dts : Nat) (dB : Int32) (Q : Nat) (mem : Mem) : Prop :=
  (Complete 2 6 la nlen ndist wd ∧ dB = Int32.ofNat (rootOf 6 (cntOf la nlen ndist)) ∧
      Words Q (tabOf 2 6 dts la nlen ndist wd) mem) ∨
    (offOf (cntOf la nlen ndist) 16 = 0 ∧ dB = Int32.ofNat 1 ∧
      Words Q (fun j => if j = dts + 1 then some invalid else if j = dts then some invalid else none) mem) ∨
    (offOf (cntOf la nlen ndist) 16 = 1 ∧ cntOf la nlen ndist 1 = 1)

/-- Where `inflate_table` starts the literal/length table's successor. -/
def litEnd (la wl : Array UInt16) (nlen : Nat) : Nat :=
  (run (paramsOf 1 9 0 (cntOf la 0 nlen) (workArr la 0 (cntOf la 0 nlen) wl nlen)) (cntOf la 0 nlen)
    (offOf (cntOf la 0 nlen) 16)).used

/-- What `read_dynamic_tables` leaves, by the spec's answer `Rs`: an error
where the spec reports one; otherwise the spec's two codes, the
literal/length table complete at 0 and the distance table after it, under the
frame `Fr`. -/
def DynPost (st : State) (data out : ByteArray) (Q : Nat) (Fr : Mem → Prop)
    (Rs : Except Zlib.Error ((Huffman × Huffman) × Zlib.State)) : Unit' × State → Mem → Prop
  | (.Err _, _), _ => ∃ e, Rs = .error e
  | (.Ok, st'), mem => ∃ (la wl : Array UInt16) (wk : L16) (nlen ndist pos' b' : Nat) (dB : Int32),
      Rs = .ok ((Huffman.ofLengths (lensOf la 0 nlen), Huffman.ofLengths (lensOf la nlen ndist)), ⟨pos', out⟩) ∧
      Fits data pos' b' ∧
      st' = { seek { st with lens := { repr := la, used := Int32.ofNat 320 }, work := wk } data pos' b' with
        lencode_off := Int32.ofNat 0, lenbits := Int32.ofNat (rootOf 9 (cntOf la 0 nlen)),
        distcode_off := Int32.ofNat (litEnd la wl nlen), distbits := dB } ∧
      Complete 1 9 la 0 nlen wl ∧ Words Q (tabOf 1 9 0 la 0 nlen wl) mem ∧ Fr mem ∧
      DistTab la (workArr la 0 (cntOf la 0 nlen) wl nlen) nlen ndist (litEnd la wl nlen) dB Q mem

/-- A store into a table leaves the words at other indices. -/
theorem Words.stored_other {P k v : Nat} {f : Nat → Option Nat} {mem mem' : Mem}
    (hs : Stored (P + 4 * k) 4 v mem mem') (hk : f k = none) (h : Words P f mem) : Words P f mem' := by
  obtain ⟨hsz, -, -, -, -, hj⟩ := hs
  intro j u hu
  have hjk : j ≠ k := fun e => by subst e; rw [hk] at hu; cases hu
  obtain ⟨h1, h2, h3⟩ := h j u hu
  refine ⟨by omega, h2, fun t ht => ?_⟩
  · have := hj (P + 4 * j + t)
    simp only [show ¬ (P + 4 * k ≤ P + 4 * j + t ∧ P + 4 * j + t < P + 4 * k + 4) by omega, ↓reduceIte] at this
    rw [this.1, this.2]
    exact h3 t ht

/-- A length in `1..15` makes a code. -/
theorem offOf_pos (la : Array UInt16) (lo n s : Nat) (hs : s < n) (h1 : 1 ≤ la[lo + s]!.toNat)
    (h15 : la[lo + s]!.toNat ≤ 15) : 0 < offOf (cntOf la lo n) 16 := by
  have := cntOf_lt la lo s n hs
  have e1 := offOf_le (cntOf la lo n) (la[lo + s]!.toNat + 1) 16 (by omega)
  rw [offOf_succ _ _ h1] at e1
  omega

/-- One code of length 1 asks for no more codes than there are. -/
theorem one_lft (c : Nat → Nat) (hone : offOf c 16 = 1) (hc1 : c 1 = 1) : ∀ D, D ≤ 15 → 0 ≤ lft c D := by
  have hz := (one_facts c hone hc1).1
  have : ∀ D, D ≤ 15 → 1 ≤ lft c D := by
    intro D
    induction D with
    | zero => intro _; simp [lft]
    | succ D ih =>
      intro hD
      have := ih (by omega)
      by_cases h0 : D = 0
      · subst h0; simp only [lft, hc1]; omega
      · simp only [lft, hz (D + 1) (by omega) hD]; omega
  exact fun D hD => by have := this D hD; omega

theorem seek_stL_codes (st0 : State) (la : Array UInt16) (data : ByteArray) (pos b : Nat) :
    (seek (stL st0 la) data pos b).codes = st0.codes := rfl

theorem seek_stL_work (st0 : State) (la : Array UInt16) (data : ByteArray) (pos b : Nat) :
    (seek (stL st0 la) data pos b).work = st0.work := rfl

theorem tables_reaches (st0 : State) (data : ByteArray) (w : Nat) (out : ByteArray) (la wl : Array UInt16)
    (acc : Array Nat) (nlen ndist pos b F Q : Nat) (Fr : Mem → Prop)
    (hla : la.size = 320) (hacc : acc.size = nlen + ndist)
    (hpre : ∀ k, k < nlen + ndist → la[k]!.toNat = acc[k]! ∧ acc[k]! < 16)
    (hn1 : 257 ≤ nlen) (hn1' : nlen ≤ 286) (hn2 : 1 ≤ ndist) (hn2' : ndist ≤ 32)
    (hw : st0.work = { repr := wl, used := Int32.ofNat 288 }) (hwl : wl.size = 288)
    (hq : st0.codes.block.ptr = Int32.ofNat Q) (hql : st0.codes.len = Int32.ofNat 1450)
    (hFr : Framed Q 0 1450 Fr) (hF : 2 ^ 16 < F) (hf : Fits data pos b) :
    Reaches F (rdtTables (seek (stL st0 la) data pos b) (Int32.ofNat nlen) (Int32.ofNat ndist))
      (Tbl Q 1450 (fun _ => none) Fr) (DynPost st0 data out Q Fr (tabTail nlen ndist acc ⟨data, w⟩ ⟨pos, out⟩)) := by
  have hlitE : acc.extract 0 nlen = lensOf la 0 nlen := by
    simpa using extract_lens acc la 0 nlen (by omega) (fun k hk => (hpre k (by omega)).1)
  have hdistE : acc.extract nlen (nlen + ndist) = lensOf la nlen ndist :=
    extract_lens acc la nlen ndist (by omega) (fun k hk => (hpre k (by omega)).1)
  have h256 : (lensOf la 0 nlen)[256]! = la[256]!.toNat := by rw [lensOf_get la 0 nlen 256 (by omega)]
  simp only [tabTail, hlitE, hdistE, h256]
  simp only [rdtTables, seek_stL_lens, i32_lit]
  refine Reaches.bind_yields (get_yields la 320 hla (by decide) 256 F (by omega) _) (fun _ _ => trivial) ?_
  by_cases hz : la[256]! = 0
  · simp only [hz, beq_self_eq_true, ↓reduceIte]
    refine Reaches.of_yields (Yields.pure _ _ (fun _ => True)) (fun _ _ => trivial) (fun mem _ => ⟨.missingEndOfBlock, ?_⟩)
    simp only [UInt16.toNat_zero]
    rfl
  have hz' : la[256]!.toNat ≠ 0 := fun e => hz (UInt16.toNat_inj.mp (by simpa using e))
  simp only [beq_iff_eq, hz, ↓reduceIte, hz', «core:zlib/LENS_TYPE», «core:zlib/DISTS_TYPE», pure_bind,
    seek_stL_codes, seek_stL_work, hw, i32_lit]
  have hl16 : ∀ s, s < nlen → la[0 + s]!.toNat < 16 := fun s hs => by
    rw [Nat.zero_add, (hpre s (by omega)).1]; exact (hpre s (by omega)).2
  refine Reaches.bind (inflate_table_cases 1 (by decide) la 320 0 nlen st0.codes 0 9 wl 288 F Q 1450 Fr hla
    (by decide) (by omega) (by omega) hl16 (by simp; omega) hwl (by decide) (by omega) (by decide)
    (.inr (.inl ⟨rfl, rfl, .inl hn1'⟩)) hq hql (by decide) (by decide) hF hFr) ?_
  rintro ⟨r, t', wa'⟩ mem ⟨rfl, hcase⟩
  have h256p := offOf_pos la 0 nlen 256 (by omega) (by rw [Nat.zero_add]; omega)
    (by rw [Nat.zero_add]; have := hl16 256 (by omega); rw [Nat.zero_add] at this; omega)
  rcases hcase with ⟨hC, rfl, rfl, hm⟩ | ⟨h0, -, -⟩ | ⟨h12, -⟩ | ⟨hbad, -, hr1, -⟩
  rotate_left
  · omega
  · exact absurd h12 (by decide)
  · obtain ⟨r1, r2, r3⟩ := r
    dsimp only at hr1
    subst hr1
    simp only [show ((-1 : Int32) != Int32.ofNat 0) = true by decide, ↓reduceIte]
    refine ⟨_, mem, rfl, ?_⟩
    have hck : ¬ (Huffman.ofLengths (lensOf la 0 nlen)).check false ⟨data, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos, out⟩) :=
      fun h => hbad (by simpa [CheckOk] using (check_ok_iff la 0 nlen false _ _).1 h)
    rcases check_cases (Huffman.ofLengths (lensOf la 0 nlen)) false ⟨data, w⟩ ⟨pos, out⟩ with h | ⟨e, h⟩
    · exact absurd h hck
    · exact ⟨e, by rw [dec_bind, h]⟩
  simp only [i32_add, Nat.zero_add]
  have hlu := hC.used_le 0
  simp only [enoughOf, ↓reduceIte] at hlu
  have hdom := run_dom (paramsOf 1 9 0 (cntOf la 0 nlen) (workArr la 0 (cntOf la 0 nlen) wl nlen)) (cntOf la 0 nlen)
    (offOf (cntOf la 0 nlen) 16)
  let Fr' : Mem → Prop := fun m => Fr m ∧ Words Q (tabOf 1 9 0 la 0 nlen wl) m
  have hFr' : Framed Q (litEnd la wl nlen) 1450 Fr' := by
    intro k v m m' hlo hk hs ⟨hFm, hWm⟩
    refine ⟨hFr k v m m' (Nat.zero_le _) hk hs hFm, Words.stored_other hs ?_ hWm⟩
    cases e : tabOf 1 9 0 la 0 nlen wl k with
    | none => rfl
    | some u =>
      have := (hdom.2.2.2 k u e).2
      rw [show (paramsOf 1 9 0 (cntOf la 0 nlen) (workArr la 0 (cntOf la 0 nlen) wl nlen)).ts = 0 from rfl] at this
      simp only [litEnd] at hlo
      omega
  have hl16d : ∀ s, s < ndist → la[nlen + s]!.toNat < 16 := fun s hs => by
    rw [(hpre (nlen + s) (by omega)).1]; exact (hpre (nlen + s) (by omega)).2
  refine Reaches.bind (inflate_table_cases 2 (by decide) la 320 nlen ndist st0.codes (litEnd la wl nlen) 6
    (workArr la 0 (cntOf la 0 nlen) wl nlen) 288 F Q 1450 Fr' hla (by decide) (by omega) (by omega) hl16d
    (by simp; omega) (by rw [workArr_size, hwl]) (by decide) (by omega) (by decide)
    (.inr (.inr ⟨rfl, .inl ⟨rfl, hn2'⟩⟩)) hq hql (by simp only [litEnd, show enoughOf 2 = 598 from rfl]; omega)
    (by decide) hF hFr') ?_
    mem ⟨hm.1, hm.2.1, hm.2.2.1, fun _ _ e => absurd e (by simp), hm.2.2.2.2, hm.2.2.2.1⟩
  rintro ⟨r, t', wa''⟩ mem' ⟨rfl, hcase⟩
  have hlitok : (Huffman.ofLengths (lensOf la 0 nlen)).check false ⟨data, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos, out⟩) :=
    (check_ok_iff la 0 nlen false _ _).2 ⟨hC.hok, .inl hC.hzero⟩
  simp only [dec_bind, hlitok, used_eq]
  rcases hcase with ⟨hCd, rfl, rfl, hmd⟩ | ⟨h0, rfl, hmd⟩ | ⟨-, hone, hc1, hr0, hmd⟩ | ⟨hbad, hpos, hr1, -⟩
  · have hdok : (Huffman.ofLengths (lensOf la nlen ndist)).check true ⟨data, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos, out⟩) :=
      (check_ok_iff la nlen ndist true _ _).2 ⟨hCd.hok, .inl hCd.hzero⟩
    simp only [bne_iff_ne, ne_eq, show ¬ offOf (cntOf la nlen ndist) 16 = 0 by have := hCd.hpos; omega,
      not_false_eq_true, ↓reduceIte]
    exact ⟨_, mem', rfl, la, wl,
      { repr := workArr la nlen (cntOf la nlen ndist) (workArr la 0 (cntOf la 0 nlen) wl nlen) ndist,
        used := Int32.ofNat 288 }, nlen, ndist, pos, b, _, by rw [dec_bind, hdok]; rfl, hf, rfl, hC,
      hmd.2.2.2.2.2, hmd.2.2.2.2.1, .inl ⟨hCd, rfl, hmd.2.2.2.1⟩⟩
  · simp only [h0, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte]
    exact ⟨_, mem', rfl, la, wl, wa'', nlen, ndist, pos, b, _, rfl, hf, rfl, hC, hmd.2.2.2.2.2, hmd.2.2.2.2.1,
      .inr (.inl ⟨h0, rfl, hmd.2.2.2.1⟩)⟩
  · obtain ⟨r1, r2, r3⟩ := r
    dsimp only at hr0
    subst hr0
    have hdok : (Huffman.ofLengths (lensOf la nlen ndist)).check true ⟨data, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos, out⟩) :=
      (check_ok_iff la nlen ndist true _ _).2 ⟨one_lft _ hone hc1, .inr ⟨rfl, hone, hc1⟩⟩
    simp only [hone, show ((1 : Nat) != 0) = true by decide, ↓reduceIte]
    exact ⟨_, mem', rfl, la, wl, wa'', nlen, ndist, pos, b, r2, by rw [dec_bind, hdok]; rfl, hf, rfl, hC,
      hmd.2.2.2.2.2, hmd.2.2.2.2.1, .inr (.inr ⟨hone, hc1⟩)⟩
  · obtain ⟨r1, r2, r3⟩ := r
    dsimp only at hr1
    subst hr1
    simp only [show ((-1 : Int32) != Int32.ofNat 0) = true by decide, ↓reduceIte]
    refine ⟨_, mem', rfl, ?_⟩
    have hck : ¬ (Huffman.ofLengths (lensOf la nlen ndist)).check true ⟨data, w⟩ ⟨pos, out⟩ = .ok ((), ⟨pos, out⟩) :=
      fun h => hbad (by simpa [CheckOk] using (check_ok_iff la nlen ndist true _ _).1 h)
    simp only [show (offOf (cntOf la nlen ndist) 16 != 0) = true by simp; omega, ↓reduceIte]
    rcases check_cases (Huffman.ofLengths (lensOf la nlen ndist)) true ⟨data, w⟩ ⟨pos, out⟩ with h | ⟨e, h⟩
    · exact absurd h hck
    · exact ⟨e, by rw [dec_bind, h]⟩

end TranslatedInflateDynamic
