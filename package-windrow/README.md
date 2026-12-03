# Windrow

Windrow finds code that repeats one shape. It reads each file with a Gale
grammar, and reports the nodes of the tree that are alike up to renamed names
and changed literals, to a similarity you set. Two nodes' similarity estimates
the Jaccard index of their sets of six-token runs: 1 for a copy, less as the
operators, calls and structure part. The estimate is the share of 64 MinHash
values the two sets agree on, so two sets that differ can still score 1.

It reads only the tree, never types or name resolution, so it runs fast and
works for any language Gale has a grammar for. It reads Rust, Wado and Dart.

A name a function or a closure binds, such as a variable, a parameter, a
generic parameter or a label, stands for any other, since a copy is free to
rename it. So does a type, since a copy for another type is what a generic
folds. Every other name is kept as written: a field, a method, a function
called. Which names are bound is read off where the grammar binds them, and
which are types off where it puts a type. A keyword the grammar admits as a
name is one there, such as Dart's `await` or Rust's `union`. Some names stand where a binding
does, so they read as a variable too: a Rust unit variant in a pattern, such as
`None`, the field `v` a Rust pattern renames in `P { v: w }`, the `x` a
Wado struct literal reads in `P { x }`, and the `x` a Dart declaration's
pattern binds in `final (x, y) = p;`, which Dart's grammar reads as a constant.
A constant a `case` names keeps its spelling, and so does a Rust macro's
metavariable, `$x`.

## Usage

```sh
wado run package-windrow/src/main.wado -- [--min-tokens N] [--similarity S] [--names] [--diff] [--cache DIR] <path>…
```

A path is a `.rs` or `.wado` file, or a directory searched for them. In a Git
work tree, a directory holds the files Git lists, tracked or not but never
ignored, and none in a submodule: the code that is the repository's own to
fold. Elsewhere it is walked, skipping a directory named `target` or `build`,
or one whose name starts with `.`. A file Git's attributes mark
`linguist-generated` is left out too, since a generator repeats its own shapes
by construction. So is one they mark `-windrow`, for code that repeats a shape
on purpose:

```gitattributes
# Each fixture states one case whole, so fixtures repeat their setup.
wado-compiler/tests/fixtures/** -windrow
```

`--min-tokens` is the smallest node compared, in tokens, at least 6; the
default is 40.
`--similarity` is the least similarity reported, in (0, 1]; the default is 0.8.
`--names` also counts two nodes alike by the names they call, types, methods
and paths, when both call at least eight and are somewhat alike in shape: one
logic written as a loop and as an iterator chain shares those, not its runs.
`--diff` reads a unified diff on standard input and reports only the groups
with a member on a line the diff adds, so a change is checked against the
whole tree for copies it wrote. The diff's paths are read from where Windrow
runs, so run it from the repository root. Its line numbers must be the working
tree's, which Windrow reads, so diff against the working tree:

```sh
git diff $(git merge-base origin/main HEAD) | wado run package-windrow/src/main.wado -- --diff .
```

Standard error names a source file the diff adds lines to that Windrow did not
read, and counts the lines added under a header with no `b/` path, as
`diff.noprefix` writes.

`--cache` keeps what each file adds to a scan under `DIR`, one file per source
content, so a later scan parses only the files whose content it has not seen.
An entry is keyed by the source's extension and content, under a directory
keyed by the options that change what is gathered and by the grammars, so
neither an edit, an option nor a grammar change reads a stale one. Scans
sharing a directory may run at once. Each scan then removes the entries it did
not use, written longest ago first, until the entries hold at most 256 MB
(`LIMIT` in `src/cache.wado`). A file it did not write is never removed.

Each group prints its largest member's size, the least similarity between two
of its members, and every member's lines, the groups that repeat the most
tokens first:

```text
747 tokens x 2, similarity 0.89
  wado-compiler/src/nir.rs:1582-1697
  wado-compiler/src/tir.rs:4295-4404
```

Standard error ends with how many files it read, how many megabytes they hold
and how many groups it found, then the seconds it spent reading and parsing,
comparing, and in all, and the megabytes it read per second.

Over this repository (`wado run -O2 package-windrow/src/main.wado -- [--cache build/windrow] .`,
32 MB in 1,634 files), relative to comparing:

| Scan                   | Reading | Comparing | Cache size |
| ---------------------- | ------- | --------- | ---------- |
| No cache               | 9×      | 1×        |            |
| Cache, first scan      | 11×     | 1×        | 37 MB      |
| Cache, nothing changed | 1×      | 1×        | 37 MB      |

Every two members of a group are alike, and of sizes within the similarity of
each other. A group is reported at the largest nodes that are, so a member's
inner nodes are not listed again. A node that repeats one small shape, such as
a long list of literals, is not compared: its few distinct runs make any two
such nodes look alike. Nor is test code, a Rust item under `#[test]` or
`#[cfg(test)]` or a Wado `test` block: a fixture repeats its shape on purpose.
A test module in a file of its own (`#[cfg(test)] mod tests;`) is compared,
since nothing reads which file a module declaration names.

## Recall

`tools/recall.wado` replays past commits on this repository and counts those
where a group joins a node the commit deleted to another node. Commits whose
subject names a deduplication are measured against feature commits, a baseline
for chance. A commit that deletes no hunk of three lines or more is not
counted. At 40 tokens and similarity 0.8:

| Files | Measure       | Deduplications | Feature commits |
| ----- | ------------- | -------------- | --------------- |
| Rust  | shape         | 39% of 289     | 14% of 194      |
| Rust  | shape + names | 45% of 289     | 24% of 194      |
| Wado  | shape         | 33% of 84      | 17% of 123      |
| Wado  | shape + names | 37% of 84      | 17% of 123      |

Names find a few more deduplications, and in Rust more chance matches as well,
so they are not on by default. A match on a feature commit is often a real copy
nobody folded yet, so the baseline overstates the noise.

The commit lists are selected from `e9bace24ce3` by their subjects:

```sh
R=e9bace24ce3
git log $R --no-merges --format='%h %s' -- '*.rs' | grep -E '^[0-9a-f]+ refactor' |
  grep -i -E 'dedup|duplicat|one implementation|share|reuse|unif|consolidat|twin|copies|one (walk|helper|resolver|query|path|loop|place|function|table|source)|single (helper|walk|source|place)|fold .* into|merge .* into|extract|hoist' > rs-dedup.txt
git log $R --no-merges --format='%h %s' -- '*.rs' | grep -E '^[0-9a-f]+ feat' |
  grep -v -i -E 'dedup|duplicat|share|reuse|unif|consolidat|one (walk|helper|place)|fold|merge|extract|hoist|refactor' |
  shuf -n 286 --random-source=<(yes 2) > rs-feat.txt
P=(-- '*.wado' ':!wado-compiler/tests/**' ':!**/generated/**')
git log $R --no-merges --format='%h %s' -E -i --grep='^refactor.*(dedup|duplicat|shar|unif|consolidat|hoist|one (helper|place|implementation))' "${P[@]}" |
  grep -v -F -f <(cut -d' ' -f1 rs-dedup.txt) > wado-dedup.txt
git log $R --no-merges --format='%h %s' -E -i --grep='^feat' "${P[@]}" | head -200 > wado-feat.txt
```

Each cell replays one list, with `--names` for the shape + names rows:

```sh
for N in '' --names; do
  for L in dedup feat; do
    wado run package-windrow/tools/recall.wado -- --commits rs-$L.txt --files '*.rs' $N
    wado run package-windrow/tools/recall.wado -- --commits wado-$L.txt --files '*.wado' $N
  done
done
```

Below 30 tokens a match is about as likely by chance as on a deduplication, hence
the default of 40.

## Other Detectors

`--tool jscpd` or `--tool similarity-rs`, with `--bin <path>`, replays the same
lists through that detector, run as a black box on a copy of the files.
`tools/external.wado` holds the options, set as near Windrow's as each detector
allows. The figures below were taken with jscpd 5.4.3 and similarity-rs 0.5.0,
on Rust at 40 tokens and similarity 0.8.

### Recall

similarity-rs replays a commit about 20 times slower than Windrow, so it ran
only the first 56 deduplications and 38 feature commits. The other two are
shown on that subset as well:

| Detector      | Deduplications | Feature commits | Lists  |
| ------------- | -------------- | --------------- | ------ |
| Windrow       | 39% of 289     | 14% of 194      | full   |
| jscpd         | 61% of 289     | 43% of 194      | full   |
| Windrow       | 23% of 56      | 13% of 38       | subset |
| jscpd         | 34% of 56      | 42% of 38       | subset |
| similarity-rs | 77% of 56      | 58% of 38       | subset |

jscpd scores nearly the same at 0.7 and 0.9: its token clones outnumber the
others, and `--similarity` filters only its syntax-tree clones. similarity-rs reports
whole functions, which overlap a deleted hunk more easily. Both match feature
commits nearly as often as deduplications.

### Precision

Twenty reports of each detector, drawn at random from one scan of the tracked,
non-generated Rust files of the `wado-*` crates (635 files, 20.6 MB) and read by
hand. A report is a copy worth folding into a helper, a repeated shape not
worth folding, or code that differs:

| Detector      | Reports | Worth folding | Not worth it | Differs |
| ------------- | ------- | ------------- | ------------ | ------- |
| Windrow       | 845     | 12            | 5            | 3       |
| jscpd         | 16,867  | 3             | 5            | 12      |
| similarity-rs | 24,216  | 0             | 6            | 14      |

jscpd's sample leaves out files under `tests/`, which it cannot skip. Most of
its reports are `use` lists and lists of `match` arms. similarity-rs
pairs short functions that share a skeleton, such as one `match` on a type,
and differ in what each arm does. Windrow's three are exhaustive `match` arm
lists, which the no-wildcard rule keeps from folding.

### Speed

On the same files, relative to jscpd on 4 threads:

| Detector      | Wall time |
| ------------- | --------- |
| jscpd         | 1×        |
| Windrow       | 30×       |
| similarity-rs | 190×      |

Windrow spends nine tenths of its time parsing with the Gale Rust parser.
