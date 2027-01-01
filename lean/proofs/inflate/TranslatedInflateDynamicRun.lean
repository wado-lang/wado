import TranslatedInflateDynamicLens

/-!
# `read_dynamic_tables` builds the tables of the spec's `dynamicTables`

`rdtTables` builds the literal/length and distance tables from the lengths
the loops read, and fails where the spec's checks do.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun TranslatedInflateDecode
  TranslatedInflateTableEdge TranslatedInflateTableHuffman TranslatedInflateTableMain TranslatedInflateTablePre
  TranslatedInflateSymbol TranslatedInflateTableSort
open Zlib.Canonical (lft)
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
    h.check d env s = .ok () s ∨ ∃ e, e ≠ .truncated ∧ h.check d env s = .error e s := by
  simp only [Huffman.check]
  split
  · exact .inr ⟨.oversubscribedCode, nofun, rfl⟩
  · split
    · exact .inl rfl
    · exact .inr ⟨.incompleteCode, nofun, rfl⟩

/-- The distance table as `inflate_table` left it at `dts`. -/
def DistTab (la wd : Array UInt16) (nlen ndist dts : Nat) (dB : Int32) (Q : Nat) (mem : Mem) : Prop :=
  DistOk 6 la nlen ndist wd ∧ dB = Int32.ofNat (distRoot 6 (cntOf la nlen ndist)) ∧
    Words Q (distWords 6 dts la nlen ndist wd) mem

/-- Where `inflate_table` starts the literal/length table's successor. -/
def litEnd (la wl : Array UInt16) (nlen : Nat) : Nat :=
  (run (paramsOf 1 9 0 (cntOf la 0 nlen) (workArr la 0 (cntOf la 0 nlen) wl nlen)) (cntOf la 0 nlen)
    (offOf (cntOf la 0 nlen) 16)).used

/-- `st` with the lengths `la` and the work array `wr`. -/
def withArrs (st : State) (la wr : Array UInt16) : State :=
  { st with lens := { repr := la, used := Int32.ofNat 320 }, work := { repr := wr, used := Int32.ofNat 288 } }

/-- What a table read cut short by the input leaves of the state `st` it
started from: the input's end, `fixed`, and the arrays at their sizes. -/
structure Short (st st' : State) : Prop where
  he : st'.«end» = st.«end»
  hfx : st'.fixed = st.fixed
  ha : Arrs st'

/-- What `read_dynamic_tables` leaves, by the spec's answer `Rs`: an error
where the spec reports one, short input where the spec runs out of it, the
input ending before bit `B`; otherwise the spec's two codes, the
literal/length table complete at 0 and the distance table after it, under the
frame `Fr`; on the piece of the input from byte `a`. -/
def DynPost (st : State) (data : ByteArray) (a : Nat) (out : ByteArray) (Q : Nat) (Fr : Mem → Prop) (B : Nat)
    (Rs : Zlib.Result (Huffman × Huffman)) : Unit' × State → Mem → Prop
  | (.Err werr, st'), mem => st'.codes = st.codes ∧ st'.«$moved» = st.«$moved» ∧ Fr mem ∧
      (werr = .TruncatedDeflateData → Short st st' ∧ data.size * 8 < B) ∧
      ∃ e s, Rs = .error e s ∧ (e = .truncated → werr = .TruncatedDeflateData)
  | (.Ok, st'), mem => ∃ (la wl wr : Array UInt16) (nlen ndist pos' b' : Nat) (dB : Int32),
      Rs = .ok (Huffman.ofLengths (lensOf la 0 nlen), Huffman.ofLengths (lensOf la nlen ndist)) ⟨pos', out⟩ ∧
      FitsIn data a pos' b' ∧ 8 * a ≤ pos' + b' ∧ b' < 8 ∧ la.size = 320 ∧ wr.size = 288 ∧
      st' = { seekIn (withArrs st la wr) data a pos' b' with
        lencode_off := Int32.ofNat 0, lenbits := Int32.ofNat (rootOf 9 (cntOf la 0 nlen)),
        distcode_off := Int32.ofNat (litEnd la wl nlen), distbits := dB } ∧
      Complete 1 9 la 0 nlen wl ∧ Words Q (tabOf 1 9 0 la 0 nlen wl) mem ∧ Fr mem ∧
      DistTab la (workArr la 0 (cntOf la 0 nlen) wl nlen) nlen ndist (litEnd la wl nlen) dB Q mem

/-- A store into a table leaves the words at other indices. -/
theorem Words.stored_other {P k v : Nat} {f : Nat → Option Nat} {mem mem' : Mem}
    (hs : Stored (P + 4 * k) 4 v mem mem') (hk : f k = none) (h : Words P f mem) : Words P f mem' :=
  Wado.Words.stored_other hs (fun j u hu => by
    have hjk : j ≠ k := fun e => by subst e; rw [hk] at hu; cases hu
    omega) h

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

theorem seekIn_stL_codes (st0 : State) (la : Array UInt16) (data : ByteArray) (a pos b : Nat) :
    (seekIn (stL st0 la) data a pos b).codes = st0.codes := rfl

theorem seekIn_stL_work (st0 : State) (la : Array UInt16) (data : ByteArray) (a pos b : Nat) :
    (seekIn (stL st0 la) data a pos b).work = st0.work := rfl

theorem tables_reaches (st0 : State) (data : ByteArray) (w : Nat) (out : ByteArray) (la wl : Array UInt16)
    (acc : Array Nat) (nlen ndist a pos b F Q : Nat) (Fr : Mem → Prop) {B : Nat}
    (hla : la.size = 320) (hacc : acc.size = nlen + ndist)
    (hpre : ∀ k, k < nlen + ndist → la[k]!.toNat = acc[k]! ∧ acc[k]! < 16)
    (hn1 : 257 ≤ nlen) (hn1' : nlen ≤ 286) (hn2 : 1 ≤ ndist) (hn2' : ndist ≤ 32)
    (hw : st0.work = { repr := wl, used := Int32.ofNat 288 }) (hwl : wl.size = 288)
    (hq : st0.codes.block.ptr = Int32.ofNat Q) (hql : st0.codes.len = Int32.ofNat 1450)
    (hFr : Framed Q 0 1450 Fr) (hF : 2 ^ 16 < F) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) :
    Reaches F (rdtTables (seekIn (stL st0 la) data a pos b) (Int32.ofNat nlen) (Int32.ofNat ndist))
      (Tbl Q 1450 (fun _ => none) Fr) (DynPost st0 data a out Q Fr B (tabTail nlen ndist acc ⟨data, w⟩ ⟨pos, out⟩)) := by
  have hlitE : acc.extract 0 nlen = lensOf la 0 nlen := by
    simpa using extract_lens acc la 0 nlen (by omega) (fun k hk => (hpre k (by omega)).1)
  have hdistE : acc.extract nlen (nlen + ndist) = lensOf la nlen ndist :=
    extract_lens acc la nlen ndist (by omega) (fun k hk => (hpre k (by omega)).1)
  have h256 : (lensOf la 0 nlen)[256]! = la[256]!.toNat := by rw [lensOf_get la 0 nlen 256 (by omega)]
  simp only [tabTail, hlitE, hdistE, h256]
  simp only [rdtTables, seekIn_stL_lens, i32_lit]
  refine Reaches.bind_returns (get_returns la 320 hla (by decide) 256 F (by omega) _) (fun _ _ => trivial) ?_
  by_cases hz : la[256]! = 0
  · simp only [hz, beq_self_eq_true, ↓reduceIte]
    refine Reaches.of_returns (Returns.pure _ _ (fun _ => True)) (fun _ _ => trivial)
      (fun mem hm => ⟨rfl, rfl, hm.2.2.2.2, nofun, .missingEndOfBlock, ⟨pos, out⟩, ?_, nofun⟩)
    simp only [UInt16.toNat_zero]
    rfl
  have hz' : la[256]!.toNat ≠ 0 := fun e => hz (UInt16.toNat_inj.mp (by simpa using e))
  simp only [beq_iff_eq, hz, ↓reduceIte, hz', «core:deflate/LENS_TYPE», «core:deflate/DISTS_TYPE», pure_bind,
    seekIn_stL_codes, seekIn_stL_work, hw, i32_lit]
  have hl16 : ∀ s, s < nlen → la[0 + s]!.toNat < 16 := fun s hs => by
    rw [Nat.zero_add, (hpre s (by omega)).1]; exact (hpre s (by omega)).2
  refine Reaches.bind (inflate_table_cases 1 (by decide) la 320 0 nlen st0.codes 0 9 wl 288 F Q 1450 Fr hla
    (by decide) (by omega) (by omega) hl16 (by simp; omega) hwl (by decide) (by omega) (by decide)
    (.inr (.inl ⟨rfl, rfl, .inl hn1'⟩)) hq hql (by decide) (by decide) hF hFr) ?_
  rintro ⟨r, t', wa'⟩ mem ⟨rfl, hcase⟩
  have h256p := offOf_pos la 0 nlen 256 (by omega) (by rw [Nat.zero_add]; omega)
    (by rw [Nat.zero_add]; have := hl16 256 (by omega); rw [Nat.zero_add] at this; omega)
  rcases hcase with ⟨hC, rfl, rfl, hm⟩ | ⟨h0, -, -⟩ | ⟨h12, -⟩ | ⟨hbad, -, hr1, hm4⟩
  rotate_left
  · omega
  · exact absurd h12 (by decide)
  · obtain ⟨r1, r2, r3⟩ := r
    dsimp only at hr1
    subst hr1
    simp only [show ((-1 : Int32) != Int32.ofNat 0) = true by decide, ↓reduceIte]
    refine ⟨_, mem, rfl, rfl, rfl, hm4.2.2.2.2, nofun, ?_⟩
    have hck : ¬ (Huffman.ofLengths (lensOf la 0 nlen)).check false ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos, out⟩ :=
      fun h => hbad (by simpa [CheckOk] using (check_ok_iff la 0 nlen false _ _).1 h)
    rcases check_cases (Huffman.ofLengths (lensOf la 0 nlen)) false ⟨data, w⟩ ⟨pos, out⟩ with h | ⟨e, he, h⟩
    · exact absurd h hck
    · exact ⟨e, _, by rw [Dec.bind_run, h], fun h' => absurd h' he⟩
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
  have hlitok : (Huffman.ofLengths (lensOf la 0 nlen)).check false ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos, out⟩ :=
    (check_ok_iff la 0 nlen false _ _).2 ⟨hC.hok, .inl hC.hzero⟩
  simp only [Dec.bind_run, hlitok, used_eq]
  have hwd : ndist ≤ (workArr la 0 (cntOf la 0 nlen) wl nlen).size := by rw [workArr_size, hwl]; omega
  rcases hcase with ⟨hCd, rfl, rfl, hmd⟩ | ⟨h0, rfl, rfl, hmd⟩ | ⟨-, hone, hc1, rfl, rfl, hmd⟩ | ⟨hbad, hpos, hr1, hm4⟩
  · have hdok : (Huffman.ofLengths (lensOf la nlen ndist)).check true ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos, out⟩ :=
      (check_ok_iff la nlen ndist true _ _).2 ⟨hCd.hok, .inl hCd.hzero⟩
    simp only [bne_iff_ne, ne_eq, show ¬ offOf (cntOf la nlen ndist) 16 = 0 by have := hCd.hpos; omega,
      not_false_eq_true, ↓reduceIte]
    exact ⟨_, mem', rfl, la, wl, workArr la nlen (cntOf la nlen ndist) (workArr la 0 (cntOf la 0 nlen) wl nlen) ndist,
      nlen, ndist, pos, b, _, by rw [Dec.bind_run, hdok]; rfl, hf, hlo, hb, hla,
      by rw [workArr_size, workArr_size, hwl],
      rfl, hC,
      hmd.2.2.2.2.2, hmd.2.2.2.2.1, .inl hCd, by rw [(hCd.dist 0).2],
      by rw [(hCd.dist (litEnd la wl nlen)).1]; exact hmd.2.2.2.1⟩
  · simp only [h0, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte]
    have hsm : Small la nlen ndist (workArr la 0 (cntOf la 0 nlen) wl nlen) := ⟨by omega, hn2', hwd, .inl h0⟩
    exact ⟨_, mem', rfl, la, wl, _, nlen, ndist, pos, b, _, rfl, hf, hlo, hb, hla, by rw [workArr_size, hwl], rfl, hC,
      hmd.2.2.2.2.2, hmd.2.2.2.2.1,
      .inr hsm, by rw [hsm.root]; rfl, by simp only [distWords, h0, ↓reduceIte]; exact hmd.2.2.2.1⟩
  · have hsm : Small la nlen ndist (workArr la 0 (cntOf la 0 nlen) wl nlen) := ⟨by omega, hn2', hwd, .inr ⟨hone, hc1⟩⟩
    have hdok : (Huffman.ofLengths (lensOf la nlen ndist)).check true ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos, out⟩ :=
      (check_ok_iff la nlen ndist true _ _).2 ⟨one_lft _ hone hc1, .inr ⟨rfl, hone, hc1⟩⟩
    simp only [hone, show ((1 : Nat) != 0) = true by decide, ↓reduceIte]
    exact ⟨_, mem', rfl, la, wl, _, nlen, ndist, pos, b, _, by rw [Dec.bind_run, hdok]; rfl, hf, hlo, hb, hla,
      by rw [workArr_size, workArr_size, hwl], rfl, hC,
      hmd.2.2.2.2.2, hmd.2.2.2.2.1, .inr hsm, by rw [hsm.root],
      by simp only [distWords, hone, hc1, Nat.one_ne_zero, and_self, ↓reduceIte]; exact hmd.2.2.2.1⟩
  · obtain ⟨r1, r2, r3⟩ := r
    dsimp only at hr1
    subst hr1
    simp only [show ((-1 : Int32) != Int32.ofNat 0) = true by decide, ↓reduceIte]
    refine ⟨_, mem', rfl, rfl, rfl, hm4.2.2.2.2.1, nofun, ?_⟩
    have hck : ¬ (Huffman.ofLengths (lensOf la nlen ndist)).check true ⟨data, w⟩ ⟨pos, out⟩ = .ok () ⟨pos, out⟩ :=
      fun h => hbad (by simpa [CheckOk] using (check_ok_iff la nlen ndist true _ _).1 h)
    simp only [show (offOf (cntOf la nlen ndist) 16 != 0) = true by simp; omega, ↓reduceIte]
    rcases check_cases (Huffman.ofLengths (lensOf la nlen ndist)) true ⟨data, w⟩ ⟨pos, out⟩ with h | ⟨e, he, h⟩
    · exact absurd h hck
    · exact ⟨e, _, by rw [Dec.bind_run, h], fun h' => absurd h' he⟩

/-- Lengths below 8 make no code longer than 7, as the code length code's call
asks. -/
theorem down_le7 (la : Array UInt16) (lo n : Nat) (h8 : ∀ s, s < n → la[lo + s]!.toNat < 8) :
    down (cntOf la lo n) 15 ≤ 7 := by
  refine Nat.le_of_not_lt fun hd => ?_
  have hc := (down_spec (cntOf la lo n) 15).1 (by omega)
  obtain ⟨s, hs, hL, -⟩ := cntOf_hit la lo _ 0 n (Nat.pos_of_ne_zero hc)
  have := h8 s hs
  omega

/-- Where the spec's check refuses the counts, it reports an error other than
short input. -/
theorem check_fails (la : Array UInt16) (lo n : Nat) (d : Bool) (env : Env) (s : Zlib.State)
    (h : ¬ ((∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D) ∧ (lft (cntOf la lo n) 15 = 0 ∨
      (d = true ∧ offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1)))) :
    ∃ e, e ≠ .truncated ∧ (Huffman.ofLengths (lensOf la lo n)).check d env s = .error e s := by
  rcases check_cases (Huffman.ofLengths (lensOf la lo n)) d env s with e | e
  · exact absurd ((check_ok_iff la lo n d env s).1 e) h
  · exact e

/-- With no lengths at all, the spec's check refuses the code. -/
theorem empty_check_fails (la : Array UInt16) (lo n : Nat) (h0 : offOf (cntOf la lo n) 16 = 0) (env : Env)
    (s : Zlib.State) : ∃ e, e ≠ .truncated ∧ (Huffman.ofLengths (lensOf la lo n)).check false env s = .error e s := by
  have hz : ∀ L, 0 < L → L ≤ 15 → cntOf la lo n L = 0 := fun L h1 h15 => by
    have e1 := offOf_le (cntOf la lo n) (L + 1) 16 (by omega)
    rw [offOf_succ _ _ h1] at e1
    omega
  have h15 : lft (cntOf la lo n) 15 = 32768 := by
    have := lft_flat (cntOf la lo n) 0 hz 15 (by decide)
    rw [Nat.zero_add] at this
    rw [this]
    rfl
  refine check_fails la lo n false env s fun ⟨_, h⟩ => ?_
  rcases h with h | ⟨h, -⟩
  · omega
  · exact absurd h (by decide)

/-- Without an end-of-block length, `rdtTables` fails at once. -/
theorem rdt_zero (st0 : State) (la : Array UInt16) (data : ByteArray) (a pos b nlen ndist F : Nat) (H : Mem → Prop)
    (hla : la.size = 320) (hz : la[256]! = 0) :
    Returns F (rdtTables (seekIn (stL st0 la) data a pos b) (Int32.ofNat nlen) (Int32.ofNat ndist))
      (.Err .InvalidDeflateData, seekIn (stL st0 la) data a pos b) H := by
  simp only [rdtTables, seekIn_stL_lens, i32_lit]
  refine Returns.bind (get_returns la 320 hla (by decide) 256 F (by omega) H) ?_
  simp only [hz, beq_self_eq_true, ↓reduceIte]
  exact Returns.pure _ _ _

theorem dynPost_work {st : State} {x : L16} {data out : ByteArray} {a Q B : Nat} {Fr : Mem → Prop}
    {Rs : Zlib.Result (Huffman × Huffman)} {r : Unit' × State} {mem : Mem}
    (h : DynPost { st with work := x } data a out Q Fr B Rs r mem) : DynPost st data a out Q Fr B Rs r mem := by
  obtain ⟨res, st'⟩ := r
  cases res with
  | Ok => exact h
  | Err =>
    obtain ⟨h1, h2, h3, h4, h5⟩ := h
    exact ⟨h1, h2, h3, fun t => let hS := h4 t; ⟨⟨hS.1.he, hS.1.hfx, hS.1.ha⟩, hS.2⟩, h5⟩

/-- `read_dynamic_tables` fails where `dynamicTables` errs, and otherwise ends
where it does, whatever code length code the header gives. Where it fails, the
cursor it leaves is not stated. On the piece of the input from byte `a`. -/
theorem dyn_reaches (st : State) (data : ByteArray) (w : Nat) (input : Input) (P Q a pos b F : Nat)
    (out : ByteArray) (Fr : Mem → Prop) (la0 wa0 : Array UInt16)
    (hl : st.lens = { repr := la0, used := Int32.ofNat 320 }) (hla : la0.size = 320)
    (hw : st.work = { repr := wa0, used := Int32.ofNat 288 }) (hwa : wa0.size = 288)
    (hq : st.codes.block.ptr = Int32.ofNat Q) (hql : st.codes.len = Int32.ofNat 1450)
    (hp : input.block.ptr = Int32.ofNat P) (he : st.«end» = Int32.ofNat (data.size - a))
    (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hFr : Framed Q 0 1450 Fr)
    (hFi : ∀ mem, Fr mem → Piece data a P mem)
    (hF : data.size * 8 + 2 ^ 16 < F) :
    Reaches F («core:deflate/read_dynamic_tables» (seekIn st data a pos b) input) (Tbl Q 1450 (fun _ => none) Fr)
      (DynPost st data a out Q Fr (pos + 7200) (dynamicTables ⟨data, w⟩ ⟨pos, out⟩)) := by
  have hpos : pos ≤ data.size * 8 := by have := hf.2.2.1; omega
  have hS : ∀ p b', Short st (seekIn st data a p b') := fun _ _ => ⟨rfl, rfl, ⟨la0, hl, hla⟩, ⟨wa0, hw, hwa⟩⟩
  rw [rdt_eq, dyn_spec data w pos out hpos]
  have hH : ∀ mem, Tbl Q 1450 (fun _ => none) Fr mem →
      Piece data a P mem :=
    fun mem hm => hFi mem hm.2.2.2.2
  refine Reaches.bind_returns (need_bits_checked_in_returns st data input P a pos b 14 F hp hf hlo he (by decide)
    (by omega)) hH ?_
  by_cases h14 : pos + 14 ≤ data.size * 8
  rotate_left
  · simp only [h14, ↓reduceIte]
    refine Reaches.of_returns (Returns.pure _ _ (fun _ => True)) (fun _ _ => trivial)
      (fun _ hm => ⟨rfl, rfl, hm.2.2.2.2, fun _ => ⟨hS _ _, by omega⟩, ?_⟩)
    by_cases h5 : data.size * 8 < pos + 5
    · exact ⟨_, _, by simp only [h5, ↓reduceIte]; rfl, fun _ => rfl⟩
    by_cases hm : lsb data pos 5 + 257 > 286
    · exact ⟨_, _, by simp only [h5, hm, ↓reduceIte]; rfl, fun _ => rfl⟩
    · refine ⟨.truncated, ⟨data.size * 8 + 1, out⟩, ?_, fun _ => rfl⟩
      simp only [h5, hm, show data.size * 8 < pos + 14 + 3 * (lsb data (pos + 10) 4 + 4) by omega, ↓reduceIte]
  simp only [h14, ↓reduceIte, i32_lit]
  obtain ⟨b1, hb1⟩ : ∃ b1, b1 = b + 8 * ((14 - b + 7) / 8) := ⟨_, rfl⟩
  rw [← hb1]
  have hf1 : FitsIn data a pos b1 := by obtain ⟨h1, h2, h3, h4⟩ := hf; exact ⟨h1, by omega, by omega, by omega⟩
  obtain ⟨hs31, ha1, hw1, hb64⟩ := hf1
  refine Reaches.bind_returns (take_bits_in_returns st data a pos b1 5 F _ ⟨hs31, ha1, hw1, hb64⟩ (by omega)
    (by decide)) (fun _ _ => trivial) ?_
  refine Reaches.bind_returns (take_bits_in_returns st data a (pos + 5) (b1 - 5) 5 F _
    ⟨hs31, by omega, by omega, by omega⟩ (by omega) (by decide)) (fun _ _ => trivial) ?_
  refine Reaches.bind_returns (take_bits_in_returns st data a (pos + 5 + 5) (b1 - 5 - 5) 4 F _
    ⟨hs31, by omega, by omega, by omega⟩ (by omega) (by decide)) (fun _ _ => trivial) ?_
  simp only [show pos + 5 + 5 = pos + 10 by omega, show pos + 10 + 4 = pos + 14 by omega,
    show b1 - 5 - 5 - 4 = b1 - 14 by omega, show ¬ data.size * 8 < pos + 5 by omega, ↓reduceIte]
  have hx1 := lsb_lt data pos 5
  have hx2 := lsb_lt data (pos + 5) 5
  have hx3 := lsb_lt data (pos + 10) 4
  generalize lsb data pos 5 = x1 at hx1 ⊢
  generalize lsb data (pos + 5) 5 = x2 at hx2 ⊢
  generalize lsb data (pos + 10) 4 = x3 at hx3 ⊢
  simp only [i32_add, i32_mul, i32_lt 286 (x1 + 257) (by decide) (by omega)]
  by_cases hm : 286 < x1 + 257
  · simp only [hm, decide_true, ↓reduceIte]
    exact Reaches.of_returns (Returns.pure _ _ (fun _ => True)) (fun _ _ => trivial)
      (fun _ hm => ⟨rfl, rfl, hm.2.2.2.2, nofun, _, _, rfl, nofun⟩)
  simp only [hm, decide_false, Bool.false_eq_true, ↓reduceIte]
  have hx3' : x3 < 16 := by simpa using hx3
  refine Reaches.bind_returns (need_bits_checked_in_returns st data input P a (pos + 14) (b1 - 14) ((x3 + 4) * 3) F hp
    ⟨hs31, by omega, by omega, by omega⟩ (by omega) he (by omega) (by omega)) hH ?_
  by_cases hcl : pos + 14 + (x3 + 4) * 3 ≤ data.size * 8
  rotate_left
  · simp only [hcl, ↓reduceIte]
    exact Reaches.of_returns (Returns.pure _ _ (fun _ => True)) (fun _ _ => trivial) (fun _ hm => ⟨rfl, rfl,
      hm.2.2.2.2, fun _ => ⟨hS _ _, by omega⟩, _, _,
      by simp only [show data.size * 8 < pos + 14 + 3 * (x3 + 4) by omega, ↓reduceIte]; rfl, fun _ => rfl⟩)
  simp only [hcl, ↓reduceIte, show pos + 14 + 3 * (x3 + 4) = pos + 14 + (x3 + 4) * 3 by omega,
    show ¬ data.size * 8 < pos + 14 + (x3 + 4) * 3 by omega]
  obtain ⟨b2, hb2⟩ : ∃ b2, b2 = b1 - 14 + 8 * (((x3 + 4) * 3 - (b1 - 14) + 7) / 8) := ⟨_, rfl⟩
  rw [← hb2]
  have hf2 : FitsIn data a (pos + 14) b2 := ⟨hs31, by omega, by omega, by omega⟩
  refine Reaches.bind_returns (cl_pass_returns st data a (pos + 14) b2 (x3 + 4) la0 F _ hl hla hf2 (by omega)
    (by omega) (by omega)) (fun _ _ => trivial) ?_
  simp only [«core:deflate/CODES_TYPE», pure_bind, i32_lit]
  rw [show ({ st with lens := { repr := clL data (pos + 14) (x3 + 4) la0 19, used := Int32.ofNat 320 } } : State) =
    stL st (clL data (pos + 14) (x3 + 4) la0 19) from rfl, seekIn_stL_lens, seekIn_stL_codes, seekIn_stL_work, hw,
    show pos + 14 + (x3 + 4) * 3 = pos + 14 + 3 * (x3 + 4) by omega,
    ← clL_lens data (pos + 14) (x3 + 4) la0 (by omega) (by omega)]
  have hcla : (clL data (pos + 14) (x3 + 4) la0 19).size = 320 := by rw [clL_size, hla]
  have hcl8 : ∀ s, s < 19 → (clL data (pos + 14) (x3 + 4) la0 19)[0 + s]!.toNat < 8 := fun s hs => by
    rw [Nat.zero_add, clL, order_fold_get _ _ (by omega) s hs 19 (Nat.le_refl _)]
    simp only [inv_lt s hs, ↓reduceIte]
    split
    · have := lsb_lt data (pos + 14 + 3 * invArr[s]!) 3
      simp only [UInt16.toNat_ofNat', Nat.reducePow]; omega
    · simp
  have hf3 : FitsIn data a (pos + 14 + 3 * (x3 + 4)) (b2 - 3 * (x3 + 4)) := ⟨hs31, by omega, by omega, by omega⟩
  have hb3 : b2 - 3 * (x3 + 4) < 8 := by omega
  have hlo3 : 8 * a ≤ pos + 14 + 3 * (x3 + 4) + (b2 - 3 * (x3 + 4)) := by omega
  generalize clL data (pos + 14) (x3 + 4) la0 19 = lc at hcla hcl8 ⊢
  generalize hp2 : pos + 14 + 3 * (x3 + 4) = p2 at hf3 hlo3 ⊢
  generalize b2 - 3 * (x3 + 4) = b3 at hf3 hb3 hlo3 ⊢
  refine Reaches.bind (inflate_table_cases 0 (by decide) lc 320 0 19 st.codes 0 7 wa0 288 F Q 1450 Fr hcla
    (by decide) (by decide) (by decide) (fun s hs => by have := hcl8 s hs; omega) (by simp) hwa (by decide)
    (by decide) (by decide) (.inl ⟨rfl, rfl, down_le7 lc 0 19 hcl8⟩) hq hql (by decide) (by decide) (by omega) hFr) ?_
  rintro ⟨r, t', wa'⟩ mem ⟨rfl, hcase⟩
  rw [dynTail_eq]
  rcases hcase with ⟨hC, rfl, rfl, hm⟩ | ⟨h0, rfl, hwa', hm⟩ | ⟨h02, -⟩ | ⟨hbad, -, hr1, hm4⟩
  rotate_left 2
  · exact absurd h02 (by decide)
  · obtain ⟨r1, r2, r3⟩ := r
    dsimp only at hr1
    subst hr1
    refine ⟨_, mem, rfl, rfl, rfl, hm4.2.2.2.2, nofun, ?_⟩
    obtain ⟨e, he, h⟩ := check_fails lc 0 19 false _ _ (by simpa [CheckOk] using hbad)
    exact ⟨e, _, by rw [Dec.bind_run, h], fun h' => absurd h' he⟩
  · dsimp only
    simp only [show ((0 : Int32) != Int32.ofNat 0) = false by decide, Bool.false_eq_true, ↓reduceIte]
    rw [Dec.bind_run, (check_ok_iff lc 0 19 false _ _).2 ⟨hC.hok, .inl hC.hzero⟩]
    dsimp only
    rw [Dec.bind_run, Zlib.Fuel.bitsLeft_run]
    dsimp only [Zlib.Fuel.left]
    rw [readLengths_eq]
    let st0 : State := { st with work := { repr := workArr lc 0 (cntOf lc 0 19) wa0 19, used := Int32.ofNat 288 } }
    refine Reaches.bind (lens_loop (lens_ctx_complete hC st0 data w input a P Q (x1 + 257 + (x2 + 1)) F
      (Tbl Q 1450 (tabOf 0 7 0 lc 0 19 wa0) Fr) hp hq he (fun m hm => ⟨hFi m hm.2.2.2.2, hm.2.2.2.1⟩) (by omega)
      (by omega)) out _ (data.size * 8 - p2) (seekIn (stL st0 lc) data a p2 b3, Int32.ofNat 0, default) (pos + 7200)
      ⟨p2, b3, lc, #[], data.size * 8 - p2 + 1, rfl, rfl, hf3, hlo3, hb3, hcla, rfl, by simp, by simp, by omega, rfl,
        by simp; omega⟩
      (by omega)) ?_ mem hm
    rintro ⟨e, state', have', ret'⟩ mem' ⟨hout, hHm⟩
    rcases hout with ⟨rfl, hc, hmv, err, e', s', rfl, he', hle, hsh⟩ |
      ⟨rfl, p3, b4, la, acc, rfl, hf4, hlo4, hb4, hla4, hacc, hpre, hRs⟩
    · refine ⟨_, mem', rfl, hc, hmv, hHm.2.2.2.2, fun h => ?_, e', _, by rw [Dec.bind_run, he'], hle⟩
      obtain ⟨⟨la, p, b, hla, rfl⟩, hB⟩ := hsh h
      exact ⟨⟨rfl, rfl, ⟨la, rfl, hla⟩, ⟨_, rfl, by rw [workArr_size, hwa]⟩⟩, hB⟩
    · rw [Dec.bind_run, hRs]
      dsimp only
      simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte]
      obtain ⟨r, m2, he2, hpost⟩ := tables_reaches st0 data w out la (workArr lc 0 (cntOf lc 0 19) wa0 19) acc
        (x1 + 257) (x2 + 1) a p3 b4 F Q Fr hla4 hacc hpre (by omega) (by omega) (by omega) (by omega) rfl
        (by rw [workArr_size, hwa]) hq hql hFr (by omega) hf4 hlo4 hb4 mem' (Tbl.forget hHm)
      exact ⟨r, m2, he2, dynPost_work hpost⟩
  · dsimp only
    simp only [show ((0 : Int32) != Int32.ofNat 0) = false by decide, Bool.false_eq_true, ↓reduceIte]
    obtain ⟨e0, he0, hck⟩ := empty_check_fails lc 0 19 h0 ⟨data, w⟩ ⟨p2, out⟩
    let st0 : State := { st with work := wa' }
    refine Reaches.bind (lens_loop (lens_ctx_empty st0 data w input a P Q (x1 + 257 + (x2 + 1)) F _
      (Tbl Q 1450 _ Fr) hp hq he (fun m hm => ⟨hFi m hm.2.2.2.2, hm.2.2.2.1⟩) (by simp) (by simp) (by omega)
      (by omega)) out _ (data.size * 8 - p2) (seekIn (stL st0 lc) data a p2 b3, Int32.ofNat 0, default) (pos + 7200)
      ⟨p2, b3, lc, #[], data.size * 8 - p2 + 1, rfl, rfl, hf3, hlo3, hb3, hcla, rfl, by simp, by simp, by omega, rfl,
        by simp; omega⟩
      (by omega)) ?_ mem hm
    rintro ⟨e, state', have', ret'⟩ mem' ⟨hout, hHm⟩
    rcases hout with ⟨rfl, hc, hmv, err, -, -, rfl, -, -, hsh⟩ |
      ⟨rfl, p3, b4, la, acc, rfl, hf4, -, -, hla4, hacc, hpre, hRs⟩
    · refine ⟨_, mem', rfl, hc, hmv, hHm.2.2.2.2, fun h => ?_, e0, _, by rw [Dec.bind_run, hck],
        fun h' => absurd h' he0⟩
      obtain ⟨⟨la, p, b, hla, rfl⟩, hB⟩ := hsh h
      exact ⟨⟨rfl, rfl, ⟨la, rfl, hla⟩, ⟨wa0, hwa', hwa⟩⟩, hB⟩
    · have h256 := readLens_dec0 _ _ #[] _ _ acc _ (by simp) hRs 256 (by omega)
      have hz : la[256]! = 0 := UInt16.toNat_inj.mp (by rw [(hpre 256 (by omega)).1, h256]; rfl)
      dsimp only
      simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte]
      exact ⟨_, mem', rdt_zero st0 la data a p3 b4 (x1 + 257) (x2 + 1) F (fun _ => True) hla4 hz mem' trivial, rfl, rfl,
        hHm.2.2.2.2, nofun, e0, _, by rw [Dec.bind_run, hck], fun h' => absurd h' he0⟩

end TranslatedInflateDynamic
