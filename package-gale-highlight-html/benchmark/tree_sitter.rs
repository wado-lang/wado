// Highlight throughput of tree-sitter-highlight over the same page as the Gale
// arm: tree-sitter-html, with JavaScript, CSS and JSON injected where the page
// carries them.
//
// Reports highlighting throughput (MB/s). The iteration count auto-calibrates
// so the timed loop runs for about a second.

use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

#[path = "../../benchmark/harness.rs"]
mod harness;
use harness::bench;

const INPUT: &str = include_str!("input.html");

// The stock HTML injections cover `<script>` and `<style>` bodies only. These
// add the regions the Gale arm highlights too, except `style="..."`: the CSS
// grammar parses a stylesheet, not a declaration list.
const EXTRA_INJECTIONS: &str = r#"
((script_element
  (start_tag
    (attribute
      (attribute_name) @_attr
      (quoted_attribute_value (attribute_value) @_type)))
  (raw_text) @injection.content)
 (#eq? @_attr "type")
 (#match? @_type "json")
 (#set! injection.language "json"))

((attribute
  (attribute_name) @_attr
  (quoted_attribute_value (attribute_value) @injection.content))
 (#match? @_attr "^on")
 (#set! injection.language "javascript"))
"#;

const HIGHLIGHT_NAMES: &[&str] = &[
    "attribute",
    "comment",
    "constant",
    "constant.builtin",
    "constructor",
    "embedded",
    "escape",
    "function",
    "function.builtin",
    "function.method",
    "keyword",
    "number",
    "operator",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "punctuation.special",
    "string",
    "string.special",
    "string.special.key",
    "tag",
    "type",
    "variable",
    "variable.builtin",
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
                let class = HIGHLIGHT_NAMES[highlight.0].replace('.', " ");
                html.push_str(&format!("<span class=\"{class}\">"));
            }
            HighlightEvent::HighlightEnd => html.push_str("</span>"),
        }
    }
    html
}

fn configuration(
    language: tree_sitter::Language,
    name: &str,
    highlights: &str,
    injections: &str,
) -> HighlightConfiguration {
    let mut config = HighlightConfiguration::new(language, name, highlights, injections, "")
        .expect("Failed to create highlight configuration");
    config.configure(HIGHLIGHT_NAMES);
    config
}

fn main() {
    let size = INPUT.len();
    println!("gale-highlight-html (tree-sitter): {size} bytes");

    let html_injections = format!("{}{EXTRA_INJECTIONS}", tree_sitter_html::INJECTIONS_QUERY);
    let html = configuration(
        tree_sitter_html::LANGUAGE.into(),
        "html",
        tree_sitter_html::HIGHLIGHTS_QUERY,
        &html_injections,
    );
    let javascript = configuration(
        tree_sitter_javascript::LANGUAGE.into(),
        "javascript",
        tree_sitter_javascript::HIGHLIGHT_QUERY,
        tree_sitter_javascript::INJECTIONS_QUERY,
    );
    let css = configuration(tree_sitter_css::LANGUAGE.into(), "css", tree_sitter_css::HIGHLIGHTS_QUERY, "");
    let json = configuration(tree_sitter_json::LANGUAGE.into(), "json", tree_sitter_json::HIGHLIGHTS_QUERY, "");
    let mut highlighter = Highlighter::new();
    let mut render = || {
        let injected = |name: &str| match name {
            "javascript" => Some(&javascript),
            "css" => Some(&css),
            "json" => Some(&json),
            _ => None,
        };
        let events: Vec<_> = highlighter
            .highlight(&html, INPUT.as_bytes(), None, injected)
            .expect("Highlight error")
            .map(|e| e.expect("Event error"))
            .collect();
        render_html(INPUT.as_bytes(), events)
    };
    let out = render();
    // Injected, not left as text: a JavaScript keyword and a CSS property.
    assert!(out.contains("<span class=\"keyword\">class</span>"));
    assert!(out.contains("<span class=\"property\">margin</span>"));
    bench("gale-highlight-html", "", size as f64, "B", || render().len());
}
