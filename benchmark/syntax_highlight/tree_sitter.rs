// Tree-sitter syntax highlighting benchmark for SQL.
// Comparison baseline for Gale-generated syntax highlighter.
//
// Reports highlighting throughput (MB/s). The iteration count auto-calibrates
// so the timed loop runs for about a second.

use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

#[path = "../harness.rs"]
mod harness;
use harness::bench;

// Standard tree-sitter highlight capture names
const HIGHLIGHT_NAMES: &[&str] = &[
    "attribute",
    "comment",
    "constant",
    "constant.builtin",
    "constructor",
    "function",
    "function.builtin",
    "keyword",
    "module",
    "number",
    "operator",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "string",
    "string.special",
    "tag",
    "type",
    "type.builtin",
    "variable",
    "variable.builtin",
    "variable.parameter",
];

fn render_html(source: &[u8], events: Vec<HighlightEvent>) -> String {
    let mut html = String::with_capacity(source.len() * 2);
    for event in events {
        match event {
            HighlightEvent::Source { start, end } => {
                let text = std::str::from_utf8(&source[start..end]).unwrap_or("");
                for ch in text.chars() {
                    match ch {
                        '<' => html.push_str("&lt;"),
                        '>' => html.push_str("&gt;"),
                        '&' => html.push_str("&amp;"),
                        '"' => html.push_str("&quot;"),
                        _ => html.push(ch),
                    }
                }
            }
            HighlightEvent::HighlightStart(highlight) => {
                let name = HIGHLIGHT_NAMES[highlight.0];
                let class = name.replace('.', " ");
                html.push_str(&format!("<span class=\"{}\">", class));
            }
            HighlightEvent::HighlightEnd => {
                html.push_str("</span>");
            }
        }
    }
    html
}

fn main() {
    let sql = std::fs::read_to_string("sqlite_parse/queries.sql")
        .or_else(|_| std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../sqlite_parse/queries.sql"
        )))
        .expect("Failed to read queries.sql");

    let size = sql.len();

    println!("syntax-highlight (tree-sitter): {size} bytes");

    let language = tree_sitter_sequel::LANGUAGE.into();
    let mut config = HighlightConfiguration::new(
        language,
        "sql",
        tree_sitter_sequel::HIGHLIGHTS_QUERY,
        "",  // injections query
        "",  // locals query
    )
    .expect("Failed to create highlight configuration");
    config.configure(HIGHLIGHT_NAMES);

    let mut highlighter = Highlighter::new();

    let last_len = bench("syntax-highlight", "", size as f64, "B", || {
        let events: Vec<_> = highlighter
            .highlight(&config, sql.as_bytes(), None, |_| None)
            .expect("Highlight error")
            .map(|e| e.expect("Event error"))
            .collect();
        render_html(sql.as_bytes(), events).len()
    });

    assert!(last_len > 0);
}
