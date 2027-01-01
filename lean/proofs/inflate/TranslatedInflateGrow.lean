import TranslatedInflateCodes
import TranslatedInflateReserve

/-!
# The output's block may move

`inflate_codes`, `inflate_fast` and `inflate_stored` call `Output::reserve`
before they write, and it may move the output to a bigger block. `OutG` is the
output's state where only the output allocates: its block in the heap, a
frontier bounded by how far the block grew, and a frame `Fr` that reads only
the blocks `S`.
-/

namespace TranslatedInflateGrow

open Wado Translated TranslatedAllocator TranslatedInflateBits TranslatedInflateOutput TranslatedInflateCodes
  TranslatedInflateReserve TranslatedLinear

/-- `o` with the array `bytes`, `n` bytes long. -/
def outWith (o : Output) (bytes : Arr) (n : Nat) : Output := { o with bytes := bytes, len := Int32.ofNat n }

@[simp] theorem outAt_outWith (o : Output) (bytes : Arr) (k n : Nat) :
    outAt (outWith o bytes k) n = outWith o bytes n := rfl

/-- The output's fields that no pass changes: where it starts, past the bytes
`pre` ahead of it, its `max` and its window. -/
structure Outq (o : Output) (pre : ByteArray) (s mx w : Nat) : Prop where
  hs : o.start = Int32.ofNat s
  hpre : pre.size ≤ s
  hm : o.max = Int32.ofNat mx
  hwin : o.window = Int32.ofNat w
  hw31 : w < 2 ^ 31
  hmx : mx + 273 < 2 ^ 31

theorem BlkFramed.mono {P lo lo' cap : Nat} {Fr : Mem → Prop} (h : BlkFramed P lo cap Fr) (hl : lo ≤ lo') :
    BlkFramed P lo' cap Fr :=
  fun a w mem mem' h1 => h a w mem mem' (by omega)

theorem Outq.outp {o : Output} {pre : ByteArray} {s mx w : Nat} (oq : Outq o pre s mx w) {bytes : Arr}
    {P B cap n : Nat} {Fr : Mem → Prop}
    (hb : bytes.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B }) (hc : bytes.len = Int32.ofNat cap)
    (hcap31 : cap < 2 ^ 31) (hFr : BlkFramed P pre.size cap Fr) : Outp (outWith o bytes n) P cap s mx w Fr :=
  ⟨by simp only [outWith, hb], hc, oq.hs, oq.hm, oq.hwin, oq.hw31, oq.hmx, hcap31, BlkFramed.mono hFr oq.hpre⟩

/-- A step that ends where a second, from where the first left, returns in place
leaves its continuation running from the same place. -/
theorem bind_moved {m1 m2 : M α} {k : α → M β} {a : α} {mem1 mem2 : Mem} {F : Nat}
    (h1 : m1 mem1 F = .ok (a, mem2)) (h2 : m2 mem2 F = .ok (a, mem2)) : (m1 >>= k) mem1 F = (m2 >>= k) mem2 F := by
  show (do let (a, s) ← m1 mem1 F; k a s F : Except Trap (β × Mem)) = (do let (a, s) ← m2 mem2 F; k a s F)
  rw [h1, h2]

/-- `inflate_symbol` from where its `reserve` moved the output to. -/
theorem symbol_moved (input : Input) (st : TranslatedInflateBits.State) (o1 o2 : Output) (mem1 mem2 : Mem) (F : Nat)
    (h1 : «core:deflate/core:deflate/Output::reserve» o1 (Int32.ofNat 273) mem1 F = .ok (((), o2), mem2))
    (h2 : «core:deflate/core:deflate/Output::reserve» o2 (Int32.ofNat 273) mem2 F = .ok (((), o2), mem2)) :
    «core:deflate/inflate_symbol» st input o1 mem1 F = «core:deflate/inflate_symbol» st input o2 mem2 F := by
  simp only [«core:deflate/inflate_symbol», symbol_room, pure_bind]
  exact bind_moved h1 h2

/-- `Fr` reads only the bytes of the blocks `S`, in a memory no smaller. -/
def Supported (Fr : Mem → Prop) (S : List (Nat × Nat)) : Prop :=
  ∀ mem mem', Fr mem → mem.bytes.size ≤ mem'.bytes.size → (∀ x ∈ S, ∀ j, x.1 ≤ j → j < x.1 + x.2 →
    mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!) → Fr mem'

/-- The input's bytes, held in a block, are a frame on that block. -/
theorem holds_supported (P m : Nat) (data : ByteArray) (h : data.size ≤ m) :
    Supported (Holds P data 0 data.size) [(P, m)] := by
  intro mem mem' ⟨h1, h2, h3⟩ hsz hS
  refine ⟨by omega, h2, fun k hk1 hk2 => ?_⟩
  rw [(hS (P, m) (List.mem_singleton_self _) (P + k) (by simp) (by simp; omega)).1,
    (hS (P, m) (List.mem_singleton_self _) (P + k) (by simp) (by simp; omega)).2]
  exact h3 k hk1 hk2

/-- The heap around the output's block of `B` bytes at `P`: the frontier past
`base` by at most twice the block and 32 bytes for each of `k` growths, each
growth at least doubling the block, the frame `Fr` on blocks `S` apart from it,
no block but the output's, those of `S` and those of `E`, and the bytes `pre`
the block holds ahead of the output. -/
def Around (base : Nat) (S E : List (Nat × Nat)) (Fr : Mem → Prop) (pre : ByteArray) (P B : Nat) (mem : Mem) :
    Prop :=
  Fr mem ∧ Holds P pre 0 pre.size mem ∧ Owns mem P B ∧ (∀ x ∈ S, x ∈ mem.blocks ∧ x.1 ≠ P) ∧
    (∀ x ∈ mem.blocks, x.1 = P ∨ x ∈ S ∨ x ∈ E) ∧
    ∃ bs bins fr k, Heap bs bins fr mem ∧ fr ≤ base + 2 * B + 32 * k ∧ (k = 0 ∧ B = 0 ∨ 2 ^ k ≤ 2 * B)

/-- A block of `B` bytes for an output of `n` bytes from `s`: no more than a
growth for a symbol past the output makes it, or, for a block a stream kept
from an earlier call, twice it no more than `base`. A definition, so `omega`
reads it only where a proof unfolds it: beside `8 * (s + n + 273)`, a factor
of 2 sends `omega` past Lean's recursion limit. -/
def Capped (base s n B : Nat) : Prop := 2 * B ≤ base ∨ B ≤ 4 * (s + n + 273)

theorem Capped.mono {base base' s n n' B : Nat} (h : Capped base s n B) (hb : base ≤ base') (hn : n ≤ n') :
    Capped base' s n' B := by
  unfold Capped at h ⊢
  omega

theorem Capped.grown {base s n B : Nat} (h : B ≤ 4 * (s + n + 273)) : Capped base s n B := .inr h

/-- Twice a block no more than `Capped` allows is no more than `base` and
eight times the room past the output. -/
theorem Capped.le {base s n B : Nat} (h : Capped base s n B) : 2 * B ≤ base + 8 * (s + n + 273) := by
  unfold Capped at h
  omega

/-- A block capped for an output of `n` bytes, where `base` counts for that
many, is capped for an output of any size. -/
theorem Capped.keep {base s n B : Nat} (h : Capped base s n B) (hb : 8 * (s + n + 273) ≤ base) (s' n' : Nat) :
    Capped base s' n' B := by
  rcases h with h | h
  · exact .inl h
  · have := Nat.mul_le_mul_left 2 h
    rw [← Nat.mul_assoc] at this
    exact .inl (Nat.le_trans this hb)

/-- The output's array `bytes`, not moved out, holds `pre`, then `out` from
`s`, in a block of the heap as long as the array and `Capped`. -/
def OutG (base s : Nat) (pre : ByteArray) (S E : List (Nat × Nat)) (Fr : Mem → Prop) (bytes : Arr) (out : ByteArray)
    (mem : Mem) : Prop :=
  ∃ P B cap, bytes.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧ bytes.len = Int32.ofNat cap ∧
    s + out.size ≤ cap ∧ cap = B ∧ B < 2 ^ 31 ∧ Capped base s out.size B ∧ bytes.«$moved» = false ∧
    Outs P cap s out (Around base S E Fr pre P B) mem

theorem OutG.base_le {base base' s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : Arr} {out : ByteArray} {mem : Mem} (h : OutG base s pre S E Fr bytes out mem)
    (hb : base ≤ base') : OutG base' s pre S E Fr bytes out mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  exact ⟨P, B, cap, e1, e2, e3, e4, e5, e6.mono hb (Nat.le_refl _), e7,
    ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, by omega, hk⟩, hH⟩

/-- What a pass needs for its `reserve` to succeed: a frame on the blocks `S`
alone, room under 4 GiB for the block a symbol past an output of `M` bytes
grows to, and fuel for `realloc`. -/
structure Room (base M F : Nat) (S : List (Nat × Nat)) (Fr : Mem → Prop) : Prop where
  hFr : Supported Fr S
  hmem : base + 8 * (M + 273) + 1024 < 2 ^ 32
  hF : 2 ^ 27 + 33 < F

/-- A write within the output's array keeps the heap around it. -/
theorem Around.framed {base : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop} {pre : ByteArray} {P B cap : Nat}
    (hFr : Supported Fr S) (hcB : cap ≤ B) : BlkFramed P pre.size cap (Around base S E Fr pre P B) := by
  intro a w mem mem' h1 h2 ht ⟨hF, hpre, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩
  have ht' := ht
  obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht'
  have hout : ∀ x ∈ S, ∀ j, x.1 ≤ j → j < x.1 + x.2 → ¬ (a ≤ j ∧ j < a + w) := by
    intro x hx j hj1 hj2
    obtain ⟨q, m⟩ := x
    obtain ⟨hxm, hxP⟩ := hS _ hx
    have := (hh.block hxm).2.1
    rcases hown with hPB | ⟨rfl, rfl⟩
    · have := hh.apart hxm hPB hxP
      simp only at hj1 hj2 hxP this ⊢
      omega
    · omega
  refine ⟨hFr mem mem' hF (by omega) fun x hx j hj1 hj2 => tj j (hout x hx j hj1 hj2), hpre.touched ht (.inr h1),
    by unfold Owns; rw [t3]; exact hown,
    fun x hx => t3 ▸ hS x hx, fun x hx => hA x (t3 ▸ hx), bs, bins, fr, k, ?_, hfr, hk⟩
  rcases hown with hPB | ⟨rfl, rfl⟩
  · exact hh.touched ht hPB (by omega) (by omega)
  · exact hh.untouched (show w = 0 by omega ▸ ht)

theorem pow_k {k B : Nat} (hk : 2 ^ k ≤ 2 * B) (hB : B < 2 ^ 30) : k < 31 :=
  (Nat.pow_lt_pow_iff_right (by decide)).mp (show 2 ^ k < 2 ^ 31 by omega)

/-- A block under 2 GiB has grown at most 32 times. -/
theorem growths_le {k B : Nat} (hk : k = 0 ∧ B = 0 ∨ 2 ^ k ≤ 2 * B) (hB : B < 2 ^ 31) : k ≤ 32 := by
  rcases hk with ⟨rfl, -⟩ | hk
  · omega
  · exact Nat.le_of_lt_succ ((Nat.pow_lt_pow_iff_right (by decide)).mp (show 2 ^ k < 2 ^ 33 by omega))

/-- `reserve` leaves `n` bytes of room past the output, in a block of the
heap, given room under 4 GiB for the block it may grow to. -/
theorem reserve_step (o : Output) (bytes : Arr) (base s n F : Nat) (pre : ByteArray) (S : List (Nat × Nat))
    (Fr : Mem → Prop) (out : ByteArray) (mem : Mem) (hFr : Supported Fr S) (hpre : pre.size ≤ s)
    (hO : OutG base s pre S E Fr bytes out mem)
    (hmem : base + 8 * (s + out.size + n) + 1024 < 2 ^ 32) (hF : 2 ^ 27 + 33 < F) :
    ∃ bytes' P B cap mem', «core:deflate/core:deflate/Output::reserve» (outWith o bytes (s + out.size)) (Int32.ofNat n)
        mem F = .ok (((), outWith o bytes' (s + out.size)), mem') ∧
      bytes'.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧ bytes'.len = Int32.ofNat cap ∧
      s + out.size + n ≤ cap ∧ cap = B ∧ B < 2 ^ 31 ∧
      (B ≤ 4 * (s + out.size + n) ∨ Capped base s out.size B) ∧ bytes'.«$moved» = false ∧
      Outs P cap s out (Around base S E Fr pre P B) mem' := by
  obtain ⟨P, B, cap, hb, hc, hsc, hcB, hB31, hB4, hmv,
    ⟨hb1, hb2, hb3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩, hhold⟩ := hO
  by_cases hroom : s + out.size + n ≤ cap
  · exact ⟨bytes, P, B, cap, mem, reserve_returns (outWith o bytes (s + out.size)) cap (s + out.size) n F
      (fun _ => True) hc rfl
      hroom (by omega) mem trivial, hb, hc, hroom, hcB, hB31, .inr hB4, hmv,
      ⟨hb1, hb2, hb3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩, hhold⟩
  have hlen := hh.length
  have hR : s + out.size + n ≤ reserveLen cap (s + out.size) n ∧
      reserveLen cap (s + out.size) n < 2 * (s + out.size + n) := by
    simp only [reserveLen, grownSize]; split <;> omega
  obtain ⟨mem', P', B', bs', bins', fr', hr, h', hsz', hPB', hLR, hRB, hB'31, hcase, hcp, hce, hgl, hbl', hoth⟩ :=
    reserve_grows mem F (outWith o bytes (s + out.size)) P B cap (s + out.size) n hh hb hc rfl hown hsc
      (Nat.le_of_eq hcB) hB31 (by omega) (by omega) (by omega) (fun hBR => by
        have hk31 : k < 31 := by
          rcases hk with ⟨rfl, -⟩ | hk
          · omega
          · exact pow_k hk (by omega)
        have : grownSize B (reserveLen cap (s + out.size) n) < 4 * (s + out.size + n) := by
          simp only [grownSize]; split <;> omega
        have := wide_le (grownSize B (reserveLen cap (s + out.size) n))
        omega)
  have hP'B' := h'.block hPB'
  refine ⟨{ bytes with
    block := { ptr := Int32.ofNat P', bytes := Int32.ofNat B' }
    len := Int32.ofNat (reserveLen cap (s + out.size) n) }, P', B', reserveLen cap (s + out.size) n, mem', hr, rfl, rfl,
    hLR, ?_, hB'31, ?_, hmv, ⟨by omega, by rw [h'.hwsz]; omega, by omega, ?_, ?_, .inl hPB', fun x hx => ?_,
      fun x hx => ?_, bs', bins', fr', ?_⟩, ?_⟩
  · subst hcB
    rcases hcase with ⟨rfl, -⟩ | ⟨-, hG, -⟩
    · simp only [reserveLen, grownSize] at hRB ⊢; split <;> split at hRB <;> omega
    · rw [hG]; simp only [reserveLen, grownSize]; split <;> omega
  · rcases hcase with ⟨rfl, rfl⟩ | ⟨hBR, hG, -⟩
    · exact .inr hB4
    · left; rw [hG]; simp only [grownSize]; split <;> omega
  · refine hFr mem mem' hF0 hsz' fun x hx j hj1 hj2 => ?_
    obtain ⟨q, m⟩ := x
    exact (hoth q m (hS _ hx).1 (hS _ hx).2).2.2 j hj1 hj2
  · obtain ⟨-, -, hj⟩ := hpr
    refine ⟨by omega, by omega, fun i hi1 hi2 => ?_⟩
    rw [(hcp i (by omega)).1, (hcp i (by omega)).2]
    exact hj i hi1 hi2
  · obtain ⟨q, m⟩ := x
    obtain ⟨hm1, hm2, -⟩ := hoth q m (hS _ hx).1 (hS _ hx).2
    have := (hh.block (hS _ hx).1).2.1
    exact ⟨hm1, by simp only at hm2 ⊢; omega⟩
  · rcases hbl' x hx with h | ⟨hx, hxP⟩
    · exact .inl h
    · exact .inr ((hA x hx).resolve_left hxP)
  · rcases hcase with ⟨rfl, rfl⟩ | ⟨hBR, hG, hfr'⟩
    · exact ⟨k, h', hfr, hk⟩
    · have h2B : 2 * B ≤ B' := by
        rw [hG]; simp only [grownSize]; split <;> omega
      have hw := wide_le B'
      refine ⟨k + 1, h', by omega, .inr ?_⟩
      rw [Nat.pow_succ]
      rcases hk with ⟨rfl, rfl⟩ | hk
      · omega
      · omega
  · obtain ⟨-, -, hj⟩ := hhold
    refine ⟨by omega, by omega, fun i hi1 hi2 => ?_⟩
    rw [show P' + s + i = P' + (s + i) by omega, (hcp (s + i) (by omega)).1, (hcp (s + i) (by omega)).2,
      show P + (s + i) = P + s + i by omega]
    exact hj i hi1 hi2

theorem reserve_reaches (o : Output) (bytes : Arr) (base s n F : Nat) (pre : ByteArray) (S : List (Nat × Nat))
    (Fr : Mem → Prop) (out : ByteArray) (hFr : Supported Fr S) (hpre : pre.size ≤ s)
    (hmem : base + 8 * (s + out.size + n) + 1024 < 2 ^ 32) (hF : 2 ^ 27 + 33 < F) :
    Reaches F («core:deflate/core:deflate/Output::reserve» (outWith o bytes (s + out.size)) (Int32.ofNat n))
      (OutG base s pre S E Fr bytes out)
      (fun r mem => ∃ bytes' P B cap, r = ((), outWith o bytes' (s + out.size)) ∧
        bytes'.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧ bytes'.len = Int32.ofNat cap ∧
        s + out.size + n ≤ cap ∧ cap = B ∧ B < 2 ^ 31 ∧
        (B ≤ 4 * (s + out.size + n) ∨ Capped base s out.size B) ∧ bytes'.«$moved» = false ∧
        Outs P cap s out (Around base S E Fr pre P B) mem) := by
  intro mem hO
  obtain ⟨bytes', P, B, cap, mem', hr, h⟩ := reserve_step o bytes base s n F pre S Fr out mem hFr hpre hO hmem hF
  exact ⟨_, mem', hr, bytes', P, B, cap, rfl, h⟩

/-- A pass that starts with `reserve` for a symbol's room runs as it would from
the block `reserve` leaves, where the room is there. -/
theorem pass_grows {β : Type} (pass : Output → M β) (o : Output) (bytes : Arr) {base s L F : Nat} {pre : ByteArray}
    {S : List (Nat × Nat)} {Fr : Mem → Prop} (out : ByteArray) (Post : Arr → Nat → Nat → Nat → β → Mem → Prop)
    (rm : Room base L F S Fr) (hpre : pre.size ≤ s) (hs : s + out.size ≤ L)
    (moved : ∀ o2 mem1 mem2,
      «core:deflate/core:deflate/Output::reserve» (outWith o bytes (s + out.size)) (Int32.ofNat 273) mem1 F =
        .ok (((), o2), mem2) →
      «core:deflate/core:deflate/Output::reserve» o2 (Int32.ofNat 273) mem2 F = .ok (((), o2), mem2) →
      pass (outWith o bytes (s + out.size)) mem1 F = pass o2 mem2 F)
    (hpass : ∀ bytes' P B cap, bytes'.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } →
      bytes'.len = Int32.ofNat cap → s + out.size + 273 ≤ cap → cap ≤ B → B < 2 ^ 31 →
      Reaches F (pass (outWith o bytes' (s + out.size))) (Outs P cap s out (Around base S E Fr pre P B))
        (Post bytes' P B cap)) :
    Reaches F (pass (outWith o bytes (s + out.size))) (OutG base s pre S E Fr bytes out)
      (fun r mem => ∃ bytes' P B cap, bytes'.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧
        bytes'.len = Int32.ofNat cap ∧ s + out.size + 273 ≤ cap ∧ cap = B ∧ B < 2 ^ 31 ∧
        Capped base s out.size B ∧ bytes'.«$moved» = false ∧ Post bytes' P B cap r mem) := by
  intro mem hO
  have hm0 : base + 8 * (L + 273) + 1024 < 2 ^ 32 := rm.hmem
  have hmem : base + 8 * (s + out.size + 273) + 1024 < 2 ^ 32 :=
    Nat.lt_of_le_of_lt (by clear moved hpass hO hm0; omega) hm0
  obtain ⟨bytes', P, B, cap, mem', hr, hb, hc, hroom, hcB, hB31, hB4, hmv, hO'⟩ :=
    reserve_step o bytes base s 273 F pre S Fr out mem rm.hFr hpre hO hmem rm.hF
  obtain ⟨a, mem'', e, hq⟩ := hpass bytes' P B cap hb hc hroom (Nat.le_of_eq hcB) hB31 mem' hO'
  refine ⟨a, mem'', (moved _ mem mem' hr (reserve_returns _ cap (s + out.size) 273 F (fun _ => True) hc rfl hroom
    (by omega) mem' trivial)).trans e, bytes', P, B, cap, hb, hc, hroom, hcB, hB31, hB4.elim Capped.grown id, hmv,
    hq⟩

end TranslatedInflateGrow
