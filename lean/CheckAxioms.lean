import Lean

/-!
Fails when a declaration of the modules named on the command line depends on
an axiom beyond Lean's standard three, as `sorry`, `native_decide` and
`bv_decide` each make one. `mise run translate` runs it over every module its
libraries build, so a theorem needs no guard of its own to be checked.

The files under `Translated/` share one namespace, so no environment holds
them all. A run imports one module at a time and checks every named module
that environment holds. Each environment lives in a child process of its own,
which frees it on exit: a run imports dozens, and freeing one in place is
undefined while anything it holds is still referenced.
-/

open Lean

def permitted : NameSet := .ofList [``propext, ``Classical.choice, ``Quot.sound]

abbrev CheckM := StateRefT (NameMap NameSet) IO

/--
The axioms `c` depends on in `env`, transitively. Lean's `collectAxioms` walks
afresh for each declaration, which over every declaration here took minutes;
this caches across them.
-/
partial def axiomsOf (env : Environment) (c : Name) : CheckM NameSet := do
  if let some found := (← get).find? c then
    return found
  -- A constant reached again through itself, as a constructor reaches its
  -- type, adds nothing beyond what its first visit collects.
  modify (·.insert c {})
  let union (acc : NameSet) (cs : Array Name) : CheckM NameSet :=
    cs.foldlM (init := acc) fun acc d => return acc.append (← axiomsOf env d)
  let fromExprs (es : List Expr) : CheckM NameSet :=
    es.foldlM (init := {}) fun acc e => union acc e.getUsedConstants
  let found ← match env.find? c with
    | some (.axiomInfo v) => (·.insert c) <$> fromExprs [v.type]
    | some (.defnInfo v) => fromExprs [v.type, v.value]
    | some (.thmInfo v) => fromExprs [v.type, v.value]
    | some (.opaqueInfo v) => fromExprs [v.type, v.value]
    | some (.quotInfo _) => pure {}
    | some (.ctorInfo v) => fromExprs [v.type]
    | some (.recInfo v) => fromExprs [v.type]
    | some (.inductInfo v) => do union (← fromExprs [v.type]) v.ctors.toArray
    | none => throw <| IO.userError s!"{c} is not in the environment"
  modify (·.insert c found)
  return found

/-- One line per declaration of `module` in `env` that depends on an axiom not permitted. -/
def violations (env : Environment) (module : Name) : CheckM (Array String) := do
  let some idx := env.getModuleIdx? module
    | throw <| IO.userError s!"{module} is not in the environment that imports it"
  let mut found := #[]
  for c in env.header.moduleData[idx]!.constNames do
    let extra := (← axiomsOf env c).toArray.filter (!permitted.contains ·)
    unless extra.isEmpty do
      found := found.push s!"{module}: {c} depends on {extra.qsort Name.lt}"
  return found

/--
The child's part: imports `root`, and of `modules` checks those its environment
holds. Prints `checked <module>` for each, then the violations.
-/
def checkWithin (root : Name) (modules : List Name) : IO Unit := do
  let env ← importModules #[{ module := root }] {}
  let held := modules.filter (env.getModuleIdx? · |>.isSome)
  for module in held do
    IO.println s!"checked {module}"
  for line in ← (held.toArray.flatMapM (violations env)).run' {} do
    IO.println line

def main : List String → IO UInt32
  | "--within" :: root :: modules => do
    initSearchPath (← findSysroot)
    checkWithin root.toName (modules.map String.toName)
    return 0
  | modules => do
    let self ← IO.appPath
    let mut unchecked := modules
    let mut found := #[]
    -- The last of a library's modules tend to import the rest, so starting
    -- from them imports the fewest environments.
    for root in modules.reverse do
      unless unchecked.contains root do
        continue
      let child ← IO.Process.output
        { cmd := self.toString, args := #["--within", root] ++ unchecked.toArray }
      unless child.exitCode == 0 do
        throw <| IO.userError s!"checking within {root} failed:\n{child.stderr}"
      for line in child.stdout.splitOn "\n" do
        if let some module := line.dropPrefix? "checked " then
          unchecked := unchecked.erase module.toString
        else unless line.isEmpty do
          found := found.push line
    for line in found do
      IO.eprintln line
    unless found.isEmpty do
      return 1
    IO.println s!"{modules.length} modules use only {permitted.toList}"
    return 0
