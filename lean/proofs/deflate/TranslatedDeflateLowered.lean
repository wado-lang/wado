import TranslatedDeflateBlock
import TranslatedLz77

open Wado Translated Zlib BlockWrite TranslatedStep TranslatedDeflateBlock TranslatedLz77

/-!
# `deflate_lowered` writes blocks that inflate to its input
-/

namespace TranslatedDeflateLowered

/-- `get_deflate_config` at levels 1 to 9 and any strategy: a chain and a nice
length within what `lz77_tokens_ok` takes. -/
theorem deflate_config_ok (k : Nat) (h1 : 1 ≤ k) (h9 : k ≤ 9) (strategy : «core:deflate/Strategy») (F : Nat) :
    ∃ config mc nice, (∀ H, Yields F («core:deflate/get_deflate_config» (Int32.ofNat k) strategy) config H) ∧
      config.max_chain = Int32.ofNat mc ∧ mc ≤ 4096 ∧ config.nice_length = Int32.ofNat nice ∧ nice ≤ 258 := by
  have : ∀ config, (∀ H, Yields F («core:deflate/get_deflate_config» (Int32.ofNat k) strategy) config H) →
      (∃ mc, config.max_chain = Int32.ofNat mc ∧ mc ≤ 4096) →
      (∃ nice, config.nice_length = Int32.ofNat nice ∧ nice ≤ 258) →
      ∃ config mc nice, (∀ H, Yields F («core:deflate/get_deflate_config» (Int32.ofNat k) strategy) config H) ∧
        config.max_chain = Int32.ofNat mc ∧ mc ≤ 4096 ∧ config.nice_length = Int32.ofNat nice ∧ nice ≤ 258 :=
    fun config a ⟨mc, b, c⟩ ⟨nice, d, e⟩ => ⟨config, mc, nice, a, b, c, d, e⟩
  cases hs : strategy == «core:deflate/Strategy».Fixed
  all_goals rcases (show k = 1 ∨ k = 2 ∨ k = 3 ∨ k = 4 ∨ k = 5 ∨ k = 6 ∨ k = 7 ∨ k = 8 ∨ k = 9 by omega) with
    rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl
  all_goals
    apply this
    · intro H
      wado_step [«core:deflate/get_deflate_config», hs]
      exact Yields.pure _ _ _
    all_goals exact ⟨_, rfl, by decide⟩

/-- `deflate_lowered`, at a level from 0 to 9 and any strategy, over the input
as `lower_padded` leaves it in a block the heap owns, writes blocks that
inflate to the input and leaves a heap holding none of the blocks it took and
not the input's. -/
theorem deflate_lowered_ok {bs : List TranslatedAllocator.Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem)
    (F : Nat) (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : TranslatedLinear.Rep input (bytesOf x)) (hx : x.length < 2 ^ 26) (P : Nat)
    (h : TranslatedAllocator.Heap bs bins fr mem) (hb : (P, x.length + 16) ∈ mem.blocks)
    (hd : Wado.Holds P (TranslatedLz77.padded (bytesOf x)) 0 (x.length + 16) mem)
    (k : Nat) (hk : k ≤ 9) (strategy : «core:deflate/Strategy»)
    (hroom : fr + 2 * TranslatedAllocator.wide 131072 < 2 ^ 31) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:deflate/deflate_lowered» input (TranslatedLinear.linAt P (x.length + 16))
        (Int32.ofNat k) strategy mem F = .ok (out, mem') ∧ Inflates out x ∧
      (∃ bs' bins' fr', TranslatedAllocator.Heap bs' bins' fr' mem' ∧ fr' < 2 ^ 31) ∧
      ∀ y ∈ mem'.blocks, y ∈ mem.blocks ∧ y.1 ≠ P := by
  have hu := hin.hu
  rw [bytesOf_size] at hu
  rw [«core:deflate/deflate_lowered»]
  wado_step [«core:linear/core:linear/LinearArray<u8>::len», «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len»,
    hu, «core:deflate/LOWERED_PAD»]
  have hps : (padded (bytesOf x)).size = x.length + 16 := by rw [padded_size, bytesOf_size]
  by_cases hk0 : k = 0
  · subst hk0
    obtain ⟨out, hi, hyo⟩ := deflate_stored_inflates input x hin (by omega) F (by omega) (fun _ => True)
<<<<<<< HEAD
    obtain ⟨mem', bs', bins', hdrop, hh', -, hk'⟩ := TranslatedLinear.drop_ok mem F P (x.length + 16) h (Or.inl hb)
    refine ⟨out, mem', ?_, hi, ⟨bs', bins', fr, hh', by omega⟩, hk'⟩
    simp only [«core:zlib/deflate_lowered$unchecked», show (Int32.ofNat 0 == 0) = true from rfl, ↓reduceIte,
||||||| 4d0464ba83c
    obtain ⟨mem', bs', bins', hdrop, hh', -⟩ := TranslatedLinear.drop_ok mem F P (x.length + 16) h (Or.inl hb)
    refine ⟨out, mem', ?_, hi, bs', bins', fr, hh', by omega⟩
    simp only [«core:zlib/deflate_lowered$unchecked», show (Int32.ofNat 0 == 0) = true from rfl, ↓reduceIte,
=======
    obtain ⟨mem', bs', bins', hdrop, hh', -⟩ := TranslatedLinear.drop_ok mem F P (x.length + 16) h (Or.inl hb)
    refine ⟨out, mem', ?_, hi, bs', bins', fr, hh', by omega⟩
    simp only [«core:deflate/deflate_lowered$unchecked», show (Int32.ofNat 0 == 0) = true from rfl, ↓reduceIte,
>>>>>>> origin/main
      Bool.not_false]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (hyo mem trivial)]
    simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hdrop, pure, StateT.pure, ReaderT.pure, Except.pure]
<<<<<<< HEAD
  obtain ⟨config, mc, nice, hcfg, hmc, hmc', hnice, hnice'⟩ := deflate_config_ok k (by omega) hk F
  have hl0 : (Int32.ofNat k == Int32.ofNat 0) = false := by rw [i32_beq k 0 (by omega) (by omega)]; simpa using hk0
  by_cases h4 : strategy = 4
  · subst h4
    obtain ⟨out, mem', e, hi, hh⟩ := huffman_lowered_ok mem F input x hin hx P h hb hd hroom hF
    refine ⟨out, mem', ?_, hi, hh⟩
    simp only [«core:zlib/deflate_lowered$unchecked», hl0, Bool.false_eq_true, ↓reduceIte,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, pure_bind,
      «core:zlib/huffman_lowered», i32_lit,
      «core:linear/core:linear/LinearArray<u8>::len», «core:zlib/LOWERED_PAD», i32_add,
      show (Int32.ofNat 4 == Int32.ofNat 4) = true from rfl, beq_self_eq_true, Bool.not_true]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ e]
    rfl
  have hs4 : (strategy == Int32.ofNat 4) = false := by simpa using h4
  by_cases hx0 : x = []
  · subst hx0
    obtain ⟨mem', bs', bins', hdrop, hh', -, hk'⟩ := TranslatedLinear.drop_ok mem F P (0 + 16) h (Or.inl hb)
    suffices hs : Reaches F («core:zlib/deflate_lowered$unchecked» input (TranslatedLinear.linAt P (0 + 16))
        (Int32.ofNat k) strategy) (· = mem) (fun out m => m = mem' ∧ Inflates out []) by
      obtain ⟨out, m, e, rfl, hi⟩ := hs mem rfl
      exact ⟨out, m, e, hi, ⟨bs', bins', fr, hh', by omega⟩, hk'⟩
    simp only [«core:zlib/deflate_lowered$unchecked», i32_lit, u32_lit, hl0, hs4, Bool.false_eq_true, ↓reduceIte,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, pure_bind, List.length_nil,
      show (Int32.ofNat 0 == Int32.ofNat 0) = true from rfl]
    refine Reaches.bind_yields (hcfg _) (fun _ _ => trivial) ?_
    refine reaches_bind2 (length_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
    refine reaches_bind2 (dist_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
    obtain ⟨w0, hy0, hw0⟩ := new_ok F
    refine Reaches.bind_yields hy0 (fun _ _ => trivial) ?_
    obtain ⟨lt, hylt, hlt⟩ := fixed_ltree_ok F (by omega) (fun _ => True)
    refine Reaches.bind_yields hylt (fun _ _ => trivial) ?_
    obtain ⟨w1, hy1, hw1⟩ := write_bits_ok F (by omega) w0 [] hw0 1 1 (by decide) (by decide) (by simp)
    refine Reaches.bind_yields hy1 (fun _ _ => trivial) ?_
    obtain ⟨w2, hy2, hw2⟩ := write_bits_ok F (by omega) w1 _ hw1 1 2 (by decide) (by decide)
      (by simp [lsbBits_length])
    refine Reaches.bind_yields hy2 (fun _ _ => trivial) ?_
    have hc256 : HasCode (lensArr fixLit 288) 256 := by rw [lit_arr]; exact fixed_lit_code 256 (by decide)
    have := codeBits_length _ _ hc256
    refine end_block lt hlt w2 _ hw2 (by simp [lsbBits_length]) F hF _ _ _ fun w4 hfill => ?_
    simp only [Bool.not_false, ↓reduceIte]
    refine Reaches.bind_runs (a := ()) (Q := (· = mem')) (fun m hm => ⟨mem', hm ▸ hdrop, rfl⟩) ?_
    refine fun m hm => ⟨_, m, rfl, hm, [.fixed []], ?_, ?_, by simp, by simp [Block.Ok], rfl⟩
    · simpa [stream, Block.bits, fixedBlock, blockData, lsbBits, lit_arr] using hfill
    · rw [lit_arr] at this
      simp [stream, Block.bits, fixedBlock, blockData, lsbBits_length]; omega
  obtain ⟨l, mem2, hlz, ⟨ts, htl, hex⟩, ⟨bs', bins', fr', hh2, hfr'⟩, hl2⟩ :=
||||||| 4d0464ba83c
  obtain ⟨config, mc, nice, hcfg, hmc, hmc', hnice, hnice'⟩ := deflate_config_ok k (by omega) hk F
  have hl0 : (Int32.ofNat k == Int32.ofNat 0) = false := by rw [i32_beq k 0 (by omega) (by omega)]; simpa using hk0
  by_cases h4 : strategy = 4
  · subst h4
    obtain ⟨out, mem', e, hi, hh⟩ := huffman_lowered_ok mem F input x hin hx P h hb hd hroom hF
    refine ⟨out, mem', ?_, hi, hh⟩
    simp only [«core:zlib/deflate_lowered$unchecked», hl0, Bool.false_eq_true, ↓reduceIte,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, pure_bind,
      «core:zlib/huffman_lowered», i32_lit,
      «core:linear/core:linear/LinearArray<u8>::len», «core:zlib/LOWERED_PAD», i32_add,
      show (Int32.ofNat 4 == Int32.ofNat 4) = true from rfl, beq_self_eq_true, Bool.not_true]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ e]
    rfl
  have hs4 : (strategy == Int32.ofNat 4) = false := by simpa using h4
  by_cases hx0 : x = []
  · subst hx0
    obtain ⟨mem', bs', bins', hdrop, hh', -⟩ := TranslatedLinear.drop_ok mem F P (0 + 16) h (Or.inl hb)
    suffices hs : Reaches F («core:zlib/deflate_lowered$unchecked» input (TranslatedLinear.linAt P (0 + 16))
        (Int32.ofNat k) strategy) (· = mem) (fun out m => m = mem' ∧ Inflates out []) by
      obtain ⟨out, m, e, rfl, hi⟩ := hs mem rfl
      exact ⟨out, m, e, hi, bs', bins', fr, hh', by omega⟩
    simp only [«core:zlib/deflate_lowered$unchecked», i32_lit, u32_lit, hl0, hs4, Bool.false_eq_true, ↓reduceIte,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, pure_bind, List.length_nil,
      show (Int32.ofNat 0 == Int32.ofNat 0) = true from rfl]
    refine Reaches.bind_yields (hcfg _) (fun _ _ => trivial) ?_
    refine reaches_bind2 (length_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
    refine reaches_bind2 (dist_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
    obtain ⟨w0, hy0, hw0⟩ := new_ok F
    refine Reaches.bind_yields hy0 (fun _ _ => trivial) ?_
    obtain ⟨lt, hylt, hlt⟩ := fixed_ltree_ok F (by omega) (fun _ => True)
    refine Reaches.bind_yields hylt (fun _ _ => trivial) ?_
    obtain ⟨w1, hy1, hw1⟩ := write_bits_ok F (by omega) w0 [] hw0 1 1 (by decide) (by decide) (by simp)
    refine Reaches.bind_yields hy1 (fun _ _ => trivial) ?_
    obtain ⟨w2, hy2, hw2⟩ := write_bits_ok F (by omega) w1 _ hw1 1 2 (by decide) (by decide)
      (by simp [lsbBits_length])
    refine Reaches.bind_yields hy2 (fun _ _ => trivial) ?_
    have hc256 : HasCode (lensArr fixLit 288) 256 := by rw [lit_arr]; exact fixed_lit_code 256 (by decide)
    have := codeBits_length _ _ hc256
    refine end_block lt hlt w2 _ hw2 (by simp [lsbBits_length]) F hF _ _ _ fun w4 hfill => ?_
    simp only [Bool.not_false, ↓reduceIte]
    refine Reaches.bind_runs (a := ()) (Q := (· = mem')) (fun m hm => ⟨mem', hm ▸ hdrop, rfl⟩) ?_
    refine fun m hm => ⟨_, m, rfl, hm, [.fixed []], ?_, ?_, by simp, by simp [Block.Ok], rfl⟩
    · simpa [stream, Block.bits, fixedBlock, blockData, lsbBits, lit_arr] using hfill
    · rw [lit_arr] at this
      simp [stream, Block.bits, fixedBlock, blockData, lsbBits_length]; omega
  obtain ⟨l, mem2, hlz, ⟨ts, htl, hex⟩, bs', bins', fr', hh2, hfr'⟩ :=
=======
  obtain ⟨config, mc, nice, hcfg, hmc, hmc', hnice, hnice'⟩ := deflate_config_ok k (by omega) hk strategy F
  obtain ⟨l, mem2, hlz, ⟨ts, htl, hex⟩, bs', bins', fr', hh2, hfr'⟩ :=
>>>>>>> origin/main
    lz77_tokens_ok mem F config strategy P (padded (bytesOf x)) x.length mc nice h (by rw [hps]; exact hb)
      (by rw [hps]; exact hd) hps (by omega) hmc (by omega) hnice (by omega) (by omega) (by omega) (by omega) hroom
  rw [hps, input_padded, input_bytesOf] at *
  obtain ⟨out, e, hi⟩ := deflate_lowered_block mem F input x hin hx _ (Int32.ofNat k) strategy
    (fun h => hk0 (i32_ofNat_inj (b := 0) h (by omega) (by omega))) config hcfg l ts mem2 hlz
    htl hex (by omega)
  exact ⟨out, mem2, e, hi, ⟨bs', bins', fr', hh2, hfr'⟩, hl2⟩

end TranslatedDeflateLowered
