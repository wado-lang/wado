import Zlib.Canonical
import Zlib.Resume

/-!
# How far a step of the spec reads

A step that fails for want of input starts near the input's end: it reads no
more than a bound, and it fails only where that many bits are not all there.
`InflateStream::update` keeps unread the bytes from where a step it could not
finish starts, so this bounds what it keeps.
-/

namespace Zlib.Reads

/-- `m` reads no more than `n` bits: a success ends within `n` bits of where
it starts, and a failure for want of input starts within `n` bits of the
input's end. -/
def Reads (n : Nat) (m : Dec α) : Prop :=
  ∀ e s, (∀ a s', m e s = .ok a s' → s'.pos ≤ s.pos + n) ∧
    ∀ s', m e s = .error .truncated s' → e.input.size * 8 < s.pos + n

theorem Reads.mono {n n' : Nat} {m : Dec α} (h : Reads n m) (hn : n ≤ n') : Reads n' m := fun e s =>
  ⟨fun a s' hr => Nat.le_trans ((h e s).1 a s' hr) (Nat.add_le_add_left hn _),
    fun s' hr => Nat.lt_of_lt_of_le ((h e s).2 s' hr) (Nat.add_le_add_left hn _)⟩

theorem Reads.bind {n k : Nat} {m : Dec α} {f : α → Dec β} (hm : Reads n m) (hf : ∀ a, Reads k (f a)) :
    Reads (n + k) (m >>= f) := by
  intro e s
  rw [Dec.bind_run]
  rcases hr : m e s with ⟨a, s1⟩ | ⟨err, s1⟩
  · have h1 := (hm e s).1 a s1 hr
    refine ⟨fun b s' h => ?_, fun s' h => ?_⟩
    · have := (hf a e s1).1 b s' h; omega
    · have := (hf a e s1).2 s' h; omega
  · refine ⟨fun _ _ h => (nomatch h), fun s' h => ?_⟩
    cases h
    have := (hm e s).2 s1 hr; omega

theorem pure_reads (a : α) : Reads 0 (pure a : Dec α) := fun _ _ =>
  ⟨fun _ _ h => (by cases h; exact Nat.le_refl _), fun _ h => nomatch h⟩

theorem throw_reads (err : Error) (h : err ≠ .truncated) : Reads 0 (throw err : Dec α) := fun _ _ =>
  ⟨fun _ _ hr => (nomatch hr), fun _ hr => by cases hr; exact absurd rfl h⟩

theorem ite_reads {n : Nat} {c : Prop} [Decidable c] {m m' : Dec α} (h : Reads n m) (h' : Reads n m') :
    Reads n (if c then m else m') := by
  split
  · exact h
  · exact h'

theorem dite_reads {n : Nat} {c : Prop} [Decidable c] {m : c → Dec α} {m' : ¬ c → Dec α}
    (h : ∀ hc, Reads n (m hc)) (h' : ∀ hc, Reads n (m' hc)) : Reads n (if hc : c then m hc else m' hc) := by
  split
  · exact h _
  · exact h' _

theorem bit_reads : Reads 1 bit := by
  rintro ⟨input, w⟩ s
  by_cases h : s.pos / 8 < input.size
  · rw [Canonical.bit_run input s h]
    exact ⟨fun _ _ hr => (by cases hr; exact Nat.le_refl _), fun _ hr => nomatch hr⟩
  · rw [Canonical.bit_trunc input s h]
    exact ⟨fun _ _ hr => (nomatch hr), fun _ _ => show input.size * 8 < s.pos + 1 by omega⟩

theorem bits_reads : ∀ n, Reads n (bits n)
  | 0 => pure_reads 0
  | n + 1 => by
    have := bit_reads.bind fun b => (bits_reads n).bind fun r => pure_reads (b + r * 2)
    rw [show 1 + (n + 0) = n + 1 by omega] at this
    exact this

theorem go_reads (h : Huffman) (len code first index : Nat) :
    Reads (maxBits + 1 - len) (Huffman.decode.go h len code first index) := by
  induction hk : maxBits + 1 - len generalizing len code first index with
  | zero =>
    rw [Huffman.decode.go]
    simp only [show ¬ len ≤ maxBits by omega, ↓reduceIte]
    exact throw_reads _ (by decide)
  | succ k ih =>
    rw [Huffman.decode.go]
    simp only [show len ≤ maxBits by omega, ↓reduceIte]
    rw [show k + 1 = 1 + k by omega]
    refine bit_reads.bind fun b => ?_
    split
    · exact (pure_reads _).mono (Nat.zero_le _)
    · split
      · exact (throw_reads _ (by decide)).mono (Nat.zero_le _)
      · exact ih _ _ _ _ (by omega)

/-- A Huffman code is no longer than fifteen bits. -/
theorem decode_reads (h : Huffman) : Reads 15 h.decode := go_reads h 1 0 0 0

theorem value_reads (r : Row) : Reads r.extra r.value := by
  unfold Row.value
  rw [show r.extra = r.extra + 0 by rfl]
  refine (bits_reads r.extra).bind fun v => ?_
  dsimp only
  split
  · exact ((throw_reads (α := Unit) .invalidLength (by decide)).bind fun _ => pure_reads (r.low + v)).mono (by omega)
  · exact pure_reads _

theorem emit_reads (b : UInt8) : Reads 0 (emit b) := fun _ _ =>
  ⟨fun _ _ h => (by cases h; exact Nat.le_refl _), fun _ h => nomatch h⟩

theorem copyBack_reads (dist len : Nat) : Reads 0 (copyBack dist len) := by
  rintro ⟨input, w⟩ ⟨pos, out⟩
  unfold copyBack
  simp only [Std.Legacy.Range.forIn_eq_forIn_range', List.forIn_pure_yield_eq_foldl, pure_bind]
  by_cases h : dist > out.size ∨ dist > w
  · rcases h with h | h <;> simp [h]
  · simp [show ¬ dist > out.size by omega, show ¬ dist > w by omega]

theorem lengthRows_extra : ∀ r ∈ lengthRows, r.extra ≤ 5 := by decide

theorem distanceRows_extra : ∀ r ∈ distanceRows, r.extra ≤ 13 := by decide

/-- A symbol of a compressed block, a length's distance with it, reads no more
than 48 bits: fifteen for each code and the extra bits of both. -/
theorem symbol_reads (lit dist : Huffman) : Reads 48 (Resume.symbol lit dist) := by
  unfold Resume.symbol
  rw [show 48 = 15 + 33 by rfl]
  refine (decode_reads lit).bind fun v => ?_
  refine ite_reads (((emit_reads _).bind fun _ => pure_reads false).mono (Nat.zero_le _)) ?_
  refine ite_reads ((pure_reads _).mono (Nat.zero_le _)) ?_
  refine dite_reads (fun hv => ?_) fun _ => (throw_reads _ (by decide)).mono (Nat.zero_le _)
  rw [show 33 = 5 + 28 by rfl]
  refine ((value_reads _).mono (lengthRows_extra _ (List.getElem_mem hv))).bind fun _ => ?_
  rw [show 28 = 15 + 13 by rfl]
  refine (decode_reads dist).bind fun d => ?_
  refine dite_reads (fun hd => ?_) fun _ => (throw_reads _ (by decide)).mono (Nat.zero_le _)
  rw [show 13 = 13 + 0 by rfl]
  refine ((value_reads _).mono (distanceRows_extra _ (List.getElem_mem hd))).bind fun x => ?_
  exact ((copyBack_reads _ _).bind fun _ => pure_reads false).mono (by omega)

end Zlib.Reads
