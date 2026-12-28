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
    ∃ config mc nice, (∀ H, Returns F («core:deflate/get_deflate_config» (Int32.ofNat k) strategy) config H) ∧
      config.max_chain = Int32.ofNat mc ∧ mc ≤ 4096 ∧ config.nice_length = Int32.ofNat nice ∧ nice ≤ 258 := by
  have : ∀ config, (∀ H, Returns F («core:deflate/get_deflate_config» (Int32.ofNat k) strategy) config H) →
      (∃ mc, config.max_chain = Int32.ofNat mc ∧ mc ≤ 4096) →
      (∃ nice, config.nice_length = Int32.ofNat nice ∧ nice ≤ 258) →
      ∃ config mc nice, (∀ H, Returns F («core:deflate/get_deflate_config» (Int32.ofNat k) strategy) config H) ∧
        config.max_chain = Int32.ofNat mc ∧ mc ≤ 4096 ∧ config.nice_length = Int32.ofNat nice ∧ nice ≤ 258 :=
    fun config a ⟨mc, b, c⟩ ⟨nice, d, e⟩ => ⟨config, mc, nice, a, b, c, d, e⟩
  cases hs : strategy == «core:deflate/Strategy».Fixed
  all_goals rcases (show k = 1 ∨ k = 2 ∨ k = 3 ∨ k = 4 ∨ k = 5 ∨ k = 6 ∨ k = 7 ∨ k = 8 ∨ k = 9 by omega) with
    rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl
  all_goals
    apply this
    · intro H
      wado_step [«core:deflate/get_deflate_config», hs]
      exact Returns.pure _ _ _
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
    obtain ⟨mem', bs', bins', hdrop, hh', -, hk'⟩ := TranslatedLinear.drop_ok mem F P (x.length + 16) h (Or.inl hb)
    refine ⟨out, mem', ?_, hi, ⟨bs', bins', fr, hh', by omega⟩, hk'⟩
    simp only [«core:deflate/deflate_lowered$unchecked», show (Int32.ofNat 0 == 0) = true from rfl, ↓reduceIte,
      Bool.not_false]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (hyo mem trivial)]
    simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hdrop, pure, StateT.pure, ReaderT.pure, Except.pure]
  obtain ⟨config, mc, nice, hcfg, hmc, hmc', hnice, hnice'⟩ := deflate_config_ok k (by omega) hk strategy F
  obtain ⟨l, mem2, hlz, ⟨ts, htl, hex⟩, ⟨bs', bins', fr', hh2, hfr'⟩, hl2⟩ :=
    lz77_tokens_ok mem F config strategy P (padded (bytesOf x)) x.length mc nice h (by rw [hps]; exact hb)
      (by rw [hps]; exact hd) hps (by omega) hmc (by omega) hnice (by omega) (by omega) (by omega) (by omega) hroom
  rw [hps, input_padded, input_bytesOf] at *
  obtain ⟨out, e, hi⟩ := deflate_lowered_block mem F input x hin hx _ (Int32.ofNat k) strategy
    (fun h => hk0 (i32_ofNat_inj (b := 0) h (by omega) (by omega))) config hcfg l ts mem2 hlz
    htl hex (by omega)
  exact ⟨out, mem2, e, hi, ⟨bs', bins', fr', hh2, hfr'⟩, hl2⟩

end TranslatedDeflateLowered
