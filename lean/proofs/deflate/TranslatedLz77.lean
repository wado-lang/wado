import TranslatedTokens

/-!
# `deflate_lowered`'s LZ77 tokens explain the input, from a heap holding it
-/

open Wado Translated TranslatedStep TranslatedMatcher TranslatedTokens TranslatedAllocator TranslatedLinear
  TranslatedInflateCopy Zlib.Lz77

namespace TranslatedLz77

/-- A table holding `v` in each of the window's slots. -/
def slots (v k : Nat) : Option Nat := if k < 32768 then some v else none

theorem slots_full (v : Nat) : Full (slots v) :=
  ⟨fun k hk => ⟨v, by simp [slots, hk]⟩, fun k u hu => by simp only [slots] at hu; split at hu <;> simp_all⟩

theorem repeats_words {Q V : Nat} {mem : Mem} (h : Repeats Q 131072 V mem) (hsz : Q + 131072 ≤ mem.bytes.size)
    (h32 : Q + 131072 ≤ 2 ^ 32) : Words Q (slots V) mem := by
  intro k u hu
  simp only [slots] at hu
  split at hu
  · next hk =>
    simp only [Option.some.injEq] at hu
    subst hu
    refine ⟨by omega, by omega, fun t ht => ?_⟩
    have := h (4 * k + t) (by omega)
    rw [show (4 * k + t) % 4 = t by omega, ← Nat.add_assoc] at this
    exact this
  · simp at hu

theorem holds_keeps {P S p : Nat} {data : ByteArray} {mem mem' : Mem} (h : Holds P data 0 S mem)
    (hk : KeepsOthers mem mem' p) (hb : (P, S) ∈ mem.blocks) (hp : P ≠ p) (hsz : mem.bytes.size ≤ mem'.bytes.size) :
    Holds P data 0 S mem' :=
  Holds.kept h (by have := h.1; omega) (Nat.le_refl P) (Nat.le_refl _) (Or.inl hb)
    fun hb' => hk P S hb' hp

theorem words_keeps {Q V p : Nat} {mem mem' : Mem} (h : Words Q (slots V) mem) (hk : KeepsOthers mem mem' p)
    (hb : (Q, 131072) ∈ mem.blocks) (hp : Q ≠ p) (hsz : mem.bytes.size ≤ mem'.bytes.size) :
    Words Q (slots V) mem' := by
  intro k u hu
  obtain ⟨h1, h2, h3⟩ := h k u hu
  have hk' : k < 32768 := by simp only [slots] at hu; split at hu <;> simp_all
  refine ⟨by omega, h2, fun t ht => ?_⟩
  rw [(hk Q 131072 hb hp (Q + 4 * k + t) (by omega) (by omega)).1,
    (hk Q 131072 hb hp (Q + 4 * k + t) (by omega) (by omega)).2]
  exact h3 t ht

/-- `Matcher::of` builds its two tables apart from every block handed out before
and from each other, -1 in each of their slots. -/
theorem of_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (bytes : «core:linear/LinearArray<u8>») (len : Int32) (P : Nat) (data : ByteArray)
    (h : Heap bs bins fr mem) (hb : (P, data.size) ∈ mem.blocks) (hd : Holds P data 0 data.size mem)
    (hF : 2 ^ 27 + 33 < F) (hroom : fr + 2 * wide 131072 < 2 ^ 31) :
    ∃ mem' Qh Qp, «core:deflate/core:deflate/Matcher::of» bytes len 32768 mem F =
        .ok ({ bytes, len, window := 32768, low := 0, head := filledAt Qh 32768, prev := filledAt Qp 32768 }, mem') ∧
      (∀ q m, (q, m) ∈ mem.blocks → (q + m ≤ Qh ∨ Qh + 131072 ≤ q) ∧ (q + m ≤ Qp ∨ Qp + 131072 ≤ q)) ∧
      Apart P data.size Qh Qp ∧ MT P Qh Qp data mem.blocks mem' ∧
      Words Qh (slots (Bits.toNat (-1 : Int32))) mem' ∧ Words Qp (slots (Bits.toNat (-1 : Int32))) mem' := by
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  have hP := h.block hb
  simp only [wide] at hroom
  obtain ⟨m1, Qh, bs1, bins1, fr1, hf1, h1, hfr1, hbl1, hsz1, hap1, -, -, hko1, hr1, -⟩ :=
    filled_ok mem F 32768 (-1) h (by decide) (by decide) (by omega) (by omega) (by simp only [wide]; omega)
  have hl1 := h1.core.tiles.length
  have h132 := h1.core.hfr32
  simp only [wide] at hfr1
  have hQh1 : (Qh, 131072) ∈ m1.blocks := by rw [hbl1]; exact List.mem_cons_self ..
  have hP1 : (P, data.size) ∈ m1.blocks := by rw [hbl1]; exact List.mem_cons_of_mem _ hb
  obtain ⟨m2, Qp, bs2, bins2, fr2, hf2, h2, hfr2, hbl2, hsz2, hap2, -, -, hko2, hr2, -⟩ :=
    filled_ok m1 F 32768 (-1) h1 (by decide) (by decide) (by omega) (by omega) (by simp only [wide]; omega)
  have hQh2 : (Qh, 131072) ∈ m2.blocks := by rw [hbl2]; exact List.mem_cons_of_mem _ hQh1
  have hQp2 : (Qp, 131072) ∈ m2.blocks := by rw [hbl2]; exact List.mem_cons_self ..
  have hbh := h2.block hQh2
  have hbp := h2.block hQp2
  have hw2 := h2.hwsz
  have aPh := hap1 P data.size hb
  have aPp := hap2 P data.size hP1
  have ahp := hap2 Qh 131072 hQh1
  have wh := words_keeps (repeats_words hr1 (h1.block hQh1).2.2.1 (by have := (h1.block hQh1).2.2.2; omega))
    hko2 hQh1 (by omega) hsz2
  have wp := repeats_words hr2 hbp.2.2.1 (by omega)
  refine ⟨m2, Qh, Qp, ?_, fun q m hq => by
    have := hap1 q m hq; have := hap2 q m (by rw [hbl1]; exact List.mem_cons_of_mem _ hq); omega,
    ⟨by omega, by omega, by omega, by omega, by omega⟩,
    ⟨_, _, ⟨holds_keeps (holds_keeps hd hko1 hb (by omega) hsz1) hko2 hP1 (by omega) hsz2, wh, wp⟩,
      slots_full _, slots_full _, ⟨bs2, bins2, fr2, h2, by rw [hbl2]; exact List.mem_cons_of_mem _ hP1, hQh2, hQp2,
        by simp only [wide] at hfr2; omega, fun x hx => by
          rw [hbl2, List.mem_cons, hbl1, List.mem_cons] at hx
          rcases hx with rfl | rfl | hx
          · exact .inr (.inr (.inl rfl))
          · exact .inr (.inl rfl)
          · exact .inr (.inr (.inr hx))⟩,
      by omega, by omega, by omega, by omega⟩, wh, wp⟩
  have e1 : «core:linear/core:linear/LinearArray<i32>::filled» (32768 : Int32) (-1) mem F =
      .ok (filledAt Qh 32768, m1) := hf1
  have e2 : «core:linear/core:linear/LinearArray<i32>::filled» (32768 : Int32) (-1) m1 F =
      .ok (filledAt Qp 32768, m2) := hf2
  simp only [«core:deflate/core:deflate/Matcher::of»]
  rw [bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2]
  rfl

/-- Dropping the matcher's bytes and its two tables leaves a heap holding no
block but the blocks `E`. -/
theorem matcher_drops {P Qh Qp : Nat} {data : ByteArray} {E : List (Nat × Nat)} (F : Nat) (m2 : Mem)
    (hap : Apart P data.size Qh Qp) (hpos : 0 < data.size) (hm2 : MT P Qh Qp data E m2) :
    ∃ m3 m4 m5 bs5 bins5 fr5, Heap bs5 bins5 fr5 m5 ∧ fr5 < 2 ^ 31 ∧ (∀ x ∈ m5.blocks, x ∈ E ∧ x.1 ≠ P) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P, bytes := Int32.ofNat data.size } m2 F = .ok ((), m3) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qh, bytes := Int32.ofNat (32768 * 4) } m3 F = .ok ((), m4) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qp, bytes := Int32.ofNat (32768 * 4) } m4 F = .ok ((), m5) := by
  obtain ⟨d1, d2, d3, -, -⟩ := hap
  obtain ⟨-, -, -, -, -, ⟨bs2, bins2, fr2, hh2, iP, iQh, iQp, ifr, iall⟩, -⟩ := hm2
  obtain ⟨m3, bs3, bins3, e3, hh3, hk3, hl3⟩ := drop_ok m2 F P data.size hh2 (Or.inl iP)
  obtain ⟨m4, bs4, bins4, e4, hh4, hk4, hl4⟩ := drop_ok m3 F Qh (32768 * 4) hh3
    (Or.inl (hk3 _ iQh (by show Qh ≠ P; omega)))
  obtain ⟨m5, bs5, bins5, e5, hh5, -, hl5⟩ := drop_ok m4 F Qp (32768 * 4) hh4
    (Or.inl (hk4 _ (hk3 _ iQp (by show Qp ≠ P; omega)) (by show Qp ≠ Qh; omega)))
  refine ⟨m3, m4, m5, bs5, bins5, fr2, hh5, ifr, fun x hx => ?_, e3, e4, e5⟩
  obtain ⟨hx4, hxp⟩ := hl5 x hx
  obtain ⟨hx3, hxh⟩ := hl4 x hx4
  obtain ⟨hx2, hxP⟩ := hl3 x hx3
  exact ⟨(((iall x hx2).resolve_left hxP).resolve_left hxh).resolve_left hxp, hxP⟩

/-- `lz77_tokens` emits tokens that expand to the input, whatever the strategy,
from a heap holding the lowered input, and leaves a heap holding none of the
blocks it took and not the input's. -/
theorem lz77_tokens_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (config : Config)
    (strategy : «core:deflate/Strategy») (P : Nat) (data : ByteArray) (L mc nice : Nat)
    (h : Heap bs bins fr mem) (hb : (P, data.size) ∈ mem.blocks) (hd : Holds P data 0 data.size mem)
    (hsz : data.size = L + 16) (hL : L + 16 < 2 ^ 28)
    (hmc : config.max_chain = Int32.ofNat mc) (hmc' : mc < 2 ^ 31)
    (hnice : config.nice_length = Int32.ofNat nice) (hnice' : nice < 2 ^ 31)
    (hF : 2 ^ 27 + 33 < F) (hFL : L < F) (hFmc : mc < F) (hroom : fr + 2 * wide 131072 < 2 ^ 31) :
    ∃ l mem', «core:deflate/lz77_tokens» (linAt P data.size) (Int32.ofNat L) strategy config mem F = .ok (l, mem') ∧
      (∃ ts, IntsHold l (ts.map pack) ∧ Explained (input data L) ts) ∧
        (∃ bs' bins' fr', Heap bs' bins' fr' mem' ∧ fr' < 2 ^ 31) ∧
        ∀ x ∈ mem'.blocks, x ∈ mem.blocks ∧ x.1 ≠ P := by
  have hP := h.block hb
<<<<<<< HEAD
  by_cases h2 : strategy = 2
  · subst h2
    obtain ⟨l, hex, hy⟩ := literal_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL
    obtain ⟨m1, bs1, bins1, hdrop, h1, -, hk1⟩ := drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, ⟨bs1, bins1, fr, h1, by omega⟩, hk1⟩
    simp only [«core:zlib/lz77_tokens», show ((2 : Int32) == 2) = true from rfl, ↓reduceIte]
||||||| 4d0464ba83c
  by_cases h2 : strategy = 2
  · subst h2
    obtain ⟨l, hex, hy⟩ := literal_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL
    obtain ⟨m1, bs1, bins1, hdrop, h1, -⟩ := drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, bs1, bins1, fr, h1, by omega⟩
    simp only [«core:zlib/lz77_tokens», show ((2 : Int32) == 2) = true from rfl, ↓reduceIte]
=======
  cases h2 : strategy == «core:deflate/Strategy».HuffmanOnly
  case true =>
    obtain ⟨l, hex, (hy : Yields F («core:deflate/literal_tokens» _ 0 _) _ _)⟩ :=
      literal_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL
    obtain ⟨m1, bs1, bins1, hdrop, h1, -⟩ := drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, bs1, bins1, fr, h1, by omega⟩
    simp only [«core:deflate/lz77_tokens», h2, ↓reduceIte]
>>>>>>> origin/main
    rw [bind_ok _ _ _ _ _ _ (hy mem hd)]
    simp only [Bool.not_false, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ hdrop]
    rfl
<<<<<<< HEAD
  by_cases h3 : strategy = 3
  · subst h3
    obtain ⟨l, hex, hy⟩ := rle_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL (by omega)
    obtain ⟨m1, bs1, bins1, hdrop, h1, -, hk1⟩ := drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, ⟨bs1, bins1, fr, h1, by omega⟩, hk1⟩
    simp only [«core:zlib/lz77_tokens», show ((3 : Int32) == 2) = false from rfl,
      show ((3 : Int32) == 3) = true from rfl, Bool.false_eq_true, ↓reduceIte]
||||||| 4d0464ba83c
  by_cases h3 : strategy = 3
  · subst h3
    obtain ⟨l, hex, hy⟩ := rle_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL (by omega)
    obtain ⟨m1, bs1, bins1, hdrop, h1, -⟩ := drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, bs1, bins1, fr, h1, by omega⟩
    simp only [«core:zlib/lz77_tokens», show ((3 : Int32) == 2) = false from rfl,
      show ((3 : Int32) == 3) = true from rfl, Bool.false_eq_true, ↓reduceIte]
=======
  cases h3 : strategy == «core:deflate/Strategy».Rle
  case true =>
    obtain ⟨l, hex, (hy : Yields F («core:deflate/rle_tokens» _ 0 _) _ _)⟩ :=
      rle_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL (by omega)
    obtain ⟨m1, bs1, bins1, hdrop, h1, -⟩ := drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, bs1, bins1, fr, h1, by omega⟩
    simp only [«core:deflate/lz77_tokens», h2, h3, Bool.false_eq_true, ↓reduceIte]
>>>>>>> origin/main
    rw [bind_ok _ _ _ _ _ _ (hy mem hd)]
    simp only [Bool.not_false, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ hdrop]
    rfl
  obtain ⟨m1, Qh, Qp, hof, -, hap, hmt, -⟩ := of_ok mem F (linAt P data.size) (Int32.ofNat L) P data h hb hd hF hroom
<<<<<<< HEAD
  let m : Matcher := { bytes := linAt P data.size, len := Int32.ofNat L, head := filledAt Qh 32768, prev := filledAt Qp 32768 }
  have hpick : ∀ b : Bool, ∃ r m2, (if b then «core:zlib/lazy_tokens» m config else «core:zlib/fast_tokens» m config)
      m1 F = .ok (r, m2) ∧ Emitted m P Qh Qp data L mem.blocks r m2 := by
    intro b
    cases b
    · exact fast_tokens_ok m config P Qh Qp data L mc nice F rfl rfl rfl rfl hap hsz hL hmc hmc' hnice hnice' hFL
        hFmc (by omega) m1 hmt
    · exact lazy_tokens_ok m config P Qh Qp data L mc nice F rfl rfl rfl rfl hap hsz hL hmc hmc' hnice hnice' hFL
        hFmc (by omega) m1 hmt
  have hne2 : (strategy == 2) = false := by simp [h2]
  have hne3 : (strategy == 3) = false := by simp [h3]
  simp only [«core:zlib/lz77_tokens», hne2, hne3, Bool.false_eq_true, ↓reduceIte]
||||||| 4d0464ba83c
  have dd := hap
  obtain ⟨d1, d2, d3, -, -⟩ := dd
  let m : Matcher := { bytes := linAt P data.size, len := Int32.ofNat L, head := filledAt Qh 32768, prev := filledAt Qp 32768 }
  have hdrops : ∀ m2, MT P Qh Qp data m2 → ∃ m3 m4 m5 bs5 bins5 fr5, Heap bs5 bins5 fr5 m5 ∧ fr5 < 2 ^ 31 ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P, bytes := Int32.ofNat data.size } m2 F = .ok ((), m3) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qh, bytes := Int32.ofNat (32768 * 4) } m3 F = .ok ((), m4) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qp, bytes := Int32.ofNat (32768 * 4) } m4 F = .ok ((), m5) := by
    intro m2 hm2
    obtain ⟨-, -, -, -, -, ⟨bs2, bins2, fr2, hh2, iP, iQh, iQp, ifr⟩, -⟩ := hm2
    obtain ⟨m3, bs3, bins3, e3, hh3, hk3, -⟩ := drop_ok m2 F P data.size hh2 (Or.inl iP)
    obtain ⟨m4, bs4, bins4, e4, hh4, hk4, -⟩ := drop_ok m3 F Qh (32768 * 4) hh3
      (Or.inl (hk3 _ iQh (by show Qh ≠ P; omega)))
    obtain ⟨m5, bs5, bins5, e5, hh5, -⟩ := drop_ok m4 F Qp (32768 * 4) hh4
      (Or.inl (hk4 _ (hk3 _ iQp (by show Qp ≠ P; omega)) (by show Qp ≠ Qh; omega)))
    exact ⟨m3, m4, m5, bs5, bins5, fr2, hh5, ifr, e3, e4, e5⟩
  have hpick : ∀ b : Bool, ∃ r m2, (if b then «core:zlib/lazy_tokens» m config else «core:zlib/fast_tokens» m config)
      m1 F = .ok (r, m2) ∧ Emitted m P Qh Qp data L r m2 := by
    intro b
    cases b
    · exact fast_tokens_ok m config P Qh Qp data L mc nice F rfl rfl rfl rfl hap hsz hL hmc hmc' hnice hnice' hFL
        hFmc (by omega) m1 hmt
    · exact lazy_tokens_ok m config P Qh Qp data L mc nice F rfl rfl rfl rfl hap hsz hL hmc hmc' hnice hnice' hFL
        hFmc (by omega) m1 hmt
  have hne2 : (strategy == 2) = false := by simp [h2]
  have hne3 : (strategy == 3) = false := by simp [h3]
  simp only [«core:zlib/lz77_tokens», hne2, hne3, Bool.false_eq_true, ↓reduceIte]
=======
  have dd := hap
  obtain ⟨d1, d2, d3, -, -⟩ := dd
  let m : Matcher :=
    { bytes := linAt P data.size, len := Int32.ofNat L, window := 32768, low := 0, head := filledAt Qh 32768,
      prev := filledAt Qp 32768 }
  have hw : Whole m L := ⟨rfl, rfl, rfl⟩
  have hdrops : ∀ m2, MT P Qh Qp data m2 → ∃ m3 m4 m5 bs5 bins5 fr5, Heap bs5 bins5 fr5 m5 ∧ fr5 < 2 ^ 31 ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P, bytes := Int32.ofNat data.size } m2 F = .ok ((), m3) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qh, bytes := Int32.ofNat (32768 * 4) } m3 F = .ok ((), m4) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qp, bytes := Int32.ofNat (32768 * 4) } m4 F = .ok ((), m5) := by
    intro m2 hm2
    obtain ⟨-, -, -, -, -, ⟨bs2, bins2, fr2, hh2, iP, iQh, iQp, ifr⟩, -⟩ := hm2
    obtain ⟨m3, bs3, bins3, e3, hh3, hk3, -⟩ := drop_ok m2 F P data.size hh2 (Or.inl iP)
    obtain ⟨m4, bs4, bins4, e4, hh4, hk4, -⟩ := drop_ok m3 F Qh (32768 * 4) hh3
      (Or.inl (hk3 _ iQh (by show Qh ≠ P; omega)))
    obtain ⟨m5, bs5, bins5, e5, hh5, -⟩ := drop_ok m4 F Qp (32768 * 4) hh4
      (Or.inl (hk4 _ (hk3 _ iQp (by show Qp ≠ P; omega)) (by show Qp ≠ Qh; omega)))
    exact ⟨m3, m4, m5, bs5, bins5, fr2, hh5, ifr, e3, e4, e5⟩
  have hsearch : Reaches F («core:deflate/search_tokens» m 0 config) (MT P Qh Qp data)
      (Emitted m P Qh Qp data L) := by
    simp only [«core:deflate/search_tokens»]
    cases config.use_lazy <;> simp only [Bool.false_eq_true, ↓reduceIte] <;>
      refine (bind_pure (m := M) _).symm ▸ ?_
    · exact fast_tokens_ok m config P Qh Qp data L mc nice F rfl rfl rfl hw hap hsz hL hmc hmc' hnice hnice' hFL
        hFmc (by omega)
    · exact lazy_tokens_ok m config P Qh Qp data L mc nice F rfl rfl rfl hw hap hsz hL hmc hmc' hnice hnice' hFL
        hFmc (by omega)
  simp only [«core:deflate/lz77_tokens», h2, h3, Bool.false_eq_true, ↓reduceIte, «core:deflate/WINDOW», pure_bind]
>>>>>>> origin/main
  rw [bind_ok _ _ _ _ _ _ hof]
  obtain ⟨⟨l, mm⟩, m2, e2, ⟨hex, hmm, hm2⟩⟩ := hsearch m1 hmt
  simp only at hmm
  subst hmm
<<<<<<< HEAD
  obtain ⟨m3, m4, m5, bs5, bins5, fr5, hh5, hfr5, hl5, e3, e4, e5⟩ := matcher_drops F m2 hap (by omega) hm2
  refine ⟨l, m5, ?_, hex, ⟨bs5, bins5, fr5, hh5, hfr5⟩, hl5⟩
  cases hu : config.use_lazy <;> simp only [hu, Bool.false_eq_true, ↓reduceIte] at e2 ⊢ <;>
  · rw [bind_ok _ _ _ _ _ _ e2]
    simp only [m, Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ e3, bind_ok _ _ _ _ _ _ e4, bind_ok _ _ _ _ _ _ e5]
    rfl
||||||| 4d0464ba83c
  obtain ⟨m3, m4, m5, bs5, bins5, fr5, hh5, hfr5, e3, e4, e5⟩ := hdrops m2 hm2
  refine ⟨l, m5, ?_, hex, bs5, bins5, fr5, hh5, hfr5⟩
  cases hu : config.use_lazy <;> simp only [hu, Bool.false_eq_true, ↓reduceIte] at e2 ⊢ <;>
  · rw [bind_ok _ _ _ _ _ _ e2]
    simp only [m, Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ e3, bind_ok _ _ _ _ _ _ e4, bind_ok _ _ _ _ _ _ e5]
    rfl
=======
  obtain ⟨m3, m4, m5, bs5, bins5, fr5, hh5, hfr5, e3, e4, e5⟩ := hdrops m2 hm2
  refine ⟨l, m5, ?_, hex, bs5, bins5, fr5, hh5, hfr5⟩
  rw [bind_ok _ _ _ _ _ _ e2]
  simp only [m, Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  rw [bind_ok _ _ _ _ _ _ e3, bind_ok _ _ _ _ _ _ e4, bind_ok _ _ _ _ _ _ e5]
  rfl
>>>>>>> origin/main

/-- The input and the zeros `lower_padded` puts after it. -/
def padded (data : ByteArray) : ByteArray := data ++ ⟨Array.replicate 16 0⟩

theorem padded_size (data : ByteArray) : (padded data).size = data.size + 16 := by
  rw [padded, ByteArray.size_append]
  rfl

/-- `lower_padded`, run from `mem0`, whose `realloc` is the heap `mem`'s, hands
out a block holding the input and 16 zeros, apart from every block handed out
before. -/
theorem lower_padded_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem0 mem : Mem) (F : Nat)
    (hfirst : ReallocsAs mem0 mem F) (input : Bytes) (data : ByteArray) (hr : Rep input data)
    (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hFd : data.size < F)
    (hroom : fr + wide (data.size + 16) < 2 ^ 32) :
    ∃ mem' P bs' bins' fr', «core:deflate/lower_padded» input mem0 F = .ok (linAt P (data.size + 16), mem') ∧
      Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide (data.size + 16) ∧
      mem'.blocks = (P, data.size + 16) :: mem.blocks ∧ (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ P ∨ P + data.size + 16 ≤ q) ∧
      Holds P (padded data) 0 (padded data).size mem' := by
  have h30 := hr.h30
  obtain ⟨m1, P, bs1, bins1, fr1, hR, h1, hfr1, hbl, hpb, -, hap, -, -, -, -⟩ :=
    realloc_alloc_ok mem F (data.size + 16) h 0 16 (by omega) (by omega) hF hroom
  have hP1 : (P, data.size + 16) ∈ m1.blocks := by rw [hbl]; exact List.mem_cons_self ..
  have hblk := h1.block hP1
  have hw1 := h1.hwsz
  obtain ⟨m2, e2, hc⟩ := to_memory_runs input.repr data 0 P F m1 (by simpa using hr.hd) (by have := hr.hsz; omega)
    (by omega) (by omega) hFd m1 ⟨⟨by omega, by omega, fun k _ hk => absurd hk (Nat.not_lt_zero _)⟩,
      Touched.refl _ _ _, by omega, by omega⟩
  obtain ⟨hcopy, ht2, -, -⟩ := hc
  have hPd := address_ofNat (show P + data.size < 2 ^ 32 by omega)
  have h16 := address_ofNat (show 16 < 2 ^ 32 by omega)
  obtain ⟨m3, e3, f1, f2, f3, f4, f5, fj⟩ := Builtin.memory_fill_ok (Int32.ofNat (P + data.size)) 0
    (Int32.ofNat 16) m2 F (by rw [hPd, h16, ht2.1]; omega) (by rw [hPd, h16, ht2.2.1]; omega)
  rw [hPd, h16] at fj
  have ht3 : Touched (P + data.size) 16 m2 m3 := ⟨f1, f2, f3, f4, f5, fun j hj => by
    have := fj j
    simp only [hj, ↓reduceIte] at this
    exact this⟩
  have ht := Touched.trans (Touched.widen ht2 (Nat.le_refl P) (by omega))
    (Touched.widen ht3 (show P ≤ P + data.size by omega) (show P + data.size + 16 ≤ P + (data.size + 16) by omega))
  refine ⟨m3, P, bs1, bins1, fr1, ?_, h1.touched ht hP1 (Nat.le_refl P) (Nat.le_refl _), hfr1,
    ht.2.2.1 ▸ hbl, fun q m hq => by have := hap q m hq; omega, ?_⟩
  · have e2' : «core:rt/gc_array_to_memory» input.repr (Int32.ofNat 0 + Int32.ofNat 0) (Int32.ofNat P)
        (Int32.ofNat data.size) m1 F = .ok ((), m2) := by rw [i32_add]; exact e2
    simp (disch := omega) only [«core:deflate/lower_padded», «core:deflate/LOWERED_PAD»,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len»,
      «core:linear/core:linear/LinearArray<u8>::of_bytes<&core:prelude/bytes.wado/ByteList>»,
      «core:linear/core:linear/LinearArray<u8>::of_bytes$unchecked<&core:prelude/bytes.wado/ByteList>»,
      «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/slice.wado/AsSlice::as_slice»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_new»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start»,
      «core:linear/core:linear/LinearArray<u8>::unwritten$unchecked», «core:linear/ALIGN», Builtin.size_of,
      show Bits.width UInt8 = 1 from rfl, hr.hu, i32_lit, i32_le, i32_sub, i32_add, i32_mul, Nat.zero_le,
      Nat.sub_zero, Nat.add_zero, Nat.mul_one, decide_true, Bool.true_and, Bool.and_self,
      Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, bind_assoc, Nat.le_refl,
      show (16 ≤ 2147483647 - data.size) = True from eq_true (by omega)]
    have hR' : Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0) (Int32.ofNat 16)
        (Int32.ofNat (data.size + 16)) mem0 F = .ok (Int32.ofNat P, m1) := by
      have hR2 := hR
      rw [cast_u32_i32] at hR2
      rw [hfirst]
      exact hR2
    rw [bind_ok _ _ _ _ _ _ hR', bind_ok _ _ _ _ _ _ e2, i32_add, bind_ok _ _ _ _ _ _ e3]
    rfl
  · have hs := ht.1
    rw [padded_size]
    refine ⟨by omega, by omega, fun k _ hk => ?_⟩
    have := fj (P + k)
    by_cases hk' : k < data.size
    · simp only [show ¬ (P + data.size ≤ P + k ∧ P + k < P + data.size + 16) by omega, ↓reduceIte] at this
      rw [this.1, this.2, (hcopy.2.2 k (Nat.zero_le _) hk').1, (hcopy.2.2 k (Nat.zero_le _) hk').2, padded,
        append_zeros_get!]
      exact ⟨rfl, rfl⟩
    · simp only [show P + data.size ≤ P + k ∧ P + k < P + data.size + 16 by omega, and_self, ↓reduceIte] at this
      rw [this.1, this.2, padded, append_zeros_get!, getElem!_neg data k hk']
      exact ⟨rfl, rfl⟩

theorem input_padded (data : ByteArray) (n : Nat) : input (padded data) n = input data n := by
  simp only [input, padded, append_zeros_get!]

open Zlib.BlockWrite in
theorem input_bytesOf (x : List UInt8) : input (bytesOf x) x.length = x := by
  apply List.ext_getElem (by rw [input_length])
  intro i h1 h2
  rw [input_get _ _ _ h1]
  rw [getElem!_pos (bytesOf x) i (by rw [bytesOf_size]; exact h2)]
  simp [bytesOf, ByteArray.getElem_eq_getElem_data]

/-- `lower_padded`, then `lz77_tokens` on what it hands out, as `deflate_raw`
and `deflate_lowered` call them: tokens that expand to the input, whatever the
strategy, and a heap. -/
theorem lowered_tokens_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (input' : Bytes) (data : ByteArray) (hr : Rep input' data) (config : Config)
    (strategy : «core:deflate/Strategy») (mc nice : Nat) (h : Heap bs bins fr mem) (hL : data.size + 16 < 2 ^ 28)
    (hmc : config.max_chain = Int32.ofNat mc) (hmc' : mc < 2 ^ 31)
    (hnice : config.nice_length = Int32.ofNat nice) (hnice' : nice < 2 ^ 31)
    (hF : 2 ^ 28 < F) (hFmc : mc < F) (hroom : fr + wide (data.size + 16) + 2 * wide 131072 < 2 ^ 31) :
    ∃ lowered mem1 l mem2, «core:deflate/lower_padded» input' mem F = .ok (lowered, mem1) ∧
      «core:deflate/lz77_tokens» lowered (Int32.ofNat data.size) strategy config mem1 F = .ok (l, mem2) ∧
      (∃ ts, IntsHold l (ts.map pack) ∧ Explained (input data data.size) ts) ∧
      ∃ bs' bins' fr', Heap bs' bins' fr' mem2 ∧ fr' < 2 ^ 31 := by
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  obtain ⟨m1, P, bs1, bins1, fr1, e1, h1, hfr1, hbl, -, hd⟩ :=
    lower_padded_ok mem mem F (fun _ _ _ _ => rfl) input' data hr h (by omega) (by omega) (by omega)
  have hps := padded_size data
  obtain ⟨l, m2, e2, hex, hh2⟩ := lz77_tokens_ok m1 F config strategy P (padded data) data.size mc nice h1
    (by rw [hbl, hps]; exact List.mem_cons_self ..) hd hps (by omega) hmc hmc' hnice hnice' (by omega) (by omega)
    hFmc (by omega)
  rw [hps, input_padded] at *
  exact ⟨_, m1, l, m2, e1, e2, hex, hh2.1⟩

end TranslatedLz77
