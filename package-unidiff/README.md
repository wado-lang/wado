# Unidiff

Unidiff reads a unified diff, such as `git diff` prints. It does not compute
one: run `git diff`, or any tool that writes the format, and hand its output
over.

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { diff_lines, diff_files, old_ranges, AddedLines } from "wado-lang:unidiff";

test {
    let diff = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n a\n-b\n+c\n";

    assert diff_files(&diff) == ["f"] as List<String>;
    assert old_ranges(&diff, 1)[0] == [1, 2];  // the old lines the hunk replaces
    assert AddedLines::of(&diff).touches(&"f", 2, 2);
    let added = diff_lines(&diff).into_iter().filter(|line| line.1 matches { _::Added }).count();
    assert added == 1;
}
```

- `diff_lines` gives each line with what it is: a file's start, the path its
  hunks change, a hunk header and its ranges, or an added, removed or context
  line. Inside a hunk a line is read by its first character alone, so a removed
  line that reads `--- x` is a line of the file, not a header. The hunk ends
  with the last line its header counts.
- `diff_files` gives the paths of the files the diff changes and leaves in
  place.
- `old_ranges` gives the lines of the old side each hunk replaces, for the hunks
  that replace at least the number of lines asked for.
- `AddedLines` gives the lines the diff adds, by file.

A path git quotes C-style, as `core.quotePath` does for a byte past ASCII, is
read back to its text.
