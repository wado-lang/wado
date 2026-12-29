import Zlib.Inflate

/-!
# Canonical Huffman codes (RFC 1951, section 3.2.2)

`code` assigns codes to symbols by the three steps of section 3.2.2, written
apart from the decoder. `decode_canonical` and `decode_sound` prove that
`Huffman.decode` reads exactly those codes: on input that starts with a
symbol's code it returns that symbol and consumes the code's bits, and a symbol
it returns is always one whose code the input started with.
-/

namespace Zlib.Canonical

-- How far back a distance may reach: decoding a code never reads it.
variable {w : Nat}

/-- Bit `pos` of `input`, counting from the least significant bit of each byte
(section 3.1.1). -/
def bitAt (input : ByteArray) (pos : Nat) : Nat :=
  (input.get! (pos / 8)).toNat >>> (pos % 8) % 2

/-- The `n` bits from `pos` read as a Huffman code is: most significant bit
first (section 3.1.1). -/
def readMsb (input : ByteArray) (pos : Nat) : Nat → Nat
  | 0 => 0
  | n + 1 => readMsb input pos n * 2 + bitAt input (pos + n)

/-- Step 1: how many codes have each length. A length of 0 is no code. -/
def blCount (lengths : Array Nat) (l : Nat) : Nat :=
  if l = 0 then 0 else (withLength lengths l).length

/-- The recurrence of step 2, over any count. -/
def firstCode (c : Nat → Nat) : Nat → Nat
  | 0 => 0
  | l + 1 => (firstCode c l + c l) * 2

/-- Step 2: the smallest code of each length. -/
def nextCode (lengths : Array Nat) (l : Nat) : Nat := firstCode (blCount lengths) l

/-- Step 3: a length's codes go to its symbols in increasing order. -/
def code (lengths : Array Nat) (s : Nat) : Nat :=
  nextCode lengths lengths[s]! + ((List.range s).filter (lengths[·]! == lengths[s]!)).length

/-- How many symbols have codes shorter than `l` bits. -/
def indexOf (c : Nat → Nat) : Nat → Nat
  | 0 => 0
  | l + 1 => indexOf c l + c l

/-! ## Reading bits -/

theorem bit_run (input : ByteArray) (s : State) (h : s.pos / 8 < input.size) :
    bit ⟨input, w⟩ s = .ok (bitAt input s.pos) { s with pos := s.pos + 1 } := by
  simp [bit, h, bitAt, ByteArray.get!]
  rfl

theorem bit_trunc (input : ByteArray) (s : State) (h : ¬ s.pos / 8 < input.size) :
    bit ⟨input, w⟩ s = .error .truncated { s with pos := s.pos + 1 } := by
  simp [bit, h]

theorem bitAt_lt (input : ByteArray) (pos : Nat) : bitAt input pos < 2 := by
  unfold bitAt; omega

theorem readMsb_succ (input : ByteArray) (pos l : Nat) :
    readMsb input pos l * 2 + bitAt input (pos + l) = readMsb input pos (l + 1) := rfl

/-- The first `l` bits of a code are the code shifted right. -/
theorem readMsb_prefix (input : ByteArray) (pos l : Nat) :
    ∀ d, readMsb input pos (l + d) / 2 ^ d = readMsb input pos l := by
  intro d
  induction d with
  | zero => simp
  | succ d ih =>
    rw [← Nat.add_assoc, ← readMsb_succ, Nat.pow_succ, Nat.mul_comm (2 ^ d), ← Nat.div_div_eq_div_mul]
    have := bitAt_lt input (pos + (l + d))
    rw [show (readMsb input pos (l + d) * 2 + bitAt input (pos + (l + d))) / 2 = readMsb input pos (l + d) by omega]
    exact ih

/-! ## The decoder's loop -/

theorem go_step (h : Huffman) (len code first index : Nat) (input : ByteArray) (s : State)
    (hlen : len ≤ maxBits) (hb : s.pos / 8 < input.size) :
    Huffman.decode.go h len code first index ⟨input, w⟩ s =
      let code := code + bitAt input s.pos
      if first ≤ code && code < first + h.count[len]! then
        .ok h.symbol[index + (code - first)]! { s with pos := s.pos + 1 }
      else if first + h.reach[len]! ≤ code then
        .error .invalidCode { s with pos := s.pos + 1 }
      else
        Huffman.decode.go h (len + 1) (code * 2) ((first + h.count[len]!) * 2) (index + h.count[len]!)
          ⟨input, w⟩ { s with pos := s.pos + 1 } := by
  rw [Huffman.decode.go]
  simp only [hlen, ↓reduceIte, Dec.bind_run, bit_run input s hb]
  split
  · rfl
  · split
    · exact Dec.throw_run _ _ _
    · rfl

theorem go_trunc (h : Huffman) (len code first index : Nat) (input : ByteArray) (s : State)
    (hlen : len ≤ maxBits) (hb : ¬ s.pos / 8 < input.size) :
    Huffman.decode.go h len code first index ⟨input, w⟩ s = .error .truncated { s with pos := s.pos + 1 } := by
  rw [Huffman.decode.go]
  simp only [hlen, ↓reduceIte, Dec.bind_run, bit_trunc input s hb]

/-- The bits from `pos0` fall among the codes of length `l`. -/
def Hits (h : Huffman) (input : ByteArray) (pos0 l : Nat) : Prop :=
  firstCode (h.count[·]!) l ≤ readMsb input pos0 l ∧
    readMsb input pos0 l < firstCode (h.count[·]!) l + h.count[l]!

/-- The symbol `go` returns when the bits from `pos0` hit at length `L`. -/
def symbolAt (h : Huffman) (input : ByteArray) (pos0 L : Nat) : Nat :=
  h.symbol[indexOf (h.count[·]!) L + (readMsb input pos0 L - firstCode (h.count[·]!) L)]!

/-- No code of length `len + d` starts with a string of `len` bits at or past
the first code of length `len` plus its `reachOf`. -/
theorem reach_covers (c : Array Nat) :
    ∀ d len, len + d ≤ maxBits →
      firstCode (c[·]!) (len + d) + c[len + d]! ≤ (firstCode (c[·]!) len + reachOf c len) * 2 ^ d := by
  intro d
  induction d with
  | zero =>
    intro len hl
    rw [reachOf]
    simp only [Nat.add_zero, show len ≤ maxBits by omega, ↓reduceIte, Nat.pow_zero, Nat.mul_one]
    omega
  | succ d ih =>
    intro len hl
    have hn := ih (len + 1) (by omega)
    rw [show len + 1 + d = len + (d + 1) by omega] at hn
    have hr : reachOf c len = c[len]! + (reachOf c (len + 1) + 1) / 2 := by
      rw [reachOf]; simp only [show len ≤ maxBits by omega, ↓reduceIte]
    have hstep : firstCode (c[·]!) (len + 1) + reachOf c (len + 1) ≤ (firstCode (c[·]!) len + reachOf c len) * 2 := by
      simp only [firstCode]; omega
    rw [Nat.pow_succ, Nat.mul_comm (2 ^ d) 2, ← Nat.mul_assoc]
    exact Nat.le_trans hn (Nat.mul_le_mul_right _ hstep)

/-- Started at length `len`, `go` reads up to the first length the bits hit. -/
theorem go_finds (h : Huffman) (input out : ByteArray) (pos0 L : Nat)
    (hL : L ≤ maxBits) (hbits : (pos0 + L - 1) / 8 < input.size) (hhit : Hits h input pos0 L)
    (hreach : ∀ l, l ≤ maxBits → h.reach[l]! = reachOf h.count l) :
    ∀ len, 1 ≤ len → len ≤ L → (∀ l, len ≤ l → l < L → ¬ Hits h input pos0 l) →
    Huffman.decode.go h len (readMsb input pos0 (len - 1) * 2) (firstCode (h.count[·]!) len)
        (indexOf (h.count[·]!) len) ⟨input, w⟩ ⟨pos0 + len - 1, out⟩
      = .ok (symbolAt h input pos0 L) ⟨pos0 + L, out⟩ := by
  intro len h1 hle hmiss
  induction hk : L - len generalizing len with
  | zero =>
    obtain rfl : len = L := by omega
    rw [go_step h _ _ _ _ input _ hL hbits]
    obtain ⟨l, rfl⟩ : ∃ l, len = l + 1 := ⟨len - 1, by omega⟩
    simp only [Nat.add_sub_cancel, show pos0 + (l + 1) - 1 = pos0 + l by omega, readMsb_succ]
    simp [hhit.1, hhit.2, symbolAt]
    omega
  | succ k ih =>
    have hb : (pos0 + len - 1) / 8 < input.size :=
      Nat.lt_of_le_of_lt (Nat.div_le_div_right (by omega)) hbits
    rw [go_step h _ _ _ _ input _ (by omega) hb]
    obtain ⟨l, rfl⟩ : ∃ l, len = l + 1 := ⟨len - 1, by omega⟩
    simp only [Nat.add_sub_cancel, show pos0 + (l + 1) - 1 = pos0 + l by omega, readMsb_succ]
    have miss := hmiss (l + 1) (by omega) (by omega)
    unfold Hits at miss
    have live : ¬ firstCode (h.count[·]!) (l + 1) + h.reach[l + 1]! ≤ readMsb input pos0 (l + 1) := by
      have cov := reach_covers h.count (L - (l + 1)) (l + 1) (by omega)
      rw [← hreach (l + 1) (by omega)] at cov
      have pre := readMsb_prefix input pos0 (l + 1) (L - (l + 1))
      rw [show l + 1 + (L - (l + 1)) = L by omega] at cov pre
      have hlt := Nat.lt_of_lt_of_le hhit.2 cov
      rw [← pre]
      exact Nat.not_le.mpr ((Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _)).mpr hlt)
    simp only [Bool.and_eq_true, decide_eq_true_eq, miss, live, ↓reduceIte]
    have := ih (l + 2) (by omega) (by omega) (fun l' a b => hmiss l' (by omega) b) (by omega)
    simpa [firstCode, indexOf, Nat.add_assoc] using this

/-- What `go` returns, it returned at the first length the bits hit, a length
whose last bit the input holds. -/
theorem go_ok (h : Huffman) (input out : ByteArray) (pos0 x : Nat) (st : State) :
    ∀ len, 1 ≤ len →
    Huffman.decode.go h len (readMsb input pos0 (len - 1) * 2) (firstCode (h.count[·]!) len)
        (indexOf (h.count[·]!) len) ⟨input, w⟩ ⟨pos0 + len - 1, out⟩ = .ok x st →
    ∃ L, len ≤ L ∧ L ≤ maxBits ∧ Hits h input pos0 L ∧ x = symbolAt h input pos0 L ∧
      st = ⟨pos0 + L, out⟩ ∧ (pos0 + L - 1) / 8 < input.size := by
  intro len h1 hok
  induction hk : maxBits + 1 - len generalizing len with
  | zero =>
    rw [Huffman.decode.go] at hok
    simp [show ¬ len ≤ maxBits by omega] at hok
  | succ k ih =>
    obtain ⟨l, rfl⟩ : ∃ l, len = l + 1 := ⟨len - 1, by omega⟩
    have hlen : l + 1 ≤ maxBits := by omega
    by_cases hb : (pos0 + (l + 1) - 1) / 8 < input.size
    · rw [go_step h _ _ _ _ input _ hlen hb] at hok
      simp only [Nat.add_sub_cancel, show pos0 + (l + 1) - 1 = pos0 + l by omega, readMsb_succ] at hok
      split at hok
      · next hit =>
        simp only [EStateM.Result.ok.injEq] at hok
        simp only [Bool.and_eq_true, decide_eq_true_eq] at hit
        exact ⟨l + 1, Nat.le_refl _, hlen, hit, hok.1.symm, by rw [← hok.2, Nat.add_assoc], hb⟩
      split at hok
      · cases hok
      · obtain ⟨L, h2, rest⟩ :=
          ih (l + 2) (by omega) (by simpa [firstCode, indexOf, Nat.add_assoc] using hok) (by omega)
        exact ⟨L, by omega, rest⟩
    · rw [go_trunc h _ _ _ _ input _ hlen hb] at hok
      cases hok

/-! ## The tables `Huffman.ofLengths` builds -/

theorem count_ofLengths (lengths : Array Nat) (l : Nat) (hl : l ≤ maxBits) :
    (Huffman.ofLengths lengths).count[l]! = blCount lengths l := by
  have : l < maxBits + 1 := by omega
  simp [Huffman.ofLengths, blCount, getElem!_pos, this]

theorem reach_ofLengths (lengths : Array Nat) (l : Nat) (hl : l ≤ maxBits) :
    (Huffman.ofLengths lengths).reach[l]! = reachOf (Huffman.ofLengths lengths).count l := by
  have : l < maxBits + 1 := by omega
  simp [Huffman.ofLengths, getElem!_pos, this]

theorem firstCode_congr (c c' : Nat → Nat) (L : Nat) (h : ∀ l, l < L → c l = c' l) :
    firstCode c L = firstCode c' L := by
  induction L with
  | zero => rfl
  | succ L ih => simp [firstCode, ih (fun l hl => h l (by omega)), h L (by omega)]

theorem indexOf_congr (c c' : Nat → Nat) (L : Nat) (h : ∀ l, l < L → c l = c' l) :
    indexOf c L = indexOf c' L := by
  induction L with
  | zero => rfl
  | succ L ih => simp [indexOf, ih (fun l hl => h l (by omega)), h L (by omega)]

/-- Every code of length `l` is smaller, shifted to a longer length, than the
first code of that length: no code is a prefix of a longer one. -/
theorem firstCode_grows (c : Nat → Nat) (l : Nat) :
    ∀ d, (firstCode c l + c l) * 2 ^ (d + 1) ≤ firstCode c (l + d + 1) := by
  intro d
  induction d with
  | zero => simp [firstCode]
  | succ d ih =>
    show (firstCode c l + c l) * 2 ^ (d + 2) ≤ (firstCode c (l + d + 1) + c (l + d + 1)) * 2
    rw [Nat.pow_succ, ← Nat.mul_assoc]
    exact Nat.mul_le_mul_right 2 (Nat.le_trans ih (Nat.le_add_right _ _))

theorem indexOf_eq (lengths : Array Nat) :
    ∀ m, indexOf (blCount lengths) (m + 1) =
      ((List.range m).flatMap (fun l => withLength lengths (l + 1))).length := by
  intro m
  induction m with
  | zero => simp [indexOf, blCount]
  | succ m ih =>
    rw [indexOf, ih, List.range_succ, List.flatMap_append, List.length_append]
    simp [blCount]

/-- `symbol` lists the symbols of each length after those of every shorter one. -/
theorem symbol_ofLengths (lengths : Array Nat) (L j : Nat) (hL1 : 1 ≤ L) (hL : L ≤ maxBits)
    (hj : j < (withLength lengths L).length) :
    (Huffman.ofLengths lengths).symbol[indexOf (blCount lengths) L + j]! = (withLength lengths L)[j] := by
  obtain ⟨m, rfl⟩ : ∃ m, L = m + 1 := ⟨L - 1, by omega⟩
  rw [indexOf_eq lengths m]
  obtain ⟨r, hr⟩ : ∃ r, maxBits = m + 1 + r := ⟨maxBits - m - 1, by omega⟩
  show ((List.range maxBits).flatMap (fun l => withLength lengths (l + 1))).toArray[_]! = _
  simp only [hr, List.range_add, List.range_succ, List.flatMap_append, List.flatMap_cons, List.flatMap_nil,
    List.append_nil, List.append_assoc]
  rw [getElem!_pos _ _ (by simp; omega), List.getElem_toArray, List.getElem_append_right (by simp),
    List.getElem_append_left (by simp; omega)]
  simp

/-- A symbol's place among the symbols of its length is how many smaller ones
share it, the offset step 3 adds to `nextCode`. -/
theorem withLength_rank (lengths : Array Nat) (s L : Nat) (hs : s < lengths.size) (hL : lengths[s]! = L) :
    ∃ h, (withLength lengths L)[((List.range s).filter (lengths[·]! == L)).length]'h = s := by
  subst hL
  obtain ⟨r, hr⟩ : ∃ r, lengths.size = s + 1 + r := ⟨lengths.size - s - 1, by omega⟩
  unfold withLength
  simp only [hr, List.range_add, List.range_succ, List.filter_append, List.append_assoc]
  refine ⟨by simp, ?_⟩
  rw [List.getElem_append_right (by simp)]
  simp

/-! ## The check that the lengths form a code -/

/-- The codes of length `k` left unused once the lengths up to `k` take theirs:
negative when they ask for more codes than there are. -/
def lft (c : Nat → Nat) : Nat → Int
  | 0 => 1
  | k + 1 => 2 * lft c k - c (k + 1)

theorem lft_le (c : Nat → Nat) : ∀ k, lft c k ≤ 2 ^ k
  | 0 => by simp [lft]
  | k + 1 => by
    have := lft_le c k
    simp only [lft]; push_cast [Nat.pow_succ]; omega

/-- Once negative, what is left stays negative. -/
theorem lft_neg (c : Nat → Nat) (j : Nat) (h : lft c j < 0) : ∀ d, lft c (j + d) < 0
  | 0 => h
  | d + 1 => by
    have := lft_neg c j h d
    rw [show j + (d + 1) = j + d + 1 by omega, lft]; omega

/-- `lft` in closed form: what is left of the `2^k` bit strings of length `k`
once the codes up to `k` bits take theirs. `S k` counts those they take, so it
starts at 0 and doubles at each length, plus that length's codes. -/
theorem lft_eq_sub (c S : Nat → Nat) (h0 : S 0 = 0) (hs : ∀ k, S (k + 1) = 2 * S k + c (k + 1)) :
    ∀ k, lft c k = 2 ^ k - (S k : Int)
  | 0 => by simp [lft, h0]
  | k + 1 => by
    rw [lft, lft_eq_sub c S h0 hs k, hs k]
    push_cast [Int.pow_succ]
    omega

/-- `Huffman.left`'s loop, after `k` lengths. -/
theorem left_foldl (h : Huffman) (c : Nat → Nat) (hc : ∀ L, 1 ≤ L → L ≤ maxBits → h.count[L]! = c L) :
    ∀ k, k ≤ maxBits →
      (List.range k).foldl (init := (1 : Int)) (fun (left : Int) l => left * 2 - (h.count[l + 1]! : Int)) =
        lft c k
  | 0, _ => rfl
  | k + 1, hk => by
    rw [List.range_succ, List.foldl_append, left_foldl h c hc k (by omega), List.foldl_cons, List.foldl_nil,
      hc (k + 1) (by omega) hk, lft]
    omega

/-- What is left after length `k` is the slots past the last code of that
length. -/
theorem lft_blCount (lengths : Array Nat) (c : Nat → Nat) (hc : ∀ k, 1 ≤ k → blCount lengths k = c k) :
    ∀ k, lft c k = 2 ^ k - ((firstCode (blCount lengths) k + blCount lengths k : Nat) : Int)
  | 0 => by simp [lft, firstCode, blCount]
  | k + 1 => by
    rw [lft, lft_blCount lengths c hc k, ← hc (k + 1) (by omega), firstCode, Int.pow_succ]
    push_cast
    omega

/-! ## Decoding reads the canonical codes -/

/-- The input starts with the code of `s`, and `Huffman.decode` reads it. -/
theorem decode_canonical (lengths : Array Nat) (s : Nat) (hs : s < lengths.size)
    (hL1 : 1 ≤ lengths[s]!) (hL : lengths[s]! ≤ maxBits)
    (input : ByteArray) (pos : Nat) (out : ByteArray)
    (hbits : (pos + lengths[s]! - 1) / 8 < input.size)
    (hread : readMsb input pos lengths[s]! = code lengths s) :
    (Huffman.ofLengths lengths).decode ⟨input, w⟩ ⟨pos, out⟩ = .ok s ⟨pos + lengths[s]!, out⟩ := by
  generalize hLdef : lengths[s]! = L at *
  let h := Huffman.ofLengths lengths
  have hc : ∀ l, l ≤ maxBits → h.count[l]! = blCount lengths l := count_ofLengths lengths
  have hfirst : ∀ l, l ≤ L → firstCode (h.count[·]!) l = nextCode lengths l :=
    fun l hl => firstCode_congr _ _ l (fun l' hl' => hc l' (by omega))
  have hindex : indexOf (h.count[·]!) L = indexOf (blCount lengths) L :=
    indexOf_congr _ _ L (fun l' hl' => hc l' (by omega))
  obtain ⟨hrank, hsym⟩ := withLength_rank lengths s L hs hLdef
  have hcode : code lengths s = nextCode lengths L + ((List.range s).filter (lengths[·]! == L)).length := by
    simp [code, hLdef]
  have hcountL : h.count[L]! = (withLength lengths L).length := by
    rw [hc L hL]; simp [blCount]; omega
  have h0 : h.count[0]! = 0 := by rw [hc 0 (by omega)]; rfl
  have hgo := go_finds (w := w) h input out pos L hL hbits
    (by
      unfold Hits
      rw [hfirst L (by omega), hread, hcode, hcountL]
      exact ⟨Nat.le_add_right _ _, Nat.add_lt_add_left hrank _⟩)
    (reach_ofLengths lengths) 1 (by omega) hL1
    (by
      intro l hl1 hl ⟨lo, hi⟩
      have pre := readMsb_prefix input pos l (L - l)
      rw [show l + (L - l) = L by omega] at pre
      have grow := firstCode_grows (h.count[·]!) l (L - l - 1)
      rw [show l + (L - l - 1) + 1 = L by omega, show L - l - 1 + 1 = L - l by omega] at grow
      have big : firstCode (h.count[·]!) L ≤ readMsb input pos L := by
        rw [hfirst L (by omega), hread, hcode]; exact Nat.le_add_right _ _
      have : firstCode (h.count[·]!) l + h.count[l]! ≤ readMsb input pos L / 2 ^ (L - l) :=
        (Nat.le_div_iff_mul_le (Nat.two_pow_pos _)).mpr (Nat.le_trans grow big)
      omega)
  show Huffman.decode.go h 1 0 0 0 ⟨input, w⟩ ⟨pos, out⟩ = _
  simp only [readMsb, Nat.sub_self, Nat.zero_mul, firstCode, indexOf, h0, Nat.add_zero, Nat.zero_mul,
    Nat.add_sub_cancel] at hgo
  rw [hgo, symbolAt, hindex, hfirst L (Nat.le_refl _), hread, hcode, Nat.add_sub_cancel_left,
    symbol_ofLengths lengths L _ hL1 hL hrank]
  rw [hsym]

/-- A symbol `Huffman.decode` returns has a code, the input started with it and
holds its last bit, and decoding consumed exactly its bits. -/
theorem decode_sound (lengths : Array Nat) (input : ByteArray) (pos : Nat) (out : ByteArray)
    (x : Nat) (st : State)
    (hok : (Huffman.ofLengths lengths).decode ⟨input, w⟩ ⟨pos, out⟩ = .ok x st) :
    x < lengths.size ∧ 1 ≤ lengths[x]! ∧ lengths[x]! ≤ maxBits ∧
      st = ⟨pos + lengths[x]!, out⟩ ∧ readMsb input pos lengths[x]! = code lengths x ∧
      (pos + lengths[x]! - 1) / 8 < input.size := by
  let h := Huffman.ofLengths lengths
  have hc : ∀ l, l ≤ maxBits → h.count[l]! = blCount lengths l := count_ofLengths lengths
  have h0 : h.count[0]! = 0 := by rw [hc 0 (by decide)]; rfl
  have hgo : Huffman.decode.go h 1 0 0 0 ⟨input, w⟩ ⟨pos, out⟩ = .ok x st := hok
  obtain ⟨L, hL1, hL, ⟨lo, hi⟩, hx, hst, hin⟩ := go_ok h input out pos x st 1 (Nat.le_refl _)
    (by simpa [readMsb, firstCode, indexOf, h0] using hgo)
  have hfirst : firstCode (h.count[·]!) L = nextCode lengths L :=
    firstCode_congr _ _ L (fun l' hl' => hc l' (by omega))
  have hindex : indexOf (h.count[·]!) L = indexOf (blCount lengths) L :=
    indexOf_congr _ _ L (fun l' hl' => hc l' (by omega))
  have hcountL : h.count[L]! = (withLength lengths L).length := by
    rw [hc L hL]; simp [blCount]; omega
  unfold symbolAt at hx
  generalize hj : readMsb input pos L - firstCode (h.count[·]!) L = j at hx
  have hjlt : j < (withLength lengths L).length := by omega
  rw [hindex, symbol_ofLengths lengths L j hL1 hL hjlt] at hx
  have mem : x ∈ withLength lengths L := hx ▸ List.getElem_mem hjlt
  simp only [withLength, List.mem_filter, List.mem_range, beq_iff_eq] at mem
  obtain ⟨hxs, hxL⟩ := mem
  obtain ⟨hrank, hsym⟩ := withLength_rank lengths x L hxs hxL
  have hrj : ((List.range x).filter (lengths[·]! == L)).length = j :=
    (List.Nodup.getElem_inj (List.nodup_range.filter _)).mp (hsym.trans hx)
  refine ⟨hxs, hxL ▸ hL1, hxL ▸ hL, hxL ▸ hst, ?_, hxL ▸ hin⟩
  simp only [code, hxL, hrj, nextCode]
  have : firstCode (blCount lengths) L = firstCode (h.count[·]!) L := hfirst.symm
  omega

/-! ## Where decoding fails

A code that leaves no bit string unused fails only where the input ends. One
that leaves some unused fails on the last bit of an unused string, whatever
follows it. -/

theorem lft_congr (c c' : Nat → Nat) : ∀ K, (∀ k, 1 ≤ k → k ≤ K → c k = c' k) → lft c K = lft c' K
  | 0, _ => rfl
  | K + 1, h => by
    simp only [lft, lft_congr c c' K (fun k a b => h k a (by omega)), h (K + 1) (by omega) (Nat.le_refl _)]

/-- What is left after length `k`, in closed form for counts with none of
length 0. -/
theorem lft_first (c : Array Nat) (h0 : c[0]! = 0) :
    ∀ k, lft (c[·]!) k = 2 ^ k - ((firstCode (c[·]!) k + c[k]! : Nat) : Int) :=
  lft_eq_sub (c[·]!) (fun k => firstCode (c[·]!) k + c[k]!) (by simp [firstCode, h0])
    (fun k => by simp only [firstCode]; omega)

/-- With no bit string left unused, the strings of `len` bits that start a code
run from the first code of length `len` to the last string. -/
theorem reach_full (c : Array Nat) (h0 : c[0]! = 0) (hz : lft (c[·]!) maxBits = 0) :
    ∀ d, d ≤ maxBits → firstCode (c[·]!) (maxBits - d) + reachOf c (maxBits - d) = 2 ^ (maxBits - d) := by
  have hl := lft_first c h0
  intro d
  induction d with
  | zero =>
    intro _
    have h15 := hl maxBits
    rw [hz] at h15
    have hp : ((2 ^ maxBits : Nat) : Int) = 2 ^ maxBits := by norm_cast
    rw [Nat.sub_zero, reachOf, reachOf]
    simp only [Nat.le_refl, ↓reduceIte, show ¬ maxBits + 1 ≤ maxBits by omega]
    omega
  | succ d ih =>
    intro hd
    have h := ih (by omega)
    obtain ⟨l, hl'⟩ : ∃ l, maxBits - d = l + 1 := ⟨maxBits - d - 1, by omega⟩
    rw [show maxBits - (d + 1) = l by omega]
    rw [hl'] at h
    rw [reachOf]
    simp only [show l ≤ maxBits by omega, ↓reduceIte]
    simp only [firstCode, Nat.pow_succ] at h
    omega

/-- `reachOf` past the longest code is 0. -/
theorem reach_zero (c : Array Nat) :
    ∀ l, (∀ l', l ≤ l' → l' ≤ maxBits → c[l']! = 0) → reachOf c l = 0 := by
  intro l
  induction hk : maxBits + 1 - l generalizing l with
  | zero =>
    intro _
    rw [reachOf]; simp only [show ¬ l ≤ maxBits by omega, ↓reduceIte]
  | succ k ih =>
    intro hz
    rw [reachOf]
    simp only [show l ≤ maxBits by omega, ↓reduceIte, hz l (Nat.le_refl _) (by omega),
      ih (l + 1) (by omega) (fun l' a b => hz l' (by omega) b)]

/-- `go` over a code that leaves no bit string unused, from a string at or past
the first code of its length: it fails only where the input ends. -/
theorem go_complete (h : Huffman) (input : ByteArray) (h0 : h.count[0]! = 0)
    (hz : lft (h.count[·]!) maxBits = 0) (hreach : ∀ l, l ≤ maxBits → h.reach[l]! = reachOf h.count l) :
    ∀ len code index s e st, 1 ≤ len → len ≤ maxBits + 1 → firstCode (h.count[·]!) len ≤ code →
      code + 1 < 2 ^ len →
      Huffman.decode.go h len code (firstCode (h.count[·]!) len) index ⟨input, w⟩ s = .error e st →
      e = .truncated := by
  intro len
  induction hk : maxBits + 1 - len generalizing len with
  | zero =>
    intro code index s e st _ hl hf hc _
    obtain rfl : len = maxBits + 1 := by omega
    have h15 := lft_first h.count h0 maxBits
    rw [hz] at h15
    have hp : ((2 ^ maxBits : Nat) : Int) = 2 ^ maxBits := by norm_cast
    simp only [firstCode, Nat.pow_succ] at hf hc
    omega
  | succ k ih =>
    intro code index s e st h1 hl hf hc herr
    have hlen : len ≤ maxBits := by omega
    by_cases hb : s.pos / 8 < input.size
    · rw [go_step h _ _ _ _ input _ hlen hb] at herr
      have hbit : bitAt input s.pos < 2 := Nat.mod_lt _ (by decide)
      have full := reach_full h.count h0 hz (maxBits - len) (by omega)
      rw [show maxBits - (maxBits - len) = len by omega, ← hreach len hlen] at full
      dsimp only at herr
      split at herr
      · cases herr
      · next miss =>
        simp only [Bool.and_eq_true, decide_eq_true_eq, not_and, Nat.not_lt] at miss
        simp only [show ¬ firstCode (h.count[·]!) len + h.reach[len]! ≤ code + bitAt input s.pos by omega,
          ↓reduceIte] at herr
        exact ih (len + 1) (by omega) ((code + bitAt input s.pos) * 2) (index + h.count[len]!) _ _ _
          (by omega) (by omega) (by simp only [firstCode]; have := miss (by omega); omega)
          (by rw [Nat.pow_succ]; omega) (by simpa [firstCode] using herr)
    · rw [go_trunc h _ _ _ _ input _ hlen hb] at herr
      cases herr
      rfl

/-- `Huffman.decode` over a code that leaves no bit string unused fails only
where the input ends. -/
theorem decode_fails (lengths : Array Nat) (hz : lft (blCount lengths) maxBits = 0) (input : ByteArray)
    (s : State) (e : Error) (st : State)
    (herr : (Huffman.ofLengths lengths).decode ⟨input, w⟩ s = .error e st) : e = .truncated := by
  let h := Huffman.ofLengths lengths
  have hc : ∀ l, l ≤ maxBits → h.count[l]! = blCount lengths l := count_ofLengths lengths
  have h0 : h.count[0]! = 0 := by rw [hc 0 (by decide)]; rfl
  have hz' : lft (h.count[·]!) maxBits = 0 := by
    rw [← hz]; exact lft_congr _ _ maxBits (fun k _ hk => hc k hk)
  have hgo : Huffman.decode.go h 1 0 0 0 ⟨input, w⟩ s = .error e st := herr
  exact go_complete h input h0 hz' (reach_ofLengths lengths) 1 0 0 s e st (Nat.le_refl _) (by decide)
    (by simp [firstCode, h0]) (by decide) (by simpa [firstCode, h0] using hgo)

/-- `Huffman.decode` over a code with no codes longer than one bit, on a first
bit at or past its one-bit codes: that bit is an unused code, and decoding
fails on it. -/
theorem decode_dead (lengths : Array Nat) (hz : ∀ l, 2 ≤ l → l ≤ maxBits → blCount lengths l = 0)
    (input : ByteArray) (pos : Nat) (out : ByteArray) (hb : blCount lengths 1 ≤ bitAt input pos)
    (hin : pos / 8 < input.size) :
    (Huffman.ofLengths lengths).decode ⟨input, w⟩ ⟨pos, out⟩ = .error .invalidCode ⟨pos + 1, out⟩ := by
  let h := Huffman.ofLengths lengths
  have hc : ∀ l, l ≤ maxBits → h.count[l]! = blCount lengths l := count_ofLengths lengths
  have hr1 : h.reach[1]! = blCount lengths 1 := by
    rw [reach_ofLengths lengths 1 (by decide), reachOf, reach_zero h.count 2 (fun l a b => by rw [hc l b]; exact hz l a b)]
    simp only [show 1 ≤ maxBits by decide, ↓reduceIte, count_ofLengths lengths 1 (by decide), Nat.zero_add,
      Nat.reduceDiv, Nat.add_zero]
  show Huffman.decode.go h 1 0 0 0 ⟨input, w⟩ ⟨pos, out⟩ = _
  rw [go_step h _ _ _ _ input _ (by decide) hin]
  simp only [Nat.zero_add, Nat.zero_le, decide_true, Bool.true_and, hc 1 (by decide), hr1, hb,
    decide_eq_true_eq, Nat.not_lt.mpr hb, ↓reduceIte]

/-! ## The RFC's own examples

Each restates a table of the RFC, so a transcription the RFC disagrees with
fails to build. -/

/-- Section 3.2.2's example: the lengths (3, 3, 3, 3, 3, 2, 4, 4) of ABCDEFGH
give `next_code` 0, 0, 2, 14 for lengths 1 to 4, and the codes 010, 011, 100,
101, 110, 00, 1110, 1111. -/
theorem rfc_example :
    (List.range 4).map (fun n => nextCode #[3, 3, 3, 3, 3, 2, 4, 4] (n + 1)) = [0, 0, 2, 14] ∧
    (List.range 8).map (code #[3, 3, 3, 3, 3, 2, 4, 4]) =
      [0b010, 0b011, 0b100, 0b101, 0b110, 0b00, 0b1110, 0b1111] := by decide

/-- Section 3.2.6's Codes column: 0 to 143 take 00110000 through 10111111, 144
to 255 take 110010000 through 111111111, 256 to 279 take 0000000 through
0010111, and 280 to 287 take 11000000 through 11000111. -/
theorem fixed_lit_codes : (List.range 288).all (fun v => code fixedLitLengths.toArray v ==
    if v < 144 then 0b00110000 + v else if v < 256 then 0b110010000 + (v - 144)
    else if v < 280 then v - 256 else 0b11000000 + (v - 280)) := by decide +kernel

/-- "Distance codes 0-31 are represented by (fixed-length) 5-bit codes": code
`d` is `d` in five bits. -/
theorem fixed_dist_codes : fixedDistLengths.length = 32 ∧
    (List.range 32).all (fun d => fixedDistLengths.toArray[d]! == 5 && code fixedDistLengths.toArray d == d) := by
  decide +kernel

end Zlib.Canonical
