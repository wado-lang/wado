import Lean

/-- The rewrites `wado_step` runs a translation with: each turns one operation
on values in range into its result, or composes two steps. A simp attribute
must be declared a module before its first use, hence this file of its own. -/
register_simp_attr wado_step

/-- The definitions of the functions holding a default argument, which
`wado lean` tags, so a proof unfolds every holder it reaches at once. -/
register_simp_attr wado_default
