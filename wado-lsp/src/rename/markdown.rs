//! A rename's edits carried into the Markdown that quotes the renamed files.
//!
//! A `wado` block that names its source quotes it verbatim, as `wado test`
//! holds it to: each line of the block is one line of the source, under one
//! indentation prefix the source adds to them all. An edit on a quoted line is
//! made on the block's line too, so the block goes on quoting the renamed
//! source. A block that names no source, or no longer quotes the one it names,
//! is left as it is, and noted where it spells the old name.

use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

use wado_compiler::CompilerHost;
use wado_compiler::lexer::lex;
use wado_compiler::token::TokenKind;

use super::{FileRename, RenameEdit, RenamePlan, apply};
use crate::host::discovery::normalize_path;
use crate::markdown::{FencedBlock, fenced_blocks, offset_in, quotation, quotes, reference_of};
use crate::uri::Uri;

/// A Markdown file of the renamed package, as the rename reads it.
pub struct MarkdownFile {
    pub uri: String,
    pub text: String,
}

/// A `wado` block the rename leaves as it is although it spells the old name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockNotice {
    /// The Markdown file.
    pub uri: String,
    /// The block's opening fence, counted from 1.
    pub line: usize,
    pub name: String,
    pub left: BlockLeft,
}

/// Why a block is left as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockLeft {
    /// It names no source, so nothing says what its names refer to.
    Unnamed,
    /// It names `source`, which the rename edits, and does not quote it.
    Unquoted { source: String },
}

impl fmt::Display for BlockNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.name;
        match &self.left {
            BlockLeft::Unnamed => write!(
                f,
                "a `wado` block that names no source spells `{name}`, and is left as it is"
            ),
            BlockLeft::Unquoted { source } => write!(
                f,
                "a `wado` block spells `{name}` and does not quote `{source}`, so it is left as it is"
            ),
        }
    }
}

impl RenamePlan {
    /// Carries the plan's edits into the `wado` blocks of `markdown` that quote
    /// a file it edits, and notes each block left spelling the old name.
    pub fn carry_into_markdown(&mut self, markdown: &[MarkdownFile]) {
        for file in markdown {
            let edits = self.block_edits(file);
            if !edits.is_empty() {
                self.files.push(FileRename {
                    uri: file.uri.clone(),
                    text: file.text.clone(),
                    edits,
                });
            }
        }
        self.files.sort_by(|a, b| a.uri.cmp(&b.uri));
    }

    /// The edits `file`'s blocks take, sorted; the blocks left are noted.
    fn block_edits(&mut self, file: &MarkdownFile) -> Vec<RenameEdit> {
        let path = path_of(&file.uri);
        let dir = path.parent().expect("a file has a directory");
        let blocks = fenced_blocks(&file.text);
        let mut edits = Vec::new();
        // Each block that took edits, by its place among `blocks`, and the
        // file of `self.files` it quotes.
        let mut carried_into = Vec::new();
        for (ordinal, block) in blocks.iter().enumerate() {
            if block.lang != "wado" {
                continue;
            }
            let source = block
                .comment_before
                .as_deref()
                .and_then(|comment| reference_of(comment).ok().flatten());
            let left = match source {
                None => BlockLeft::Unnamed,
                Some(source) => {
                    let target = normalize_path(&dir.join(&source));
                    let Some(quoted) = self.files.iter().position(|f| path_of(&f.uri) == target)
                    else {
                        continue;
                    };
                    match carried(&self.files[quoted], block, &file.text) {
                        Some(carried) => {
                            edits.extend(carried);
                            carried_into.push((ordinal, quoted));
                            continue;
                        }
                        None => BlockLeft::Unquoted { source },
                    }
                }
            };
            if spells(&block.code, &self.old_name) {
                self.blocks.push(BlockNotice {
                    uri: file.uri.clone(),
                    line: block.line,
                    name: self.old_name.clone(),
                    left,
                });
            }
        }
        let edited = apply(&file.text, &edits);
        let edited_blocks = fenced_blocks(&edited);
        for (ordinal, quoted) in carried_into {
            assert!(
                quotes(
                    &self.files[quoted].edited_text(),
                    &edited_blocks[ordinal].code
                ),
                "a carried block quotes the renamed source"
            );
        }
        edits
    }
}

/// Each Markdown file at `paths`, read through `host`, which holds the buffers
/// an editor has open.
pub async fn read_markdown<H: CompilerHost>(
    paths: &[PathBuf],
    host: &H,
) -> Result<Vec<MarkdownFile>, String> {
    let mut files = Vec::new();
    for path in paths {
        let display = path.display();
        let bytes = host
            .load_source(&path.to_string_lossy())
            .await
            .map_err(|e| format!("{display}: {e}"))?;
        files.push(MarkdownFile {
            uri: Uri::from_file_path(path).as_str().to_string(),
            text: String::from_utf8(bytes).map_err(|e| format!("{display}: {e}"))?,
        });
    }
    Ok(files)
}

fn path_of(uri: &str) -> PathBuf {
    normalize_path(Path::new(&Uri::new(uri).to_filename()))
}

/// The edits on `quoted`'s lines that `block`, a block of `markdown`, quotes,
/// made on the block's lines. `None` where the block quotes no place of
/// `quoted`'s text.
fn carried(quoted: &FileRename, block: &FencedBlock, markdown: &str) -> Option<Vec<RenameEdit>> {
    let at = quotation(&quoted.text, &block.code)?;
    let source_lines = line_spans(&quoted.text);
    let mut edits = Vec::new();
    for (i, &md_start) in block.code_offsets.iter().enumerate() {
        let line = source_lines[at.first_line + i].clone();
        let code_start = line.start + at.prefix.len();
        let md_indent = &markdown[markdown[..md_start].rfind('\n').map_or(0, |n| n + 1)..md_start];
        for edit in quoted.edits.iter().filter(|e| line.contains(&e.start)) {
            assert!(
                code_start <= edit.start && edit.end <= line.end,
                "a rename edit stays within the code of one line"
            );
            edits.push(RenameEdit {
                start: md_start + edit.start - code_start,
                end: md_start + edit.end - code_start,
                new_text: edit
                    .new_text
                    .replace(&format!("\n{}", at.prefix), &format!("\n{md_indent}")),
            });
        }
    }
    Some(edits)
}

/// The byte range of each line of `text`, its line break left out.
fn line_spans(text: &str) -> Vec<Range<usize>> {
    text.lines()
        .map(|line| {
            let start = offset_in(text, line);
            start..start + line.len()
        })
        .collect()
}

/// Whether `code` lexes `name` as an identifier.
fn spells(code: &str, name: &str) -> bool {
    lex(code)
        .tokens
        .iter()
        .any(|token| matches!(&token.kind, TokenKind::Ident(ident) if ident == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(path: &str) -> String {
        Uri::from_file_path(Path::new(path)).as_str().to_string()
    }

    /// A plan renaming `old` to `new` at every place `text` spells it as a word.
    fn plan(path: &str, text: &str, old: &str, new: &str) -> RenamePlan {
        let edits = text
            .match_indices(old)
            .filter(|(at, _)| {
                let before = text[..*at].chars().next_back();
                let after = text[at + old.len()..].chars().next();
                !before.is_some_and(char::is_alphanumeric)
                    && !after.is_some_and(char::is_alphanumeric)
            })
            .map(|(at, _)| RenameEdit {
                start: at,
                end: at + old.len(),
                new_text: new.to_string(),
            })
            .collect();
        RenamePlan {
            old_name: old.to_string(),
            new_name: new.to_string(),
            files: vec![FileRename {
                uri: uri(path),
                text: text.to_string(),
                edits,
            }],
            notices: Vec::new(),
            blocks: Vec::new(),
        }
    }

    fn carry(plan: &mut RenamePlan, markdown: &str) -> Option<String> {
        let md = uri("/pkg/README.md");
        plan.carry_into_markdown(&[MarkdownFile {
            uri: md.clone(),
            text: markdown.to_string(),
        }]);
        plan.files
            .iter()
            .find(|f| f.uri == md)
            .map(FileRename::edited_text)
    }

    const SOURCE: &str =
        "fn helper() -> i32 {\n    return 1;\n}\ntest {\n    assert helper() == 1;\n}\n";

    #[test]
    fn a_quoting_block_takes_the_edits_on_its_lines() {
        let mut renamed = plan("/pkg/tests/a.wado", SOURCE, "helper", "assist");
        let markdown = "# A\n\n- step\n\n  <!-- {\"source\": \"./tests/a.wado\"} -->\n\n  ```wado\n  assert helper() == 1;\n  ```\n";
        assert_eq!(
            carry(&mut renamed, markdown).as_deref(),
            Some(
                "# A\n\n- step\n\n  <!-- {\"source\": \"./tests/a.wado\"} -->\n\n  ```wado\n  assert assist() == 1;\n  ```\n"
            )
        );
        assert_eq!(renamed.blocks, []);
    }

    #[test]
    fn a_line_break_in_an_edit_takes_the_blocks_indentation() {
        let source = "struct P {\n    x: i32,\n}\n";
        let mut renamed = plan("/pkg/a.wado", source, "x", "xx");
        renamed.files[0].edits[0].new_text = "#[wire(name = \"x\")]\n    xx".to_string();
        let markdown =
            "<!-- {\"source\": \"./a.wado\"} -->\n\n```wado\nstruct P {\n    x: i32,\n}\n```\n";
        assert_eq!(
            carry(&mut renamed, markdown).as_deref(),
            Some(
                "<!-- {\"source\": \"./a.wado\"} -->\n\n```wado\nstruct P {\n    #[wire(name = \"x\")]\n    xx: i32,\n}\n```\n"
            )
        );
    }

    #[test]
    fn a_block_of_a_file_the_rename_leaves_is_untouched() {
        let mut renamed = plan("/pkg/tests/a.wado", SOURCE, "helper", "assist");
        let markdown = "<!-- {\"source\": \"./tests/b.wado\"} -->\n```wado\nhelper();\n```\n";
        assert_eq!(carry(&mut renamed, markdown), None);
        assert_eq!(renamed.blocks, []);
    }

    #[test]
    fn a_block_left_spelling_the_old_name_is_noted() {
        let mut renamed = plan("/pkg/tests/a.wado", SOURCE, "helper", "assist");
        let markdown = "```wado\nhelper();\n```\n```wado\nother();\n```\n<!-- {\"source\": \"./tests/a.wado\"} -->\n```wado\nhelper(2);\n```\n";
        assert_eq!(carry(&mut renamed, markdown), None);
        let md = uri("/pkg/README.md");
        assert_eq!(
            renamed.blocks,
            [
                BlockNotice {
                    uri: md.clone(),
                    line: 1,
                    name: "helper".to_string(),
                    left: BlockLeft::Unnamed,
                },
                BlockNotice {
                    uri: md,
                    line: 8,
                    name: "helper".to_string(),
                    left: BlockLeft::Unquoted {
                        source: "./tests/a.wado".to_string()
                    },
                },
            ]
        );
    }
}
