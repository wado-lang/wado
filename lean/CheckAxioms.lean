import Lean

/-!
Fails when a declaration depends on an axiom beyond Lean's standard three, as
`sorry`, `native_decide` and `bv_decide` each make one. It checks every module
outside the toolchain that the modules named on the command line import, those
included. `mise run translate` names every module its libraries build, so a
theorem needs no guard of its own to be checked.

The files under `Translated/` share one namespace, so no environment holds
them all. A run imports one named module at a time and checks the modules that
environment holds which no earlier one did. Each environment lives in a child
process of its own, which frees it on exit: a run imports dozens, and freeing
one in place is undefined while anything it holds is still referenced.
-/

open Lean

def permitted : NameSet := .ofList [``propext, ``Classical.choice, ``Quot.sound]

/--
A walk over the constants, as Tarjan's algorithm for strongly connected
components walks a graph. A constant can reach itself, as an inductive type
reaches its constructors and they reach it, and every constant of such a
component depends on the same axioms. So a set is final, and cached, only once
the walk leaves the component's first constant. Lean's `#print axioms` caches
the set it has when it meets a constant again, so it says `Forest.nil` of
`checks/axioms/` depends on no axiom.
-/
structure Walk where
  /-- The axioms of every constant whose component the walk has left. -/
  done : NameMap NameSet := {}
  /-- The order in which the walk reached each constant it has not left yet. -/
  order : NameMap Nat := {}
  /-- Those constants, in that order. -/
  pending : Array Name := #[]

abbrev CheckM := StateRefT Walk IO

/--
What the walk from `c` found: the axioms it reached, and the earliest of the
constants not yet left that it reached again, if any.
-/
partial def visit (env : Environment) (c : Name) : CheckM (NameSet × Option Nat) := do
  let s ← get
  if let some found := s.done.find? c then
    return (found, none)
  if let some reached := s.order.find? c then
    return ({}, some reached)
  let mine := s.pending.size
  set { s with order := s.order.insert c mine, pending := s.pending.push c }
  let step (acc : NameSet × Option Nat) (d : Name) : CheckM (NameSet × Option Nat) := do
    let (found, reached) ← visit env d
    return (acc.1.append found, match acc.2, reached with
      | some a, some b => some (min a b)
      | a, none => a
      | none, b => b)
  let fromExprs (es : List Expr) : CheckM (NameSet × Option Nat) :=
    es.foldlM (init := ({}, none)) fun acc e => e.getUsedConstants.foldlM step acc
  let (found, reached) ← match env.find? c with
    | some (.axiomInfo v) => (fun (f, r) => (f.insert c, r)) <$> fromExprs [v.type]
    | some (.defnInfo v) => fromExprs [v.type, v.value]
    | some (.thmInfo v) => fromExprs [v.type, v.value]
    | some (.opaqueInfo v) => fromExprs [v.type, v.value]
    | some (.quotInfo _) => pure ({}, none)
    | some (.ctorInfo v) => fromExprs [v.type]
    | some (.recInfo v) => fromExprs [v.type]
    | some (.inductInfo v) => do v.ctors.foldlM step (← fromExprs [v.type])
    | none => throw <| IO.userError s!"{c} is not in the environment"
  if let some r := reached then
    if r < mine then
      return (found, reached)
  -- `c` is its component's first constant: the rest follow it in `pending`.
  modify fun s =>
    let members := s.pending.extract mine
    { done := members.foldl (·.insert · found) s.done
      order := members.foldl (·.erase ·) s.order
      pending := s.pending.shrink mine }
  return (found, none)

/--
The axioms `c` depends on in `env`, transitively. Lean's `collectAxioms` walks
afresh for each declaration, which over every declaration here took minutes;
this caches across them.
-/
def axiomsOf (env : Environment) (c : Name) : CheckM NameSet :=
  Prod.fst <$> visit env c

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

/-- Whether `path` lies in `dir`. -/
def isWithin (dir path : System.FilePath) : Bool :=
  dir.components.isPrefixOf path.components

#guard isWithin "/opt/lean/lib/lean" "/opt/lean/lib/lean/Init.olean"
#guard !isWithin "/opt/lean/lib/lean" "/opt/lean/lib/lean-project/Bad.olean"
#guard !isWithin "/opt/lean/lib/lean" "/opt/lean/lib"

/--
The child's part: imports `root`, and checks every module its environment
holds that is not the toolchain's, nor among those `skipped`. Prints
`checked <module>` for each, then the violations.
-/
def checkWithin (root : Name) (skipped : List Name) : IO Unit := do
  let toolchain := (← findSysroot) / "lib" / "lean"
  let env ← importModules #[{ module := root }] {}
  let held ← env.header.moduleNames.filterM fun m => do
    return !skipped.contains m && !isWithin toolchain (← findOLean m)
  for module in held do
    IO.println s!"checked {module}"
  for line in ← (held.flatMapM (violations env)).run' {} do
    IO.println line

def main : List String → IO UInt32
  | "--within" :: root :: skipped => do
    initSearchPath (← findSysroot)
    checkWithin root.toName (skipped.map String.toName)
    return 0
  | [] => throw <| IO.userError "name the modules whose imports to check"
  | roots => do
    let self ← IO.appPath
    let mut checked : Array String := #[]
    let mut found := #[]
    -- The last of a library's modules tend to import the rest, so starting
    -- from them imports the fewest environments.
    for root in roots.reverse do
      if checked.contains root then
        continue
      let child ← IO.Process.output
        { cmd := self.toString, args := #["--within", root] ++ checked }
      unless child.exitCode == 0 do
        throw <| IO.userError s!"checking within {root} failed:\n{child.stderr}"
      for line in child.stdout.splitOn "\n" do
        if let some module := line.dropPrefix? "checked " then
          checked := checked.push module.toString
        else unless line.isEmpty do
          found := found.push line
    for line in found do
      IO.eprintln line
    unless found.isEmpty do
      return 1
    IO.println s!"{checked.size} modules use only {permitted.toList}"
    return 0
