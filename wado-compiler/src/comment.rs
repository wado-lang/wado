// Comment handling for the Wado formatter and `wado doc`. `TriviaMap` is the
// single AstId-keyed store: `leading_of` (populated by the parser at each
// `alloc_ast_id`), `trailing_of`, `inner_tail_of`, and `dangling`. The last
// three are repatriated out of their parser-assigned slots post-parse, so the
// unparser reads `TriviaMap` alone with no positional reconstruction.

use crate::ast::{AstId, AstVisitor, Block, Ident, Module, walk_block};
use crate::token::Span;
use std::collections::{BTreeMap, BTreeSet};

/// A comment in the source code
#[derive(Debug, Clone)]
pub struct Comment {
    /// The comment text (without delimiters like `//` or `/* */`)
    pub text: String,
    /// The kind of comment
    pub kind: CommentKind,
    /// Source location
    pub span: Span,
}

/// The kind of comment
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentKind {
    /// Line comment: `// ...`
    Line,
    /// Block comment: `/* ... */`
    Block,
    /// Doc comment: `/// ...`
    DocLine,
    /// Module doc comment: `//! ...`
    ModuleDoc,
}

impl Comment {
    /// The text after the `///` or `//!` marker, which the lexer has dropped,
    /// and one space after it.
    pub fn doc_text(&self) -> &str {
        assert!(matches!(
            self.kind,
            CommentKind::DocLine | CommentKind::ModuleDoc
        ));
        self.text.trim_prefix(' ')
    }
}

/// The doc comment of a declaration whose first line is `item_line`: the `///`
/// lines of `leading` that end it, each on the line above the next, joined by
/// newlines. Any other comment, or a blank line, ends the block.
pub fn doc_block(leading: &[Comment], item_line: u32) -> Option<String> {
    let mut expected_line = item_line;
    let mut start = leading.len();
    for comment in leading.iter().rev() {
        if comment.kind != CommentKind::DocLine || comment.span.line + 1 != expected_line {
            break;
        }
        expected_line = comment.span.line;
        start -= 1;
    }
    let block = &leading[start..];
    if block.is_empty() {
        return None;
    }
    Some(
        block
            .iter()
            .map(Comment::doc_text)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Trivia (currently: comments) attached to AST nodes by [`AstId`]. `leading` is
/// filled by the parser in DFS order, so a comment lands on the outermost node
/// starting at its position — `/*flag=*/true` belongs to the literal, not the
/// call. [`populate_trailing`] and [`populate_inner_tail`] then move what they
/// own; the rest, past the last node, stays `dangling`.
#[derive(Debug, Clone, Default)]
pub struct TriviaMap {
    leading: BTreeMap<AstId, Vec<Comment>>,
    trailing: BTreeMap<AstId, Vec<Comment>>,
    inner_tail: BTreeMap<AstId, Vec<Comment>>,
    dangling: Vec<Comment>,
    /// Every `{` token, in source order. No node records where its body's
    /// brace sits, and a comment before it is the head's while one after it is
    /// the body's.
    open_braces: Vec<Span>,
    /// The starts of the `///` lines that document a declaration: the block
    /// of consecutive ones nearest it, blank lines between the block and it
    /// ignored. Any other `///` documents nothing.
    doc_lines: BTreeSet<u32>,
}

impl TriviaMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach `comments` as leading trivia on `id`. Idempotent within a
    /// single parse — the parser only calls this once per id.
    pub fn attach_leading(&mut self, id: AstId, comments: Vec<Comment>) {
        if comments.is_empty() {
            return;
        }
        debug_assert!(
            !self.leading.contains_key(&id),
            "TriviaMap::attach_leading called twice for {id:?}",
        );
        self.leading.insert(id, comments);
    }

    /// Set the file-tail dangling comments — those that appear in source
    /// after the last AST node's end. Called once at parse end.
    pub fn set_dangling(&mut self, comments: Vec<Comment>) {
        self.dangling = comments;
    }

    /// Record the `{` tokens. Called once at parse end.
    pub fn set_open_braces(&mut self, open_braces: Vec<Span>) {
        assert!(open_braces.is_sorted_by_key(|b| b.start));
        self.open_braces = open_braces;
    }

    /// The one `{` token in `lo..hi`.
    pub fn only_open_brace_in(&self, lo: u32, hi: u32) -> Span {
        let first = self.open_braces.partition_point(|b| b.start < lo);
        let end = self.open_braces.partition_point(|b| b.start < hi);
        match self.open_braces[first..end] {
            [brace] => brace,
            ref braces => panic!("{} `{{` tokens in {lo}..{hi}, not one", braces.len()),
        }
    }

    /// Whether a `{` token is at `pos`. A block the parser builds around an
    /// `else if` or a bare `return` starts at none.
    pub fn is_open_brace(&self, pos: u32) -> bool {
        self.open_braces
            .binary_search_by_key(&pos, |b| b.start)
            .is_ok()
    }

    /// Record the `///` lines ending `before`, the comments between a
    /// declaration and the token ahead of it, as documenting that declaration.
    pub fn mark_doc_lines(&mut self, before: &[Comment]) {
        let mut below: Option<u32> = None;
        for c in before.iter().rev() {
            let adjoins = below.is_none_or(|line| c.span.line + 1 == line);
            if c.kind != CommentKind::DocLine || !adjoins {
                break;
            }
            self.doc_lines.insert(c.span.start);
            below = Some(c.span.line);
        }
    }

    /// Take over the doc lines a parse of part of this file recorded, such as
    /// a template interpolation's.
    pub fn absorb_doc_lines(&mut self, part: TriviaMap) {
        self.doc_lines.extend(part.doc_lines);
    }

    /// Whether the `///` line starting at `pos` documents a declaration.
    pub fn is_doc_line(&self, pos: u32) -> bool {
        self.doc_lines.contains(&pos)
    }

    /// Leading trivia for `id`, or an empty slice if none.
    pub fn leading_of(&self, id: AstId) -> &[Comment] {
        self.leading.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Trailing trivia for `id`, or an empty slice if none. Populated by
    /// [`populate_trailing`].
    pub fn trailing_of(&self, id: AstId) -> &[Comment] {
        self.trailing.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Inner-tail trivia for a block `id`, or an empty slice if none.
    /// Populated by [`populate_inner_tail`].
    pub fn inner_tail_of(&self, id: AstId) -> &[Comment] {
        self.inner_tail.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// File-tail dangling comments (after the last AST node).
    pub fn dangling(&self) -> &[Comment] {
        &self.dangling
    }

    /// Every comment across all buckets, sorted by source position. Used by
    /// the unparser to emit interior comments positionally where node-keyed
    /// lookup is insufficient (e.g. a comment attached to a descendant of a
    /// collection element).
    pub fn all_comments(&self) -> Vec<Comment> {
        let mut all: Vec<Comment> = self
            .leading
            .values()
            .chain(self.trailing.values())
            .chain(self.inner_tail.values())
            .flatten()
            .chain(self.dangling.iter())
            .cloned()
            .collect();
        all.sort_by_key(|c| c.span.start);
        all
    }

    /// Drop every leading-trivia entry whose key is `>= threshold`.
    /// Used by the parser when a speculative branch backtracks: the
    /// AST ids it allocated are about to be re-issued, so any trivia
    /// keyed by them must be cleared first. `trailing` is not pruned
    /// here because it is populated only after parsing completes, so
    /// no speculative ids can be in it.
    pub fn discard_from(&mut self, threshold: AstId) {
        self.leading.retain(|id, _| *id < threshold);
    }
}

/// Per-line index over a node table, used by [`NodeLookup::trailing_owner`]
/// so each per-comment lookup is bounded by the number of nodes ending or
/// starting on the comment's line — not the whole module's node count.
struct NodeLookup {
    /// `(AstId, Span)` for each node, grouped by `span.end_line()`.
    /// The bucket for a line holds every node whose span ends on that
    /// line; the candidate filter in [`NodeLookup::trailing_owner`]
    /// only needs to scan this bucket.
    by_end_line: BTreeMap<u32, Vec<(AstId, Span)>>,
    /// `span.start` byte positions, grouped by the node's start line
    /// and sorted ascending. Used to binary-search the
    /// "is there a node starting after `c.span.end` on `c`'s end
    /// line?" disqualification check.
    starts_by_line: BTreeMap<u32, Vec<u32>>,
}

impl NodeLookup {
    fn build(nodes: &[(AstId, Span)]) -> Self {
        let mut by_end_line: BTreeMap<u32, Vec<(AstId, Span)>> = BTreeMap::new();
        let mut starts_by_line: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (id, span) in nodes {
            by_end_line
                .entry(span.end_line())
                .or_default()
                .push((*id, *span));
            starts_by_line
                .entry(span.line)
                .or_default()
                .push(span.start);
        }
        for v in starts_by_line.values_mut() {
            v.sort_unstable();
        }
        Self {
            by_end_line,
            starts_by_line,
        }
    }

    /// The AST node owning `c` as a trailing comment: among the nodes ending at
    /// or before `c.span.start` on its line, the largest `span.end` wins, ties
    /// going to the smallest `span.start`. `None` if none fits, including when
    /// another node follows on the same line — `foo(1, /*flag=*/true)` is
    /// interior trivia and stays leading of the next node.
    fn trailing_owner(&self, c: &Comment) -> Option<AstId> {
        if let Some(starts) = self.starts_by_line.get(&c.span.end_line()) {
            // Sorted ascending; if any value is >= c.span.end, the
            // comment is interior trivia and stays leading of the
            // following node.
            let cut = starts.partition_point(|&s| s < c.span.end);
            if cut < starts.len() {
                return None;
            }
        }
        let bucket = self.by_end_line.get(&c.span.line)?;
        // Largest end, then smallest start. On a full tie (a node and a child
        // sharing the exact span, e.g. an expression statement and its sole
        // expression) keep the first — the outermost — since the unparser emits
        // trailing comments at statement/item granularity. `fold` keeps the
        // earlier candidate on ties; `max_by_key` would keep the later (inner).
        let key = |s: &Span| (s.end, std::cmp::Reverse(s.start));
        bucket
            .iter()
            .filter(|(_, s)| s.end <= c.span.start)
            .fold(None, |best: Option<&(AstId, Span)>, cand| match best {
                Some(b) if key(&b.1) >= key(&cand.1) => best,
                _ => Some(cand),
            })
            .map(|(id, _)| *id)
    }
}

/// Collect `(AstId, Span)` for every node reached from `module` that can own a
/// comment.
fn collect_node_spans(module: &Module) -> Vec<(AstId, Span)> {
    struct Collector(Vec<(AstId, Span)>);
    impl AstVisitor<'_> for Collector {
        fn visit_id(&mut self, id: AstId, span: Span) {
            self.0.push((id, span));
        }

        /// A comment at a name belongs to what the name is part of.
        fn visit_ident(&mut self, _ident: &Ident) {}
    }
    let mut c = Collector(Vec::new());
    for item in &module.items {
        c.visit_item(item);
    }
    c.0
}

/// Repatriate same-line trailing comments out of `leading[*]` and
/// `dangling` into `trailing[owner]`, using the
/// `NodeLookup::trailing_owner` rule. Idempotent: a second call is
/// a no-op because the surviving `leading`/`dangling` entries by
/// definition have no trailing owner.
pub fn populate_trailing(trivia: &mut TriviaMap, module: &Module) {
    let nodes = collect_node_spans(module);
    populate_trailing_from_nodes(trivia, &nodes);
}

/// Identify the innermost block whose interior — between the last
/// statement's end and the closing `}` — contains `c`. Returns `None`
/// if `c` is not inside any block's interior. Innermost = smallest end
/// position among the candidate set.
fn inner_tail_owner(c: &Comment, blocks: &[(AstId, u32, u32)]) -> Option<AstId> {
    blocks
        .iter()
        .filter(|(_, after, end)| *after <= c.span.start && c.span.start < *end)
        .min_by_key(|(_, _, end)| *end)
        .map(|(id, _, _)| *id)
}

/// Collect `(block.id, after, end)` for every [`Block`] in `module`,
/// where `after` is the byte position immediately after the block's
/// last statement (or `block.span.start` for an empty block) and `end`
/// is `block.span.end`. The interval `[after, end)` is the block's
/// "inner-tail" range — the source bytes between its content and its
/// closing brace.
fn collect_block_ranges(module: &Module) -> Vec<(AstId, u32, u32)> {
    struct Collector(Vec<(AstId, u32, u32)>);
    impl AstVisitor<'_> for Collector {
        fn visit_block(&mut self, b: &Block) {
            let after = b.stmts.last().map_or(b.span.start, |last| last.span().end);
            self.0.push((b.id, after, b.span.end));
            walk_block(self, b);
        }
    }
    let mut c = Collector(Vec::new());
    for item in &module.items {
        c.visit_item(item);
    }
    c.0
}

/// Repatriate comments between a block's last statement and its closing `}`
/// into `inner_tail[block.id]`, innermost block winning. Idempotent, the
/// survivors being outside every inner-tail range by definition. Run *after*
/// [`populate_trailing`], so a comment already moved to a trailing slot keeps
/// its stronger same-line attribution.
pub fn populate_inner_tail(trivia: &mut TriviaMap, module: &Module) {
    let blocks = collect_block_ranges(module);
    populate_inner_tail_from_blocks(trivia, &blocks);
}

/// AST-shape-free core of [`populate_inner_tail`]. Exposed for unit
/// tests that construct synthetic block tables.
fn populate_inner_tail_from_blocks(trivia: &mut TriviaMap, blocks: &[(AstId, u32, u32)]) {
    let leading_ids: Vec<AstId> = trivia.leading.keys().copied().collect();
    for id in leading_ids {
        let comments = trivia.leading.remove(&id).expect("key was just listed");
        let mut stayers: Vec<Comment> = Vec::with_capacity(comments.len());
        for c in comments {
            match inner_tail_owner(&c, blocks) {
                Some(owner) => trivia.inner_tail.entry(owner).or_default().push(c),
                None => stayers.push(c),
            }
        }
        if !stayers.is_empty() {
            trivia.leading.insert(id, stayers);
        }
    }

    let dangling = std::mem::take(&mut trivia.dangling);
    let mut stayers: Vec<Comment> = Vec::with_capacity(dangling.len());
    for c in dangling {
        match inner_tail_owner(&c, blocks) {
            Some(owner) => trivia.inner_tail.entry(owner).or_default().push(c),
            None => stayers.push(c),
        }
    }
    trivia.dangling = stayers;
}

/// AST-shape-free core of [`populate_trailing`]. Exposed for unit tests
/// that construct synthetic `(AstId, Span)` tables.
fn populate_trailing_from_nodes(trivia: &mut TriviaMap, nodes: &[(AstId, Span)]) {
    let lookup = NodeLookup::build(nodes);
    let leading_ids: Vec<AstId> = trivia.leading.keys().copied().collect();
    for id in leading_ids {
        let comments = trivia.leading.remove(&id).expect("key was just listed");
        let mut stayers: Vec<Comment> = Vec::with_capacity(comments.len());
        for c in comments {
            match lookup.trailing_owner(&c) {
                Some(owner) => trivia.trailing.entry(owner).or_default().push(c),
                None => stayers.push(c),
            }
        }
        if !stayers.is_empty() {
            trivia.leading.insert(id, stayers);
        }
    }

    let dangling = std::mem::take(&mut trivia.dangling);
    let mut stayers: Vec<Comment> = Vec::with_capacity(dangling.len());
    for c in dangling {
        match lookup.trailing_owner(&c) {
            Some(owner) => trivia.trailing.entry(owner).or_default().push(c),
            None => stayers.push(c),
        }
    }
    trivia.dangling = stayers;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::AstIdSpace;
    use crate::lexer::lex;

    fn line_comment(text: &str, start: usize, end: usize, line: usize, column: usize) -> Comment {
        Comment {
            text: text.to_string(),
            kind: CommentKind::Line,
            span: Span::new(start, end, line, column),
        }
    }

    /// Span helper that places start/end on the same line `line`. Used to
    /// build small synthetic node tables for the trailing-attribution
    /// tests; trailing attribution only inspects `span.end`/`span.line`,
    /// so the column values are irrelevant beyond their byte order.
    fn one_line_span(start: usize, end: usize, line: usize) -> Span {
        Span::new(start, end, line, 1)
    }

    /// Test [`AstId`] in a space shared by every id this test module
    /// fabricates — `TriviaMap` ordering and `discard_from` thresholds
    /// assume one space per map, like one parser produces.
    fn aid(local: u32) -> AstId {
        use std::sync::LazyLock;
        static SPACE: LazyLock<AstIdSpace> = LazyLock::new(AstIdSpace::next);
        AstId::new(*SPACE, local)
    }

    /// The lexer drops the marker, so what follows it, a `/` or `!` included,
    /// is the text.
    #[test]
    fn doc_text_keeps_everything_after_the_marker_and_one_space() {
        let texts: Vec<String> = lex("//!! loud\n/// /path\n///tight\n")
            .comments
            .iter()
            .map(|c| c.doc_text().to_string())
            .collect();
        assert_eq!(texts, ["! loud", "/path", "tight"]);
    }

    #[test]
    fn populate_picks_outermost_when_nodes_tie_at_same_end() {
        // Three nodes end on the same line as a trailing comment.
        //   A: 0..10  (outer)
        //   B: 5..10  (inner, same end as A — outer wins on tiebreak)
        //   C: 0..8   (smaller end — never wins)
        // Without the (largest-end, smallest-start) rule the trailing
        // comment would land on B and the unparser — which only emits
        // trailing of stmt/item ids — would silently drop it.
        let nodes = vec![
            (aid(0), one_line_span(0, 10, 1)),
            (aid(1), one_line_span(5, 10, 1)),
            (aid(2), one_line_span(0, 8, 1)),
        ];
        let mut trivia = TriviaMap::new();
        trivia.set_dangling(vec![line_comment(" tail", 12, 18, 1, 13)]);

        populate_trailing_from_nodes(&mut trivia, &nodes);

        assert_eq!(trivia.trailing_of(aid(0)).len(), 1);
        assert!(trivia.trailing_of(aid(1)).is_empty());
        assert!(trivia.trailing_of(aid(2)).is_empty());
    }

    #[test]
    fn populate_keeps_interior_block_comment_as_leading_of_next() {
        // `1, /*flag=*/true` shape: the parser attaches the inline
        // block comment as leading of `true`. Repatriating it as
        // trailing of `1` would lose the named-argument hint, which
        // is why the trailing rule disqualifies any comment with a
        // following node on its end line. Pinned by the user-visible
        // `test_format_preserves_inline_block_comment_in_call_args`
        // formatter test as well; this is the algorithm-level guard.
        let one_lit = (aid(0), Span::new(0, 1, 1, 1));
        let true_lit = (aid(1), Span::new(12, 16, 1, 13));
        let nodes = vec![one_lit, true_lit];
        let mut trivia = TriviaMap::new();
        let inline = Comment {
            text: "flag=".to_string(),
            kind: CommentKind::Block,
            span: Span::new(3, 12, 1, 4),
        };
        trivia.attach_leading(aid(1), vec![inline]);

        populate_trailing_from_nodes(&mut trivia, &nodes);

        assert!(
            trivia.trailing_of(aid(0)).is_empty(),
            "interior block comment must not become trailing of the previous node",
        );
        assert_eq!(
            trivia.leading_of(aid(1)).len(),
            1,
            "interior block comment must remain leading of the following node",
        );
    }

    #[test]
    fn populate_moves_from_dangling_to_trailing() {
        let nodes = vec![(aid(0), one_line_span(0, 10, 1))];
        let mut trivia = TriviaMap::new();
        trivia.set_dangling(vec![line_comment(" tail", 12, 18, 1, 13)]);

        populate_trailing_from_nodes(&mut trivia, &nodes);

        assert_eq!(trivia.trailing_of(aid(0)).len(), 1);
        assert_eq!(trivia.trailing_of(aid(0))[0].text, " tail");
        assert!(trivia.dangling().is_empty());
    }

    #[test]
    fn populate_moves_from_leading_of_next_to_trailing_of_prev() {
        // Source-shape:  prev_node ends at byte 10, line 1.
        //                 // tail of prev    (line 1, byte 12)
        //                 next_node starts at line 2, byte 30.
        // Parser would attach the comment as leading of next_node;
        // populate_trailing must move it to trailing of prev_node.
        let nodes = vec![
            (aid(0), one_line_span(0, 10, 1)),
            (aid(1), Span::new(30, 40, 2, 1)),
        ];
        let mut trivia = TriviaMap::new();
        trivia.attach_leading(aid(1), vec![line_comment(" tail", 12, 18, 1, 13)]);

        populate_trailing_from_nodes(&mut trivia, &nodes);

        assert_eq!(trivia.trailing_of(aid(0)).len(), 1);
        assert_eq!(trivia.trailing_of(aid(0))[0].text, " tail");
        assert!(
            trivia.leading_of(aid(1)).is_empty(),
            "comment must be removed from the leading slot it was repatriated out of",
        );
    }

    #[test]
    fn populate_keeps_non_trailing_leading_in_place() {
        // Comment is a true header (different line from the node it
        // precedes), parser attaches it as leading; populate_trailing
        // should leave it alone.
        let nodes = vec![(aid(0), Span::new(20, 30, 3, 1))];
        let mut trivia = TriviaMap::new();
        let header = line_comment(" header", 0, 8, 2, 1);
        trivia.attach_leading(aid(0), vec![header]);

        populate_trailing_from_nodes(&mut trivia, &nodes);

        assert_eq!(trivia.leading_of(aid(0)).len(), 1);
        assert_eq!(trivia.leading_of(aid(0))[0].text, " header");
        assert!(trivia.trailing_of(aid(0)).is_empty());
    }

    #[test]
    fn inner_tail_owner_picks_innermost_containing_block() {
        // Outer block: [10..100), inner block: [50..80). A comment at
        // byte 70 is contained by both — innermost (= smallest end)
        // should win.
        let blocks = vec![
            (aid(1), 10, 100), // outer
            (aid(2), 50, 80),  // inner
        ];
        let comment = line_comment(" inner-tail", 70, 84, 5, 1);
        assert_eq!(inner_tail_owner(&comment, &blocks), Some(aid(2)));
    }

    #[test]
    fn populate_inner_tail_moves_dangling_in_block_to_inner_tail() {
        // Block id 0 spans [0..50), last stmt ends at byte 20.
        // A comment at byte 30 is inside the block's tail range.
        let blocks = vec![(aid(0), 20, 50)];
        let mut trivia = TriviaMap::new();
        trivia.set_dangling(vec![line_comment(" tail", 30, 38, 3, 5)]);

        populate_inner_tail_from_blocks(&mut trivia, &blocks);

        assert_eq!(trivia.inner_tail_of(aid(0)).len(), 1);
        assert_eq!(trivia.inner_tail_of(aid(0))[0].text, " tail");
        assert!(trivia.dangling().is_empty());
    }

    #[test]
    fn populate_inner_tail_does_not_disturb_unrelated_leading() {
        // Leading comment of a node OUTSIDE any block's inner-tail
        // range stays as leading.
        let blocks = vec![(aid(0), 100, 200)];
        let mut trivia = TriviaMap::new();
        trivia.attach_leading(aid(99), vec![line_comment(" header", 0, 8, 1, 1)]);

        populate_inner_tail_from_blocks(&mut trivia, &blocks);

        assert_eq!(trivia.leading_of(aid(99)).len(), 1);
        assert!(trivia.inner_tail_of(aid(0)).is_empty());
    }

    #[test]
    fn populate_inner_tail_is_idempotent() {
        let blocks = vec![(aid(0), 20, 50)];
        let mut trivia = TriviaMap::new();
        trivia.set_dangling(vec![line_comment(" tail", 30, 38, 3, 5)]);

        populate_inner_tail_from_blocks(&mut trivia, &blocks);
        let after_first: Vec<_> = trivia
            .inner_tail_of(aid(0))
            .iter()
            .map(|c| c.text.clone())
            .collect();

        populate_inner_tail_from_blocks(&mut trivia, &blocks);
        let after_second: Vec<_> = trivia
            .inner_tail_of(aid(0))
            .iter()
            .map(|c| c.text.clone())
            .collect();

        assert_eq!(after_first, after_second);
        assert_eq!(after_first.len(), 1);
    }

    #[test]
    fn populate_is_idempotent() {
        let nodes = vec![(aid(0), one_line_span(0, 10, 1))];
        let mut trivia = TriviaMap::new();
        trivia.set_dangling(vec![line_comment(" tail", 12, 18, 1, 13)]);

        populate_trailing_from_nodes(&mut trivia, &nodes);
        let trailing_after_first = trivia.trailing_of(aid(0)).to_vec();

        populate_trailing_from_nodes(&mut trivia, &nodes);
        let trailing_after_second = trivia.trailing_of(aid(0)).to_vec();

        assert_eq!(trailing_after_first.len(), 1);
        assert_eq!(trailing_after_second.len(), 1);
        assert_eq!(
            trailing_after_first[0].text, trailing_after_second[0].text,
            "second call must not duplicate the comment",
        );
    }
}
