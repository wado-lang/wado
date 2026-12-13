import TranslatedTokens
import TranslatedInflateNew

/-!
# `deflate_lowered`'s LZ77 tokens explain the input, from a heap holding it
-/

open Wado Translated TranslatedStep TranslatedMatcher TranslatedTokens TranslatedAllocator TranslatedInflateNew
  TranslatedInflateZlib Zlib.Lz77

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
  TranslatedInflateBlocks.Holds.kept h (by have := h.1; omega) (Nat.le_refl P) (Nat.le_refl _) (Or.inl hb)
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
    (hF : 2 ^ 27 + 33 < F) (hroom : fr + 2 * wide 131072 < 2 ^ 32) :
    ∃ mem' Qh Qp, «core:zlib/core:zlib/Matcher::of» bytes len mem F =
        .ok ({ bytes, len, head := filledAt Qh 32768, prev := filledAt Qp 32768 }, mem') ∧
      (∀ q m, (q, m) ∈ mem.blocks → (q + m ≤ Qh ∨ Qh + 131072 ≤ q) ∧ (q + m ≤ Qp ∨ Qp + 131072 ≤ q)) ∧
      Apart P data.size Qh Qp ∧ MT P Qh Qp data mem' ∧
      Words Qh (slots (Bits.toNat (-1 : Int32))) mem' ∧ Words Qp (slots (Bits.toNat (-1 : Int32))) mem' := by
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  have hP := h.block hb
  simp only [wide] at hroom
  obtain ⟨m1, Qh, bs1, bins1, fr1, hf1, h1, hfr1, hbl1, hsz1, hap1, -, -, hko1, hr1⟩ :=
    filled_ok mem F 32768 (-1) h (by decide) (by decide) (by omega) (by omega) (by simp only [wide]; omega)
  have hl1 := h1.core.tiles.length
  have h132 := h1.core.hfr32
  simp only [wide] at hfr1
  have hQh1 : (Qh, 131072) ∈ m1.blocks := by rw [hbl1]; exact List.mem_cons_self ..
  have hP1 : (P, data.size) ∈ m1.blocks := by rw [hbl1]; exact List.mem_cons_of_mem _ hb
  obtain ⟨m2, Qp, bs2, bins2, fr2, hf2, h2, -, hbl2, hsz2, hap2, -, -, hko2, hr2⟩ :=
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
      slots_full _, slots_full _, ⟨bs2, bins2, fr2, h2, by rw [hbl2]; exact List.mem_cons_of_mem _ hP1, hQh2, hQp2⟩,
      by omega, by omega, by omega, by omega⟩, wh, wp⟩
  have e1 : «core:linear/core:linear/LinearArray<i32>::filled» (32768 : Int32) (-1) mem F =
      .ok (filledAt Qh 32768, m1) := hf1
  have e2 : «core:linear/core:linear/LinearArray<i32>::filled» (32768 : Int32) (-1) m1 F =
      .ok (filledAt Qp 32768, m2) := hf2
  simp only [«core:zlib/core:zlib/Matcher::of», «core:zlib/WINDOW», pure_bind]
  rw [bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2]
  rfl

/-- `lz77_tokens` emits tokens that expand to the input, whatever the strategy,
from a heap holding the lowered input, and leaves a heap. -/
theorem lz77_tokens_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat) (config : Config)
    (strategy : Int32) (P : Nat) (data : ByteArray) (L mc nice : Nat)
    (h : Heap bs bins fr mem) (hb : (P, data.size) ∈ mem.blocks) (hd : Holds P data 0 data.size mem)
    (hsz : data.size = L + 16) (hL : L + 16 < 2 ^ 28)
    (hmc : config.max_chain = Int32.ofNat mc) (hmc' : mc < 2 ^ 31)
    (hnice : config.nice_length = Int32.ofNat nice) (hnice' : nice < 2 ^ 31)
    (hF : 2 ^ 27 + 33 < F) (hFL : L < F) (hFmc : mc < F) (hroom : fr + 2 * wide 131072 < 2 ^ 32) :
    ∃ l mem', «core:zlib/lz77_tokens» (linAt P data.size) (Int32.ofNat L) strategy config mem F = .ok (l, mem') ∧
      (∃ ts, IntsHold l (ts.map pack) ∧ Explained (input data L) ts) ∧ ∃ bs' bins' fr', Heap bs' bins' fr' mem' := by
  have hP := h.block hb
  by_cases h2 : strategy = 2
  · subst h2
    obtain ⟨l, hex, hy⟩ := literal_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL
    obtain ⟨m1, bs1, bins1, hdrop, h1, -⟩ := TranslatedInflateZlib.drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, bs1, bins1, fr, h1⟩
    simp only [«core:zlib/lz77_tokens», show ((2 : Int32) == 2) = true from rfl, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ (hy mem hd)]
    simp only [linAt, Bool.not_false, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ hdrop]
    rfl
  by_cases h3 : strategy = 3
  · subst h3
    obtain ⟨l, hex, hy⟩ := rle_tokens_ok (linAt P data.size) P data L F rfl rfl (by omega) (by omega) hFL (by omega)
    obtain ⟨m1, bs1, bins1, hdrop, h1, -⟩ := TranslatedInflateZlib.drop_ok mem F P data.size h (Or.inl hb)
    refine ⟨l, m1, ?_, hex, bs1, bins1, fr, h1⟩
    simp only [«core:zlib/lz77_tokens», show ((3 : Int32) == 2) = false from rfl,
      show ((3 : Int32) == 3) = true from rfl, Bool.false_eq_true, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ (hy mem hd)]
    simp only [linAt, Bool.not_false, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ hdrop]
    rfl
  obtain ⟨m1, Qh, Qp, hof, -, hap, hmt, -⟩ := of_ok mem F (linAt P data.size) (Int32.ofNat L) P data h hb hd hF hroom
  have dd := hap
  obtain ⟨d1, d2, d3, -, -⟩ := dd
  let m : Matcher := { bytes := linAt P data.size, len := Int32.ofNat L, head := filledAt Qh 32768, prev := filledAt Qp 32768 }
  have hdrops : ∀ m2, MT P Qh Qp data m2 → ∃ m3 m4 m5 bs5 bins5 fr5, Heap bs5 bins5 fr5 m5 ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P, bytes := Int32.ofNat data.size } m2 F = .ok ((), m3) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qh, bytes := Int32.ofNat (32768 * 4) } m3 F = .ok ((), m4) ∧
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Qp, bytes := Int32.ofNat (32768 * 4) } m4 F = .ok ((), m5) := by
    intro m2 hm2
    obtain ⟨-, -, -, -, -, ⟨bs2, bins2, fr2, hh2, iP, iQh, iQp⟩, -⟩ := hm2
    obtain ⟨m3, bs3, bins3, e3, hh3, hk3⟩ := TranslatedInflateZlib.drop_ok m2 F P data.size hh2 (Or.inl iP)
    obtain ⟨m4, bs4, bins4, e4, hh4, hk4⟩ := TranslatedInflateZlib.drop_ok m3 F Qh (32768 * 4) hh3
      (Or.inl (hk3 _ iQh (by show Qh ≠ P; omega)))
    obtain ⟨m5, bs5, bins5, e5, hh5, -⟩ := TranslatedInflateZlib.drop_ok m4 F Qp (32768 * 4) hh4
      (Or.inl (hk4 _ (hk3 _ iQp (by show Qp ≠ P; omega)) (by show Qp ≠ Qh; omega)))
    exact ⟨m3, m4, m5, bs5, bins5, fr2, hh5, e3, e4, e5⟩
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
  rw [bind_ok _ _ _ _ _ _ hof]
  obtain ⟨⟨l, mm⟩, m2, e2, ⟨hex, hmm, hm2⟩⟩ := hpick config.use_lazy
  simp only at hmm
  subst hmm
  obtain ⟨m3, m4, m5, bs5, bins5, fr5, hh5, e3, e4, e5⟩ := hdrops m2 hm2
  refine ⟨l, m5, ?_, hex, bs5, bins5, fr5, hh5⟩
  cases hu : config.use_lazy <;> simp only [hu, Bool.false_eq_true, ↓reduceIte] at e2 ⊢ <;>
  · rw [bind_ok _ _ _ _ _ _ e2]
    simp only [m, linAt, filledAt, Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    rw [bind_ok _ _ _ _ _ _ e3, bind_ok _ _ _ _ _ _ e4, bind_ok _ _ _ _ _ _ e5]
    rfl

/-- info: 'TranslatedLz77.of_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms of_ok

/-- info: 'TranslatedLz77.lz77_tokens_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms lz77_tokens_ok

end TranslatedLz77
