import Lean

/-- The rewrites `wado_step` runs a translation with: each turns one operation
on values in range into its result, or composes two steps. A simp attribute
must be declared a module before its first use, hence this file of its own. -/
register_simp_attr wado_step

/-- The definitions of the functions holding a default argument, which
`wado lean` tags. A holder's name records the line and column of its default,
so a proof unfolds holders through this set rather than by name. -/
register_simp_attr wado_default
