import Lean

/-!
Prints the words Lean's parser reads as tokens, one per line: a name spelled
as one is not an identifier unless it is quoted in guillemets. `mise run
translate` writes them to `wado-compiler/src/lean_reserved_words.txt`, which
`wado lean` reads. `Lean` holds every token a translation's imports hold, and
more, which costs a quoted name and nothing else.
-/

open Lean Elab Command

#eval show CommandElabM Unit from do
  let words := (Parser.getTokenTable (← getEnv)).values.filter fun t =>
    !t.isEmpty && t.front.isAlpha && t.all fun c => c.isAlphanum || c == '_'
  for word in words.qsort (· < ·) do
    IO.println word
