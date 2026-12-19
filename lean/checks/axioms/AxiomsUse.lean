import AxiomsBase

/-! Declarations that reach `red_ax` only through a type of `AxiomsBase`, a
`sorry` and a `native_decide`, for `check-axioms`'s own test. -/

def forestOnly (f : Forest) : Forest := f

theorem through_sorry : 1 = 2 := sorry

theorem through_native : 2 + 2 = 4 := by native_decide

theorem clean_use : 2 = 2 := rfl
