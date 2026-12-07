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

open Wado Translated TranslatedAllocator TranslatedInflateOutput TranslatedInflateCodes TranslatedInflateReserve

/-- `o` with the array `bytes`, `n` bytes long. -/
def outWith (o : Output) (bytes : Arr) (n : Nat) : Output := { o with bytes := bytes, len := Int32.ofNat n }

/-- `Fr` reads only the bytes of the blocks `S`. -/
def Supported (Fr : Mem → Prop) (S : List (Nat × Nat)) : Prop :=
  ∀ mem mem', Fr mem → (∀ x ∈ S, ∀ j, x.1 ≤ j → j < x.1 + x.2 →
    mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!) → Fr mem'

/-- The heap around the output's block of `B` bytes at `P`: the frontier past
`base` by at most twice the block and 32 bytes for each of `k` growths, each
growth at least doubling the block, and the frame `Fr` on blocks `S` apart
from it. -/
def Around (base : Nat) (S : List (Nat × Nat)) (Fr : Mem → Prop) (P B : Nat) (mem : Mem) : Prop :=
  Fr mem ∧ Owns mem P B ∧ (∀ x ∈ S, x ∈ mem.blocks ∧ x.1 ≠ P) ∧
    ∃ bs bins fr k, Heap bs bins fr mem ∧ fr ≤ base + 2 * B + 32 * k ∧ (k = 0 ∧ B = 0 ∨ 2 ^ k ≤ 2 * B)

/-- The output's array `bytes` holds `out` from `s`, in a block of the heap. -/
def OutG (base s : Nat) (S : List (Nat × Nat)) (Fr : Mem → Prop) (bytes : Arr) (out : ByteArray) (mem : Mem) :
    Prop :=
  ∃ P B cap, bytes.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧ bytes.len = Int32.ofNat cap ∧
    s + out.size ≤ cap ∧ cap ≤ B ∧ B < 2 ^ 31 ∧ Outs P cap s out (Around base S Fr P B) mem

/-- A write within the output's array keeps the heap around it. -/
theorem Around.framed {base : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop} {P B cap : Nat} (hFr : Supported Fr S)
    (hcB : cap ≤ B) : BlkFramed P cap (Around base S Fr P B) := by
  intro a w mem mem' h1 h2 ht ⟨hF, hown, hS, bs, bins, fr, k, hh, hfr, hk⟩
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
  refine ⟨hFr mem mem' hF fun x hx j hj1 hj2 => tj j (hout x hx j hj1 hj2), by unfold Owns; rw [t3]; exact hown,
    fun x hx => t3 ▸ hS x hx, bs, bins, fr, k, ?_, hfr, hk⟩
  rcases hown with hPB | ⟨rfl, rfl⟩
  · exact hh.touched ht hPB h1 (by omega)
  · exact hh.untouched (show w = 0 by omega ▸ ht)

theorem pow_k {k B : Nat} (hk : 2 ^ k ≤ 2 * B) (hB : B < 2 ^ 30) : k < 31 :=
  (Nat.pow_lt_pow_iff_right (by decide)).mp (show 2 ^ k < 2 ^ 31 by omega)

/-- `reserve` leaves `n` bytes of room past the output, in a block of the
heap, given room under 4 GiB for the block it may grow to. -/
theorem reserve_step (o : Output) (bytes : Arr) (base s n F : Nat) (S : List (Nat × Nat)) (Fr : Mem → Prop)
    (out : ByteArray) (mem : Mem) (hFr : Supported Fr S) (hO : OutG base s S Fr bytes out mem) (hn0 : 0 < n)
    (hmem : base + 8 * (s + out.size + n) + 1024 < 2 ^ 32) (hF : 2 ^ 27 + 33 < F) :
    ∃ bytes' P B cap mem', «core:zlib/core:zlib/Output::reserve» (outWith o bytes (s + out.size)) (Int32.ofNat n)
        mem F = .ok (((), outWith o bytes' (s + out.size)), mem') ∧
      bytes'.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧ bytes'.len = Int32.ofNat cap ∧
      s + out.size + n ≤ cap ∧ cap ≤ B ∧ B < 2 ^ 31 ∧ Outs P cap s out (Around base S Fr P B) mem' := by
  obtain ⟨P, B, cap, hb, hc, hsc, hcB, hB31, ⟨hb1, hb2, hb3, hF0, hown, hS, bs, bins, fr, k, hh, hfr, hk⟩, hhold⟩ :=
    hO
  by_cases hroom : s + out.size + n ≤ cap
  · exact ⟨bytes, P, B, cap, mem, reserve_yields (outWith o bytes (s + out.size)) cap (s + out.size) n F
      (fun _ => True) hc rfl
      hroom (by omega) mem trivial, hb, hc, hroom, hcB, hB31,
      ⟨hb1, hb2, hb3, hF0, hown, hS, bs, bins, fr, k, hh, hfr, hk⟩, hhold⟩
  have hlen := hh.length
  have hR : s + out.size + n ≤ reserveLen cap (s + out.size) n ∧ reserveLen cap (s + out.size) n < 2 * (s + out.size + n) :=
    by simp only [reserveLen]; omega
  obtain ⟨mem', P', B', bs', bins', fr', hr, h', hPB', hLR, hRB, hB'31, hcase, hcp, hce, hgl, hoth⟩ :=
    reserve_grows mem F (outWith o bytes (s + out.size)) P B cap (s + out.size) n hh hb hc rfl hown hsc hcB hB31
      (by omega) (by omega) (by omega) (fun hBR => by
        have hk31 : k < 31 := by
          rcases hk with ⟨rfl, -⟩ | hk
          · omega
          · exact pow_k hk (by omega)
        have : grownSize B (reserveLen cap (s + out.size) n) < 4 * (s + out.size + n) := by
          simp only [grownSize]; split <;> omega
        have : wide (grownSize B (reserveLen cap (s + out.size) n)) ≤
            grownSize B (reserveLen cap (s + out.size) n) + 31 := by simp only [wide]; omega
        omega)
  have hP'B' := h'.block hPB'
  refine ⟨{ bytes with
    block := { ptr := Int32.ofNat P', bytes := Int32.ofNat B' }
    len := Int32.ofNat (reserveLen cap (s + out.size) n) }, P', B', reserveLen cap (s + out.size) n, mem', hr, rfl, rfl,
    hLR, hRB, hB'31, ⟨by omega, by rw [h'.hwsz]; omega, by omega, ?_, .inl hPB', fun x hx => ?_, bs', bins', fr', ?_⟩,
    ?_⟩
  · refine hFr mem mem' hF0 fun x hx j hj1 hj2 => ?_
    obtain ⟨q, m⟩ := x
    exact (hoth q m (hS _ hx).1 (hS _ hx).2).2.2 j hj1 hj2
  · obtain ⟨q, m⟩ := x
    obtain ⟨hm1, hm2, -⟩ := hoth q m (hS _ hx).1 (hS _ hx).2
    have := (hh.block (hS _ hx).1).2.1
    exact ⟨hm1, by simp only at hm2 ⊢; omega⟩
  · rcases hcase with ⟨rfl, rfl⟩ | ⟨hBR, hG, hfr'⟩
    · exact ⟨k, h', hfr, hk⟩
    · have h2B : 2 * B ≤ B' := by rw [hG]; simp only [grownSize]; split <;> omega
      have hw : wide B' ≤ B' + 31 := by simp only [wide]; omega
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

end TranslatedInflateGrow
