import TranslatedAllocatorAlloc

/-!
# The translated allocator takes a block back

`fl_free`, run on a heap the records hold, frees a block in use and keeps the
records, the other blocks in use and their words. The proof follows its merge
with the free blocks on either side, but the theorem does not state the
merged layout: the records do not require free blocks to be merged.
-/

namespace TranslatedAllocator

open Wado Translated

variable {bins : Nat → List Nat} {fr : Nat}

theorem Tiles.mod16 : ∀ {l : List Blk} {a e : Nat}, Tiles l a e → e % 16 = a % 16
  | [], _, _, h => h ▸ rfl
  | _ :: _, _, _, ⟨_, _, h3, h⟩ => by have := Tiles.mod16 h; omega

/-- A block in use is in no bin. -/
theorem Core.used_out {bs : List Blk} {xs : List Nat} {W : Nat → Nat} (h : Core bs bins fr xs W) {B : Blk}
    (hB : B ∈ bs) (hu : B.used = true) (k : Nat) : B.addr ∉ bins k := fun hk => by
  obtain ⟨C, hC, hCa, hCu, -⟩ := h.binned k _ hk
  have := h.align hB; have := h.align hC
  have := h.own hB hC (o := 0) (o' := 0) (by omega) (by omega) (by omega)
  subst this
  rw [hu] at hCu; cases hCu

/-- The block `Core.unlink` takes out is in no bin after it. -/
theorem Core.unlinked {bs : List Blk} {xs : List Nat} {W : Nat → Nat} (h : Core bs bins fr xs W) (j i : Nat)
    (hi : i < (bins j).length) (k : Nat) :
    nth (bins j) i ∉ (fun k => if k = j then (bins j).eraseIdx i else bins k) k := fun hk => by
  by_cases hkj : k = j
  · subst hkj
    simp only [↓reduceIte] at hk
    obtain ⟨p, hp, hpi, hpe⟩ := List.mem_eraseIdx_iff_getElem.mp hk
    rw [nth_lt hi] at hpe
    exact hpi ((List.Nodup.getElem_inj (h.nodup k)).mp hpe)
  · simp only [hkj, ↓reduceIte] at hk
    obtain ⟨B, hB, hBa, -, hBk⟩ := h.member hi
    obtain ⟨C, hC, hCa, -, hCk⟩ := h.binned k _ hk
    have := h.align hB; have := h.align hC
    have := h.own hB hC (o := 0) (o' := 0) (by omega) (by omega) (by omega)
    subst this
    exact hkj (hCk.symm.trans hBk)

theorem erased_sub {j i k x : Nat} {bins : Nat → List Nat}
    (hx : x ∈ (fun k => if k = j then (bins j).eraseIdx i else bins k) k) : x ∈ bins k := by
  by_cases hkj : k = j
  · subst hkj; simp only [↓reduceIte] at hx; exact List.mem_of_mem_eraseIdx hx
  · simp only [hkj, ↓reduceIte] at hx; exact hx

theorem nth_index {l : List Nat} {x : Nat} (hx : x ∈ l) : ∃ i, i < l.length ∧ nth l i = x := by
  obtain ⟨i, hi, he⟩ := List.getElem_of_mem hx
  exact ⟨i, hi, by rw [nth_lt hi, he]⟩

/-- `A` holds `W`'s words but at `x`. -/
def Near (A W : Nat → Nat) (x : Nat) : Prop := ∀ y, y ≠ x → A y = W y

theorem Near.upd {A W : Nat → Nat} {x : Nat} (h : Near A W x) (a v : Nat) :
    Near (TranslatedAllocator.upd A a v) (TranslatedAllocator.upd W a v) x := fun y hy => by
  simp only [TranslatedAllocator.upd]; split
  · rfl
  · exact h y hy

theorem Near.ite {A1 A2 W1 W2 : Nat → Nat} {x : Nat} {c : Prop} [Decidable c] (h1 : Near A1 W1 x)
    (h2 : Near A2 W2 x) : Near (if c then A1 else A2) (if c then W1 else W2) x := by
  split
  · exact h1
  · exact h2

theorem Near.eraseW {A W : Nat → Nat} {x : Nat} (h : Near A W x) (j : Nat) (l : List Nat) (i : Nat) :
    Near (TranslatedAllocator.eraseW A j l i) (TranslatedAllocator.eraseW W j l i) x :=
  have h1 := Near.ite (c := (if i = 0 then 0 else nth l (i - 1)) = 0) (h.upd _ _) (h.upd _ _)
  Near.ite h1 (h1.upd _ _)

/-- `fl_set_tags` and `fl_push` of the blocks `mid`, all free or freed, taken
out of the bins, as one free block in its bin. -/
theorem release_ok {pre mid post : List Blk} {xs : List Nat} {a e : Nat} (mem : Mem) (F : Nat) (W A : Nat → Nat)
    (h : Core (pre ++ mid ++ post) bins fr xs W) (hA : ∀ c, c % 4 = 0 → wd mem c = A c)
    (hout : ∀ y, y % 4 = 0 → y + 4 ≤ a ∨ e ≤ y → A y = W y) (hmid : Tiles mid a e) (hne : mid ≠ [])
    (hin : ∀ m ∈ mid, ∀ k, m.addr ∉ bins k) (hxs : ∀ z ∈ xs, a ≤ z ∧ z < e) (hfr : fr ≤ mem.bytes.size)
    (h32 : mem.bytes.size ≤ 2 ^ 32) :
    ∃ m1 m2, «core:allocator/fl_set_tags» (UInt32.ofNat a) (UInt32.ofNat (e - a)) (UInt32.ofNat 0) mem F =
        .ok ((), m1) ∧ «core:allocator/fl_push» (UInt32.ofNat a) (UInt32.ofNat (e - a)) m1 F = .ok ((), m2) ∧
      Same mem m2 ∧ ∃ bins', Core (pre ++ [⟨a, e - a, false, 0⟩] ++ post) bins' fr [] (wd m2) ∧
      Untouched (pre ++ post) W (wd m2) := by
  obtain ⟨c, cs, rfl⟩ := List.exists_cons_of_ne_nil hne
  have hc := h.align (b := c) (by simp)
  have ha : c.addr = a := hmid.1
  have hlen := Tiles.length hmid
  have hm16 := Tiles.mod16 hmid
  have hle := Tiles.le hmid
  have hfr32 := h.hfr32
  obtain ⟨hpre, hpost⟩ := Tiles.seg h.tiles hmid hne
  have hef : e ≤ fr := Tiles.le hpost
  simp only [List.length_cons] at hlen
  obtain ⟨m1, e1, hs1, hW1⟩ := fl_set_tags_ok a (e - a) 0 mem F A hA (by omega) (by omega) (by omega) (by omega) h32
    (by omega) (by omega)
  let M : Blk := ⟨a, e - a, false, 0⟩
  let W1 := upd (upd A a (e - a + 0)) (a + (e - a) - 8) (e - a + 0)
  have hout1 : ∀ y, y % 4 = 0 → y + 4 ≤ a ∨ e ≤ y → W1 y = W y := fun y hy ho => by
    simp only [W1, upd, show ¬ y = a + (e - a) - 8 by omega, show ¬ y = a by omega, ↓reduceIte]
    exact hout y hy ho
  have hr := h.replace rfl hmid hne hin hxs (Ns := [M]) ⟨rfl, show 32 ≤ e - a by omega, show (e - a) % 16 = 0 by omega,
    show a + (e - a) = e by omega⟩ W1
    hout1 (fun n hn => by
      simp only [List.mem_singleton] at hn; subst hn
      simp only [W1, M, upd, Blk.tag, Bool.false_eq_true, ↓reduceIte, show ¬ a = a + (e - a) - 8 by omega,
        and_self]) [a] (fun n hn _ => by simp only [List.mem_singleton] at hn; subst hn; simp [M])
  have hy : ∀ k, a ∉ bins k := fun k => ha ▸ hin c (by simp) k
  have hM : M ∈ pre ++ [M] ++ post := by simp
  have hk : flBin (e - a) < 33 := by have := Nat.min_le_right ((e - a - 32) / 16) 32; simp only [flBin]; omega
  obtain ⟨hh4, hh⟩ := hr.head (flBin (e - a)) hk
  obtain ⟨m2, e2, hs2, hW2⟩ := fl_push_ok a (e - a) m1 F W1 hW1 (by omega) (by omega) (by omega)
    (by rw [hs1.1]; omega) (by rw [hs1.1]; exact h32) (by omega) hh4 (fun hn => by have := hh hn; rw [hs1.1]; omega)
  refine ⟨m1, m2, e1, e2, hs1.trans hs2, _, (hr.push hy hM rfl rfl).congr hW2, ?_⟩
  refine (Untouched.congr ?_ hW2)
  have hpu := (hr.push_untouched hM rfl rfl).sub (bs' := pre ++ post) fun b hb => by
    rcases List.mem_append.mp hb with hb | hb <;> simp [hb]
  refine fun b hb hu y hy h8 he => (hpu b hb hu y hy h8 he).trans ?_
  have : b.addr + b.size ≤ a ∨ e ≤ b.addr := by
    rcases List.mem_append.mp hb with hb | hb
    · exact .inl (hpre.bounds b hb).2.1
    · exact .inr (hpost.bounds b hb).1
  exact hout1 y hy (by omega)

/-- The rest of `fl_free`, once the block at `B` has its header cleared and the
free blocks `R` after it are out of the bins: merge the block before it if that
is free, and release the whole as one free block. -/
theorem merge_prev_ok {pre R post : List Blk} {B : Blk} {xs : List Nat} (mem : Mem) (F : Nat) (W A : Nat → Nat)
    (sz : Nat) (h : Core (pre ++ B :: (R ++ post)) bins fr xs W) (hBu : B.used = true)
    (hR : Tiles R (B.addr + B.size) (B.addr + sz)) (hRin : ∀ r ∈ R, ∀ k, r.addr ∉ bins k) (hxs : ∀ z ∈ xs, B.addr + B.size ≤ z ∧ z < B.addr + sz)
    (hA : ∀ c, c % 4 = 0 → wd mem c = A c) (hnear : Near A W B.addr) (hfr : fr ≤ mem.bytes.size)
    (h32 : mem.bytes.size ≤ 2 ^ 32) :
    ∃ mem', (do
        let hb ← Builtin.heap_base
        if decide (UInt32.ofNat B.addr > Wado.cast hb + UInt32.ofNat 152) = true then do
          let f ← «core:allocator/load» (UInt32.ofNat B.addr - UInt32.ofNat 8)
          let u ← «core:allocator/fl_used» f
          if (u == UInt32.ofNat 0) = true then do
            let ps ← «core:allocator/fl_size» f
            «core:allocator/fl_unlink» (UInt32.ofNat B.addr - ps)
            «core:allocator/fl_set_tags» (UInt32.ofNat B.addr - ps) (UInt32.ofNat sz + ps) (UInt32.ofNat 0)
            «core:allocator/fl_push» (UInt32.ofNat B.addr - ps) (UInt32.ofNat sz + ps)
            pure ()
          else do
            «core:allocator/fl_set_tags» (UInt32.ofNat B.addr) (UInt32.ofNat sz) (UInt32.ofNat 0)
            «core:allocator/fl_push» (UInt32.ofNat B.addr) (UInt32.ofNat sz)
            pure ()
        else do
          «core:allocator/fl_set_tags» (UInt32.ofNat B.addr) (UInt32.ofNat sz) (UInt32.ofNat 0)
          «core:allocator/fl_push» (UInt32.ofNat B.addr) (UInt32.ofNat sz)
          pure () : M Unit) mem F = .ok ((), mem') ∧ Same mem mem' ∧
      ∃ bs' bins', Core bs' bins' fr [] (wd mem') ∧
        (∀ b, b ∈ bs' ∧ b.used = true ↔ b ∈ pre ++ post ∧ b.used = true) ∧
        Untouched (pre ++ post) W (wd mem') := by
  have hB : B ∈ pre ++ B :: (R ++ post) := by simp
  have hal := h.align hB
  have hle := Tiles.le hR
  have hRs := Tiles.length hR
  have hfr32 := h.hfr32
  -- Release `B :: R`, or `P :: B :: R` with the free block `P` before `B`.
  have hBout := h.used_out hB hBu
  have hBR : Tiles (B :: R) B.addr (B.addr + sz) := ⟨rfl, hal.2.2.1, hal.2.1, hR⟩
  have usedIff : ∀ (pre' : List Blk) (M : Blk), M.used = false → (∀ b ∈ pre, b.used = true → b ∈ pre') →
      (∀ b ∈ pre', b ∈ pre) → ∀ b, b ∈ pre' ++ [M] ++ post ∧ b.used = true ↔ b ∈ pre ++ post ∧ b.used = true :=
    fun pre' M hM h1 h2 b => by
      simp only [List.mem_append, List.mem_singleton]
      constructor
      · rintro ⟨(hb | rfl) | hb, hu⟩
        · exact ⟨.inl (h2 b hb), hu⟩
        · rw [hM] at hu; cases hu
        · exact ⟨.inr hb, hu⟩
      · rintro ⟨hb | hb, hu⟩
        · exact ⟨.inl (.inl (h1 b hb hu)), hu⟩
        · exact ⟨.inr hb, hu⟩
  have whole : ∃ mem', («core:allocator/fl_set_tags» (UInt32.ofNat B.addr) (UInt32.ofNat sz) (UInt32.ofNat 0) >>=
        fun _ => «core:allocator/fl_push» (UInt32.ofNat B.addr) (UInt32.ofNat sz) >>= fun _ => pure ()) mem F =
        .ok ((), mem') ∧ Same mem mem' ∧ ∃ bs' bins', Core bs' bins' fr [] (wd mem') ∧
        (∀ b, b ∈ bs' ∧ b.used = true ↔ b ∈ pre ++ post ∧ b.used = true) ∧ Untouched (pre ++ post) W (wd mem') := by
    have hc : Core (pre ++ (B :: R) ++ post) bins fr xs W := by simpa using h
    obtain ⟨m1, m2, e1, e2, hs, bins', hc', hu'⟩ := release_ok mem F W A hc hA
      (fun y _ hy => hnear y (by omega)) hBR (by simp)
      (fun m hm k => by
        rcases List.mem_cons.mp hm with rfl | hm
        · exact hBout k
        · exact hRin m hm k) (fun z hz => by have := hxs z hz; omega) hfr h32
    rw [show B.addr + sz - B.addr = sz by omega] at e1 e2
    refine ⟨m2, ?_, hs, _, bins', hc', usedIff pre _ rfl (fun b hb _ => hb) (fun b hb => hb), hu'⟩
    rw [bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2]
    rfl
  simp only [Builtin.heap_base, pure_bind, heap_base_cast, UInt32.zero_add, GT.gt,
    u32_lt 152 B.addr (by decide) (by omega)]
  have hpre : Tiles pre 152 B.addr := (Tiles.append.mp h.tiles).elim fun m ⟨h1, h2⟩ => h2.1 ▸ h1
  rcases List.eq_nil_or_concat pre with rfl | ⟨pre', P, rfl⟩
  · simp only [show ¬ 152 < B.addr from fun e => by have : 152 = B.addr := hpre; omega, decide_false,
      Bool.false_eq_true, ↓reduceIte]
    exact whole
  simp only [List.concat_eq_append] at *
  obtain ⟨m, hpre', hP⟩ := Tiles.append.mp hpre
  obtain ⟨hPa, hP32, hP16, hPe0⟩ := hP
  have hPe : P.addr + P.size = B.addr := by have : m + P.size = B.addr := hPe0; omega
  have hPm : P ∈ pre' ++ [P] ++ B :: (R ++ post) := by simp
  have hfoot : wd mem (B.addr - 8) = P.tag := by
    rw [hA _ (by omega), hnear _ (by omega), ← (h.tags P hPm).2, show P.addr + P.size - 8 = B.addr - 8 by omega]
  simp only [show 152 < B.addr by have := Tiles.le hpre'; omega, decide_true, ↓reduceIte,
    u32_sub B.addr 8 (by omega) (by omega), bind_ok _ _ _ _ _ _ (load_at (B.addr - 8) mem F (by omega) h32), hfoot,
    fl_used_ok, pure_bind, Blk.tag]
  cases hPu : P.used
  · -- The block before is free: merge it.
    simp only [Bool.false_eq_true, ↓reduceIte, Nat.add_zero, show P.size % 2 = 0 by omega,
      show (UInt32.ofNat 0 == UInt32.ofNat 0) = true from rfl, fl_size_ok P.size (by omega), pure_bind,
      show 8 * (P.size / 8) = P.size by omega, u32_sub B.addr P.size (by omega) (by omega), u32_add,
      show B.addr - P.size = P.addr by omega]
    have hPin : P.addr ∈ bins (flBin P.size) := h.free P hPm hPu fun hz => by have := hxs _ hz; omega
    obtain ⟨i, hi, hia⟩ := nth_index hPin
    have hk : flBin P.size < 33 := by have := Nat.min_le_right ((P.size - 32) / 16) 32; simp only [flBin]; omega
    obtain ⟨m1, e1, hs1, hW1⟩ := unlink_ok mem F W A hA h hfr h32 _ i hk hi (fun o ho => by
      rw [hia]; exact hnear _ (by omega))
    rw [hia] at e1
    have hc1 := h.unlink _ i hk hi
    rw [hia] at hc1
    have hc1' := (show pre' ++ [P] ++ B :: (R ++ post) = pre' ++ (P :: B :: R) ++ post by simp) ▸ hc1
    obtain ⟨m2, m3, e2, e3, hs, bins', hc', hu'⟩ := release_ok (a := P.addr) (e := B.addr + sz) m1 F _ _ hc1' hW1
      (fun y _ hy => (hnear.eraseW _ _ _) y (by omega)) ⟨rfl, hP32, hP16, by rw [hPe]; exact hBR⟩ (by simp)
      (fun r hr k => by
        rcases List.mem_cons.mp hr with rfl | hr
        · rw [← hia]; exact h.unlinked _ i hi k
        · rcases List.mem_cons.mp hr with rfl | hr
          · exact hc1.used_out (by simp) hBu k
          · exact fun hk => hRin r hr k (erased_sub hk))
      (fun z hz => by
        rcases List.mem_cons.mp hz with rfl | hz
        · omega
        · have := hxs z hz; omega) (by rw [hs1.1]; exact hfr) (by rw [hs1.1]; exact h32)
    rw [show B.addr + sz - P.addr = sz + P.size by omega] at e2 e3
    refine ⟨m3, ?_, hs1.trans hs, _, bins', hc', usedIff pre' _ rfl (fun b hb hu => ?_) (fun b hb => by simp [hb]),
      fun b hb hu => ?_⟩
    · rw [bind_ok _ _ _ _ _ _ e1, bind_ok _ _ _ _ _ _ e2, bind_ok _ _ _ _ _ _ e3]
      rfl
    · rcases List.mem_append.mp hb with hb | hb
      · exact hb
      · simp only [List.mem_singleton] at hb; subst hb; rw [hPu] at hu; cases hu
    · have hu1 := h.unlink_untouched _ i hk hi
      have key : ∀ b ∈ pre' ++ post, b.used = true → ∀ c, c % 4 = 0 → b.addr + 8 ≤ c →
          c + 8 ≤ b.addr + b.size → wd m3 c = W c := fun b hb hu c hc h8 he =>
        (hu' b hb hu c hc h8 he).trans (hu1 b (by rcases List.mem_append.mp hb with hb | hb <;> simp [hb]) hu c hc
          h8 he)
      rcases List.mem_append.mp hb with hb | hb
      · rcases List.mem_append.mp hb with hb | hb
        · exact key b (by simp [hb]) hu
        · simp only [List.mem_singleton] at hb; subst hb; rw [hPu] at hu; cases hu
      · exact key b (by simp [hb]) hu
  · -- The block before is in use.
    simp only [↓reduceIte, show (P.size + 1) % 2 = 1 by omega, show (UInt32.ofNat 1 == UInt32.ofNat 0) = false
      from rfl, Bool.false_eq_true]
    exact whole

/-- `cast_i32_u32` past `2 ^ 31`: the bits stay as they are. -/
theorem cast_i32_u32_bits (n : Nat) : (Wado.cast (Int32.ofNat n) : UInt32) = UInt32.ofNat n := by
  apply UInt32.toNat_inj.mp
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.ofInt, Int.reducePow, UInt32.toNat_ofNat']
  rw [show Int32.ofNat n = Int32.ofBitVec (BitVec.ofNat 32 n) from rfl, Int32.toInt_ofBitVec,
    BitVec.toInt_eq_toNat_bmod, show (4294967296 : Int) = ((2 ^ 32 : Nat) : Int) by rfl, Int.bmod_emod,
    BitVec.toNat_ofNat]
  omega

/-- `fl_free` of a block in use leaves records whose blocks in use are the
others, and their words as they were. -/
theorem free_ok {pre post : List Blk} {B : Blk} (mem : Mem) (F : Nat)
    (h : Core (pre ++ B :: post) bins fr [] (wd mem)) (hBu : B.used = true)
    (hoff : mem.globals.lookup "core:allocator/heap_offset" = some (fr : Int)) (hfr : fr ≤ mem.bytes.size)
    (h32 : mem.bytes.size ≤ 2 ^ 32) :
    ∃ mem', «core:allocator/fl_free» (Int32.ofNat (B.addr + 8)) mem F = .ok ((), mem') ∧ Same mem mem' ∧
      ∃ bs' bins', Core bs' bins' fr [] (wd mem') ∧
        (∀ b, b ∈ bs' ∧ b.used = true ↔ b ∈ pre ++ post ∧ b.used = true) ∧
        Untouched (pre ++ post) (wd mem) (wd mem') := by
  have hB : B ∈ pre ++ B :: post := by simp
  have hal := h.align hB
  have hfr32 := h.hfr32
  have ht : wd mem B.addr = B.size + 1 := by
    have := (h.tags B hB).1; simp only [Blk.tag, hBu, ↓reduceIte] at this; exact this
  obtain ⟨m0, e0, p0⟩ := store_at B.addr B.size mem F (by omega) h32 (by omega)
  have hA0 := p0.words (by omega) (by omega) (fun _ _ => rfl)
  simp only [«core:allocator/fl_free», «core:allocator/fl_live_header», cast_i32_u32_bits, u32_lit, u32_sub (B.addr + 8) 8 (by omega) (by omega), Nat.add_sub_cancel, bind_assoc,
    bind_ok _ _ _ _ _ _ (load_at B.addr mem F (by omega) h32), ht, fl_used_ok, pure_bind]
  have hs0 : Same mem m0 := p0.same
  have hfr0 : fr ≤ m0.bytes.size := by rw [hs0.1]; exact hfr
  have h320 : m0.bytes.size ≤ 2 ^ 32 := by rw [hs0.1]; exact h32
  have hnear0 : Near (upd (wd mem) B.addr B.size) (wd mem) B.addr := fun y hy => by simp only [upd, hy, ↓reduceIte]
  simp only [show (B.size + 1) % 2 = 1 by omega, show (UInt32.ofNat 1 == UInt32.ofNat 0) = false from rfl,
    Bool.false_eq_true, ↓reduceIte, pure_bind, fl_size_ok (B.size + 1) (by omega),
    show 8 * ((B.size + 1) / 8) = B.size by omega, bind_ok _ _ _ _ _ _ e0,
    bind_ok _ _ _ _ _ _ (frontier_ok m0 F fr (by rw [hs0.2.2.2.1]; exact hoff)), u32_add,
    u32_lt (B.addr + B.size) fr (by omega) hfr32]
  obtain ⟨-, hpost⟩ := Tiles.seg (show Tiles (pre ++ [B] ++ post) 152 fr by simpa using h.tiles)
    (⟨rfl, hal.2.2.1, hal.2.1, rfl⟩ : Tiles [B] B.addr (B.addr + B.size)) (by simp)
  -- `B` alone, its header cleared, and nothing after it out of the bins.
  have alone : ∃ mem', (do
        let hb ← Builtin.heap_base
        if decide (UInt32.ofNat B.addr > Wado.cast hb + UInt32.ofNat 152) = true then do
          let f ← «core:allocator/load» (UInt32.ofNat B.addr - UInt32.ofNat 8)
          let u ← «core:allocator/fl_used» f
          if (u == UInt32.ofNat 0) = true then do
            let ps ← «core:allocator/fl_size» f
            «core:allocator/fl_unlink» (UInt32.ofNat B.addr - ps)
            «core:allocator/fl_set_tags» (UInt32.ofNat B.addr - ps) (UInt32.ofNat B.size + ps) (UInt32.ofNat 0)
            «core:allocator/fl_push» (UInt32.ofNat B.addr - ps) (UInt32.ofNat B.size + ps)
            pure ()
          else do
            «core:allocator/fl_set_tags» (UInt32.ofNat B.addr) (UInt32.ofNat B.size) (UInt32.ofNat 0)
            «core:allocator/fl_push» (UInt32.ofNat B.addr) (UInt32.ofNat B.size)
            pure ()
        else do
          «core:allocator/fl_set_tags» (UInt32.ofNat B.addr) (UInt32.ofNat B.size) (UInt32.ofNat 0)
          «core:allocator/fl_push» (UInt32.ofNat B.addr) (UInt32.ofNat B.size)
          pure () : M Unit) m0 F = .ok ((), mem') ∧ Same mem mem' ∧
      ∃ bs' bins', Core bs' bins' fr [] (wd mem') ∧
        (∀ b, b ∈ bs' ∧ b.used = true ↔ b ∈ pre ++ post ∧ b.used = true) ∧
        Untouched (pre ++ post) (wd mem) (wd mem') := by
    obtain ⟨mem', e, hs, rest⟩ := merge_prev_ok (R := []) m0 F (wd mem) _ B.size (by simpa using h) hBu rfl
      (fun _ h => absurd h List.not_mem_nil) (fun _ h => absurd h List.not_mem_nil) hA0 hnear0 hfr0 h320
    exact ⟨mem', e, hs0.trans hs, rest⟩
  rcases post with _ | ⟨N, post'⟩
  · -- `B` ends at the frontier.
    have he : B.addr + B.size = fr := hpost
    simp only [he, Nat.lt_irrefl, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact alone
  obtain ⟨hNa, hN32, hN16, hpost'⟩ := hpost
  have hNe := Tiles.le hpost'
  have hN : N ∈ pre ++ B :: N :: post' := by simp
  have hNt : wd m0 (B.addr + B.size) = N.tag := by
    rw [hA0 _ (by omega), hnear0 _ (by omega), ← hNa]; exact (h.tags N hN).1
  simp only [show B.addr + B.size < fr by omega, decide_true, ↓reduceIte,
    bind_ok _ _ _ _ _ _ (load_at (B.addr + B.size) m0 F (by omega) h320), hNt, fl_used_ok, pure_bind, Blk.tag]
  cases hNu : N.used
  · -- The block after is free: merge it.
    simp only [Bool.false_eq_true, ↓reduceIte, Nat.add_zero, show N.size % 2 = 0 by omega,
      show (UInt32.ofNat 0 == UInt32.ofNat 0) = true from rfl]
    have hNin : N.addr ∈ bins (flBin N.size) := h.free N hN hNu (List.not_mem_nil)
    obtain ⟨i, hi, hia⟩ := nth_index hNin
    have hk : flBin N.size < 33 := by have := Nat.min_le_right ((N.size - 32) / 16) 32; simp only [flBin]; omega
    obtain ⟨m1, e1, hs1, hW1⟩ := unlink_ok m0 F (wd mem) _ hA0 h hfr0 h320 _ i hk hi (fun o ho => by
      rw [hia]; exact hnear0 _ (by omega))
    rw [hia, hNa] at e1
    have hc1 := h.unlink _ i hk hi
    rw [hia] at hc1
    have hc1' := (show pre ++ B :: N :: post' = pre ++ B :: ([N] ++ post') by simp) ▸ hc1
    obtain ⟨mem', e, hs, bs', bins', hc', hiff, hu'⟩ := merge_prev_ok (R := [N]) m1 F _ _ (B.size + N.size) hc1' hBu
      ⟨hNa, hN32, hN16, show B.addr + B.size + N.size = B.addr + (B.size + N.size) by omega⟩
      (fun r hr k => by simp only [List.mem_singleton] at hr; subst hr; rw [← hia]; exact h.unlinked _ i hi k)
      (fun z hz => by simp only [List.mem_singleton] at hz; omega) hW1 (hnear0.eraseW _ _ _)
      (by rw [hs1.1]; exact hfr0) (by rw [hs1.1]; exact h320)
    refine ⟨mem', ?_, hs0.trans (hs1.trans hs), bs', bins', hc', fun b => ?_, fun b hb hu => ?_⟩
    · simp only [bind_ok _ _ _ _ _ _ e1, fl_size_ok N.size (by omega), pure_bind,
        show 8 * (N.size / 8) = N.size by omega, u32_add]
      exact e
    · rw [hiff b]
      simp only [List.mem_append, List.mem_cons]
      constructor
      · rintro ⟨hb | hb, hu⟩
        · exact ⟨.inl hb, hu⟩
        · exact ⟨.inr (.inr hb), hu⟩
      · rintro ⟨hb | rfl | hb, hu⟩
        · exact ⟨.inl hb, hu⟩
        · rw [hNu] at hu; cases hu
        · exact ⟨.inr hb, hu⟩
    · have hu1 := h.unlink_untouched _ i hk hi
      have key : ∀ b ∈ pre ++ post', b.used = true → ∀ c, c % 4 = 0 → b.addr + 8 ≤ c →
          c + 8 ≤ b.addr + b.size → wd mem' c = wd mem c := fun b hb hu c hc h8 he =>
        (hu' b hb hu c hc h8 he).trans (hu1 b (by rcases List.mem_append.mp hb with hb | hb <;> simp [hb]) hu c hc
          h8 he)
      rcases List.mem_append.mp hb with hb | hb
      · exact key b (by simp [hb]) hu
      · rcases List.mem_cons.mp hb with rfl | hb
        · rw [hNu] at hu; cases hu
        · exact key b (by simp [hb]) hu
  · -- The block after is in use.
    simp only [↓reduceIte, show (N.size + 1) % 2 = 1 by omega, show (UInt32.ofNat 1 == UInt32.ofNat 0) = false
      from rfl, Bool.false_eq_true]
    exact alone

end TranslatedAllocator
