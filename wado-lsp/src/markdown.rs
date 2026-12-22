//! The `CommonMark` rules `wado spec`, `wado test` and a rename read Markdown
//! by, and what it takes for a `wado` block to quote a source file.

/// `CommonMark` fenced code block delimiter — three or more `` ` `` or `~`.
#[derive(Clone, Copy)]
pub struct FenceMarker {
    /// Fence character (`` ` `` or `~`).
    ch: char,
    /// Number of fence characters in the opening run.
    len: usize,
    /// The opening line's indentation, in bytes.
    indent: usize,
}

/// The fence `line` opens, if any.
pub fn fence_open(line: &str) -> Option<FenceMarker> {
    let s = line.trim_start();
    let ch = s.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = s.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    // Backtick fences forbid backticks in the info string per CommonMark; the
    // remaining content after a tilde fence has no such restriction.
    if ch == '`' && s[len..].contains('`') {
        return None;
    }
    Some(FenceMarker {
        ch,
        len,
        indent: line.len() - s.len(),
    })
}

/// Whether `line` closes `open`. "The closing code fence may be preceded by up
/// to three spaces of indentation" (`CommonMark` 0.31.2, §4.5), counted here
/// from the opening fence's, which stands for the container's.
pub fn matches_fence_close(line: &str, open: &FenceMarker) -> bool {
    let s = line.trim_start();
    if line.len() - s.len() > open.indent + 3 {
        return false;
    }
    let count = s.chars().take_while(|&c| c == open.ch).count();
    if count < open.len {
        return false;
    }
    s[count..].chars().all(|c| c == ' ' || c == '\t')
}

/// A fenced code block of a Markdown document.
#[derive(Debug, PartialEq, Eq)]
pub struct FencedBlock {
    /// The first word of the info string: the block's language.
    pub lang: String,
    /// The opening fence's line, counted from 1.
    pub line: usize,
    /// The block's lines, with the fence's own indentation taken off each.
    pub code: String,
    /// Where each line of `code` starts in the document, in bytes.
    pub code_offsets: Vec<usize>,
    /// The body of the HTML comment that is the block before this one, if it
    /// is one: blank lines may stand between them, and nothing else may.
    pub comment_before: Option<String>,
}

/// Every fenced code block of `text`, in source order. An unclosed fence runs
/// to the end of the document, as `CommonMark` has it.
pub fn fenced_blocks(text: &str) -> Vec<FencedBlock> {
    let mut blocks = Vec::new();
    let mut comment_before: Option<String> = None;
    let mut lines = text.lines().enumerate();
    while let Some((i, line)) = lines.next() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let Some(open) = fence_open(line) else {
            comment_before = trimmed
                .strip_prefix("<!--")
                .and_then(|rest| html_comment_body(rest, &mut lines));
            continue;
        };
        let mut code = String::new();
        let mut code_offsets = Vec::new();
        for (_, body) in lines.by_ref() {
            if matches_fence_close(body, &open) {
                break;
            }
            let strip = (body.len() - body.trim_start_matches(' ').len()).min(open.indent);
            code_offsets.push(offset_in(text, body) + strip);
            code.push_str(&body[strip..]);
            code.push('\n');
        }
        blocks.push(FencedBlock {
            lang: trimmed[open.len..]
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string(),
            line: i + 1,
            code,
            code_offsets,
            comment_before: comment_before.take(),
        });
    }
    blocks
}

/// Where `part`, a slice of `text` such as `lines` yields, starts in it.
pub(crate) fn offset_in(text: &str, part: &str) -> usize {
    let offset = part.as_ptr() as usize - text.as_ptr() as usize;
    assert!(
        offset + part.len() <= text.len(),
        "`part` is a slice of `text`"
    );
    offset
}

/// The body of the comment `rest` continues after its `<!--`, read on through
/// `lines` to the `-->`. `None` where text follows the `-->`, which makes the
/// line more than a comment.
fn html_comment_body<'a>(
    rest: &'a str,
    lines: &mut impl Iterator<Item = (usize, &'a str)>,
) -> Option<String> {
    let mut body = String::new();
    let mut line = rest;
    loop {
        if let Some((inside, after)) = line.split_once("-->") {
            body.push_str(inside);
            return after.trim().is_empty().then_some(body);
        }
        body.push_str(line);
        body.push('\n');
        line = lines.next()?.1;
    }
}

/// The file a block's comment names: `None` where the body is no JSON object,
/// or why the object is no reference.
pub fn reference_of(comment: &str) -> Result<Option<String>, String> {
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

/// Where a block's code stands in a source file it quotes.
#[derive(Debug, PartialEq, Eq)]
pub struct Quotation<'a> {
    /// The source line, counted from 0, that the code's first line is.
    pub first_line: usize,
    /// The indentation each of the code's lines carries in the source.
    pub prefix: &'a str,
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// The first place where `code`'s lines appear in `text` in order and
/// contiguous, each shifted by one whitespace prefix. A blank line matches a
/// blank line.
pub fn quotation<'a>(text: &'a str, code: &str) -> Option<Quotation<'a>> {
    quotations(text, code).into_iter().next()
}

/// Every place [`quotation`] could find, in order.
pub fn quotations<'a>(text: &'a str, code: &str) -> Vec<Quotation<'a>> {
    let want: Vec<&str> = code.lines().collect();
    let have: Vec<&str> = text.lines().collect();
    let Some(anchor) = want.iter().position(|w| !is_blank(w)) else {
        return Vec::new();
    };
    have.windows(want.len())
        .enumerate()
        .filter_map(|(first_line, window)| {
            let prefix = window[anchor].strip_suffix(want[anchor])?;
            let quoted = is_blank(prefix)
                && window.iter().zip(&want).all(|(have, want)| {
                    if is_blank(want) {
                        is_blank(have)
                    } else {
                        have.strip_prefix(prefix) == Some(want)
                    }
                });
            quoted.then_some(Quotation { first_line, prefix })
        })
        .collect()
}

/// Whether `text` holds `code` verbatim, as [`quotation`] finds it.
pub fn quotes(text: &str, code: &str) -> bool {
    quotation(text, code).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// "The closing code fence may be preceded by up to three spaces of
    /// indentation" (`CommonMark` 0.31.2, §4.5), counted from the block's own.
    #[test]
    fn a_fence_indented_four_spaces_past_the_block_closes_nothing() {
        let blocks = fenced_blocks("```wado\nlet s = `\n    ```\n`;\n   ```\n");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].code, "let s = `\n    ```\n`;\n");
        let listed = fenced_blocks("- a\n\n  ```wado\n  x\n      ```\n     ```\n");
        assert_eq!(listed[0].code, "x\n    ```\n");
    }

    #[test]
    fn a_quotation_matches_under_one_indentation_prefix() {
        let text = "fn main() {\n    let x = 1;\n\n    f(x);\n}\n";
        assert_eq!(
            quotation(text, "let x = 1;\n\nf(x);\n"),
            Some(Quotation {
                first_line: 1,
                prefix: "    "
            })
        );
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
    fn a_block_carries_its_language_line_and_comment() {
        let text = "# T\n\n<!-- {\"source\": \"a.wado\"} -->\n\n```wado title\nlet x = 1;\n```\n";
        assert_eq!(
            fenced_blocks(text),
            vec![FencedBlock {
                lang: "wado".to_string(),
                line: 5,
                code: "let x = 1;\n".to_string(),
                code_offsets: vec![50],
                comment_before: Some(" {\"source\": \"a.wado\"} ".to_string()),
            }]
        );
    }

    #[test]
    fn a_paragraph_between_comment_and_fence_breaks_the_link() {
        let text = "<!-- x -->\nprose\n```wado\nf();\n```\n";
        assert_eq!(fenced_blocks(text)[0].comment_before, None);
        let after = "<!-- x --> trailing\n```wado\nf();\n```\n";
        assert_eq!(fenced_blocks(after)[0].comment_before, None);
    }

    #[test]
    fn a_comment_spans_lines() {
        let text = "<!--\n{\"source\": \"a.wado\"}\n-->\n```wado\nf();\n```\n";
        assert_eq!(
            fenced_blocks(text)[0].comment_before.as_deref(),
            Some("\n{\"source\": \"a.wado\"}\n")
        );
    }

    #[test]
    fn a_comment_reaches_only_the_next_block() {
        let text = "<!-- x -->\n```wado\nf();\n```\n```wado\ng();\n```\n";
        let blocks = fenced_blocks(text);
        assert!(blocks[0].comment_before.is_some());
        assert_eq!(blocks[1].comment_before, None);
    }

    #[test]
    fn an_indented_fence_takes_its_indentation_off_the_code() {
        let text = "- item\n\n  ```wado\n  if a {\n      b();\n  }\n  ```\n";
        let blocks = fenced_blocks(text);
        assert_eq!(blocks[0].code, "if a {\n    b();\n}\n");
        assert_eq!(blocks[0].line, 3);
        assert_eq!(&text[blocks[0].code_offsets[1]..], "    b();\n  }\n  ```\n");
    }

    #[test]
    fn a_longer_fence_holds_a_shorter_one() {
        let text = "````markdown\n```wado\nf();\n```\n````\n";
        let blocks = fenced_blocks(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].lang, "markdown");
    }
}
