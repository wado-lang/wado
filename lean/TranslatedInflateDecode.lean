import TranslatedInflateTableEdge

/-!
# `InflateState::decode`, as `wado lean` translates it, is the spec's `Huffman.decode`

`decode` looks the bits it holds up in the table `inflate_table` built, and
pulls a byte whenever the entry it finds asks for more bits than it holds.
-/

open Wado Translated Zlib Zlib.Canonical TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun
  TranslatedInflateTablePre TranslatedInflateTableSort TranslatedInflateTableMain TranslatedInflateTableHuffman

namespace TranslatedInflateDecode

/-! ## Two codes never match the same bits -/

theorem lft_blCount (lengths : Array Nat) (c : Nat → Nat) (hc : ∀ k, 1 ≤ k → blCount lengths k = c k) :
    ∀ k, lft c k = 2 ^ k - ((firstCode (blCount lengths) k + blCount lengths k : Nat) : Int)
  | 0 => by simp [lft, firstCode, blCount]
  | k + 1 => by
    rw [lft, lft_blCount lengths c hc k, ← hc (k + 1) (by omega), firstCode, Int.pow_succ]
    push_cast
    omega

theorem code_rank (lengths : Array Nat) (s L : Nat) (hs : s < lengths.size) (hL : lengths[s]! = L) (hL1 : 1 ≤ L) :
    code lengths s = firstCode (blCount lengths) L + ((List.range s).filter (lengths[·]! == L)).length ∧
      ((List.range s).filter (lengths[·]! == L)).length < blCount lengths L := by
  obtain ⟨hrank, -⟩ := withLength_rank lengths s L hs hL
  refine ⟨by simp [code, nextCode, hL], ?_⟩
  simp only [blCount, show L ≠ 0 by omega, ↓reduceIte]
  exact hrank

/-- Under Kraft's inequality, bits that start with the codes of `s` and `t`
start with one code: `s` and `t` are the same symbol. -/
theorem match_unique_le (lengths : Array Nat)
    (hk : ∀ L, 1 ≤ L → L ≤ 15 → firstCode (blCount lengths) L + blCount lengths L ≤ 2 ^ L)
    (s t Ls Lt b : Nat) (hs : s < lengths.size) (ht : t < lengths.size) (hLs : lengths[s]! = Ls) (hLt : lengths[t]! = Lt)
    (h1 : 1 ≤ Ls) (hle : Ls ≤ Lt) (h15 : Lt ≤ 15)
    (hbs : b % 2 ^ Ls = rev Ls (code lengths s)) (hbt : b % 2 ^ Lt = rev Lt (code lengths t)) : s = t := by
  obtain ⟨cs, rs⟩ := code_rank lengths s Ls hs hLs h1
  obtain ⟨ct, rt⟩ := code_rank lengths t Lt ht hLt (by omega)
  have ks := hk Ls h1 (by omega)
  have kt := hk Lt (by omega) h15
  have hpow : 2 ^ Lt = 2 ^ Ls * 2 ^ (Lt - Ls) := by rw [← Nat.pow_add]; congr 1; omega
  have h1' : b % 2 ^ Ls = rev Ls (code lengths t / 2 ^ (Lt - Ls)) := by
    rw [← rev_low (Lt - Ls) Ls, show Ls + (Lt - Ls) = Lt by omega, ← hbt,
      Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 hle)]
  have hq : code lengths t / 2 ^ (Lt - Ls) < 2 ^ Ls :=
    (Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _)).mpr (by rw [← hpow]; omega)
  have he := rev_inj Ls _ _ (by omega) hq (hbs ▸ h1')
  by_cases hlt : Ls < Lt
  · exfalso
    have grow := firstCode_grows (blCount lengths) Ls (Lt - Ls - 1)
    rw [show Ls + (Lt - Ls - 1) + 1 = Lt by omega, show Lt - Ls - 1 + 1 = Lt - Ls by omega] at grow
    have : firstCode (blCount lengths) Ls + blCount lengths Ls ≤ code lengths t / 2 ^ (Lt - Ls) :=
      (Nat.le_div_iff_mul_le (Nat.two_pow_pos _)).mpr (by omega)
    omega
  · obtain rfl : Ls = Lt := by omega
    rw [Nat.sub_self, Nat.pow_zero, Nat.div_one] at he
    have hr : ((List.range s).filter (lengths[·]! == Ls)).length = ((List.range t).filter (lengths[·]! == Ls)).length := by
      omega
    obtain ⟨hs', es⟩ := withLength_rank lengths s Ls hs hLs
    obtain ⟨ht', et⟩ := withLength_rank lengths t Ls ht hLt
    rw [← es, ← et]
    simp only [hr]

theorem match_unique (lengths : Array Nat)
    (hk : ∀ L, 1 ≤ L → L ≤ 15 → firstCode (blCount lengths) L + blCount lengths L ≤ 2 ^ L)
    (s t b : Nat) (hs : s < lengths.size) (ht : t < lengths.size)
    (hs1 : 1 ≤ lengths[s]!) (ht1 : 1 ≤ lengths[t]!) (hs15 : lengths[s]! ≤ 15) (ht15 : lengths[t]! ≤ 15)
    (hbs : b % 2 ^ lengths[s]! = rev lengths[s]! (code lengths s))
    (hbt : b % 2 ^ lengths[t]! = rev lengths[t]! (code lengths t)) : s = t := by
  by_cases h : lengths[s]! ≤ lengths[t]!
  · exact match_unique_le lengths hk s t _ _ b hs ht rfl rfl hs1 h ht15 hbs hbt
  · exact (match_unique_le lengths hk t s _ _ b ht hs rfl rfl ht1 (by omega) hs15 hbt hbs).symm

/-! ## Entries -/

theorem i32_and_240 : ∀ o, o < 256 → (Int32.ofNat o &&& Int32.ofNat 240 == Int32.ofNat 0) = decide (o < 16) := by
  decide +kernel

theorem op_of_pack (o bt v : Nat) (ho : o < 256) :
    Int32.ofNat (pack o bt v) &&& Int32.ofNat 255 = Int32.ofNat o := by
  rw [show Int32.ofNat 255 = Int32.ofNat (2 ^ 8 - 1) from rfl, i32_and_low _ _ (by decide)]
  congr 1; simp only [pack]; omega

theorem bits_of_pack (o bt v : Nat) (ho : o < 256) (hb : bt < 256) (hv : v < 32768) :
    (Int32.ofNat (pack o bt v) >>> Int32.ofNat 8) &&& Int32.ofNat 255 = Int32.ofNat bt := by
  rw [i32_shr _ _ (by simp only [pack]; omega) (by decide),
    show Int32.ofNat 255 = Int32.ofNat (2 ^ 8 - 1) from rfl, i32_and_low _ _ (by decide)]
  congr 1; simp only [pack]; omega

theorem val_of_pack (o bt v : Nat) (ho : o < 256) (hb : bt < 256) (hv : v < 32768) :
    (Int32.ofNat (pack o bt v) >>> Int32.ofNat 16) &&& Int32.ofNat 65535 = Int32.ofNat v := by
  rw [i32_shr _ _ (by simp only [pack]; omega) (by decide),
    show Int32.ofNat 65535 = Int32.ofNat (2 ^ 16 - 1) from rfl, i32_and_low _ _ (by decide)]
  congr 1; simp only [pack]; omega

theorem at_yields (t : Table) (Q k v F : Nat) (f : Nat → Option Nat) (hp : t.block.ptr = Int32.ofNat Q)
    (hk : f k = some v) :
    Yields F («core:linear/core:linear/LinearArray<i32>::at$unchecked» t (Int32.ofNat k)) (Int32.ofNat v)
      (Words Q f) := by
  simp only [«core:linear/core:linear/LinearArray<i32>::at$unchecked», hp, Builtin.size_of,
    show Bits.width Int32 = 4 from rfl, i32_mul, i32_add, pure_bind, Nat.mul_comm k 4]
  exact load_word_yields Q k v F f hk

/-- An entry that fits the root holds the code's length. -/
theorem decode_entry_root (t : Table) (Q ts R v F : Nat) (f : Nat → Option Nat) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Words Q f mem) (hp : t.block.ptr = Int32.ofNat Q) (hR : R ≤ 15) (hv : v < 2 ^ 64)
    (o L val : Nat) (hf : f (ts + v % 2 ^ R) = some (pack o L val)) (ho : o = 0 ∨ 16 ≤ o) (ho2 : o < 256)
    (hL : L < 256) (hval : val < 32768) :
    Yields F («core:zlib/decode_entry» t (Int32.ofNat ts) (Int32.ofNat R) (UInt64.ofNat v))
      (Int32.ofNat (pack o L val), Int32.ofNat L) H := by
  have hm : v % 2 ^ R < 2 ^ 31 := Nat.lt_of_lt_of_le (Nat.mod_lt _ (Nat.two_pow_pos _))
    (Nat.pow_le_pow_right (by decide) (by omega))
  simp only [«core:zlib/decode_entry», «core:zlib/low_bits», «core:zlib/code_op», «core:zlib/code_bits»,
    u64_lit, cast_i32_u64 R (by omega), u64_low v R hv (by omega), cast_u64_i32 _ hm, i32_add, pure_bind]
  refine Yields.bind ((at_yields t Q _ _ F f hp hf).mono hH) ?_
  simp only [i32_lit]
  simp only [op_of_pack o L val ho2, bits_of_pack o L val ho2 hL hval]
  rcases ho with rfl | ho
  · simp only [show (Int32.ofNat 0 != Int32.ofNat 0) = false from rfl, Bool.false_eq_true, ↓reduceIte]
    exact Yields.pure _ _ _
  · simp only [i32_and_240 o ho2, show ¬ o < 16 by omega, decide_false, Bool.false_eq_true, ↓reduceIte,
      TranslatedInflateTableEdge.i32_bne o 0 (by omega) (by decide), ite_self]
    exact Yields.pure _ _ _

/-- A root entry that points to a sub-table, `E` bits wide at `V`, leads to the
entry there; the code's length is the root's bits plus the entry's. -/
theorem decode_entry_sub (t : Table) (Q ts R v F : Nat) (f : Nat → Option Nat) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Words Q f mem) (hp : t.block.ptr = Int32.ofNat Q) (hR : R ≤ 15) (hv : v < 2 ^ 64)
    (E V : Nat) (hE1 : 1 ≤ E) (hE : E ≤ 15) (hV : V < 32768) (hf : f (ts + v % 2 ^ R) = some (pack E R V))
    (o L val : Nat) (hf2 : f (ts + V + v / 2 ^ R % 2 ^ E) = some (pack o L val)) (ho2 : o < 256)
    (hL : L < 256) (hval : val < 32768) :
    Yields F («core:zlib/decode_entry» t (Int32.ofNat ts) (Int32.ofNat R) (UInt64.ofNat v))
      (Int32.ofNat (pack o L val), Int32.ofNat (R + L)) H := by
  have hm : ∀ k, k ≤ 15 → ∀ x, x % 2 ^ k < 2 ^ 31 := fun k hk x =>
    Nat.lt_of_lt_of_le (Nat.mod_lt _ (Nat.two_pow_pos _)) (Nat.pow_le_pow_right (by decide) (by omega))
  have hvR : v / 2 ^ R < 2 ^ 64 := Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hv
  simp only [«core:zlib/decode_entry», «core:zlib/low_bits», «core:zlib/code_op», «core:zlib/code_bits»,
    «core:zlib/code_val», u64_lit, cast_i32_u64 R (by omega), u64_low v R hv (by omega), cast_u64_i32 _ (hm R hR v),
    i32_add, pure_bind]
  refine Yields.bind ((at_yields t Q _ _ F f hp hf).mono hH) ?_
  simp only [i32_lit]
  simp only [op_of_pack E R V (by omega), bits_of_pack E R V (by omega) (by omega) hV, val_of_pack E R V (by omega)
    (by omega) hV]
  simp only [i32_and_240 E (by omega), show E < 16 by omega, decide_true,
    TranslatedInflateTableEdge.i32_bne E 0 (by omega) (by decide),
    show decide (E ≠ 0) = true from decide_eq_true (by omega), ↓reduceIte,
    cast_i32_u64 R (by omega), u64_shr v R hv (by omega), cast_i32_u64 E (by omega), u64_low _ E hvR (by omega),
    cast_u64_i32 _ (hm E hE _), i32_add]
  refine Yields.bind ((at_yields t Q _ _ F f hp hf2).mono hH) ?_
  simp only [bits_of_pack o L val ho2 hL hval, i32_add]
  exact Yields.pure _ _ _

/-! ## Looking bits up -/

/-- An entry's operation is 0 for a literal, and otherwise at least 16: the
tables hold section 3.2.5's extra bits plus 16, or more for a code no stream
uses. The values fit an entry. -/
theorem symEnt_ok (ct s : Nat) (hs : s < if ct = 0 then 19 else if ct = 1 then 288 else 32) :
    ((symEnt ct s).1 = 0 ∨ 16 ≤ (symEnt ct s).1) ∧ (symEnt ct s).1 < 256 ∧ (symEnt ct s).2 < 32768 := by
  have hl : ∀ j, j < 31 → (lextArr[j]!.toNat = 0 ∨ 16 ≤ lextArr[j]!.toNat) ∧ lextArr[j]!.toNat < 256 ∧
      lbaseArr[j]!.toNat < 32768 := by decide +kernel
  have hd : ∀ j, j < 32 → (dextArr[j]!.toNat = 0 ∨ 16 ≤ dextArr[j]!.toNat) ∧ dextArr[j]!.toNat < 256 ∧
      dbaseArr[j]!.toNat < 32768 := by decide +kernel
  simp only [symEnt]
  by_cases h0 : ct = 0
  · simp only [h0, ↓reduceIte] at hs ⊢; exact ⟨.inl trivial, by decide, by omega⟩
  · by_cases h1 : ct = 1
    · subst h1
      simp only [show (1 : Nat) ≠ 0 by decide, ↓reduceIte] at hs ⊢
      by_cases h256 : s < 256
      · simp only [h256, ↓reduceIte]; exact ⟨.inl trivial, by decide, by omega⟩
      · by_cases he : s = 256
        · simp only [he, ↓reduceIte]; decide
        · simp only [h256, he, ↓reduceIte]
          exact hl (s - 257) (by omega)
    · simp only [h0, h1, ↓reduceIte] at hs ⊢
      exact hd s hs

/-- The lengths `inflate_table` was called with form a complete code, at one
of the calls the decoder makes. -/
structure Complete (ct R0 : Nat) (la : Array UInt16) (lo n : Nat) (wa0 : Array UInt16) : Prop where
  hn : n < 2 ^ 16
  hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16
  hsym : n ≤ if ct = 0 then 19 else if ct = 1 then 288 else 32
  hw : n ≤ wa0.size
  hpos : 0 < offOf (cntOf la lo n) 16
  hok : ∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D
  hzero : lft (cntOf la lo n) 15 = 0
  hcall : Caller ct R0 n (down (cntOf la lo n) 15)

/-- The entry `decode` returns for symbol `s`, of an `L`-bit code under a root
of `R` bits: its operation and value, and the bits it takes past the root. -/
def decEnt (ct R L s : Nat) : Nat := pack (symEnt ct s).1 (if L ≤ R then L else L - R) (symEnt ct s).2

theorem Complete.root_le {ct R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16}
    (h : Complete ct R0 la lo n wa0) : rootOf R0 (cntOf la lo n) ≤ 15 := by
  have := down_le (cntOf la lo n) 15
  have := (blk_spec (cntOf la lo n) 0 h.hpos).2.1
  simp only [rootOf]; omega

theorem Complete.len_le {ct R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16}
    (h : Complete ct R0 la lo n wa0) (s : Nat) (hs : s < n) : (lensOf la lo n)[s]! ≤ 15 := by
  rw [lensOf_get la lo n s hs]; have := h.hl16 s hs; omega

/-- The bits `v` start with the code of some symbol `s`, and `decode_entry`
returns `s`'s entry and code length. -/
theorem lookup_yields {ct R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16}
    (h : Complete ct R0 la lo n wa0) (t : Table) (Q ts v F : Nat) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Words Q (tabOf ct R0 ts la lo n wa0) mem) (hp : t.block.ptr = Int32.ofNat Q) :
    ∃ s, s < n ∧ 1 ≤ (lensOf la lo n)[s]! ∧ (lensOf la lo n)[s]! ≤ 15 ∧
      v % 2 ^ (lensOf la lo n)[s]! = rev (lensOf la lo n)[s]! (code (lensOf la lo n) s) ∧
      (∀ (input out : ByteArray) (pos w : Nat), lsb input pos (lensOf la lo n)[s]! = v % 2 ^ (lensOf la lo n)[s]! →
        (pos + (lensOf la lo n)[s]! - 1) / 8 < input.size →
        (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ = .ok (s, ⟨pos + (lensOf la lo n)[s]!, out⟩)) ∧
      (v < 2 ^ 64 → Yields F («core:zlib/decode_entry» t (Int32.ofNat ts) (Int32.ofNat (rootOf R0 (cntOf la lo n))) (UInt64.ofNat v))
        (Int32.ofNat (decEnt ct (rootOf R0 (cntOf la lo n)) (lensOf la lo n)[s]! s),
          Int32.ofNat (lensOf la lo n)[s]!) H) := by
  obtain ⟨s, hs, hL1, hbits, hroot, hsub, hdec⟩ :=
    table_decodes ct la lo n R0 ts wa0 h.hn h.hl16 h.hsym h.hw h.hpos h.hok h.hzero v
  have hL15 := h.len_le s hs
  have hR := h.root_le
  obtain ⟨ho, ho2, hval⟩ := symEnt_ok ct s (by have := h.hsym; split at this <;> split <;> omega)
  refine ⟨s, hs, hL1, hL15, hbits, hdec, fun hv => ?_⟩
  by_cases hLR : (lensOf la lo n)[s]! ≤ rootOf R0 (cntOf la lo n)
  · simp only [decEnt, hLR, ↓reduceIte]
    exact decode_entry_root t Q ts _ v F _ H hH hp hR hv _ _ _ (hroot hLR) ho ho2 (by omega) hval
  · have hE := enough_ok ct R0 n _ (offOf_cnt_le la lo n 16) h.hpos (cnt_high la lo n h.hl16) h.hok h.hzero
      h.hcall
    have hEb : enoughOf ct < 2 ^ 15 := by simp only [enoughOf]; split <;> (try split) <;> decide
    obtain ⟨E, V, hE1, hE15, hVle, h1, h2⟩ := hsub (by omega)
    simp only [decEnt, hLR, ↓reduceIte]
    have := decode_entry_sub t Q ts _ v F _ H hH hp hR hv E V hE1 hE15 (by omega) h1 _ _ _ h2 ho2 (by omega) hval
    rwa [show rootOf R0 (cntOf la lo n) + ((lensOf la lo n)[s]! - rootOf R0 (cntOf la lo n)) =
      (lensOf la lo n)[s]! by omega] at this

theorem Complete.kraft {ct R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16}
    (h : Complete ct R0 la lo n wa0) (L : Nat) (h15 : L ≤ 15) :
    firstCode (blCount (lensOf la lo n)) L + blCount (lensOf la lo n) L ≤ 2 ^ L := by
  have := lft_blCount (lensOf la lo n) (cntOf la lo n) (fun k hk => blCount_eq la lo n k hk) L
  have := h.hok L h15
  have : ((2 ^ L : Nat) : Int) = (2 : Int) ^ L := by simp
  omega

/-- The table ends within the bound `inflate_table` asserts. -/
theorem Complete.used_le {ct R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16}
    (h : Complete ct R0 la lo n wa0) (ts : Nat) :
    (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n)
      (offOf (cntOf la lo n) 16)).used ≤ enoughOf ct := by
  have hc16 := cnt_high la lo n h.hl16
  have hE := enough_ok ct R0 n _ (offOf_cnt_le la lo n 16) h.hpos hc16 h.hok h.hzero h.hcall
  have hpos := h.hpos
  obtain ⟨n', hn'⟩ : ∃ n', offOf (cntOf la lo n) 16 = n' + 1 := ⟨offOf (cntOf la lo n) 16 - 1, by omega⟩
  have hcodes := blk_codes (cntOf la lo n) (n' + 1) hn'.symm (by omega) hc16 h.hok h.hzero
    (entOf (workArr la lo (cntOf la lo n) wa0 n) (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.1
      (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.2 (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).1)
    (rootOf R0 (cntOf la lo n)) ts
  have hfull : seqCode (blk (cntOf la lo n)) n' + 1 = 2 ^ down (cntOf la lo n) 15 := by simpa using hcodes.2
  have hR0' : blk (cntOf la lo n) 0 ≤ rootOf R0 (cntOf la lo n) := by simp only [rootOf]; omega
  have hRle := h.root_le
  rw [hn'] at hE ⊢
  exact Nat.le_trans (TranslatedInflateTableLoop.run_used_le hcodes.1 hfull hR0'
    (Nat.lt_of_le_of_lt hRle (by decide)) (cntOf la lo n)
    (blk_rem (cntOf la lo n) (n' + 1) hn'.symm hc16) (n' + 1) (Nat.le_refl _)) hE

/-! ## Decoding -/

/-- A pass of `decode`'s loop with `m` bits held, by the entry of `L` bits the
lookup finds: it takes the code, or pulls a byte, or finds the input ended. -/
theorem decode_pass (st : TranslatedInflateBits.State) (data : ByteArray) (input : Input) (P ts Rb pos m F : Nat)
    (H : Mem → Prop) (hHi : ∀ mem, H mem → Holds P data 0 data.size mem) (hp : input.block.ptr = Int32.ofNat P)
    (he : st.«end» = Int32.ofNat data.size) (hF : 8 < F) (ret : «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>»)
    (ent L : Nat) (hfm : Fits data pos m) (hL1 : 1 ≤ L) (hL15 : L ≤ 15)
    (hlook : Yields F («core:zlib/decode_entry» st.codes (Int32.ofNat ts) (Int32.ofNat Rb)
      (UInt64.ofNat (lsb data pos m))) (Int32.ofNat ent, Int32.ofNat L) H) :
    Yields F (do
        let __do_lift ← «core:zlib/decode_entry» (seek st data pos m, ret).fst.codes (Int32.ofNat ts)
          (Int32.ofNat Rb) (seek st data pos m, ret).fst.hold
        if decide (__do_lift.snd ≤ (seek st data pos m, ret).fst.bits) = true then do
            let __x ← «core:zlib/core:zlib/InflateState::drop_bits» (seek st data pos m, ret).fst __do_lift.snd
            pure (Step.done 1 (__x.snd, «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Ok __do_lift.fst))
          else do
            let __x ← «core:zlib/core:zlib/InflateState::need_bits» (seek st data pos m, ret).fst input
              ((seek st data pos m, ret).fst.bits + 1)
            match __x.fst with
              | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Ok => pure (Step.next (__x.snd, (seek st data pos m, ret).snd))
              | «core:prelude/option.wado/Result<(),core:zlib/ZlibError>».Err «$qm_e» =>
                pure (Step.done 1 (__x.snd, «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>».Err «$qm_e»)))
      (if L ≤ m then .done 1 (seek st data (pos + L) (m - L), .Ok (Int32.ofNat ent))
      else if pos + (m + 1) ≤ data.size * 8 then .next (seek st data pos (m + 8), ret)
      else .done 1 (seek st data pos (data.size * 8 - pos), .Err .InvalidDeflateData)) H := by
  have hm64 := hfm.2.2.2
  have hcodes : (seek st data pos m).codes = st.codes := rfl
  simp only [hcodes, seek_hold, seek_bits]
  refine Yields.bind hlook ?_
  by_cases hle : L ≤ m
  · simp (disch := omega) only [i32_le, hle, decide_true, ↓reduceIte]
    refine Yields.bind (drop_bits_yields st data pos m _ F H hfm hle (by omega)) ?_
    exact Yields.pure _ _ _
  · have hm : m < 15 := by omega
    simp (disch := omega) only [i32_le, hle, decide_false, Bool.false_eq_true, ↓reduceIte, i32_lit, i32_add]
    refine Yields.bind ((need_bits_checked_yields st data input P pos m (m + 1) F hp hfm he (by omega) hF).mono hHi) ?_
    by_cases hin : pos + (m + 1) ≤ data.size * 8
    · simp only [hin, ↓reduceIte, show m + 8 * ((m + 1 - m + 7) / 8) = m + 8 by omega]
      exact Yields.pure _ _ _
    · simp only [hin, ↓reduceIte]
      exact Yields.pure _ _ _

theorem decode_yields {ct R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16}
    (h : Complete ct R0 la lo n wa0) (st : TranslatedInflateBits.State) (data : ByteArray) (input : Input)
    (P Q ts pos b F w : Nat) (out : ByteArray) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Holds P data 0 data.size mem ∧ Words Q (tabOf ct R0 ts la lo n wa0) mem)
    (hp : input.block.ptr = Int32.ofNat P) (hq : st.codes.block.ptr = Int32.ofNat Q)
    (he : st.«end» = Int32.ofNat data.size) (hf : Fits data pos b) (hF : 8 < F) :
    Yields F («core:zlib/core:zlib/InflateState::decode» (seek st data pos b) input (Int32.ofNat ts)
        (Int32.ofNat (rootOf R0 (cntOf la lo n))))
      (match (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ with
       | .ok (s, _) =>
         (.Ok (Int32.ofNat (decEnt ct (rootOf R0 (cntOf la lo n)) (lensOf la lo n)[s]! s)),
           seek st data (pos + (lensOf la lo n)[s]!) (b + 8 * (((lensOf la lo n)[s]! - b + 7) / 8) - (lensOf la lo n)[s]!))
       | .error _ => (.Err .InvalidDeflateData, seek st data pos (data.size * 8 - pos))) H := by
  simp only [«core:zlib/core:zlib/InflateState::decode»]
  have hHi : ∀ mem, H mem → Holds P data 0 data.size mem := fun mem hm => (hH mem hm).1
  have hHw : ∀ mem, H mem → Words Q (tabOf ct R0 ts la lo n wa0) mem := fun mem hm => (hH mem hm).2
  obtain ⟨hs31, ha, hw, hb⟩ := hf
  have pass := fun m ret (s' : Nat) (hfm : Fits data pos m) (_ : s' < n) (hL1 : 1 ≤ (lensOf la lo n)[s']!)
      (hL15 : (lensOf la lo n)[s']! ≤ 15) =>
    decode_pass st data input P ts (rootOf R0 (cntOf la lo n)) pos m F H hHi hp he hF ret
      (decEnt ct (rootOf R0 (cntOf la lo n)) (lensOf la lo n)[s']! s') _ hfm hL1 hL15
  have hlsb : ∀ m, Fits data pos m → lsb data pos m < 2 ^ 64 := fun m hfm => lsb_lt_pow data pos m 64 hfm.2.2.2
  have hkr : ∀ L, 1 ≤ L → L ≤ 15 → firstCode (blCount (lensOf la lo n)) L + blCount (lensOf la lo n) L ≤ 2 ^ L :=
    fun L _ h15 => h.kraft L h15
  cases hr : (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ with
  | ok r =>
    obtain ⟨s, st'⟩ := r
    obtain ⟨hs, hL1, hL15, -, hread, hin⟩ := decode_sound (lensOf la lo n) data pos out s st' hr
    rw [lensOf_size] at hs
    rw [show maxBits = 15 from rfl] at hL15
    obtain ⟨k, hkdef⟩ : ∃ k, k = ((lensOf la lo n)[s]! - b + 7) / 8 := ⟨_, rfl⟩
    dsimp only
    rw [← hkdef]
    have hfit : ∀ i, i ≤ k → Fits data pos (b + 8 * i) := fun i hi => ⟨hs31, by omega, by omega, by omega⟩
    refine Yields.bind (loop_leaves (H := H) _ _ (fun i => (seek st data pos (b + 8 * i), default)) k F 1
      (seek st data (pos + (lensOf la lo n)[s]!) (b + 8 * k - (lensOf la lo n)[s]!),
        .Ok (Int32.ofNat (decEnt ct (rootOf R0 (cntOf la lo n)) (lensOf la lo n)[s]! s)))
      (by simp) (by omega) ?_ ?_) (Yields.pure _ _ _)
    · intro i hi
      obtain ⟨s', hs', hL1', hL15', -, hdec', hlook⟩ := lookup_yields h st.codes Q ts (lsb data pos (b + 8 * i)) F H hHw hq
      have hgt : b + 8 * i < (lensOf la lo n)[s']! := by
        refine Nat.lt_of_not_le fun hle => ?_
        have := hdec' data out pos w (lsb_mod data pos _ _ hle).symm (by have := hfit i (by omega); omega)
        rw [hr] at this
        obtain ⟨rfl, -⟩ := Prod.mk.inj (Except.ok.inj this)
        omega
      have := pass (b + 8 * i) default s' (hfit i (by omega)) hs' hL1' hL15' (hlook (hlsb _ (hfit i (by omega))))
      simp only [show ¬ (lensOf la lo n)[s']! ≤ b + 8 * i by omega, ↓reduceIte,
        show pos + (b + 8 * i + 1) ≤ data.size * 8 by omega] at this
      rw [show b + 8 * (i + 1) = b + 8 * i + 8 by omega]
      exact this
    · obtain ⟨s', hs', hL1', hL15', hbits', -, hlook⟩ := lookup_yields h st.codes Q ts (lsb data pos (b + 8 * k)) F H hHw hq
      have hLm : (lensOf la lo n)[s]! ≤ b + 8 * k := by omega
      obtain rfl : s' = s := (match_unique (lensOf la lo n) hkr s s' (lsb data pos (b + 8 * k))
        (by rw [lensOf_size]; exact hs) (by rw [lensOf_size]; exact hs') hL1 hL1' hL15 hL15'
        (by rw [lsb_mod data pos _ _ hLm, lsb_readMsb, hread]) hbits').symm
      have := pass (b + 8 * k) default s' (hfit k (Nat.le_refl _)) hs' hL1' hL15' (hlook (hlsb _ (hfit k (Nat.le_refl _))))
      simp only [hLm, ↓reduceIte] at this
      exact this
  | error e =>
    have hno : ∀ s' st'', (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ ≠ .ok (s', st'') := by
      intro s' st'' h'; rw [hr] at h'; cases h'
    obtain ⟨k, hkdef⟩ : ∃ k, k = (data.size * 8 - pos - b) / 8 := ⟨_, rfl⟩
    have hkb : b + 8 * k = data.size * 8 - pos := by omega
    -- No code ends within the bits the input holds.
    have hlong : ∀ i, i ≤ k → ∀ s', s' < n → 1 ≤ (lensOf la lo n)[s']! →
        lsb data pos (b + 8 * i) % 2 ^ (lensOf la lo n)[s']! = rev (lensOf la lo n)[s']! (code (lensOf la lo n) s') →
        (∀ (input out : ByteArray) (pos' w : Nat), lsb input pos' (lensOf la lo n)[s']! =
          lsb data pos (b + 8 * i) % 2 ^ (lensOf la lo n)[s']! → (pos' + (lensOf la lo n)[s']! - 1) / 8 < input.size →
          (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos', out⟩ =
            .ok (s', ⟨pos' + (lensOf la lo n)[s']!, out⟩)) →
        b + 8 * i < (lensOf la lo n)[s']! := by
      intro i hi s' _ hL1' _ hdec'
      exact Nat.lt_of_not_le fun hle =>
        hno _ _ (hdec' data out pos w (lsb_mod data pos _ _ hle).symm (by omega))
    have hsmall : b + 8 * k < 15 := by
      obtain ⟨s', hs', hL1', hL15', hbits', hdec', -⟩ := lookup_yields h st.codes Q ts (lsb data pos (b + 8 * k)) F H hHw hq
      have := hlong k (Nat.le_refl _) s' hs' hL1' hbits' hdec'
      omega
    have hfit : ∀ i, i ≤ k → Fits data pos (b + 8 * i) := fun i hi => ⟨hs31, by omega, by omega, by omega⟩
    dsimp only
    refine Yields.bind (loop_leaves (H := H) _ _ (fun i => (seek st data pos (b + 8 * i), default)) k F 1
      (seek st data pos (data.size * 8 - pos), .Err .InvalidDeflateData) (by simp) (by omega) ?_ ?_) (Yields.pure _ _ _)
    · intro i hi
      obtain ⟨s', hs', hL1', hL15', hbits', hdec', hlook⟩ := lookup_yields h st.codes Q ts (lsb data pos (b + 8 * i)) F H hHw hq
      have hgt := hlong i (by omega) s' hs' hL1' hbits' hdec'
      have := pass (b + 8 * i) default s' (hfit i (by omega)) hs' hL1' hL15' (hlook (hlsb _ (hfit i (by omega))))
      simp only [show ¬ (lensOf la lo n)[s']! ≤ b + 8 * i by omega, ↓reduceIte,
        show pos + (b + 8 * i + 1) ≤ data.size * 8 by omega] at this
      rw [show b + 8 * (i + 1) = b + 8 * i + 8 by omega]
      exact this
    · obtain ⟨s', hs', hL1', hL15', hbits', hdec', hlook⟩ := lookup_yields h st.codes Q ts (lsb data pos (b + 8 * k)) F H hHw hq
      have hgt := hlong k (Nat.le_refl _) s' hs' hL1' hbits' hdec'
      have := pass (b + 8 * k) default s' (hfit k (Nat.le_refl _)) hs' hL1' hL15' (hlook (hlsb _ (hfit k (Nat.le_refl _))))
      simp only [show ¬ (lensOf la lo n)[s']! ≤ b + 8 * k by omega, ↓reduceIte,
        show ¬ pos + (b + 8 * k + 1) ≤ data.size * 8 by omega] at this
      exact this

/-- info: 'TranslatedInflateDecode.match_unique' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms match_unique
/-- info: 'TranslatedInflateDecode.decode_yields' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_yields

end TranslatedInflateDecode
