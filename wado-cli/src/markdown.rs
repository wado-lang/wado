//! The `CommonMark` rules `wado spec` and `wado test` read Markdown by.

/// `CommonMark` fenced code block delimiter — three or more `` ` `` or `~`.
#[derive(Clone, Copy)]
pub struct FenceMarker {
    /// Fence character (`` ` `` or `~`).
    ch: char,
    /// Number of fence characters in the opening run.
    len: usize,
}

/// The fence `s`, a line with its indentation trimmed, opens, if any.
pub fn fence_open(s: &str) -> Option<FenceMarker> {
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
    Some(FenceMarker { ch, len })
}

/// Whether `s`, a line with its indentation trimmed, closes `open`.
pub fn matches_fence_close(s: &str, open: &FenceMarker) -> bool {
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
        let Some(open) = fence_open(trimmed) else {
            comment_before = trimmed
                .strip_prefix("<!--")
                .and_then(|rest| html_comment_body(rest, &mut lines));
            continue;
        };
        let indent = line.len() - trimmed.len();
        let mut code = String::new();
        for (_, body) in lines.by_ref() {
            if matches_fence_close(body.trim_start(), &open) {
                break;
            }
            let strip = body.len() - body.trim_start_matches(' ').len();
            code.push_str(&body[strip.min(indent)..]);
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
            comment_before: comment_before.take(),
        });
    }
    blocks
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_carries_its_language_line_and_comment() {
        let text = "# T\n\n<!-- {\"source\": \"a.wado\"} -->\n\n```wado title\nlet x = 1;\n```\n";
        assert_eq!(
            fenced_blocks(text),
            vec![FencedBlock {
                lang: "wado".to_string(),
                line: 5,
                code: "let x = 1;\n".to_string(),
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
    }

    #[test]
    fn a_longer_fence_holds_a_shorter_one() {
        let text = "````markdown\n```wado\nf();\n```\n````\n";
        let blocks = fenced_blocks(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].lang, "markdown");
    }
}
