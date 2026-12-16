//! `wado test`'s hold on Markdown examples: a `wado` block that names a source
//! file quotes it verbatim, and the run compiles that file. A package's
//! `README.md` names one for every block. See
//! [WEP: Markdown Examples Quote Tested Files](../../docs/wep-2026-12-16-markdown-examples.md).

use std::fs;
use std::path::{Path, PathBuf};

use wado_compiler::hashmap::IndexSet;
use wado_lsp::host::discovery::absolute;

use crate::discover::display_path;
use crate::markdown::fenced_blocks;
use crate::run_cache::RunCache;

/// The README every `wado` block of which names a file, at a package's root.
const README: &str = "README.md";

/// A `wado` block that breaks a rule: `at` is the Markdown file and the line of
/// its opening fence.
#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub at: String,
    pub why: String,
}

/// One Markdown file the run read, and what its blocks break.
#[derive(Debug)]
pub struct Audit {
    pub path: String,
    pub findings: Vec<Finding>,
}

/// The findings of the Markdown file at `markdown`, in the package rooted at
/// `package`. `compiled` holds the [`absolute`] path of every file the run
/// compiles. Each file it reads goes into `run`'s watch, so an edit to one
/// before the run ends is reported with the run's other changed inputs.
pub fn audit(
    markdown: &Path,
    package: &Path,
    compiled: &IndexSet<PathBuf>,
    run: &RunCache,
) -> Vec<Finding> {
    let read = |path: &Path| {
        let text = fs::read_to_string(path)?;
        run.observe(path, None, text.as_bytes());
        Ok::<_, std::io::Error>(text)
    };
    let at = |line: usize| format!("{}:{line}", display_path(markdown));
    let text = match read(markdown) {
        Ok(text) => text,
        Err(e) => {
            return vec![Finding {
                at: display_path(markdown),
                why: format!("cannot read it: {e}"),
            }];
        }
    };
    let package = absolute(package);
    let dir = absolute(markdown.parent().expect("a file has a directory"));
    let is_readme = markdown.file_name().is_some_and(|n| n == README) && package == dir;
    let mut findings = Vec::new();
    for block in fenced_blocks(&text) {
        if block.lang != "wado" {
            continue;
        }
        let why = match block.comment_before.as_deref().map(reference_of) {
            None | Some(Ok(None)) if is_readme => Some(format!(
                "a `wado` block of a package's {README} names the file it quotes \
                 (`<!-- {{\"source\": \"./path.wado\"}} -->`); a sketch is a `text` block"
            )),
            None | Some(Ok(None)) => None,
            Some(Err(why)) => Some(why),
            Some(Ok(Some(source))) => {
                let target = absolute(&dir.join(&source));
                if !target.starts_with(&package) {
                    Some(format!("`{source}` lies outside the package"))
                } else if !compiled.contains(&target) {
                    Some(format!("this run does not compile `{source}`"))
                } else {
                    match read(&target) {
                        Err(e) => Some(format!("cannot read `{source}`: {e}")),
                        Ok(quoted) if quotes(&quoted, &block.code) => None,
                        Ok(_) => Some(format!("`{source}` does not hold this block verbatim")),
                    }
                }
            }
        };
        findings.extend(why.map(|why| Finding {
            at: at(block.line),
            why,
        }));
    }
    findings
}

/// The file a block's comment names: `None` where the body is no JSON object,
/// or why the object is no reference.
fn reference_of(comment: &str) -> Result<Option<String>, String> {
    let body = comment.trim();
    if !body.starts_with('{') {
        return Ok(None);
    }
    let object: serde_json::Map<String, serde_json::Value> = serde_json::from_str(body)
        .map_err(|e| format!("the reference is not a JSON object: {e}"))?;
    let mut source = None;
    for (key, value) in object {
        if key != "source" {
            return Err(format!("the reference has an unknown key `{key}`"));
        }
        let serde_json::Value::String(path) = value else {
            return Err("the reference's `source` is not a string".to_string());
        };
        source = Some(path);
    }
    source
        .map(Some)
        .ok_or_else(|| "the reference names no `source`".to_string())
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Whether `code`'s lines appear in `text` in order and contiguous, each shifted
/// by one whitespace prefix. A blank line matches a blank line.
fn quotes(text: &str, code: &str) -> bool {
    let want: Vec<&str> = code.lines().collect();
    let have: Vec<&str> = text.lines().collect();
    let Some(anchor) = want.iter().position(|w| !is_blank(w)) else {
        return false;
    };
    have.windows(want.len()).any(|window| {
        let Some(prefix) = window[anchor].strip_suffix(want[anchor]) else {
            return false;
        };
        is_blank(prefix)
            && window.iter().zip(&want).all(|(have, want)| {
                if is_blank(want) {
                    is_blank(have)
                } else {
                    have.strip_prefix(prefix) == Some(want)
                }
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::discover::fixture::write_manifest;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_quotation_matches_under_one_indentation_prefix() {
        let text = "fn main() {\n    let x = 1;\n\n    f(x);\n}\n";
        assert!(quotes(text, "let x = 1;\n\nf(x);\n"));
        assert!(quotes(text, "fn main() {\n    let x = 1;\n"));
    }

    #[test]
    fn a_quotation_fails_on_a_changed_line_a_gap_or_two_prefixes() {
        let text = "fn main() {\n    let x = 1;\n    let y = 2;\n    f(x);\n}\n";
        assert!(!quotes(text, "let x = 2;\n"));
        assert!(!quotes(text, "let x = 1;\nf(x);\n"));
        assert!(!quotes(text, "let x = 1;\n  let y = 2;\n"));
        assert!(!quotes(text, "x = 1;\n"), "a prefix is whitespace");
        assert!(!quotes(text, "\n"), "a block of blank lines quotes nothing");
    }

    #[test]
    fn a_comment_that_opens_no_object_names_nothing() {
        assert_eq!(reference_of(" prettier-ignore "), Ok(None));
        assert_eq!(
            reference_of(r#" {"source": "./a.wado"} "#),
            Ok(Some("./a.wado".to_string()))
        );
    }

    #[test]
    fn a_reference_holds_exactly_a_string_source() {
        for (comment, why) in [
            ("{source}", "is not a JSON object"),
            (r#"{"fixture": "a.wado"}"#, "unknown key `fixture`"),
            (r#"{"source": 1}"#, "is not a string"),
            ("{}", "names no `source`"),
        ] {
            let err = reference_of(comment).unwrap_err();
            assert!(err.contains(why), "{comment}: {err}");
        }
    }

    /// The findings, as `line: why`, of `markdown` at `name` in a package whose
    /// `tests/a.wado` holds `let x = 1;`, with a file beside the package
    /// holding it too. Both are compiled where `compiled` says.
    fn findings_of(name: &str, markdown: &str, compiled: bool) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pkg");
        fs::create_dir_all(&root).unwrap();
        write_manifest(&root, "");
        let quoted = [root.join("tests/a.wado"), tmp.path().join("outside.wado")];
        for file in &quoted {
            write(file, "fn main() {\n    let x = 1;\n}\n");
        }
        let doc = root.join(name);
        write(&doc, markdown);
        let set = if compiled {
            quoted.iter().map(|f| absolute(f)).collect()
        } else {
            IndexSet::default()
        };
        audit(&doc, &root, &set, &RunCache::new())
            .into_iter()
            .map(|f| {
                let line = f.at.rsplit_once(':').unwrap().1.to_string();
                format!("{line}: {}", f.why)
            })
            .collect()
    }

    const NAMED: &str = "<!-- {\"source\": \"./tests/a.wado\"} -->\n\n```wado\nlet x = 1;\n```\n";

    // The run's watch holds what the audit read, so an edit to the README or
    // to a file it quotes before the run ends is reported as one.
    #[test]
    fn an_audit_reads_through_the_run_watch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pkg");
        fs::create_dir_all(&root).unwrap();
        write_manifest(&root, "");
        let quoted = root.join("tests/a.wado");
        write(&quoted, "fn main() {\n    let x = 1;\n}\n");
        let doc = root.join("README.md");
        write(&doc, NAMED);
        let run = RunCache::new();
        let compiled = IndexSet::from_iter([absolute(&quoted)]);
        assert_eq!(audit(&doc, &root, &compiled, &run), []);

        write(&quoted, "fn main() {\n    let x = 2;\n}\n");
        write(&doc, "# Edited\n");
        let changed = run.inputs().changed();
        assert!(changed.contains(&absolute(&quoted)), "{changed:?}");
        assert!(changed.contains(&absolute(&doc)), "{changed:?}");
    }

    #[test]
    fn a_block_that_keeps_every_rule_passes() {
        let none: [&str; 0] = [];
        assert_eq!(findings_of("README.md", NAMED, true), none);
        let guide = NAMED.replace("./tests", "../tests");
        assert_eq!(findings_of("docs/guide.md", &guide, true), none);
    }

    #[test]
    fn a_readme_block_names_a_file() {
        let findings = findings_of(
            "README.md",
            "```wado\nlet x = 1;\n```\n```text\nsketch\n```\n",
            true,
        );
        assert_eq!(findings.len(), 1);
        assert!(findings[0].starts_with("1: a `wado` block of a package's README.md"));
        let none: [&str; 0] = [];
        assert_eq!(
            findings_of("docs/guide.md", "```wado\nlet x = 1;\n```\n", true),
            none
        );
    }

    #[test]
    fn a_named_file_inside_the_package_holds_the_block_and_compiles() {
        let outside = "<!-- {\"source\": \"../outside.wado\"} -->\n```wado\nlet x = 1;\n```\n";
        assert_eq!(
            findings_of("README.md", outside, true),
            ["2: `../outside.wado` lies outside the package"]
        );
        assert_eq!(
            findings_of("README.md", &NAMED.replace("x = 1", "x = 2"), true),
            ["3: `./tests/a.wado` does not hold this block verbatim"]
        );
        assert_eq!(
            findings_of("README.md", NAMED, false),
            ["3: this run does not compile `./tests/a.wado`"]
        );
    }
}
