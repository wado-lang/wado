/-! What `check-axioms` must flag, for its own test: an axiom reached through a
cycle of mutual inductive types, whose walk meets each type again before it
ends. Not part of any library. -/

axiom red_ax : Nat

noncomputable def big : Nat := red_ax

mutual
  inductive Tree where
    | node : Fin (big + 1) → Forest → Tree
  inductive Forest where
    | nil : Forest
    | cons : Tree → Forest → Forest
end

theorem clean : 1 = 1 := rfl
