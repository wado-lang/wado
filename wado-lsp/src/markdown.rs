//! What it takes for a `wado` block of a Markdown document to quote a source
//! file, as `wado test` holds it to and a rename keeps it. What the blocks are
//! is a [`FenceReader`]'s answer: Marl's, which only a native host can run.

/// A fenced code block of a Markdown document.
#[derive(Debug, PartialEq, Eq)]
pub struct FencedBlock {
    /// The first word of the info string: the block's language.
    pub lang: String,
    /// The opening fence's line, counted from 1.
    pub line: usize,
    /// The block's lines, each ending in `\n`, with the markers and indentation
    /// of what holds them taken off.
    pub code: String,
    /// Where each line of `code` starts in the document, in bytes, counted back
    /// from the line's end: a line whose code starts within a tab has the rest
    /// of that tab as spaces, and can start before its own line does.
    pub code_offsets: Vec<usize>,
    /// The body of the HTML comment that is the block before this one, if it
    /// is one: blank lines may stand between them, and nothing else may.
    pub comment_before: Option<String>,
}

/// Every fenced code block of a Markdown document, in source order.
pub type FenceReader = fn(&str) -> Vec<FencedBlock>;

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
}
