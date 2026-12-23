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
use std::path::PathBuf;

use wado_compiler::CompilerHost;
use wado_compiler::lexer::lex;
use wado_compiler::token::{TemplateTokenPart, TokenKind};

use super::{FileRename, RenameEdit, RenamePlan, apply};
use crate::host::discovery::normalize_path;
use crate::markdown::{FenceReader, FencedBlock, Quotation, quotations, quotes, reference_of};
use crate::uri::Uri;

/// A Markdown file of the renamed package, as the rename reads it.
struct MarkdownFile {
    uri: String,
    text: String,
}

/// Markdown the rename leaves as it is, although it may spell the old name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownNotice {
    /// The Markdown file.
    pub uri: String,
    pub left: MarkdownLeft,
}

/// What is left as it is, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownLeft {
    /// The block whose opening fence is on `line`, counted from 1, spells
    /// `name` and names no source, so nothing says what its names refer to.
    Unnamed { line: usize, name: String },
    /// The block whose opening fence is on `line` spells `name` and names
    /// `source`, which the rename edits, and does not quote it.
    Unquoted {
        line: usize,
        name: String,
        source: String,
    },
    /// The block whose opening fence is on `line` spells `name` and quotes
    /// `source` in more than one place, which the rename edits differently, so
    /// nothing says which place it shows.
    Ambiguous {
        line: usize,
        name: String,
        source: String,
    },
    /// The file cannot be read, so none of its blocks is looked at.
    Unread { reason: String },
    /// The file's blocks would take edits, but where the client applies them
    /// the plan cannot know what its buffer holds ([`Carry::Withhold`]).
    Withheld,
}

/// What becomes of the edits a Markdown file's blocks would take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carry {
    /// They join the plan.
    Edit,
    /// They are left out, and the file is noted: for a client that does not
    /// share its Markdown buffers, whose copy may not be the one read.
    Withhold,
}

impl MarkdownNotice {
    /// The line the notice is at, where it is at one.
    #[must_use]
    pub fn line(&self) -> Option<usize> {
        match &self.left {
            MarkdownLeft::Unnamed { line, .. }
            | MarkdownLeft::Unquoted { line, .. }
            | MarkdownLeft::Ambiguous { line, .. } => Some(*line),
            MarkdownLeft::Unread { .. } | MarkdownLeft::Withheld => None,
        }
    }
}

impl fmt::Display for MarkdownNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.left {
            MarkdownLeft::Unnamed { name, .. } => write!(
                f,
                "a `wado` block that names no source spells `{name}`, and is left as it is"
            ),
            MarkdownLeft::Unquoted { name, source, .. } => write!(
                f,
                "a `wado` block spells `{name}` and does not quote `{source}`, so it is left as it is"
            ),
            MarkdownLeft::Ambiguous { name, source, .. } => write!(
                f,
                "a `wado` block spells `{name}` and quotes `{source}` in more than one place, \
                 which the rename edits differently, so it is left as it is"
            ),
            MarkdownLeft::Unread { reason } => {
                write!(f, "{reason}, so its `wado` blocks are left as they are")
            }
            MarkdownLeft::Withheld => f.write_str(
                "this editor does not share its Markdown, so its `wado` blocks are left as they are",
            ),
        }
    }
}

impl RenamePlan {
    /// Carries the plan's edits into the `wado` blocks of the Markdown files at
    /// `paths`, read through `host`, that quote a file it edits, and notes what
    /// it leaves: each block left spelling the old name, each file it cannot
    /// read, and under [`Carry::Withhold`] each file it would edit. What each
    /// file's blocks are is `fenced_blocks`' answer.
    pub async fn carry_into_markdown<H: CompilerHost>(
        &mut self,
        paths: &[PathBuf],
        host: &H,
        fenced_blocks: FenceReader,
        carry: Carry,
    ) {
        let mut files = Vec::new();
        for path in paths {
            let uri = Uri::from_file_path(path).as_str().to_string();
            let text = match host.load_source(&path.to_string_lossy()).await {
                Ok(bytes) => String::from_utf8(bytes).map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            match text {
                Ok(text) => files.push(MarkdownFile { uri, text }),
                Err(reason) => self.markdown.push(MarkdownNotice {
                    uri,
                    left: MarkdownLeft::Unread { reason },
                }),
            }
        }
        self.carry(&files, fenced_blocks, carry);
    }

    fn carry(&mut self, markdown: &[MarkdownFile], fenced_blocks: FenceReader, carry: Carry) {
        for file in markdown {
            let edits = self.block_edits(file, fenced_blocks);
            if edits.is_empty() {
                continue;
            }
            match carry {
                Carry::Edit => self.files.push(FileRename {
                    uri: file.uri.clone(),
                    text: file.text.clone(),
                    edits,
                }),
                Carry::Withhold => self.markdown.push(MarkdownNotice {
                    uri: file.uri.clone(),
                    left: MarkdownLeft::Withheld,
                }),
            }
        }
        self.files.sort_by(|a, b| a.uri.cmp(&b.uri));
    }

    /// The edits `file`'s blocks take, sorted; the blocks left are noted.
    fn block_edits(&mut self, file: &MarkdownFile, fenced_blocks: FenceReader) -> Vec<RenameEdit> {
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
            let line = block.line;
            let name = self.old_name.clone();
            let left = match source {
                None => MarkdownLeft::Unnamed { line, name },
                Some(source) => {
                    let target = normalize_path(&dir.join(&source));
                    let Some(quoted) = self.files.iter().position(|f| path_of(&f.uri) == target)
                    else {
                        continue;
                    };
                    match carried(&self.files[quoted], block, &file.text) {
                        Carried::Edits(carried) => {
                            edits.extend(carried);
                            carried_into.push((ordinal, quoted));
                            continue;
                        }
                        Carried::Unquoted => MarkdownLeft::Unquoted { line, name, source },
                        Carried::Ambiguous => MarkdownLeft::Ambiguous { line, name, source },
                    }
                }
            };
            if spells(&block.code, &self.old_name) {
                self.markdown.push(MarkdownNotice {
                    uri: file.uri.clone(),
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

fn path_of(uri: &str) -> PathBuf {
    Uri::new(uri).to_path()
}

/// What a block takes from the file it quotes.
enum Carried {
    /// The edits on its lines.
    Edits(Vec<RenameEdit>),
    /// It quotes no place of the file.
    Unquoted,
    /// It quotes places the rename edits differently.
    Ambiguous,
}

/// The edits on `quoted`'s lines that `block`, a block of `markdown`, quotes,
/// made on the block's lines. Where its lines appear more than once, every
/// place must take the same edits, since nothing says which one it shows.
fn carried(quoted: &FileRename, block: &FencedBlock, markdown: &str) -> Carried {
    let source_lines = line_spans(&quoted.text);
    let mut places = quotations(&quoted.text, &block.code)
        .into_iter()
        .map(|at| edits_at(quoted, &source_lines, &at, block, markdown));
    let Some(first) = places.next() else {
        return Carried::Unquoted;
    };
    if places.any(|other| other != first) {
        return Carried::Ambiguous;
    }
    Carried::Edits(first)
}

/// The edits on the lines of `quoted` that `block` quotes `at`, made on the
/// block's lines.
fn edits_at(
    quoted: &FileRename,
    source_lines: &[Range<usize>],
    at: &Quotation,
    block: &FencedBlock,
    markdown: &str,
) -> Vec<RenameEdit> {
    let mut edits = Vec::new();
    for (i, &md_start) in block.code_offsets.iter().enumerate() {
        let line = source_lines[at.first_line + i].clone();
        let code_start = line.start + at.prefix.len();
        for edit in quoted.edits.iter().filter(|e| line.contains(&e.start)) {
            assert!(
                code_start <= edit.start && edit.end <= line.end,
                "a rename edit stays within the code of one line"
            );
            // A new line stands under the one edited, so it starts as that does
            // in either document.
            let source_line = &quoted.text[line.clone()];
            let indent = source_line.len() - source_line.trim_start().len();
            let source_indent = &source_line[..indent];
            let md_text = md_start + indent - at.prefix.len();
            let md_line = markdown[..md_text].rfind('\n').map_or(0, |n| n + 1);
            let md_indent = &markdown[md_line..md_text];
            edits.push(RenameEdit {
                start: md_start + edit.start - code_start,
                end: md_start + edit.end - code_start,
                new_text: edit
                    .new_text
                    .replace(&format!("\n{source_indent}"), &format!("\n{md_indent}")),
            });
        }
    }
    edits
}

/// The byte range of each line of `text`, its line break left out.
fn line_spans(text: &str) -> Vec<Range<usize>> {
    text.lines()
        .map(|line| {
            let start = line.as_ptr() as usize - text.as_ptr() as usize;
            start..start + line.len()
        })
        .collect()
}

/// Whether `code` holds `name` as an identifier, a template's holes included:
/// the lexer leaves each hole's expression as text, so it is lexed in turn.
fn spells(code: &str, name: &str) -> bool {
    lex(code).tokens.iter().any(|token| match &token.kind {
        TokenKind::Ident(ident) => ident == name,
        TokenKind::TemplateStringLit { parts, .. } => parts.iter().any(|part| match part {
            TemplateTokenPart::Interpolation { expr, .. } => spells(expr, name),
            TemplateTokenPart::Literal(_) => false,
        }),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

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
            markdown: Vec::new(),
        }
    }

    /// Reads the blocks these tests write: closed, each line of one indented as
    /// its fence is, and each comment one line.
    fn fenced_blocks(text: &str) -> Vec<FencedBlock> {
        let mut blocks = Vec::new();
        let mut comment_before = None;
        let mut lines = line_spans(text).into_iter().enumerate();
        while let Some((i, span)) = lines.next() {
            let line = text[span].trim_start();
            if let Some(lang) = line.strip_prefix("```") {
                let mut block = FencedBlock {
                    lang: lang.to_string(),
                    line: i + 1,
                    code: String::new(),
                    code_offsets: Vec::new(),
                    comment_before: comment_before.take(),
                };
                let indent = text.lines().nth(i).unwrap().len() - line.len();
                for (_, span) in lines.by_ref() {
                    let code = &text[span.start + indent..span.end];
                    if code == "```" {
                        break;
                    }
                    block.code.push_str(code);
                    block.code.push('\n');
                    block.code_offsets.push(span.start + indent);
                }
                blocks.push(block);
            } else if !line.is_empty() {
                comment_before = line
                    .strip_prefix("<!--")
                    .and_then(|rest| rest.strip_suffix("-->"))
                    .map(str::to_string);
            }
        }
        blocks
    }

    fn carry(plan: &mut RenamePlan, markdown: &str) -> Option<String> {
        carry_read_by(plan, markdown, fenced_blocks)
    }

    fn carry_read_by(
        plan: &mut RenamePlan,
        markdown: &str,
        fenced_blocks: FenceReader,
    ) -> Option<String> {
        let md = uri("/pkg/README.md");
        plan.carry(
            &[MarkdownFile {
                uri: md.clone(),
                text: markdown.to_string(),
            }],
            fenced_blocks,
            Carry::Edit,
        );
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
        assert_eq!(renamed.markdown, []);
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

    /// The item takes two of the tab's four columns, so its code starts with the
    /// other two as spaces, one byte ahead of the tab's line.
    #[test]
    fn a_line_break_in_an_edit_indents_past_a_split_tab() {
        let source = "struct P {\n    x: i32,\n}\n";
        let mut renamed = plan("/pkg/a.wado", source, "x", "xx");
        renamed.files[0].edits[0].new_text = "#[wire(name = \"x\")]\n    xx".to_string();
        let markdown = "- ```wado\n\tx: i32,\n  ```\n";
        let edited = carry_read_by(&mut renamed, markdown, |text| {
            let mut code = String::new();
            let mut code_offsets = Vec::new();
            for (tab, _) in text.match_indices('\t') {
                code.push_str("  ");
                code.push_str(text[tab + 1..].lines().next().unwrap());
                code.push('\n');
                code_offsets.push(tab - 1);
            }
            vec![FencedBlock {
                lang: "wado".to_string(),
                line: 1,
                code,
                code_offsets,
                comment_before: Some("{\"source\": \"./a.wado\"}".to_string()),
            }]
        });
        assert_eq!(
            edited.as_deref(),
            Some("- ```wado\n\t#[wire(name = \"x\")]\n\txx: i32,\n  ```\n")
        );
    }

    #[test]
    fn a_block_of_a_file_the_rename_leaves_is_untouched() {
        let mut renamed = plan("/pkg/tests/a.wado", SOURCE, "helper", "assist");
        let markdown = "<!-- {\"source\": \"./tests/b.wado\"} -->\n```wado\nhelper();\n```\n";
        assert_eq!(carry(&mut renamed, markdown), None);
        assert_eq!(renamed.markdown, []);
    }

    #[test]
    fn a_name_in_a_template_hole_is_spelled() {
        assert!(spells("let s = `${helper()}`;", "helper"));
        assert!(spells("let s = `a ${`b ${helper}`}`;", "helper"));
        assert!(!spells("let s = `helper ${1}`;", "helper"));
    }

    /// A block whose lines appear twice in its source, edited differently in
    /// each, quotes either: it is left as it is, and noted.
    #[test]
    fn a_block_quoting_two_places_edited_differently_is_noted() {
        let source = "fn a() {\n    let y = x;\n}\nfn b() {\n    let y = x;\n}\n";
        let second = source.rfind('x').unwrap();
        let mut renamed = RenamePlan {
            old_name: "x".to_string(),
            new_name: "z".to_string(),
            files: vec![FileRename {
                uri: uri("/pkg/tests/a.wado"),
                text: source.to_string(),
                edits: vec![RenameEdit {
                    start: second,
                    end: second + 1,
                    new_text: "z".to_string(),
                }],
            }],
            notices: Vec::new(),
            markdown: Vec::new(),
        };
        let markdown = "<!-- {\"source\": \"./tests/a.wado\"} -->\n```wado\nlet y = x;\n```\n";
        assert_eq!(carry(&mut renamed, markdown), None);
        assert_eq!(
            renamed.markdown,
            [MarkdownNotice {
                uri: uri("/pkg/README.md"),
                left: MarkdownLeft::Ambiguous {
                    line: 2,
                    name: "x".to_string(),
                    source: "./tests/a.wado".to_string(),
                },
            }]
        );
    }

    #[test]
    fn a_block_left_spelling_the_old_name_is_noted() {
        let mut renamed = plan("/pkg/tests/a.wado", SOURCE, "helper", "assist");
        let markdown = "```wado\nhelper();\n```\n```wado\nother();\n```\n<!-- {\"source\": \"./tests/a.wado\"} -->\n```wado\nhelper(2);\n```\n";
        assert_eq!(carry(&mut renamed, markdown), None);
        let md = uri("/pkg/README.md");
        assert_eq!(
            renamed.markdown,
            [
                MarkdownNotice {
                    uri: md.clone(),
                    left: MarkdownLeft::Unnamed {
                        line: 1,
                        name: "helper".to_string(),
                    },
                },
                MarkdownNotice {
                    uri: md,
                    left: MarkdownLeft::Unquoted {
                        line: 8,
                        name: "helper".to_string(),
                        source: "./tests/a.wado".to_string()
                    },
                },
            ]
        );
    }
}
