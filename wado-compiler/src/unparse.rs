// Unparser for Wado AST
//
// Converts AST back to canonical source code with comments.

use crate::ast::{
    AssertStmt, AssignExpr, AssignTarget, AssociatedConst, AssociatedTypeBinding,
    AssociatedTypeDecl, AstId, AttrArg, AttrItem, AttrObject, AttrValue, Attribute, BinaryExpr,
    BinaryOp, Block, BreakStmt, BuiltinTypeDecl, CallExpr, CastExpr, ChainedComparison,
    ClosureExpr, ComparisonChainExpr, CompoundAssignExpr, CompoundAssignOp, Condition,
    ConditionElement, EffectsSource, EnumCase, EnumDecl, Expr, ExprStmt, FieldAccessExpr,
    FlagsDecl, ForOfStmt, ForStmt, Function, FunctionType, GenericParam, GlobalDecl, Ident,
    IdentExpr, IfExpr, ImplBlock, ImportAttributes, IndexExpr, InnerAttribute, InterfaceDecl, Item,
    LabeledBlockExpr, LabeledBlockStmt, LetStmt, Literal, LiteralMember, LoopStmt, MatchArm,
    MatchExpr, MatchesExpr, MethodCallExpr, Module, Newtype, Param, PathScopes, Pattern,
    ResourceDecl, RestClause, ReturnStmt, SelfKind, StaticMethodCallExpr, Stmt, StrLit, StructDecl,
    StructField, StructLiteralExpr, StructLiteralField, StructPatternField, TaskReturnStmt,
    TemplatePart, TemplateStringExpr, TestDecl, TraitBound, TraitDecl, TraitHead,
    TupleComprehensionExpr, TupleTypeDecl, Type, UnaryExpr, UnaryOp, UseDecl, UseItem,
    UseItemSimple, UseNameSpelling, VariantCase, VariantDecl, Visibility, WhileStmt,
    WithHandlerExpr, WorldDecl, WorldExport, written_params,
};
use crate::builtin_facts::BuiltinFacts;
use crate::comment::{Comment, CommentKind, TriviaMap};
use crate::escape::{quoted, quoted_char};
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::semantics::member_visible;
use crate::tir;
use crate::tir::{EffectRef, ResolvedType, TirCapture};
use crate::token::{Delimiter, Span};

const MAX_LINE_WIDTH: usize = 120;

/// One member of a trait or an impl body.
enum Member<'a> {
    /// A trait's associated type.
    Declared(&'a AssociatedTypeDecl),
    /// An impl's associated type.
    Bound(&'a AssociatedTypeBinding),
    Const(&'a AssociatedConst),
    Method(&'a Function),
}

impl Member<'_> {
    fn id(&self) -> AstId {
        match self {
            Member::Declared(m) => m.id,
            Member::Bound(m) => m.id,
            Member::Const(m) => m.id,
            Member::Method(m) => m.id,
        }
    }

    fn span(&self) -> Span {
        match self {
            Member::Declared(m) => m.span,
            Member::Bound(m) => m.span,
            Member::Const(m) => m.span,
            Member::Method(m) => m.span,
        }
    }

    fn attrs(&self) -> &[Attribute] {
        match self {
            Member::Declared(m) => &m.attrs,
            Member::Bound(m) => &m.attrs,
            Member::Const(m) => &m.attrs,
            Member::Method(m) => &m.attrs,
        }
    }

    fn is_method(&self) -> bool {
        matches!(self, Member::Method(_))
    }
}

/// `members` in the order the source wrote them, so each keeps the comments
/// and blank lines written before it.
fn in_source_order<'a>(members: impl Iterator<Item = Member<'a>>) -> Vec<Member<'a>> {
    let mut ordered: Vec<Member<'a>> = members.collect();
    ordered.sort_by_key(|m| m.span().start);
    ordered
}

fn effective_start_line(attrs: &[Attribute], span_line: u32) -> u32 {
    attrs
        .first()
        .map_or(span_line, |attr| attr.span.line.min(span_line))
}

/// The namespace name of a `use name from "..."` import, if this declaration is
/// one (a single `Namespace` item).
fn use_namespace_name(u: &UseDecl) -> Option<&str> {
    match u.items.as_slice() {
        [UseItem::Namespace(ns)] => Some(&ns.name),
        _ => None,
    }
}

/// Whether this is a wildcard import: `use _ from "..."`.
fn use_is_wildcard(u: &UseDecl) -> bool {
    matches!(u.items.as_slice(), [UseItem::Wildcard])
}

/// Whether this declaration carries a non-empty `with { ... }` clause.
fn has_with(u: &UseDecl) -> bool {
    u.attributes
        .as_ref()
        .is_some_and(|attrs| !attrs.entries.is_empty())
}

/// Structural nesting depth of an attribute value: scalars (and empty
/// containers) are 0, a container of scalars is 1, a container holding another
/// container is 2, and so on.
fn attr_value_depth(v: &AttrValue) -> usize {
    match v {
        AttrValue::Array(items) if !items.is_empty() => {
            1 + items
                .iter()
                .map(|item| attr_value_depth(&item.value))
                .max()
                .unwrap_or(0)
        }
        AttrValue::Object(obj) if !obj.is_empty() => {
            1 + obj
                .values()
                .map(|entry| attr_value_depth(&entry.value))
                .max()
                .unwrap_or(0)
        }
        _ => 0,
    }
}

/// Whether the `with { ... }` attribute object must be expanded multi-line by
/// the depth rule: it holds at least one nested container.
fn attrs_force_multiline(u: &UseDecl) -> bool {
    u.attributes.as_ref().is_some_and(|attrs| {
        attrs
            .entries
            .values()
            .any(|entry| attr_value_depth(&entry.value) >= 1)
    })
}

/// The separated lists every printer writes, each item by a closure that
/// writes through the printer itself.
pub(crate) trait ListWriter: Sized {
    fn output(&mut self) -> &mut String;

    /// `f(self, item)` for each item, separated by `", "`.
    fn comma_sep<I, F>(&mut self, items: I, f: F)
    where
        I: IntoIterator,
        F: FnMut(&mut Self, I::Item),
    {
        self.comma_sep_with(", ", items, f);
    }

    /// Like `comma_sep`, but with a custom `separator` between items.
    fn comma_sep_with<I, F>(&mut self, separator: &str, items: I, mut f: F)
    where
        I: IntoIterator,
        F: FnMut(&mut Self, I::Item),
    {
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                self.output().push_str(separator);
            }
            f(self, item);
        }
    }

    /// `open`, the comma-separated items, then `close`.
    fn delimited<I, F>(&mut self, open: &str, close: &str, items: I, f: F)
    where
        I: IntoIterator,
        F: FnMut(&mut Self, I::Item),
    {
        self.output().push_str(open);
        self.comma_sep(items, f);
        self.output().push_str(close);
    }

    /// `{ a, b }`, or `{}` with no items.
    fn braced<I, F>(&mut self, items: I, f: F)
    where
        I: IntoIterator,
        F: FnMut(&mut Self, I::Item),
    {
        let mut items = items.into_iter().peekable();
        if items.peek().is_none() {
            self.output().push_str("{}");
        } else {
            self.delimited("{ ", " }", items, f);
        }
    }
}

/// [`ListWriter::delimited`] for the `*_into` writers, which take the item
/// first.
pub(crate) fn delimited_into<I, F>(
    open: &str,
    close: &str,
    items: I,
    output: &mut String,
    mut emit: F,
) where
    I: IntoIterator,
    F: FnMut(I::Item, &mut String),
{
    output.delimited(open, close, items, |out, item| emit(item, out));
}

/// Append `kw` to `output` if `cond` is true. Free-function counterpart of
/// `Unparser::emit_kw_if`.
fn emit_kw_if_into(cond: bool, kw: &str, output: &mut String) {
    if cond {
        output.push_str(kw);
    }
}

/// The leading keyword of a type declaration in a one-line signature, its
/// paths elided; `export` implies `pub` and is written alone.
fn type_decl_keyword(visibility: Visibility, is_export: bool) -> String {
    if is_export {
        "export ".to_string()
    } else {
        visibility.keyword(None)
    }
}

/// Leading keyword for a function declaration; `export` implies `pub` and is
/// emitted alone, with the world exports it names.
fn function_decl_keyword_into(f: &Function, output: &mut String) {
    if !f.is_export {
        output.push_str(&f.visibility.keyword(None));
        return;
    }
    output.push_str("export");
    if !f.export_targets.is_empty() {
        output.push('(');
        for (i, target) in f.export_targets.iter().enumerate() {
            if i > 0 {
                output.push_str(", ");
            }
            if let Some(ns) = &target.namespace {
                output.push_str(&ns.name);
                output.push_str("::");
            }
            output.push_str(&target.world.name);
            output.push_str("::");
            output.push_str(&target.name.name);
        }
        output.push(')');
    }
    output.push(' ');
}

/// What a line of the output holds, as far as the blank lines around it go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unit {
    /// A `//` or `/* */` comment on a line of its own, or a `///` or `//!`
    /// line that documents nothing, which is written as `//`.
    Comment,
    /// A `///` line that documents a declaration.
    Doc,
    /// A `//!` line ahead of the module's first item.
    ModuleDoc,
    /// A declaration: an item, a member, a field or a case. `braced` when it
    /// has a body of its own.
    Item { braced: bool },
    /// A statement, a match arm, anything else.
    Other,
}

impl Unit {
    fn of_function(f: &Function) -> Unit {
        Unit::Item {
            braced: f.body.is_some(),
        }
    }

    fn of_item(item: &Item) -> Unit {
        let braced = match item {
            Item::Function(f) => return Unit::of_function(f),
            Item::Impl(i) => !i.is_synthesize_request,
            Item::Resource(r) => !r.methods.is_empty(),
            Item::Struct(_)
            | Item::Enum(_)
            | Item::Variant(_)
            | Item::Flags(_)
            | Item::Trait(_)
            | Item::Interface(_)
            | Item::World(_)
            | Item::Test(_) => true,
            Item::Use(_)
            | Item::Global(_)
            | Item::Newtype(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::Error(_) => false,
        };
        Unit::Item { braced }
    }

    fn is_comment(self) -> bool {
        matches!(self, Unit::Comment | Unit::Doc | Unit::ModuleDoc)
    }
}

/// The blank lines between `prev` and `next`, where the source had
/// `source_blanks` (0 or 1); `prev` is `None` at the start of a body, which
/// opens with none. Each comment run is a unit of its own, so a `//` run is set
/// apart from the declarations on both sides, which leaves a comment that
/// should document one visibly detached. A `///` run is the declaration's own:
/// it closes up to it, and is spaced as the declaration is.
fn blank_lines(prev: Option<Unit>, next: Unit, source_blanks: usize) -> usize {
    let Some(prev) = prev else {
        return 0;
    };
    match (prev, next) {
        (Unit::Doc, _) => 0,
        (a, b) if a == b && a.is_comment() => source_blanks,
        (a, b) if a.is_comment() && b.is_comment() => 1,
        (Unit::ModuleDoc, _)
        | (Unit::Comment, Unit::Item { .. })
        | (Unit::Item { .. }, Unit::Comment) => 1,
        (Unit::Item { braced: true }, _) | (_, Unit::Item { braced: true }) => 1,
        _ => source_blanks,
    }
}

fn contains_call(expr: &Expr) -> bool {
    match expr {
        Expr::Call(_) | Expr::MethodCall(_) | Expr::StaticMethodCall(_) => true,
        Expr::Binary(e) => contains_call(&e.left) || contains_call(&e.right),
        Expr::Unary(e) => contains_call(&e.expr),
        Expr::Cast(e) => contains_call(&e.expr),
        Expr::TupleLiteral(e) => e.elements.iter().any(contains_call),
        Expr::StructLiteral(e) => {
            e.fields.iter().any(|f| contains_call(&f.value))
                || e.spreads.iter().any(|s| contains_call(&s.expr))
        }
        Expr::Index(e) => contains_call(&e.expr) || contains_call(&e.index),
        Expr::FieldAccess(e) => contains_call(&e.expr),
        Expr::TryOp(e) => contains_call(&e.expr),
        Expr::Spread(e, _) => contains_call(e),
        _ => false,
    }
}

/// Whether an expression is a non-empty kv/seq literal (array/tuple or struct
/// literal). Such an element is treated as a nested container by the depth
/// rule: it forces the surrounding literal multi-line and sits on its own line.
fn expr_is_container(expr: &Expr) -> bool {
    match expr {
        Expr::TupleLiteral(t) => !t.elements.is_empty(),
        Expr::StructLiteral(s) => !s.fields.is_empty() || !s.spreads.is_empty(),
        _ => false,
    }
}

/// Whether a comment flush keeps the blank lines the source had above a
/// comment. Only a comment still in the gap it was written in can:
/// [`Spacing::Tight`] is for one being relocated, where the gap it described
/// is not the gap it lands in and its blank lines would be invented.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spacing {
    Tight,
    KeepBlankLines,
}

/// A point a speculative rendering can be rolled back to: the output written
/// so far, and the comments emitted into it.
#[derive(Clone, Copy)]
struct Mark {
    output: usize,
    emitted: usize,
    per_line_opens: usize,
    chain_breaks: usize,
}

#[derive(Default)]
pub struct Unparser<'a> {
    /// AstId-keyed trivia store, populated by the parser plus the
    /// `populate_trailing` / `populate_inner_tail` post-parse visitors.
    /// Every comment-emitting path reads `trivia.leading_of(id)`,
    /// `trivia.trailing_of(id)`, or `trivia.inner_tail_of(id)`. `None`
    /// means "render without comments" (used by `wado dump`'s
    /// AST-rendering path, where comment fidelity is not required).
    trivia: Option<&'a TriviaMap>,
    /// All comments sorted by source position (cached from `trivia`). Used for
    /// positional emission where node-keyed lookup misses a comment.
    all_comments: Vec<Comment>,
    output: String,
    indent_level: usize,
    emitted_comments: IndexSet<u32>,
    last_source_line: u32,
    /// What the output's last line holds; `None` at the start of a body.
    last_unit: Option<Unit>,
    /// The starts of the `//!` lines that document the module: those ahead of
    /// its first item. Any other `//!` documents nothing.
    module_doc_lines: IndexSet<u32>,
    /// The span start of the one call whose arguments must take their wrapped
    /// form. Keyed by span rather than set as a flag: what needs to wrap is the
    /// call that *ends* the line, and a flag any nested rendering may consume
    /// lands on whichever call the recursion reaches first instead.
    force_wrap: Option<u32>,
    /// The output positions where a list opened its wrapped form, so a chain
    /// can tell that its own line broke and wrap at its dots instead.
    per_line_opens: Vec<usize>,
    /// How many blocks enclose what is being written.
    block_depth: usize,
    /// The block depth of each operator or method chain that broke across
    /// lines; `chain_broke_since` reads it.
    chain_breaks: Vec<usize>,
    /// `(output position, columns)`: what the caller will append to the line
    /// the construct starting at that position ends on — the ` {` after an
    /// `if` condition. The construct's own width decision counts those
    /// columns, or the line it judged to fit ends up over budget and the next
    /// format pass re-wraps it. A rendering *inside* the construct does not
    /// count them: what follows it on the line is the rest of the construct,
    /// not the caller's text.
    reserved_width: Option<(usize, usize)>,
    /// The name each listed identifier is written under instead of its own:
    /// a trait's clause shown on an impl reads the impl's parameter names.
    renames: Option<&'a IndexMap<AstId, String>>,
    /// The struct literals printed in parentheses: those the parser would read
    /// the `{` of as the block that follows, by [`unenclosed_struct_literals`].
    parenthesized_struct_literals: IndexSet<AstId>,
    /// The paths of the module's `internal(…)` modifiers.
    path_scopes: PathScopes,
}

/// Where a list entry's line-end comment is found.
#[derive(Clone, Copy)]
enum Trailing {
    /// The trivia map's trailing comments of this node.
    Of(AstId),
    /// Pending comments on the line this span ends, for an entry with no id.
    After(Span),
    /// The entry is a pattern's `..`, which ends the list with no comma after
    /// it. A comment after it is left to the list.
    Rest,
}

impl ListWriter for String {
    fn output(&mut self) -> &mut String {
        self
    }
}

impl ListWriter for Unparser<'_> {
    fn output(&mut self) -> &mut String {
        &mut self.output
    }
}

impl<'a> Unparser<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a parser-populated [`TriviaMap`](crate::comment::TriviaMap). Builder-style so the
    /// formatter pipeline can opt in with
    /// `Unparser::new().with_trivia(&trivia)`, while paths that don't
    /// care about comments (e.g. AST dump) just call `Unparser::new()`.
    pub fn with_trivia(mut self, trivia: &'a TriviaMap) -> Self {
        self.all_comments = trivia.all_comments();
        self.trivia = Some(trivia);
        self
    }

    /// True if a comment not yet emitted sits strictly inside `(start, end)`.
    /// A construct asks this before rendering itself on one line: the compact
    /// form has no slot for an interior comment, so it must take the form that
    /// gives every entry its own line.
    fn has_comment_in_range(&self, start: u32, end: u32) -> bool {
        self.pending_comments(start, end).next().is_some()
    }

    /// Emit every comment starting before `pos` that no construct has placed,
    /// each on its own indented line. The formatter's no-loss guarantee; the
    /// rules it serves are in `docs/formatter.md`. Call it only where the
    /// output is at the start of a line: a line comment written mid-line would
    /// comment out what follows.
    fn flush_comments_before(&mut self, pos: u32, spacing: Spacing) {
        self.flush_comments_in(0, pos, spacing);
    }

    /// Open the body whose `{` is at `brace`, after the head starting at
    /// `head`. A comment the head left unplaced has no slot on the head's
    /// line, and the body must not adopt it, so it takes a line of its own and
    /// the brace another, as after a `contract` clause (#2331). No `{` is there
    /// where comments are not kept, nor for the block the parser builds around
    /// an `else if` or a bare `return`, and then the body's statements own the
    /// comments the head left. Returns where the body's comments start.
    fn open_brace(&mut self, head: u32, brace: u32) -> u32 {
        let is_token = self
            .trivia
            .is_some_and(|trivia| trivia.is_open_brace(brace));
        if is_token && self.has_comment_in_range(head, brace) {
            self.open_brace_on_own_line(head, brace);
        } else {
            self.output.push_str(" {\n");
        }
        if is_token { brace } else { 0 }
    }

    /// Open the body whose `{` is at `brace` on a line of its own, the
    /// comments in `head..brace` indented under the head.
    fn open_brace_on_own_line(&mut self, head: u32, brace: u32) {
        self.output.push('\n');
        self.indent_level += 1;
        self.flush_comments_in(head, brace, Spacing::Tight);
        self.indent_level -= 1;
        self.write_indent();
        self.output.push_str("{\n");
    }

    /// [`Self::open_brace`] for a body whose node records no brace of its own:
    /// the one `{` in `search..body`, from the head's last part to the body's
    /// first entry or its end. `None` where comments are not kept, and so none
    /// can come between.
    fn open_brace_between(&mut self, head: u32, search: u32, body: u32) -> Option<Span> {
        let Some(trivia) = self.trivia else {
            self.output.push_str(" {\n");
            return None;
        };
        let brace = trivia.only_open_brace_in(search, body);
        self.open_brace(head, brace.start);
        Some(brace)
    }

    /// [`Self::flush_comments_before`] bounded below as well, for a construct
    /// that must not adopt a comment written before it.
    fn flush_comments_in(&mut self, lo: u32, hi: u32, spacing: Spacing) {
        assert!(
            self.output.is_empty() || self.output.ends_with('\n'),
            "a comment flush must start at the start of a line",
        );
        for comment in &self.pending_comments_in(lo, hi) {
            self.emitted_comments.insert(comment.span.start);
            self.emit_on_own_line(comment, spacing);
        }
    }

    /// Open a member's line: whatever the members before it had no slot for,
    /// then its own leading comments — in that order, so nothing lands between
    /// a doc comment and what it documents.
    fn open_member(&mut self, id: AstId, start: u32, attrs: &[Attribute], unit: Unit) {
        self.flush_comments_before(self.leading_start(id, start), Spacing::KeepBlankLines);
        self.emit_leading_for(id, attrs, unit);
    }

    /// Where `id`'s leading run begins: the first leading comment no construct
    /// has placed, else `fallback`.
    fn leading_start(&self, id: AstId, fallback: u32) -> u32 {
        self.first_unplaced_leading(id)
            .map_or(fallback, |c| c.span.start)
    }

    /// The first leading comment of `id` no construct has placed. One emitted
    /// elsewhere is no longer part of the run: it anchors nothing and bounds
    /// nothing.
    fn first_unplaced_leading(&self, id: AstId) -> Option<&'a Comment> {
        self.leading_of(id)
            .iter()
            .find(|c| !self.emitted_comments.contains(&c.span.start))
    }

    /// Emit the unplaced comments in `lo..pos`, then the indent for the entry
    /// that follows. A line comment takes a line of its own; a block comment
    /// stays ahead of the entry, so `/*flag=*/false` reads as its annotation.
    fn open_entry_line(&mut self, lo: u32, pos: u32) {
        for comment in &self.pending_comments_in(lo, pos) {
            self.emitted_comments.insert(comment.span.start);
            self.indent_if_at_line_start();
            self.emit_comment(comment);
            match comment.kind {
                CommentKind::Block => self.output.push(' '),
                CommentKind::Line | CommentKind::DocLine | CommentKind::ModuleDoc => {
                    self.output.push('\n');
                }
            }
        }
        self.indent_if_at_line_start();
    }

    /// Emit the unplaced block comments in `lo..hi` inline, each followed by a
    /// space. A line comment cannot go inline, so it stays pending and the
    /// caller's one-line rendering is rejected for leaving it there.
    fn emit_inline_comments_in(&mut self, lo: u32, hi: u32) {
        for comment in &self.pending_comments_in(lo, hi) {
            if comment.kind != CommentKind::Block {
                continue;
            }
            self.emitted_comments.insert(comment.span.start);
            self.emit_comment(comment);
            self.output.push(' ');
        }
    }

    /// The comments in `lo..hi` no construct has placed, in source order.
    fn pending_comments(&self, lo: u32, hi: u32) -> impl Iterator<Item = &Comment> {
        let first = self.all_comments.partition_point(|c| c.span.start < lo);
        self.all_comments[first..]
            .iter()
            .take_while(move |c| c.span.start < hi)
            .filter(|c| !self.emitted_comments.contains(&c.span.start))
    }

    /// [`Self::pending_comments`] as an owned list, for a caller that emits
    /// them and so cannot hold the borrow.
    fn pending_comments_in(&self, lo: u32, hi: u32) -> Vec<Comment> {
        self.pending_comments(lo, hi).cloned().collect()
    }

    /// Emit the delimited list at `span` one entry per line. `anchors` gives each
    /// entry the span it starts with and where its line-end comment is found.
    fn emit_entries_per_line<T, A, E>(
        &mut self,
        [open_delim, close_delim]: [&str; 2],
        span: Span,
        entries: &[T],
        anchors: A,
        mut emit: E,
    ) where
        A: Fn(&T) -> (Span, Trailing),
        E: FnMut(&mut Self, &T),
    {
        self.per_line_opens.push(self.output.len());
        self.output.push_str(open_delim);
        self.output.push('\n');
        self.indent_level += 1;
        let anchored: Vec<_> = entries.iter().map(anchors).collect();
        let mut lo = span.start;
        for (i, entry) in entries.iter().enumerate() {
            let (start, trailing) = anchored[i];
            self.open_entry_line(lo, start.start);
            lo = start.start;
            emit(self, entry);
            if !matches!(trailing, Trailing::Rest) {
                self.output.push(',');
            }
            match trailing {
                Trailing::Of(id) => self.emit_trailing_for_inline(id),
                Trailing::After(end) => {
                    let next = anchored.get(i + 1).map(|(next, _)| *next);
                    self.emit_line_end_comments(end, next, span.end);
                }
                Trailing::Rest => {}
            }
            self.output.push('\n');
        }
        // Whatever is left between the delimiters, a comment wedged inside an
        // entry included: there is no finer place for it. Bounded below, since
        // a comment written before the list is not inside it.
        self.flush_comments_in(span.start, span.end, Spacing::Tight);
        self.indent_level -= 1;
        self.write_indent();
        self.output.push_str(close_delim);
    }

    /// Leading trivia for `id`, or an empty slice when no trivia map is
    /// attached or the id has no recorded leading comments.
    fn leading_of(&self, id: AstId) -> &'a [Comment] {
        self.trivia.map(|t| t.leading_of(id)).unwrap_or(&[])
    }

    /// Trailing trivia for `id`. Same fallback as [`Self::leading_of`].
    fn trailing_of(&self, id: AstId) -> &'a [Comment] {
        self.trivia.map(|t| t.trailing_of(id)).unwrap_or(&[])
    }

    /// Inner-tail trivia for a block `id`. Same fallback as [`Self::leading_of`].
    fn inner_tail_of(&self, id: AstId) -> &'a [Comment] {
        self.trivia.map(|t| t.inner_tail_of(id)).unwrap_or(&[])
    }

    /// Emit the blank lines before `next`, which the source starts on
    /// `target_line`. A gap of any size in the source counts as one.
    fn emit_blank_lines_to(&mut self, target_line: u32, next: Unit) {
        let source_blanks =
            usize::from(self.last_source_line > 0 && target_line > self.last_source_line + 1);
        for _ in 0..blank_lines(self.last_unit, next, source_blanks) {
            self.output.push('\n');
        }
        // Never backwards. A construct written above what the output has
        // already reached is one being moved down, and re-anchoring to its line
        // would invent the gap below it.
        self.last_source_line = self.last_source_line.max(target_line);
        self.last_unit = Some(next);
    }

    pub fn unparse(mut self, module: &Module) -> String {
        self.path_scopes.clone_from(module.path_scopes());
        // A comment among an `internal(…)`'s paths is placed by
        // `emit_visibility` alone: no node's leading run may take it ahead of
        // its item.
        for scope in self.path_scopes.values() {
            for comment in &self.all_comments {
                if (scope.span.start..scope.span.end).contains(&comment.span.start) {
                    self.emitted_comments.insert(comment.span.start);
                }
            }
        }
        if let Some(shebang) = module.shebang() {
            self.output.push_str(shebang);
            self.output.push('\n');
        }

        self.unparse_module(module);

        if let Some(data) = module.data_section() {
            if !self.output.ends_with('\n') {
                self.output.push('\n');
            }
            self.output.push_str("\n__DATA__\n");
            self.output.push_str(data);
        }

        self.output
    }

    fn unparse_module(&mut self, module: &Module) {
        let ahead_of_items: &[Comment] = match module.items.first() {
            Some(first) => self.leading_of(get_item_id(first)),
            None => self.trivia.map_or(&[], TriviaMap::dangling),
        };
        self.module_doc_lines = ahead_of_items
            .iter()
            .filter(|c| c.kind == CommentKind::ModuleDoc)
            .map(|c| c.span.start)
            .collect();

        for attr in module.inner_attributes() {
            unparse_inner_attribute_into(attr, &mut self.output);
            self.output.push('\n');
            // Anchor `last_source_line` to the inner attr so blank lines
            // between it and the first item are preserved.
            self.last_source_line = attr.span.end_line();
            self.last_unit = Some(Unit::Other);
        }

        for item in &module.items {
            let item_span = get_item_span(item);
            self.unparse_item(item);
            self.last_source_line = item_span.end_line();
        }

        // Everything left: comments after the last item, plus anything no
        // construct placed. Closes the no-loss guarantee for the whole file.
        self.flush_comments_before(u32::MAX, Spacing::KeepBlankLines);
    }

    fn unparse_item(&mut self, item: &Item) {
        let id = get_item_id(item);
        self.open_member(
            id,
            get_item_span(item).start,
            item.attrs(),
            Unit::of_item(item),
        );
        self.emit_blank_lines_to(get_item_first_line(item), Unit::of_item(item));

        match item {
            Item::Use(u) => self.unparse_use(u),
            Item::Function(f) => self.unparse_function(f),
            Item::Struct(s) => self.unparse_struct(s),
            Item::Enum(e) => self.unparse_enum(e),
            Item::Variant(v) => self.unparse_variant(v),
            Item::Flags(f) => self.unparse_flags(f),
            Item::Newtype(t) => self.unparse_newtype(t),
            Item::Impl(i) => self.unparse_impl(i),
            Item::Trait(t) => self.unparse_trait(t),
            Item::Interface(e) => self.unparse_interface(e),
            Item::Resource(r) => self.unparse_resource(r),
            Item::World(w) => self.unparse_world(w),
            Item::Test(t) => self.unparse_test(t),
            Item::Global(g) => self.unparse_global(g),
            Item::TupleTypeDecl(d) => self.unparse_tuple_type_decl(d),
            Item::BuiltinTypeDecl(d) => self.unparse_builtin_type_decl(d),
            // The formatter's fail-fast path produces no Item::Error; emit
            // nothing if one is ever unparsed (e.g. a future partial-AST caller).
            Item::Error(_) => {}
        }

        self.emit_trailing_for(id);
        self.last_unit = Some(Unit::of_item(item));
    }

    fn unparse_use(&mut self, u: &UseDecl) {
        self.emit_outer_attrs(u.id, &u.attrs);
        self.emit_decl_keyword(u.visibility, u.is_export);

        // The line is rendered as a `(imports_wrapped, with_multiline)` choice.
        // We try candidates in preference order and keep the first whose every
        // line fits in `MAX_LINE_WIDTH`. The import-item list wraps purely by
        // width (items are flat names), while the `with` clause additionally
        // wraps when its attribute object is nested (the depth rule): a `with`
        // whose value contains another container is always expanded, matching
        // how struct/array literals break.
        let snap = self.snapshot();

        let candidates: &[(bool, bool)] = if !has_with(u) {
            &[(false, false), (true, false)]
        } else if attrs_force_multiline(u) {
            &[(false, true), (true, true)]
        } else {
            &[(false, false), (true, false), (false, true), (true, true)]
        };

        // A comment inside the `{ }` has no slot in the one-line item list, so
        // drop the candidates that keep the items inline. The same holds for the
        // `with` clause.
        let comment_in_items = u
            .items_span
            .is_some_and(|s| self.has_comment_in_range(s.start, s.end));
        let comment_in_with = u
            .attributes
            .as_ref()
            .is_some_and(|a| self.has_comment_in_range(a.span.start, a.span.end));
        let candidates: Vec<(bool, bool)> = candidates
            .iter()
            .copied()
            .filter(|&(wrap_imports, with_multiline)| {
                (wrap_imports || !comment_in_items) && (with_multiline || !comment_in_with)
            })
            .collect();

        for (i, &(wrap_imports, with_multiline)) in candidates.iter().enumerate() {
            self.rollback(snap);
            if wrap_imports {
                self.emit_use_imports_wrapped(u);
            } else {
                self.emit_use_imports_inline(u);
            }
            self.emit_use_from(u);
            if with_multiline {
                self.emit_use_with_multiline(u);
            } else {
                self.emit_use_with_inline(u);
            }
            self.output.push_str(";\n");

            if i + 1 == candidates.len() || !self.exceeds_width_since(snap) {
                return;
            }
        }
    }

    /// Emit the `use <imports>` portion on a single line (no from/with clause).
    fn emit_use_imports_inline(&mut self, u: &UseDecl) {
        if let Some(name) = use_namespace_name(u) {
            self.output.push_str("use ");
            self.output.push_str(name);
        } else if use_is_wildcard(u) {
            self.output.push_str("use _");
        } else {
            self.output.push_str("use ");
            self.braced(&u.items, Unparser::unparse_use_item);
        }
    }

    /// Emit the `use <imports>` portion, wrapping a multi-item list one item
    /// per line. Namespace and wildcard forms have nothing to wrap, so they
    /// stay inline.
    fn emit_use_imports_wrapped(&mut self, u: &UseDecl) {
        if use_namespace_name(u).is_some() || use_is_wildcard(u) {
            self.emit_use_imports_inline(u);
            return;
        }
        self.output.push_str("use ");
        self.emit_entries_per_line(
            ["{", "}"],
            u.items_span.unwrap_or(u.span),
            &u.items,
            |item| match item {
                UseItem::Simple { id, name_span, .. } => (*name_span, Trailing::Of(*id)),
                UseItem::InterfaceFunctions {
                    name_span, span, ..
                } => (*name_span, Trailing::After(*span)),
                UseItem::Wildcard | UseItem::Namespace(_) => {
                    unreachable!("`use _` and `use name` have no list to wrap")
                }
            },
            Unparser::unparse_use_item,
        );
    }

    /// Emit the ` from "..."` source clause.
    fn emit_use_from(&mut self, u: &UseDecl) {
        self.output.push_str(" from ");
        self.output.push_str(&u.source.as_written());
    }

    /// Emit the ` with { ... }` attribute clause on the same line (or nothing
    /// when there are no attributes).
    fn emit_use_with_inline(&mut self, u: &UseDecl) {
        if let Some(attrs) = &u.attributes {
            self.unparse_import_attributes(attrs);
        }
    }

    /// Emit the `with { ... }` attribute clause wrapped across multiple lines,
    /// with the `with` keyword on its own indented line.
    fn emit_use_with_multiline(&mut self, u: &UseDecl) {
        let Some(attrs) = &u.attributes else { return };
        if attrs.entries.is_empty() {
            return;
        }
        self.output.push('\n');
        self.indent_level += 1;
        self.write_indent();
        self.output.push_str("with ");
        self.unparse_attr_object_multiline(&attrs.entries, attrs.span);
        self.indent_level -= 1;
    }

    fn unparse_use_item(&mut self, item: &UseItem) {
        match item {
            UseItem::Simple {
                name,
                spelling,
                alias,
                ..
            } => {
                match spelling {
                    UseNameSpelling::Ident => self.output.push_str(name),
                    UseNameSpelling::InterfaceName(_, written) => {
                        assert_eq!(written.value, *name, "the literal spells the name");
                        self.output.push_str(&written.as_written());
                    }
                }
                self.unparse_alias(alias.as_ref());
            }
            UseItem::InterfaceFunctions {
                interface_name,
                functions,
                ..
            } => {
                self.output.push_str(interface_name);
                self.output.push_str("::{ ");
                self.comma_sep(functions, Unparser::unparse_use_item_simple);
                self.output.push_str(" }");
            }
            UseItem::Wildcard => {
                self.output.push('_');
            }
            UseItem::Namespace(ns) => {
                self.output.push_str(&ns.name);
            }
        }
    }

    fn unparse_use_item_simple(&mut self, item: &UseItemSimple) {
        self.output.push_str(&item.name);
        self.unparse_alias(item.alias.as_ref());
    }

    fn unparse_alias(&mut self, alias: Option<&Ident>) {
        if let Some(alias) = alias {
            self.output.push_str(" as ");
            self.output.push_str(&alias.name);
        }
    }

    fn unparse_import_attributes(&mut self, attrs: &ImportAttributes) {
        if attrs.entries.is_empty() {
            return;
        }
        self.output.push_str(" with { ");
        self.comma_sep(&attrs.entries, |s, (k, entry)| {
            s.output.push_str(k);
            s.output.push_str(": ");
            s.unparse_attr_value(&entry.value);
        });
        self.output.push_str(" }");
    }

    fn unparse_attr_value(&mut self, v: &AttrValue) {
        match v {
            AttrValue::String(s) => self.output.push_str(&s.as_written()),
            AttrValue::Int(n) => {
                self.output.push_str(&n.to_string());
            }
            AttrValue::Float(f) => {
                let s = format!("{f}");
                self.output.push_str(&s);
                if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                    self.output.push_str(".0");
                }
            }
            AttrValue::Bool(b) => {
                self.output.push_str(if *b { "true" } else { "false" });
            }
            AttrValue::Array(items) => {
                self.delimited("[", "]", items, |s, item| s.unparse_attr_value(&item.value));
            }
            AttrValue::Object(obj) => {
                self.braced(obj, |s, (k, entry)| {
                    s.output.push_str(k);
                    s.output.push_str(": ");
                    s.unparse_attr_value(&entry.value);
                });
            }
        }
    }

    /// Emit the attribute value at `span`, a container wrapped as
    /// [`Self::emit_container_value`] decides.
    fn unparse_attr_value_wrapped(&mut self, v: &AttrValue, span: Span) {
        match v {
            AttrValue::Object(obj) if !obj.is_empty() => {
                self.emit_container_value(
                    attr_value_depth(v),
                    span,
                    |s| s.unparse_attr_value(v),
                    |s| {
                        s.unparse_attr_object_multiline(obj, span);
                    },
                );
            }
            AttrValue::Array(items) if !items.is_empty() => {
                self.emit_container_value(
                    attr_value_depth(v),
                    span,
                    |s| s.unparse_attr_value(v),
                    |s| {
                        s.unparse_attr_array_multiline(items, span);
                    },
                );
            }
            _ => self.unparse_attr_value(v),
        }
    }

    /// Emit `multiline` at depth ≥ 2 or around a comment, else `inline`, rolled
    /// back to `multiline` on overflow.
    fn emit_container_value(
        &mut self,
        depth: usize,
        span: Span,
        inline: impl Fn(&mut Self),
        multiline: impl Fn(&mut Self),
    ) {
        if depth >= 2 || self.has_comment_in_range(span.start, span.end) {
            multiline(self);
            return;
        }
        let snap = self.snapshot();
        inline(self);
        if self.exceeds_width_since(snap) {
            self.rollback(snap);
            multiline(self);
        }
    }

    /// Emit `{ key: value, ... }` one entry per line, wrapping each value as
    /// needed.
    fn unparse_attr_object_multiline(&mut self, obj: &AttrObject, span: Span) {
        let entries: Vec<_> = obj.iter().collect();
        self.emit_entries_per_line(
            ["{", "}"],
            span,
            &entries,
            |(_, entry)| (entry.key_span, Trailing::After(entry.value_span)),
            |s, (key, entry)| {
                s.output.push_str(key);
                s.output.push_str(": ");
                s.unparse_attr_value_wrapped(&entry.value, entry.value_span);
            },
        );
    }

    /// Emit `[ ... ]` one element per line, wrapping each as needed.
    fn unparse_attr_array_multiline(&mut self, items: &[AttrItem], span: Span) {
        self.emit_entries_per_line(
            ["[", "]"],
            span,
            items,
            |item| (item.span, Trailing::After(item.span)),
            |s, item| s.unparse_attr_value_wrapped(&item.value, item.span),
        );
    }

    /// Emit `(params)` followed by `emit_after` (the rest of the signature line
    /// — return type, `with` clause, etc.), breaking the parameters one-per-line
    /// when the whole signature line would overflow the width budget. The width
    /// check spans `emit_after` too, since a short parameter list can still push
    /// the line over once the return type is appended. On overflow the inline
    /// attempt is rolled back and re-emitted wrapped, the same width-aware
    /// rollback the import list uses. A comment inside `params_span` (the `(`
    /// through `)`) forces the wrapped form too: the one-line form has no slot
    /// for one.
    fn delimited_params<F: Fn(&mut Self)>(
        &mut self,
        params: &[Param],
        params_span: Span,
        emit_after: F,
    ) {
        if !self.has_comment_in_range(params_span.start, params_span.end) {
            let snap = self.snapshot();
            self.delimited("(", ")", params, Unparser::unparse_param);
            emit_after(self);
            if params.is_empty() || !self.exceeds_width_since(snap) {
                return;
            }
            self.rollback(snap);
        }
        self.emit_entries_per_line(
            ["(", ")"],
            params_span,
            params,
            |p| (p.span, Trailing::Of(p.id)),
            Unparser::unparse_param,
        );
        emit_after(self);
    }

    fn unparse_function(&mut self, f: &Function) {
        let contracts: Vec<&AssertStmt> = f.contracts().collect();
        self.unparse_function_with_contracts(f, &contracts);
    }

    /// Emit `f` with `contracts` as its `contract` clauses, which a trait
    /// method's hidden holder keeps rather than its body.
    fn unparse_function_with_contracts(&mut self, f: &Function, contracts: &[&AssertStmt]) {
        self.emit_outer_attrs(f.id, &f.attrs);
        if f.is_export {
            function_decl_keyword_into(f, &mut self.output);
        } else {
            self.emit_visibility(f.visibility);
        }
        self.emit_kw_if(f.is_async, "async ");

        self.output.push_str("fn ");
        self.output.push_str(&f.name);
        self.unparse_generic_params(&f.type_params);
        self.delimited_params(&f.params, f.params_span, |s| {
            if let Some(ret) = &f.return_type
                && !ret.is_unit()
            {
                s.output.push_str(" -> ");
                s.emit_kw_if(f.walks, "yield ");
                s.unparse_type(ret);
            }
            unparse_effects_clause_into(f, &mut s.output);
        });

        self.indent_level += 1;
        for clause in contracts {
            self.output.push('\n');
            self.flush_comments_before(
                self.leading_start(clause.id, clause.span.start),
                Spacing::Tight,
            );
            self.emit_leading_for(clause.id, &[], Unit::Other);
            self.write_indent();
            self.unparse_contract_clause(clause);
            self.emit_trailing_for(clause.id);
        }
        self.indent_level -= 1;

        if let Some(body) = &f.body {
            let floor = if contracts.is_empty() {
                self.open_brace(f.span.start, body.span.start)
            } else {
                self.open_brace_on_own_line(f.span.start, body.span.start);
                body.span.start
            };
            self.block_rest(body, floor);
            self.output.push('\n');
        } else {
            self.output.push_str(";\n");
        }
    }

    fn unparse_contract_clause(&mut self, clause: &AssertStmt) {
        self.output.push_str("contract ");
        self.unparse_expr_before_block(&clause.condition);
        if let Some(message) = &clause.message {
            self.output.push_str(", ");
            self.unparse_expr_before_block(message);
        }
    }

    fn unparse_param(&mut self, param: &Param) {
        self.emit_inline_attrs(&param.attrs);
        if let Some(self_form) = self_param_shorthand(param) {
            self.output.push_str(self_form);
            return;
        }
        self.emit_kw_if(param.is_mut, "mut ");
        self.output.push_str(&param.name);
        self.output.push_str(": ");
        self.unparse_type(&param.ty);
        // Default expressions are effect-free (enforced by the analyzer), so
        // they typically have no comments to preserve. We still go through the
        // comment-aware `unparse_expr` to keep behavior consistent with bodies.
        if let Some(default) = &param.default {
            self.output.push_str(" = ");
            self.unparse_expr(default);
        }
    }

    fn unparse_attribute(&mut self, attr: &Attribute) {
        unparse_attribute_into(attr, &mut self.output);
    }

    fn unparse_struct(&mut self, s: &StructDecl) {
        self.emit_outer_attrs(s.id, &s.attrs);
        self.emit_decl_keyword(s.visibility, s.is_export);

        self.emit_kw_if(s.is_affine, "affine ");
        self.output.push_str("struct ");
        self.output.push_str(&s.name);
        self.unparse_generic_params(&s.type_params);

        self.with_braced_body(s.span, s.fields.first().map(|f| f.span), |this| {
            for field in &s.fields {
                this.emit_member(field.id, field.span, &field.attrs, |this| {
                    this.unparse_struct_field(field);
                });
            }
        });
    }

    fn unparse_struct_field(&mut self, field: &StructField) {
        self.emit_visibility(field.visibility);
        self.output.push_str(&field.name);
        self.output.push_str(": ");
        self.unparse_type(&field.ty);
        if let Some(default) = &field.default {
            self.output.push_str(" = ");
            self.unparse_expr(default);
        }
        self.output.push(',');
    }

    /// `A + B<Item = i32>` — the shared rendering of every `+`-joined bound
    /// list: generic-parameter bounds, associated-type bounds, supertraits.
    fn unparse_trait_bounds(&mut self, bounds: &[TraitBound]) {
        self.comma_sep_with(" + ", bounds, |s, bound| {
            if let Some(sig) = &bound.fn_signature {
                unparse_fn_type_into(sig, &mut s.output);
            } else {
                s.output.push_str(&bound.written_name());
                unparse_bound_arguments_into(bound, &mut s.output);
            }
        });
    }

    /// Unparse generic type parameters: `<T, U: Ord>`
    fn unparse_generic_params(&mut self, params: &[GenericParam]) {
        if written_params(params).next().is_none() {
            return;
        }
        self.delimited("<", ">", written_params(params), |s, param| {
            s.emit_inline_attrs(&param.attrs);
            s.emit_kw_if(param.is_affine, "affine ");
            s.emit_kw_if(param.is_effect, "effect ");
            s.emit_kw_if(param.is_pack, "..");
            s.output.push_str(&param.name);
            if !param.bounds.is_empty() {
                s.output.push_str(": ");
                s.unparse_trait_bounds(&param.bounds);
            }
            if let Some(default_type) = &param.default {
                s.output.push_str(" = ");
                s.unparse_type(default_type);
            }
        });
    }

    fn unparse_enum(&mut self, e: &EnumDecl) {
        self.emit_outer_attrs(e.id, &e.attrs);
        self.emit_decl_keyword(e.visibility, e.is_export);

        self.output.push_str("enum ");
        self.output.push_str(&e.name);
        self.unparse_generic_params(&e.type_params);

        self.with_braced_body(e.span, e.cases.first().map(|c| c.span), |this| {
            for case in &e.cases {
                this.emit_member(case.id, case.span, &case.attrs, |this| {
                    this.unparse_enum_case(case);
                });
            }
        });
    }

    fn unparse_enum_case(&mut self, case: &EnumCase) {
        self.output.push_str(&case.name);
        self.output.push(',');
    }

    fn unparse_variant(&mut self, v: &VariantDecl) {
        self.emit_outer_attrs(v.id, &v.attrs);
        self.emit_decl_keyword(v.visibility, v.is_export);

        self.emit_kw_if(v.is_affine, "affine ");
        self.output.push_str("variant ");
        self.output.push_str(&v.name);
        self.unparse_generic_params(&v.type_params);

        self.with_braced_body(v.span, v.cases.first().map(|c| c.span), |this| {
            for case in &v.cases {
                this.emit_member(case.id, case.span, &case.attrs, |this| {
                    this.unparse_variant_case(case);
                });
            }
        });
    }

    fn unparse_variant_case(&mut self, case: &VariantCase) {
        self.output.push_str(&case.name);
        if let Some(payload) = &case.payload {
            self.output.push('(');
            self.unparse_type(payload);
            self.output.push(')');
        }
        self.output.push(',');
    }

    fn unparse_flags(&mut self, f: &FlagsDecl) {
        self.emit_outer_attrs(f.id, f.attributes.as_deref().unwrap_or(&[]));
        self.emit_decl_keyword(f.visibility, f.is_export);

        self.output.push_str("flags ");
        self.output.push_str(&f.name);

        self.with_braced_body(f.span, f.flags.first().map(|flag| flag.span), |this| {
            for flag in &f.flags {
                this.emit_member(flag.id, flag.span, &flag.attrs, |this| {
                    this.output.push_str(&flag.name);
                    this.output.push(',');
                });
            }
        });
    }

    fn unparse_tuple_type_decl(&mut self, d: &TupleTypeDecl) {
        self.emit_outer_attrs(d.id, &d.attrs);
        self.emit_visibility(d.visibility);
        self.output.push_str("type ");
        self.unparse_type(&d.head);
        self.output.push_str(";\n");
    }

    fn unparse_builtin_type_decl(&mut self, d: &BuiltinTypeDecl) {
        self.emit_outer_attrs(d.id, &d.attrs);
        self.emit_visibility(d.visibility);
        self.output.push_str("type ");
        self.output.push_str(&d.name);
        self.unparse_generic_params(&d.type_params);
        self.output.push_str(";\n");
    }

    fn unparse_newtype(&mut self, t: &Newtype) {
        self.emit_outer_attrs(t.id, &t.attrs);
        self.emit_decl_keyword(t.visibility, t.is_export);
        self.output.push_str("type ");
        self.output.push_str(&t.name);
        self.unparse_generic_params(&t.type_params);
        self.output.push_str(" = ");
        self.unparse_type(&t.ty);
        self.output.push_str(";\n");
    }

    /// Output an inherent impl type with type param bounds inlined into type args.
    /// E.g.: `impl<T: Ord> List<T>` → `impl List<T: Ord>`
    fn unparse_impl(&mut self, i: &ImplBlock) {
        self.emit_outer_attrs(i.id, &i.attrs);
        self.output.push_str("impl");

        // Always emit explicit type params: `impl<T> Foo<T>`, not compact `impl Foo<T>`
        self.unparse_generic_params(&i.type_params);

        if let Some(trait_type) = &i.trait_type {
            self.output.push(' ');
            self.unparse_type(trait_type);
            self.output.push_str(" for ");
        } else {
            self.output.push(' ');
        }
        self.unparse_type(&i.ty);

        if i.is_synthesize_request {
            self.output.push_str(";\n");
            return;
        }

        let members = in_source_order(
            i.associated_types
                .iter()
                .map(Member::Bound)
                .chain(i.constants.iter().map(Member::Const))
                .chain(i.methods.iter().map(Member::Method)),
        );
        self.with_braced_body(i.span, members.first().map(Member::span), |this| {
            for member in &members {
                this.unparse_member(member, None);
            }

            if let Some(rest) = i.rest {
                if members.last().is_some_and(Member::is_method) {
                    this.output.push('\n');
                }
                this.write_indent();
                this.output.push_str(match rest.kind {
                    RestClause::Trap => "..trap\n",
                    RestClause::Forward => "..forward\n",
                });
            }
        });
    }

    fn unparse_trait(&mut self, t: &TraitDecl) {
        self.emit_outer_attrs(t.id, &t.attrs);
        self.emit_visibility(t.visibility);

        self.emit_kw_if(t.is_affine, "affine ");
        self.output.push_str("trait ");
        self.output.push_str(&t.name);
        self.unparse_generic_params(&t.type_params);
        if !t.supertraits.is_empty() {
            self.output.push_str(": ");
            self.unparse_trait_bounds(&t.supertraits);
        }
        unparse_trait_head_into(&t.head, &mut self.output);

        let members = in_source_order(
            t.associated_types.iter().map(Member::Declared).chain(
                t.methods
                    .iter()
                    .filter(|m| !m.is_contract_holder())
                    .map(Member::Method),
            ),
        );
        self.with_braced_body(t.span, members.first().map(Member::span), |this| {
            for member in &members {
                this.unparse_member(member, Some(t));
            }
        });
    }

    /// One member of a trait or an impl body, its leading comments and blank
    /// lines with it. A trait's method takes its clauses from the trait's
    /// holder of them.
    fn unparse_member(&mut self, member: &Member<'_>, trait_: Option<&TraitDecl>) {
        let (id, span, attrs) = (member.id(), member.span(), member.attrs());
        match member {
            Member::Declared(assoc) => self.emit_member(id, span, attrs, |this| {
                this.emit_kw_if(assoc.is_affine, "affine ");
                this.output.push_str("type ");
                this.output.push_str(&assoc.name);
                this.unparse_generic_params(&assoc.type_params);
                if !assoc.bounds.is_empty() {
                    this.output.push_str(": ");
                    this.unparse_trait_bounds(&assoc.bounds);
                }
                this.output.push(';');
            }),
            Member::Bound(assoc) => self.emit_member(id, span, attrs, |this| {
                this.output.push_str("type ");
                this.output.push_str(&assoc.name);
                this.unparse_generic_params(&assoc.type_params);
                this.output.push_str(" = ");
                this.unparse_type(&assoc.ty);
                this.output.push(';');
            }),
            Member::Const(constant) => self.emit_member(id, span, attrs, |this| {
                this.emit_visibility(constant.visibility);
                this.output.push_str("const ");
                this.output.push_str(&constant.name);
                this.output.push_str(": ");
                this.unparse_type(&constant.ty);
                this.output.push_str(" = ");
                this.unparse_expr(&constant.value);
                this.output.push(';');
            }),
            Member::Method(method) => {
                self.open_method(method);
                match trait_ {
                    Some(t) => {
                        let contracts: Vec<&AssertStmt> =
                            t.method_contracts(&method.name).collect();
                        self.unparse_function_with_contracts(method, &contracts);
                    }
                    None => self.unparse_function(method),
                }
                self.close_method(method);
            }
        }
    }

    fn unparse_interface(&mut self, e: &InterfaceDecl) {
        self.emit_outer_attrs(e.id, &e.attrs);
        self.emit_visibility(e.visibility);

        self.output.push_str("interface ");
        self.output.push_str(&e.name);

        self.with_braced_body(e.span, e.methods.first().map(|m| m.span), |this| {
            this.unparse_methods(&e.methods);
        });
    }

    fn unparse_resource(&mut self, r: &ResourceDecl) {
        self.emit_outer_attrs(r.id, &r.attrs);
        self.emit_visibility(r.visibility);

        self.output.push_str("resource ");
        self.output.push_str(&r.name);
        self.unparse_generic_params(&r.type_params);
        if let Some(parent) = &r.parent {
            self.output.push_str(" extends ");
            self.unparse_type(parent);
        }

        if r.methods.is_empty() {
            self.output.push_str(";\n");
            return;
        }

        self.with_braced_body(r.span, r.methods.first().map(|m| m.span), |this| {
            this.unparse_methods(&r.methods);
        });
    }

    /// An interface's or a resource's methods, one member each.
    fn unparse_methods(&mut self, methods: &[Function]) {
        for method in methods {
            self.open_method(method);
            self.unparse_function(method);
            self.close_method(method);
        }
    }

    /// [`Self::open_member`] for `method`, and the blank lines above it.
    fn open_method(&mut self, method: &Function) {
        self.open_member(
            method.id,
            method.span.start,
            &method.attrs,
            Unit::of_function(method),
        );
        self.emit_blank_lines_to(
            effective_start_line(&method.attrs, method.span.line),
            Unit::of_function(method),
        );
    }

    fn close_method(&mut self, method: &Function) {
        self.last_source_line = method.span.end_line();
        self.last_unit = Some(Unit::of_function(method));
    }

    fn unparse_world(&mut self, w: &WorldDecl) {
        self.emit_outer_attrs(w.id, &w.attrs);
        self.emit_visibility(w.visibility);

        self.output.push_str("world ");
        self.output.push_str(&w.name);

        let first_entry = w
            .imports
            .iter()
            .map(|imp| imp.span)
            .chain(w.exports.iter().map(WorldExport::span))
            .min_by_key(|span| span.start);
        self.with_braced_body(w.span, first_entry, |this| {
            for imp in &w.imports {
                this.world_entry(w.span, imp.span, |this| {
                    this.output.push_str("import ");
                    this.output.push_str(&imp.interface.name);
                });
            }

            for exp in &w.exports {
                match exp {
                    WorldExport::Interface(iface) => this.world_entry(w.span, iface.span, |this| {
                        this.output.push_str("export ");
                        this.output.push_str(&iface.interface.name);
                    }),
                    WorldExport::Function(func) => this.world_entry(w.span, func.span, |this| {
                        this.output.push_str("export ");
                        this.emit_kw_if(func.is_async, "async ");
                        this.output.push_str("fn ");
                        this.output.push_str(&func.name);
                        this.delimited_params(&func.params, func.params_span, |s| {
                            if let Some(ret) = &func.return_type
                                && !ret.is_unit()
                            {
                                s.output.push_str(" -> ");
                                s.unparse_type(ret);
                            }
                        });
                    }),
                }
            }
        });
    }

    /// One entry of the world at `world`, ending in `;`. An entry has no id to
    /// hold comments, so the ones before it and on its line are found by
    /// position.
    fn world_entry<F: FnOnce(&mut Self)>(&mut self, world: Span, span: Span, body: F) {
        let unit = Unit::Item { braced: false };
        self.flush_comments_in(world.start, span.start, Spacing::KeepBlankLines);
        self.emit_blank_lines_to(span.line, unit);
        self.write_indent();
        body(self);
        self.output.push(';');
        self.emit_line_end_comments(span, None, world.end);
        self.output.push('\n');
        self.last_source_line = span.end_line();
        self.last_unit = Some(unit);
    }

    fn unparse_test(&mut self, t: &TestDecl) {
        self.emit_outer_attrs(t.id, &t.attributes);
        self.output.push_str("test");
        if let Some(name) = &t.name {
            self.output.push(' ');
            self.output.push_str(&name.as_written());
        }
        self.braced_block(t.span.start, &t.body);
        self.output.push('\n');
    }

    fn unparse_global(&mut self, g: &GlobalDecl) {
        self.emit_outer_attrs(g.id, &g.attributes);
        self.emit_visibility(g.visibility);
        self.output.push_str("global ");
        self.emit_kw_if(g.mutable, "mut ");
        self.output.push_str(&g.name);
        self.output.push_str(": ");
        self.unparse_type(&g.ty);
        self.output.push_str(" = ");
        self.unparse_expr(&g.initializer);
        self.output.push_str(";\n");
    }

    fn unparse_type(&mut self, ty: &Type) {
        unparse_type_into(ty, &mut self.output);
    }

    /// `block`'s statements, taking no comment written before `floor`.
    fn unparse_block(&mut self, block: &Block, floor: u32) {
        let saved_line = self.last_source_line;
        self.last_source_line = block.span.line;
        self.last_unit = None;

        for stmt in &block.stmts {
            if stmt.as_contract().is_some() {
                continue;
            }
            let stmt_span = get_stmt_span(stmt);
            let stmt_id = stmt.id();
            // Whatever the statements before this one had no slot for. Flushing
            // at the next boundary rather than at the previous statement's end
            // puts the comment where the next parse will read it — as this
            // statement's leading trivia — so the output is a fixed point.
            self.flush_comments_in(
                floor,
                self.leading_start(stmt_id, stmt_span.start),
                Spacing::KeepBlankLines,
            );
            let (attrs, owner): (&[Attribute], Unit) = match stmt {
                Stmt::Let(l) => (&l.attrs, Unit::Other),
                Stmt::Item(item) => (item.attrs(), Unit::of_item(item)),
                _ => (&[], Unit::Other),
            };
            self.emit_leading_for(stmt_id, attrs, owner);
            // `unparse_item` spaces a local item as it does a module's, anchored
            // on its attributes.
            let is_item = matches!(stmt, Stmt::Item(_));
            if !is_item {
                self.emit_blank_lines_to(stmt_span.line, Unit::Other);
            }
            self.unparse_stmt(stmt);
            self.emit_trailing_for(stmt_id);
            self.last_source_line = stmt_span.end_line();
            if !is_item {
                self.last_unit = Some(Unit::Other);
            }
        }

        // Comments that landed after the last stmt but before the closing brace
        // would otherwise be dropped — flush them here.
        self.emit_inner_tail_for(block.id);
        self.flush_comments_in(floor, block.span.end, Spacing::Tight);

        self.last_source_line = saved_line.max(block.span.end_line());
    }

    fn unparse_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let(l) => self.unparse_let(l),
            Stmt::Expr(e) => self.unparse_expr_stmt(e),
            Stmt::Return(r) => self.unparse_return(r),
            Stmt::TaskReturn(tr) => self.unparse_task_return(tr),
            Stmt::If(i) => {
                self.write_indent();
                self.unparse_if_stmt(i);
            }
            Stmt::While(w) => self.unparse_while(w),
            Stmt::For(f) => self.unparse_for(f),
            Stmt::ForOf(f) => self.unparse_for_of(f),
            Stmt::Loop(l) => self.unparse_loop(l),
            Stmt::Match(m) => self.unparse_match_stmt(m),
            Stmt::Break(b) => self.unparse_break(b),
            Stmt::Continue(_) => self.unparse_continue(),
            Stmt::Assert(a) => self.unparse_assert(a),
            Stmt::LabeledBlock(lb) => self.unparse_labeled_block(lb),
            Stmt::Item(item) => self.unparse_item(item),
            // The formatter is fail-fast on syntax errors, so this placeholder
            // is never reached; emit nothing to keep the match total.
            Stmt::Error(_) => {}
        }
    }

    fn unparse_labeled_block(&mut self, lb: &LabeledBlockStmt) {
        self.write_indent();
        self.output.push_str(&lb.label.name);
        self.output.push(':');
        self.braced_block(lb.span.start, &lb.block);
        self.output.push('\n');
    }

    fn unparse_let(&mut self, l: &LetStmt) {
        self.emit_outer_attrs(l.id, &l.attrs);
        self.output.push_str("let ");

        if l.is_mut {
            self.output.push_str("mut ");
        }

        // A name has nowhere to wrap, so all of it follows on the line.
        let follows = match &l.value {
            Some(Expr::Ident(ident)) => " = ;".len() + ident.name.len(),
            _ => " =".len(),
        };
        self.with_reserved_width(follows, |s| s.unparse_pattern(&l.pattern));

        if let Some(ty) = &l.ty {
            self.output.push_str(": ");
            self.unparse_type(ty);
        }

        if let Some(ref v) = l.value {
            self.output.push_str(" = ");
            // A block comment between `=` and the value annotates the value, so
            // it stays there rather than moving into whatever the value is.
            self.emit_inline_comments_in(l.span.start, v.span().start);
            self.unparse_expr(v);
        }
        if let Some(else_block) = &l.else_block {
            self.output.push_str(" else");
            self.braced_block(l.span.start, else_block);
        }
        self.output.push_str(";\n");
    }

    fn unparse_expr_stmt(&mut self, e: &ExprStmt) {
        self.write_indent();
        self.with_parens_if(expr_stmt_needs_parens(&e.expr), |s| s.unparse_expr(&e.expr));
        self.output.push_str(";\n");
    }

    fn unparse_return(&mut self, r: &ReturnStmt) {
        self.write_indent();
        self.output.push_str(r.keyword.as_str());
        if let Some(value) = &r.value {
            self.output.push(' ');
            self.emit_inline_comments_in(r.span.start, value.span().start);
            self.unparse_expr(value);
        }
        self.output.push_str(";\n");
    }

    fn unparse_task_return(&mut self, tr: &TaskReturnStmt) {
        self.write_indent();
        self.output.push_str("task return ");
        self.unparse_expr(&tr.value);
        self.output.push_str(";\n");
    }

    /// An if statement from its `if` on: the indent is the caller's, so an
    /// `else if` continues the line its `else` is on.
    fn unparse_if_stmt(&mut self, i: &IfExpr) {
        self.output.push_str("if ");
        self.with_reserved_width(" {".len(), |s| s.unparse_condition(&i.condition));
        self.braced_block(i.span.start, &i.then_block);

        if let Some(else_block) = &i.else_block {
            if else_block.stmts.len() == 1
                && let Stmt::If(nested_if) = &else_block.stmts[0]
                && self.else_if_has_no_comment(&i.then_block, else_block, nested_if.span)
            {
                self.output.push_str(" else ");
                self.unparse_if_stmt(nested_if);
                return;
            }
            self.output.push_str(" else");
            self.braced_block(i.then_block.span.end, else_block);
        }

        self.output.push('\n');
    }

    fn unparse_condition(&mut self, cond: &Condition) {
        match cond {
            Condition::Expr(expr) => {
                self.unparse_expr_before_block(expr);
            }
            Condition::LetChain { elements, .. } => {
                for elem in elements {
                    self.restrict_struct_literals(elem.expr());
                }
                let snap = self.snapshot();
                self.comma_sep_with(" && ", elements, Self::unparse_chain_element);
                if !self.is_one_line_since(snap) {
                    self.rollback(snap);
                    self.unparse_chain_multiline(
                        "&&",
                        elements,
                        |s, elem, _| s.unparse_chain_element(elem),
                        |elem| tail_call_span_start(elem.expr()),
                    );
                }
            }
        }
    }

    fn unparse_chain_element(&mut self, elem: &ConditionElement) {
        if let ConditionElement::Let { pattern, .. } = elem {
            self.output.push_str("let ");
            self.unparse_pattern(pattern);
            self.output.push_str(" = ");
        }
        let expr = elem.expr();
        self.with_parens_if(chain_operand_needs_parens(expr), |s| s.unparse_expr(expr));
    }

    fn unparse_while(&mut self, w: &WhileStmt) {
        self.write_indent();
        self.output.push_str("while ");
        self.with_reserved_width(" {".len(), |s| s.unparse_condition(&w.condition));
        self.braced_block(w.span.start, &w.body);
        self.output.push('\n');
    }

    fn unparse_for(&mut self, f: &ForStmt) {
        self.write_indent();
        self.output.push_str("for ");

        if let Some(init) = &f.init {
            self.unparse_for_init(init);
        }
        self.output.push_str("; ");

        if let Some(cond) = &f.condition {
            self.unparse_condition(cond);
        }
        self.output.push_str("; ");

        if let Some(update) = &f.update {
            self.unparse_expr_before_block(update);
        }

        self.braced_block(f.span.start, &f.body);
        self.output.push('\n');
    }

    fn unparse_for_of(&mut self, f: &ForOfStmt) {
        self.write_indent();
        self.output.push_str("for let ");

        if f.is_mut {
            self.output.push_str("mut ");
        }

        self.unparse_pattern(&f.binding);
        self.output.push_str(" of ");
        self.unparse_expr_before_block(&f.iterable);
        self.braced_block(f.span.start, &f.body);
        self.output.push('\n');
    }

    fn unparse_for_init(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let(l) => {
                self.output.push_str("let ");
                if l.is_mut {
                    self.output.push_str("mut ");
                }
                self.unparse_pattern(&l.pattern);
                if let Some(ty) = &l.ty {
                    self.output.push_str(": ");
                    self.unparse_type(ty);
                }
                if let Some(ref v) = l.value {
                    self.output.push_str(" = ");
                    self.unparse_expr(v);
                }
            }
            Stmt::Expr(e) => {
                self.unparse_expr(&e.expr);
            }
            _ => {}
        }
    }

    fn unparse_loop(&mut self, l: &LoopStmt) {
        self.write_indent();
        self.output.push_str("loop");
        self.braced_block(l.span.start, &l.body);
        self.output.push('\n');
    }

    fn unparse_match_stmt(&mut self, m: &MatchExpr) {
        self.write_indent();
        self.unparse_match_multiline(m);
        self.output.push('\n');
    }

    fn unparse_break(&mut self, b: &BreakStmt) {
        self.write_indent();
        self.output.push_str("break");
        if let Some(label) = b.label_name() {
            self.output.push(' ');
            self.output.push_str(label);
            if let Some(value) = &b.value {
                self.output.push_str(": ");
                self.unparse_expr(value);
            }
        }
        self.output.push_str(";\n");
    }

    fn unparse_continue(&mut self) {
        self.write_indent();
        self.output.push_str("continue;\n");
    }

    fn unparse_assert(&mut self, a: &AssertStmt) {
        self.write_indent();
        self.output.push_str("assert ");
        self.unparse_expr(&a.condition);
        if let Some(msg) = &a.message {
            self.output.push_str(", ");
            self.unparse_expr(msg);
        }
        self.output.push_str(";\n");
    }

    fn unparse_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Ident(i) => {
                if let Some((prefix, suffix)) = prefix_turbofish_split(i) {
                    self.output.push_str(prefix);
                    self.unparse_turbofish(&i.type_args);
                    self.output.push_str("::");
                    self.output.push_str(suffix);
                } else {
                    let renamed = self.renames.and_then(|renames| renames.get(&i.id));
                    self.output.push_str(renamed.unwrap_or(&i.name));
                    self.unparse_turbofish(&i.type_args);
                }
            }
            Expr::Literal(l) => self.unparse_literal(&l.value),
            Expr::Binary(b) => self.unparse_binary(b),
            Expr::Unary(u) => self.unparse_unary(u),
            Expr::Assign(a) => self.unparse_assign(a),
            Expr::CompoundAssign(ca) => self.unparse_compound_assign(ca),
            Expr::ComparisonChain(chain) => self.unparse_comparison_chain(chain),
            Expr::Call(c) => self.unparse_call(c),
            Expr::MethodCall(m) => self.unparse_method_call(m),
            Expr::StaticMethodCall(s) => self.unparse_static_method_call(s),
            Expr::FieldAccess(f) => self.unparse_field_access(f),
            Expr::Index(i) => self.unparse_index(i),
            // A closure's or a match arm's body, printed apart from the head
            // `unparse_body` prints it after.
            Expr::Block(b) => {
                self.output.push_str("{\n");
                self.block_rest(b, b.span.start);
            }
            Expr::If(i) => self.unparse_if_expr(i),
            Expr::Match(m) => self.unparse_match(m),
            Expr::Matches(m) => self.unparse_matches(m),
            Expr::Closure(c) => self.unparse_closure(c),
            Expr::TemplateString(t) => self.unparse_template_string(t),
            Expr::TaggedTemplate(t) => {
                self.unparse_expr(&t.tag);
                self.unparse_template_string(&t.template);
            }
            Expr::Cast(c) => self.unparse_cast(c),
            Expr::StructLiteral(s) => self.unparse_struct_literal(s),
            Expr::TupleLiteral(t) => self.unparse_bracketed(&t.elements, t.span),
            Expr::TupleComprehension(c) => self.unparse_tuple_comprehension(c),
            Expr::LabeledBlock(lb) => self.unparse_labeled_block_expr(lb),
            Expr::TryOp(qm) => {
                self.unparse_postfix_base(&qm.expr);
                self.output.push('?');
            }
            Expr::Spread(inner, _) => {
                self.output.push_str("..");
                self.unparse_expr(inner);
            }
            Expr::Range(range) => {
                self.unparse_expr(&range.start);
                self.output.push_str(range.kind.operator());
                self.unparse_expr(&range.end);
            }
            Expr::WithHandler(w) => self.unparse_with_handler(w),
            // The formatter is fail-fast on syntax errors, so this placeholder
            // is never reached; emit nothing to keep the match total.
            Expr::Error(_) => {}
        }
    }

    fn unparse_with_handler(&mut self, w: &WithHandlerExpr) {
        self.output.push_str("with ");
        self.comma_sep(&w.handlers, |s, binding| {
            if let Some(effect) = &binding.effect {
                s.unparse_type(effect);
                s.output.push_str(" => ");
            }
            s.unparse_expr(&binding.handler);
        });
        self.output.push_str(" do");
        self.braced_block(w.span.start, &w.body);
    }

    fn unparse_matches(&mut self, m: &MatchesExpr) {
        self.with_parens_if(matches_scrutinee_needs_parens(&m.expr), |s| {
            s.unparse_expr(&m.expr);
        });
        self.output.push_str(" matches { ");
        self.unparse_pattern(&m.pattern);
        if let Some(guard) = &m.guard {
            self.output.push_str(" && ");
            self.unparse_expr(guard);
        }
        self.output.push_str(" }");
    }

    fn unparse_labeled_block_expr(&mut self, lb: &LabeledBlockExpr) {
        self.output.push_str(&lb.label.name);
        self.output.push(':');
        self.braced_block(lb.span.start, &lb.block);
    }

    /// `[for let v of tuple { expr }]` — always one line: the body is a single
    /// expression, so there is nothing to break across lines.
    fn unparse_tuple_comprehension(&mut self, c: &TupleComprehensionExpr) {
        self.output.push_str("[for let ");
        self.unparse_pattern(&c.binding);
        self.output.push_str(" of ");
        self.unparse_expr_before_block(&c.iterable);
        // A comment anywhere in the comprehension forces the body onto its own
        // line; the one-line form has no slot for one and would drop it.
        if self.has_comment_in_range(c.span.start, c.span.end) {
            let body = c.body.span().start;
            let floor = self
                .open_brace_between(c.span.start, c.iterable.span().end, body)
                .map_or(body, |brace| brace.end);
            self.indent_level += 1;
            self.flush_comments_in(floor, body, Spacing::Tight);
            self.write_indent();
            self.unparse_expr(&c.body);
            self.output.push('\n');
            self.flush_comments_in(floor, c.span.end, Spacing::Tight);
            self.indent_level -= 1;
            self.write_indent();
            self.output.push_str("}]");
            return;
        }
        self.output.push_str(" { ");
        self.unparse_expr(&c.body);
        self.output.push_str(" }]");
    }

    /// `[e0, e1, …]`, a tuple literal or a destructuring assignment's places.
    fn unparse_bracketed(&mut self, elements: &[Expr], span: Span) {
        let has_comment = self.has_comment_in_range(span.start, span.end);
        // An empty array still has an interior a comment can sit in, and `[]`
        // has no room for one.
        if elements.is_empty() && !has_comment {
            self.output.push_str("[]");
            return;
        }

        // The wrapping rules are docs/formatter.md's. A comment forces the
        // wrapped form too: the inline and packed forms have no slot for one.
        let has_container = elements.iter().any(expr_is_container);
        let call_elems = elements.iter().filter(|e| contains_call(e)).count();
        if !has_comment && !has_container && call_elems <= 1 {
            let snap = self.snapshot();
            self.delimited("[", "]", elements, Unparser::unparse_expr);
            if self.is_one_line_since(snap) {
                return;
            }
            self.rollback(snap);
        }

        // Leading comments are emitted positionally (by source span) because a
        // comment before a container element attaches to that element's *head*
        // node, not to the element expression's own id.
        if has_comment || has_container || call_elems > 0 {
            self.emit_entries_per_line(
                ["[", "]"],
                span,
                elements,
                |e| (e.span(), Trailing::Of(e.id())),
                Unparser::unparse_expr,
            );
            return;
        }
        self.emit_fill_bracketed(elements);
    }

    /// Emit elements in `[\n … \n]` block form, packing as many per line as fit
    /// within `MAX_LINE_WIDTH`. The last element carries a trailing comma.
    fn emit_fill_bracketed(&mut self, elements: &[Expr]) {
        self.per_line_opens.push(self.output.len());
        self.output.push_str("[\n");
        self.indent_level += 1;
        self.write_indent();

        for (i, elem) in elements.iter().enumerate() {
            if i == 0 {
                self.unparse_expr(elem);
                continue;
            }

            // Pack onto the current line; fall back to a new line on overflow.
            let snap = self.snapshot();
            self.output.push_str(", ");
            self.unparse_expr(elem);
            if self.exceeds_width_since(snap) {
                self.rollback(snap);
                self.output.push_str(",\n");
                self.write_indent();
                self.unparse_expr(elem);
            }
        }

        self.output.push_str(",\n");
        self.indent_level -= 1;
        self.write_indent();
        self.output.push(']');
    }

    fn unparse_literal(&mut self, lit: &Literal) {
        match lit {
            Literal::Number(repr) => self.output.push_str(repr),
            Literal::String(raw, quote) => {
                self.output
                    .push_str(&quote.write("", Delimiter::Quote, raw));
            }
            Literal::Bytes(raw, quote) => {
                self.output
                    .push_str(&quote.write("b", Delimiter::Quote, raw));
            }
            Literal::Byte(raw) => {
                self.output.push_str("b'");
                self.output.push_str(raw);
                self.output.push('\'');
            }
            Literal::Char(raw) => {
                self.output.push('\'');
                self.output.push_str(raw);
                self.output.push('\'');
            }
            Literal::Bool(b) => self.output.push_str(if *b { "true" } else { "false" }),
            Literal::Null => self.output.push_str("null"),
            Literal::Unit => self.output.push_str("()"),
            Literal::LocationFile => self.output.push_str("#file"),
            Literal::LocationLine => self.output.push_str("#line"),
            Literal::LocationFunction => self.output.push_str("#function"),
            Literal::DataSection => self.output.push_str("#data"),
            Literal::IncludeStr(path) => {
                self.output
                    .push_str(&format!("#include_str({})", path.as_written()));
            }
            Literal::IncludeBytes(path) => {
                self.output
                    .push_str(&format!("#include_bytes({})", path.as_written()));
            }
        }
    }

    fn unparse_binary(&mut self, b: &BinaryExpr) {
        if b.op.is_short_circuit() {
            let snap = self.snapshot();
            self.unparse_binary_inline(b);
            if self.is_one_line_since(snap) {
                return;
            }
            self.rollback(snap);
            self.unparse_logical_chain_multiline(b);
            return;
        }
        self.unparse_binary_inline(b);
    }

    fn unparse_binary_inline(&mut self, b: &BinaryExpr) {
        self.with_parens_if(needs_parens(&b.left, b.op, true), |s| {
            s.unparse_expr(&b.left);
        });

        self.output.push(' ');
        self.output.push_str(binary_op_str(b.op));
        self.output.push(' ');

        self.with_parens_if(needs_parens(&b.right, b.op, false), |s| {
            s.unparse_expr(&b.right);
        });
    }

    fn unparse_logical_chain_multiline(&mut self, b: &BinaryExpr) {
        let parts = collect_logical_chain_binary(b);
        self.unparse_chain_multiline(
            binary_op_str(b.op),
            &parts,
            |s, part, first| {
                s.with_parens_if(needs_parens(part, b.op, first), |s| s.unparse_expr(part));
            },
            |part| tail_call_span_start(part),
        );
    }

    /// `parts` joined by `op`, each after the first on a line of its own that
    /// `op` starts. `render` draws a part, told whether it is the first, and
    /// `tail_call` names the call a part ends with. The chain renders a part
    /// more than once to try another width, and every attempt must render it
    /// the same.
    fn unparse_chain_multiline<T>(
        &mut self,
        op: &str,
        parts: &[T],
        render: impl Fn(&mut Self, &T, bool),
        tail_call: impl Fn(&T) -> Option<u32>,
    ) {
        self.chain_breaks.push(self.block_depth);
        render(self, &parts[0], true);

        for (i, part) in parts[1..].iter().enumerate() {
            self.output.push('\n');
            // The operand's line is one level in from the chain, and it stays
            // that way while the operand renders: what the operand wraps has to
            // indent from the line it is on, not from the chain's own level.
            self.indent_level += 1;
            self.write_indent();
            self.output.push_str(op);
            self.output.push(' ');
            let snap = self.snapshot();
            render(self, part, false);

            // The last operand ends the chain, so the caller's ` {` lands on
            // its line. Measure that line once the operand is rendered — only
            // then is it known whether the operand ends it — and wrap the call
            // that ends the line when the two together do not fit.
            let last = i + 2 == parts.len();
            if last
                && self.last_line_exceeds_reserved()
                && let Some(tail) = tail_call(part)
            {
                self.rollback(snap);
                self.force_wrap = Some(tail);
                render(self, part, false);
                self.force_wrap = None;
                // Wrapping the tail is worth it only if it bought the line
                // back. A tail whose own arguments overflow leaves it over
                // either way, and the compact form is the better of the two.
                if self.last_line_exceeds_reserved() {
                    self.rollback(snap);
                    render(self, part, false);
                }
            }
            self.indent_level -= 1;
        }
    }

    fn unparse_unary(&mut self, u: &UnaryExpr) {
        self.output.push_str(unary_op_str(u.op));

        // "- -5", not "--5". "&&x" needs no space: the parser splits `&&`.
        let needs_space = matches!(
            (&u.op, &u.expr),
            (UnaryOp::Neg, Expr::Unary(inner)) if inner.op == UnaryOp::Neg
        );
        if needs_space {
            self.output.push(' ');
        }

        self.with_parens_if(unary_operand_needs_parens(u.op, &u.expr), |s| {
            s.unparse_expr(&u.expr);
        });
    }

    fn unparse_assign(&mut self, a: &AssignExpr) {
        match &a.target {
            AssignTarget::Place(target) => self.unparse_expr(target),
            AssignTarget::Destructuring { places, span } => self.unparse_bracketed(places, *span),
        }
        self.output.push_str(" = ");
        self.unparse_expr(&a.value);
    }

    fn unparse_compound_assign(&mut self, ca: &CompoundAssignExpr) {
        self.unparse_expr(&ca.target);
        self.output.push(' ');
        self.output.push_str(compound_op_str(ca.op));
        self.output.push(' ');
        self.unparse_expr(&ca.value);
    }

    fn unparse_comparison_chain(&mut self, chain: &ComparisonChainExpr) {
        self.with_parens_if(
            cast_before_lt(&chain.first, chain.comparisons.first()),
            |s| {
                s.unparse_expr(&chain.first);
            },
        );
        for (i, cmp) in chain.comparisons.iter().enumerate() {
            self.output.push(' ');
            self.output.push_str(binary_op_str(cmp.op));
            self.output.push(' ');
            let wrap = cast_before_lt(&cmp.right, chain.comparisons.get(i + 1));
            self.with_parens_if(wrap, |s| s.unparse_expr(&cmp.right));
        }
    }

    fn unparse_call(&mut self, c: &CallExpr) {
        self.with_parens_if(!binds_tighter_than(&c.callee, OperandSlot::Callee), |s| {
            s.unparse_expr(&c.callee);
        });
        self.unparse_turbofish(&c.type_args);
        self.unparse_call_args(&c.args, c.has_trailing_comma, c.span);
    }

    /// A chain of two or more calls stays on one line while it fits and the
    /// source wrote it on one. Otherwise each call takes a line of its own,
    /// before any call's arguments wrap: a chain that builds a tree then
    /// reads one call per line.
    fn unparse_method_call(&mut self, m: &MethodCallExpr) {
        let mut links = vec![m];
        while let Expr::MethodCall(inner) = &links[links.len() - 1].receiver {
            links.push(inner);
        }
        links.reverse();
        let base = &links[0].receiver;
        if links.len() == 1 {
            self.unparse_postfix_base(base);
            self.unparse_chain_link(m);
            return;
        }
        let source_broke = links
            .iter()
            .any(|link| link.receiver.span().end_line() < link.method_span.line);
        if !source_broke {
            let snap = self.snapshot();
            self.unparse_postfix_base(base);
            for link in &links {
                self.unparse_chain_link(link);
            }
            let first_line_end = self
                .added_since(snap)
                .find('\n')
                .map_or(self.output.len(), |nl| snap.output + nl);
            let first_line_broke = self.per_line_opens[snap.per_line_opens..]
                .iter()
                .any(|&open| open < first_line_end);
            if !first_line_broke && !self.exceeds_width_since(snap) {
                return;
            }
            self.rollback(snap);
        }
        self.chain_breaks.push(self.block_depth);
        self.unparse_postfix_base(base);
        self.indent_level += 1;
        for link in &links {
            self.output.push('\n');
            self.open_entry_line(link.receiver.span().end, link.method_span.start);
            self.unparse_chain_link(link);
        }
        self.indent_level -= 1;
    }

    /// `.method::<T>(args)`, one link of a chain.
    fn unparse_chain_link(&mut self, m: &MethodCallExpr) {
        self.output.push('.');
        self.output.push_str(&m.method);
        self.unparse_turbofish(&m.type_args);
        self.unparse_call_args(&m.args, m.has_trailing_comma, m.span);
    }

    fn unparse_static_method_call(&mut self, s: &StaticMethodCallExpr) {
        // The target is a path here, not an annotation, so its arguments are a
        // turbofish: an annotation's `Name<Args>::m()` re-parses as a chain of
        // comparisons. Both spellings a path can carry one on are written out.
        let args: &[Type] = match &s.target_type {
            Type::Generic(g) => {
                self.output.push_str(&g.name);
                &g.args
            }
            Type::NamespacedGeneric(n) => {
                self.output.push_str(&n.namespace);
                self.output.push_str("::");
                self.output.push_str(&n.name);
                &n.args
            }
            _ => {
                assert!(
                    s.self_type.is_none(),
                    "a `Self` binding is parsed on a turbofish head"
                );
                self.unparse_type(&s.target_type);
                &[]
            }
        };
        match &s.self_type {
            None => self.unparse_turbofish(args),
            Some(self_type) => {
                self.output.push_str("::<");
                for arg in args {
                    self.unparse_type(arg);
                    self.output.push_str(", ");
                }
                self.output.push_str("Self = ");
                self.unparse_type(self_type);
                self.output.push('>');
            }
        }
        self.output.push_str("::");
        self.output.push_str(&s.method);
        self.unparse_turbofish(&s.type_args);
        self.unparse_call_args(&s.args, s.has_trailing_comma, s.span);
    }

    /// Emit `::<T1, T2, ...>` turbofish; emits nothing if `args` is empty.
    fn unparse_turbofish(&mut self, args: &[Type]) {
        if args.is_empty() {
            return;
        }
        self.delimited("::<", ">", args, Unparser::unparse_type);
    }

    /// Emit `(args)`, one line per argument when the single-line form would
    /// overflow, wrap anyway, or leave a comment inside the call unplaced.
    /// `span` is the call expression's, so an empty argument list holding a
    /// comment wraps too. One holding none never does: wrapping it shortens
    /// nothing.
    fn unparse_call_args(&mut self, args: &[Expr], has_trailing_comma: bool, span: Span) {
        // Multiline-with-trailing-comma is requested explicitly by the source;
        // in that case we skip the single-line attempt entirely, as does a
        // caller that has measured the line and needs this call to wrap.
        let forced = self.force_wrap == Some(span.start);
        if forced {
            self.force_wrap = None;
        }
        if args.is_empty() || (!has_trailing_comma && !forced) {
            let snap = self.snapshot();
            self.emit_inline_call_args(args, span.start);
            if (args.is_empty() || !self.exceeds_width_since(snap))
                && !self.chain_broke_since(snap)
                && !self.has_comment_in_range(span.start, span.end)
            {
                return;
            }
            self.rollback(snap);
        }
        self.emit_entries_per_line(
            ["(", ")"],
            span,
            args,
            |a| (a.span(), Trailing::Of(a.id())),
            Unparser::unparse_expr,
        );
    }

    /// Single-line `(arg1, arg2, ...)` form. A block comment before an
    /// argument is emitted inline immediately before it, so `foo(/*x=*/1)`
    /// round-trips; anything else inside stays unplaced and the caller wraps.
    fn emit_inline_call_args(&mut self, args: &[Expr], open: u32) {
        self.output.push('(');
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                self.output.push_str(", ");
            }
            self.emit_inline_comments_in(open, arg.span().start);
            self.unparse_expr(arg);
        }
        self.output.push(')');
    }

    fn unparse_field_access(&mut self, f: &FieldAccessExpr) {
        self.unparse_postfix_base(&f.expr);
        self.output.push('.');
        self.output.push_str(&f.field);
    }

    fn unparse_index(&mut self, i: &IndexExpr) {
        if i.vouched.is_some() {
            self.output.push_str(unary_op_str(UnaryOp::Vouched));
        }
        self.unparse_postfix_base(&i.expr);
        self.output.push('[');
        self.unparse_expr(&i.index);
        self.output.push(']');
    }

    /// Emit a postfix base expression, wrapping in parens if needed.
    ///
    /// The postfix ops (`.`, `[]`, `()`) bind tightest, so a base spelled as
    /// anything looser keeps the parens the parser needs: `(*p)[i]` would
    /// otherwise read `*(p[i])`, and `(p as Point).x` would read the field
    /// access into the cast's *type*. Listed the other way round — the forms
    /// that need none are the postfix ones and the primaries — so a variant
    /// added later is parenthesized until someone says it need not be.
    fn unparse_postfix_base(&mut self, expr: &Expr) {
        self.with_parens_if(!binds_tighter_than(expr, OperandSlot::Postfix), |s| {
            s.unparse_expr(expr);
        });
    }

    /// A construct's `{ … }` body after the head starting at `head`: the brace,
    /// the statements one level in, and the `}`, with nothing after it.
    fn braced_block(&mut self, head: u32, b: &Block) {
        let floor = self.open_brace(head, b.span.start);
        self.block_rest(b, floor);
    }

    /// A closure's or a match arm's body after the head starting at `head`, a
    /// body other than a block in parentheses when `parens` says so.
    fn unparse_body(&mut self, head: u32, body: &Expr, parens: bool) {
        if let Expr::Block(b) = body {
            self.braced_block(head, b);
        } else {
            self.output.push(' ');
            self.with_parens_if(parens, |s| s.unparse_expr(body));
        }
    }

    /// A block after its `{` line: the statements one level in, and the `}`.
    fn block_rest(&mut self, b: &Block, floor: u32) {
        self.indent_level += 1;
        self.block_depth += 1;
        self.unparse_block(b, floor);
        self.block_depth -= 1;
        self.indent_level -= 1;
        self.write_indent();
        self.output.push('}');
    }

    fn unparse_if_expr(&mut self, i: &IfExpr) {
        if self.try_inline_if_expr(i) {
            return;
        }
        self.unparse_if_expr_multiline(i);
    }

    /// Try to format an if expression on a single line.
    /// Returns true if successful, false if it should fall back to multiline.
    fn try_inline_if_expr(&mut self, i: &IfExpr) -> bool {
        // Only eligible when: plain condition, else exists, both arms are single expressions,
        // and neither expression is a compound construct
        if matches!(i.condition, Condition::LetChain { .. }) {
            return false;
        }
        let Some(else_block) = &i.else_block else {
            return false;
        };
        // No else-if chains
        if else_block.stmts.len() == 1
            && matches!(
                &else_block.stmts[0],
                Stmt::Expr(ExprStmt {
                    expr: Expr::If(_),
                    ..
                })
            )
        {
            return false;
        }
        let Some(then_expr) = block_single_expr(&i.then_block) else {
            return false;
        };
        let Some(else_expr) = block_single_expr(else_block) else {
            return false;
        };
        if !is_inline_safe_expr(then_expr) || !is_inline_safe_expr(else_expr) {
            return false;
        }
        // The one-line form has no slot for a comment.
        if self.has_comment_in_range(i.span.start, i.span.end) {
            return false;
        }

        let snap = self.snapshot();
        self.output.push_str("if ");
        self.unparse_condition(&i.condition);
        self.output.push_str(" { ");
        self.with_parens_if(expr_stmt_needs_parens(then_expr), |s| {
            s.unparse_expr(then_expr);
        });
        self.output.push_str(" } else { ");
        self.with_parens_if(expr_stmt_needs_parens(else_expr), |s| {
            s.unparse_expr(else_expr);
        });
        self.output.push_str(" }");

        if !self.is_one_line_since(snap) {
            self.rollback(snap);
            return false;
        }
        true
    }

    fn unparse_if_expr_multiline(&mut self, i: &IfExpr) {
        self.output.push_str("if ");
        self.with_reserved_width(" {".len(), |s| s.unparse_condition(&i.condition));
        self.braced_block(i.span.start, &i.then_block);

        if let Some(else_block) = &i.else_block {
            // Render `else { if ... }` as `else if ...` and stay on the multiline
            // path so the whole chain shares one layout decision.
            if else_block.stmts.len() == 1
                && let Stmt::Expr(ExprStmt {
                    expr: Expr::If(nested_if),
                    ..
                }) = &else_block.stmts[0]
                && self.else_if_has_no_comment(&i.then_block, else_block, nested_if.span)
            {
                self.output.push_str(" else ");
                self.unparse_if_expr_multiline(nested_if);
                return;
            }
            self.output.push_str(" else");
            self.braced_block(i.then_block.span.end, else_block);
        }
    }

    /// Whether `else` and the `if` it chains to may share a line. A comment
    /// between them has no slot there, so the chain keeps the braces of the
    /// `else` block it is, and the comment stays inside them, around the `if`.
    fn else_if_has_no_comment(
        &self,
        then_block: &Block,
        else_block: &Block,
        nested_if: Span,
    ) -> bool {
        !self.has_comment_in_range(then_block.span.end, nested_if.start)
            && !self.has_comment_in_range(nested_if.end, else_block.span.end)
    }

    fn unparse_match(&mut self, m: &MatchExpr) {
        if self.try_inline_match(m) {
            return;
        }
        self.unparse_match_multiline(m);
    }

    /// Try to format a match expression on a single line.
    fn try_inline_match(&mut self, m: &MatchExpr) -> bool {
        // Match expressions with 2 or more arms are always formatted multiline
        if m.arms.len() >= 2 {
            return false;
        }
        if m.arms.iter().any(|arm| !is_inline_safe_expr(&arm.body)) {
            return false;
        }
        // The one-line form has no slot for a comment.
        if self.has_comment_in_range(m.span.start, m.span.end) {
            return false;
        }

        let snap = self.snapshot();
        self.output.push_str("match ");
        self.unparse_expr_before_block(&m.expr);
        self.output.push(' ');
        self.braced(&m.arms, Unparser::emit_match_arm_body);

        if !self.is_one_line_since(snap) {
            self.rollback(snap);
            return false;
        }
        true
    }

    /// Emit `pattern [&& guard] => body` (without leading indent or trailing comma).
    fn emit_match_arm_body(&mut self, arm: &MatchArm) {
        self.unparse_pattern(&arm.pattern);
        if let Some(guard) = &arm.guard {
            self.output.push_str(" && ");
            self.unparse_expr(guard);
        }
        self.output.push_str(" =>");
        self.unparse_body(arm.span.start, &arm.body, false);
    }

    fn unparse_match_multiline(&mut self, m: &MatchExpr) {
        self.output.push_str("match ");
        self.unparse_expr_before_block(&m.expr);
        let saved_line = self.last_source_line;
        // Anchor blank-line tracking to the brace's line, not the `match`
        // keyword's line: a multi-line scrutinee otherwise leaves
        // `blank_lines_between` thinking the lines occupied by the scrutinee
        // were blank source lines, and conjures spurious blanks before arm 0.
        let body = m.arms.first().map_or(m.span.end, |arm| arm.span.start);
        let brace = self.open_brace_between(m.span.start, m.expr.span().end, body);
        self.last_source_line = brace.map_or(m.expr.span().end_line(), |b| b.line);
        let floor = brace.map_or(body, |b| b.end);
        self.indent_level += 1;
        self.last_unit = None;

        for arm in &m.arms {
            self.flush_comments_in(
                floor,
                self.leading_start(arm.id, arm.span.start),
                Spacing::KeepBlankLines,
            );
            self.emit_leading_for(arm.id, &[], Unit::Other);
            self.emit_blank_lines_to(arm.span.line, Unit::Other);
            self.unparse_match_arm(arm);
            self.emit_trailing_for_inline(arm.id);
            self.output.push('\n');
            self.last_source_line = arm.span.end_line();
            self.last_unit = Some(Unit::Other);
        }
        self.flush_comments_in(floor, m.span.end, Spacing::KeepBlankLines);
        self.indent_level -= 1;

        self.last_source_line = saved_line.max(m.span.end_line());
        self.write_indent();
        self.output.push('}');
    }

    fn unparse_match_arm(&mut self, arm: &MatchArm) {
        self.write_indent();
        self.emit_match_arm_body(arm);
        self.output.push(',');
    }

    fn unparse_pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Ident { name, .. } => self.output.push_str(name),
            Pattern::MutIdent { name, .. } => {
                self.output.push_str("mut ");
                self.output.push_str(name);
            }
            Pattern::Literal { value, .. } => self.unparse_literal(value),
            Pattern::Wildcard => self.output.push('_'),
            Pattern::Tuple(patterns, has_rest) => {
                self.output.push('[');
                self.comma_sep(patterns, Unparser::unparse_pattern);
                if *has_rest {
                    if !patterns.is_empty() {
                        self.output.push_str(", ");
                    }
                    self.output.push_str("..");
                }
                self.output.push(']');
            }
            Pattern::Variant {
                variant_name,
                variant_qualifier,
                inferred_qualifier,
                bindings,
                ..
            } => {
                if let Some(qualifier) = variant_qualifier {
                    self.unparse_type(qualifier);
                    self.output.push_str("::");
                } else if inferred_qualifier.is_some() {
                    self.output.push_str("_::");
                }
                self.output.push_str(variant_name);
                // Unqualified, only the parentheses keep `Red()` from binding.
                if !bindings.is_empty()
                    || (variant_qualifier.is_none() && inferred_qualifier.is_none())
                {
                    self.delimited("(", ")", bindings, Unparser::unparse_pattern);
                }
            }
            Pattern::Struct {
                path,
                fields,
                has_rest,
                has_trailing_comma,
                span,
            } => {
                if let Some(path) = path {
                    self.output.push_str(&path.name);
                    self.output.push(' ');
                }
                // `None` is the `..` after the fields.
                let entries: Vec<Option<&StructPatternField>> = fields
                    .iter()
                    .map(Some)
                    .chain(has_rest.then_some(None))
                    .collect();
                if !has_trailing_comma && !self.has_comment_in_range(span.start, span.end) {
                    let snap = self.snapshot();
                    self.braced(&entries, |s, entry| s.emit_struct_pattern_entry(*entry));
                    // A field that wraps makes the whole pattern wrap. One that
                    // ends in `..` keeps no trailing comma to ask for it, so
                    // formatting its own output must decide the same.
                    if entries.len() <= 1 || self.is_one_line_since(snap) {
                        return;
                    }
                    self.rollback(snap);
                }
                let rest_span = Span {
                    start: span.end - 1,
                    ..*span
                };
                self.emit_entries_per_line(
                    ["{", "}"],
                    *span,
                    &entries,
                    |entry| match entry {
                        Some(field) => (field.span, Trailing::After(field.span)),
                        None => (rest_span, Trailing::Rest),
                    },
                    |s, entry| s.emit_struct_pattern_entry(*entry),
                );
            }
            Pattern::Or(alternatives) => {
                self.comma_sep_with(" | ", alternatives, Unparser::unparse_pattern);
            }
            Pattern::Range {
                start, end, kind, ..
            } => {
                self.unparse_pattern(start);
                self.output.push_str(kind.operator());
                self.unparse_pattern(end);
            }
            Pattern::Equal { operand, .. } => {
                self.output.push_str("== ");
                self.unparse_pattern(operand);
            }
            Pattern::Typed { pattern, ty, .. } => {
                self.unparse_pattern(pattern);
                self.output.push_str(": ");
                self.unparse_type(ty);
            }
            // The formatter is fail-fast on syntax errors, so this placeholder
            // is never reached; emit nothing to keep the match total.
            Pattern::Error(_) => {}
        }
    }

    /// A field of a struct pattern, or the `..` after them for `None`.
    fn emit_struct_pattern_entry(&mut self, entry: Option<&StructPatternField>) {
        let Some(field) = entry else {
            self.output.push_str("..");
            return;
        };
        self.output
            .push_str(&format_field_name(&field.field_name, field.quoted.as_ref()));
        let is_shorthand = is_valid_ident(&field.field_name)
            && matches!(&field.pattern, Pattern::Ident { name: n, .. } if n == &field.field_name);
        if !is_shorthand {
            self.output.push_str(": ");
            self.unparse_pattern(&field.pattern);
        }
    }

    fn unparse_closure(&mut self, c: &ClosureExpr) {
        self.delimited("|", "|", &c.params, |s, param| {
            s.emit_inline_attrs(&param.attrs);
            s.emit_kw_if(param.is_mut, "mut ");
            s.output.push_str(&param.name);
            if let Some(ty) = &param.ty {
                s.output.push_str(": ");
                s.unparse_type(ty);
            }
        });
        if let Some(ty) = &c.return_type {
            self.output.push_str(" -> ");
            self.unparse_type(ty);
        }
        self.unparse_body(c.span.start, &c.body, closure_body_needs_parens(&c.body));
    }

    fn unparse_template_string(&mut self, t: &TemplateStringExpr) {
        self.output.push_str(&t.quote.open(Delimiter::Backtick));
        for part in &t.parts {
            match part {
                TemplatePart::String(s) => self.output.push_str(s),
                TemplatePart::Interpolation { expr, format, open } => {
                    self.output.push_str("${");
                    // A comment inside these braces keeps its place, a line
                    // comment on a line of its own like anywhere else — the
                    // interpolation holds code, so a newline in it changes
                    // nothing. The range starts at this interpolation's own
                    // `${`, or a comment trailing the previous one would move
                    // to this expression.
                    self.open_entry_line(open.start, expr.span().start);
                    self.unparse_expr(expr);
                    if let Some(fmt) = format {
                        self.output.push(':');
                        self.output.push_str(&fmt.spec);
                    }
                    self.output.push('}');
                }
            }
        }
        self.output.push_str(&t.quote.close(Delimiter::Backtick));
    }

    fn unparse_cast(&mut self, c: &CastExpr) {
        self.with_parens_if(!binds_tighter_than(&c.expr, OperandSlot::Cast), |s| {
            s.unparse_expr(&c.expr);
        });
        self.output.push_str(" as ");
        self.unparse_type(&c.target_type);
    }

    fn unparse_struct_literal(&mut self, s: &StructLiteralExpr) {
        let parenthesized = self.parenthesized_struct_literals.contains(&s.id);
        self.with_parens_if(parenthesized, |u| u.unparse_struct_literal_bare(s));
    }

    fn unparse_struct_literal_bare(&mut self, s: &StructLiteralExpr) {
        if let Some(path) = &s.path {
            self.output.push_str(&path.name);
            self.unparse_turbofish(&s.type_args);
            self.output.push(' ');
        }

        // An empty literal still has an interior a comment can sit in, and
        // `{}` has no room for one.
        if s.fields.is_empty()
            && s.spreads.is_empty()
            && !self.has_comment_in_range(s.span.start, s.span.end)
        {
            self.output.push_str("{}");
            return;
        }

        // A struct literal breaks one field per line — never fills — when the
        // source asked for it (trailing comma), when a field value is a nested
        // container (depth rule), when more than one field bears a call, or
        // when a comment inside it needs a line of its own. A flat,
        // single-call-at-most struct is inline-first and only wraps on width.
        let member_count = s.fields.len() + s.spreads.len();
        let has_container = s.fields.iter().any(|f| expr_is_container(&f.value));
        let call_fields = s.fields.iter().filter(|f| contains_call(&f.value)).count()
            + s.spreads
                .iter()
                .filter(|sp| contains_call(&sp.expr))
                .count();
        if !s.has_trailing_comma
            && !has_container
            && call_fields <= 1
            && !self.has_comment_in_range(s.span.start, s.span.end)
        {
            let snap = self.snapshot();
            self.output.push_str("{ ");
            for (i, member) in s.members().iter().enumerate() {
                if i > 0 {
                    self.output.push_str(", ");
                }
                self.emit_literal_member(member);
            }
            self.output.push_str(" }");

            if (member_count <= 1 || !self.exceeds_width_since(snap))
                && !self.chain_broke_since(snap)
            {
                return;
            }
            self.rollback(snap);
        }

        self.emit_entries_per_line(
            ["{", "}"],
            s.span,
            &s.members(),
            |m| (m.span(), Trailing::Of(m.value_id())),
            |s, m| s.emit_literal_member(m),
        );
    }

    fn emit_literal_member(&mut self, member: &LiteralMember<'_>) {
        match member {
            LiteralMember::Spread(_, sp) => {
                self.output.push_str("..");
                self.unparse_expr(&sp.expr);
            }
            LiteralMember::Field(_, f) => self.emit_struct_literal_field(f),
        }
    }

    fn emit_struct_literal_field(&mut self, field: &StructLiteralField) {
        self.output
            .push_str(&format_field_name(&field.name, field.quoted.as_ref()));
        if !field.is_shorthand {
            self.output.push_str(": ");
            self.unparse_expr(&field.value);
        }
    }

    fn write_indent(&mut self) {
        for _ in 0..self.indent_level {
            self.output.push_str("    ");
        }
    }

    /// Indent only when the output is at the start of a line, so an entry that
    /// follows an inline block comment is not indented a second time.
    fn indent_if_at_line_start(&mut self) {
        if self.output.is_empty() || self.output.ends_with('\n') {
            self.write_indent();
        }
    }

    /// Emit `kw` if `cond` is true. Used for modifiers like `pub `, `mut `, `async `.
    fn emit_kw_if(&mut self, cond: bool, kw: &str) {
        if cond {
            self.output.push_str(kw);
        }
    }

    /// The modifier, an `internal(…)` with its paths and the block comments
    /// written among them.
    fn emit_visibility(&mut self, visibility: Visibility) {
        let Visibility::Within(id) = visibility else {
            self.output.push_str(&visibility.keyword(None));
            return;
        };
        let scope = self.path_scopes[&id].clone();
        self.output.push_str("internal(");
        let mut lo = scope.span.start;
        for (i, path) in scope.paths.iter().enumerate() {
            if i > 0 {
                self.output.push_str(", ");
            }
            self.emit_scope_comments(lo, path.span.start);
            self.output.push_str(&path.path.as_written());
            lo = path.span.end;
        }
        self.emit_scope_comments(lo, scope.span.end);
        if self.output.ends_with(' ') {
            self.output.pop();
        }
        self.output.push_str(") ");
    }

    /// The comments in `lo..hi` of a path scope, which `unparse` set aside for
    /// it: a block comment inline, a line comment ending its line.
    fn emit_scope_comments(&mut self, lo: u32, hi: u32) {
        let first = self.all_comments.partition_point(|c| c.span.start < lo);
        let comments: Vec<Comment> = self.all_comments[first..]
            .iter()
            .take_while(|c| c.span.start < hi)
            .cloned()
            .collect();
        for comment in &comments {
            self.emit_comment(comment);
            match comment.kind {
                CommentKind::Block => self.output.push(' '),
                CommentKind::Line | CommentKind::DocLine | CommentKind::ModuleDoc => {
                    self.output.push('\n');
                    self.indent_if_at_line_start();
                }
            }
        }
    }

    /// The leading keyword of a type or `use` declaration; `export` implies
    /// `pub` and is written alone.
    fn emit_decl_keyword(&mut self, visibility: Visibility, is_export: bool) {
        if is_export {
            self.output.push_str("export ");
        } else {
            self.emit_visibility(visibility);
        }
    }

    /// Run `f`; wrap its output in `( ... )` when `cond` is true. Used to
    /// disambiguate operator precedence around recursively-emitted expressions.
    fn with_parens_if<F>(&mut self, cond: bool, f: F)
    where
        F: FnOnce(&mut Self),
    {
        if cond {
            self.output.push('(');
        }
        f(self);
        if cond {
            self.output.push(')');
        }
    }

    /// An expression a `{` block follows: the parser restricts struct
    /// literals there.
    fn unparse_expr_before_block(&mut self, expr: &Expr) {
        self.restrict_struct_literals(expr);
        self.unparse_expr(expr);
    }

    fn restrict_struct_literals(&mut self, expr: &Expr) {
        unenclosed_struct_literals(expr, &mut self.parenthesized_struct_literals);
    }

    /// Emit each attribute on a binder written mid-line — a parameter, a type
    /// parameter — followed by a space.
    fn emit_inline_attrs(&mut self, attrs: &[Attribute]) {
        for attr in attrs {
            self.unparse_attribute(attr);
            self.output.push(' ');
        }
    }

    /// Emit each outer attribute on its own indented line, then write the indent
    /// for the line that follows. Replaces the `write_indent + for attr {...}` prologue
    /// shared by every item and member declaration. `id`'s leading comments
    /// written after an attribute follow it, where they were written: on its
    /// line, or below it with their blank lines.
    fn emit_outer_attrs(&mut self, id: AstId, attrs: &[Attribute]) {
        let leading = self.leading_of(id);
        for (i, attr) in attrs.iter().enumerate() {
            self.write_indent();
            self.unparse_attribute(attr);
            self.output.push('\n');
            self.last_source_line = self.last_source_line.max(attr.span.line);
            // A comment among the attributes keeps the source's spacing.
            self.last_unit = Some(Unit::Other);
            let next = attrs.get(i + 1).map_or(u32::MAX, |next| next.span.start);
            for comment in leading {
                if !(attr.span.end..next).contains(&comment.span.start)
                    || !self.emitted_comments.insert(comment.span.start)
                {
                    continue;
                }
                if comment.span.line == attr.span.line {
                    self.emit_at_line_end(comment);
                } else {
                    self.emit_on_own_line(comment, Spacing::KeepBlankLines);
                }
            }
        }
        self.write_indent();
    }

    /// Emit ` {`, run `body`, then close with the matching `}` on its own indented
    /// line. The body callback runs at one extra indent level. This captures the
    /// shared shape of `struct`/`enum`/`variant`/`flags`/`interface`/`world` bodies.
    /// `outer_span` is the AST span of the enclosing declaration (used to track
    /// blank lines around members, and to find the body's `{`, the one before
    /// `first_member`).
    fn with_braced_body<F>(&mut self, outer_span: Span, first_member: Option<Span>, body: F)
    where
        F: FnOnce(&mut Self),
    {
        let saved_line = self.last_source_line;
        let body_start = first_member.map_or(outer_span.end, |m| m.start);
        self.last_source_line = self
            .open_brace_between(outer_span.start, outer_span.start, body_start)
            .map_or(outer_span.line, |brace| brace.line);
        self.last_unit = None;
        self.indent_level += 1;

        body(self);

        // A comment between the last member and the closing brace, like a
        // block's inner tail. Without it the comment leaves the declaration.
        self.flush_comments_in(outer_span.start, outer_span.end, Spacing::Tight);

        self.indent_level -= 1;
        self.last_source_line = saved_line.max(outer_span.end_line());
        self.write_indent();
        self.output.push_str("}\n");
    }

    /// Emit a member of a braced body: leading comments → blank lines → `attrs`
    /// → indent → caller body → inline trailing comments → newline.
    fn emit_member<F>(&mut self, id: AstId, span: Span, attrs: &[Attribute], body: F)
    where
        F: FnOnce(&mut Self),
    {
        let effective_line = effective_start_line(attrs, span.line);
        let unit = Unit::Item { braced: false };
        self.open_member(id, span.start, attrs, unit);
        self.emit_blank_lines_to(effective_line, unit);
        self.emit_outer_attrs(id, attrs);
        body(self);
        self.emit_trailing_for_inline(id);
        self.output.push('\n');
        self.last_source_line = span.end_line();
        self.last_unit = Some(unit);
    }

    /// Save the current output position and emitted-comment count.
    fn snapshot(&self) -> Mark {
        Mark {
            output: self.output.len(),
            emitted: self.emitted_comments.len(),
            per_line_opens: self.per_line_opens.len(),
            chain_breaks: self.chain_breaks.len(),
        }
    }

    /// Rollback output and the emitted-comment set to a saved snapshot.
    fn rollback(&mut self, mark: Mark) {
        self.output.truncate(mark.output);
        self.emitted_comments.truncate(mark.emitted);
        self.per_line_opens.truncate(mark.per_line_opens);
        self.chain_breaks.truncate(mark.chain_breaks);
    }

    /// Whether a chain broke across lines since `mark` outside any block the
    /// construct opened, which rules out the construct's one-line form.
    fn chain_broke_since(&self, mark: Mark) -> bool {
        self.chain_breaks[mark.chain_breaks..].contains(&self.block_depth)
    }

    /// The output written since `mark`.
    fn added_since(&self, mark: Mark) -> &str {
        &self.output[mark.output..]
    }

    /// Whether what was written since `mark` is one line that fits.
    fn is_one_line_since(&self, mark: Mark) -> bool {
        !self.added_since(mark).contains('\n') && !self.exceeds_width_since(mark)
    }

    /// Check if any line since snapshot exceeds `MAX_LINE_WIDTH`, counting
    /// [`Self::reserved_width`] on the last one: the caller's ` {` is not
    /// written yet but lands there.
    fn exceeds_width_since(&self, mark: Mark) -> bool {
        let snapshot = mark.output;
        let added = self.added_since(mark);
        let last = added.rfind('\n').map_or(0, |nl| nl + 1);
        // The reservation belongs to the line the caller will write on, so it
        // counts only while the rendering is still on that line. Once the
        // construct has broken, what follows the piece being measured is the
        // rest of the construct, not the caller's ` {`.
        let reserved = match self.reserved_width {
            Some((base, extra))
                if mark.output >= base && !self.output[base..mark.output].contains('\n') =>
            {
                extra
            }
            _ => 0,
        };
        added.split('\n').any(|line| {
            let tail = if line.as_ptr() as usize - added.as_ptr() as usize == last {
                reserved
            } else {
                0
            };
            if line.as_ptr() == added.as_ptr() {
                // First chunk: column = position before snapshot + this chunk
                self.output[..snapshot]
                    .rfind('\n')
                    .map_or(snapshot + line.len(), |nl| snapshot - nl - 1 + line.len())
                    + tail
                    > MAX_LINE_WIDTH
            } else {
                line.len() + tail > MAX_LINE_WIDTH
            }
        })
    }

    /// True if the caller has text to append to the output's last line and the
    /// two together are over budget. Only what the caller adds is at issue: a
    /// line already over on its own is one no wrapping decision here can save.
    fn last_line_exceeds_reserved(&self) -> bool {
        let Some((_, reserved)) = self.reserved_width else {
            return false;
        };
        let last = self.output.rfind('\n').map_or(0, |nl| nl + 1);
        let line = self.output.len() - last;
        line + reserved > MAX_LINE_WIDTH && line <= MAX_LINE_WIDTH
    }

    /// Render `f` knowing the caller will append `extra` columns to the line it
    /// ends on.
    fn with_reserved_width<F: FnOnce(&mut Self)>(&mut self, extra: usize, f: F) {
        let saved = self.reserved_width;
        self.reserved_width = Some((self.output.len(), extra));
        f(self);
        self.reserved_width = saved;
    }

    /// Emit `trivia.leading_of(id)` written before `attrs`, each on its own
    /// indented line with the usual blank-line padding.
    /// `owner` is what `id` is, which a doc comment among them is spaced as.
    /// The doc comment goes last: a comment written inside the declaration's
    /// head, after `pub`, say, is among them, and must not part the two.
    fn emit_leading_for(&mut self, id: AstId, attrs: &[Attribute], owner: Unit) {
        let end = attrs.first().map_or(u32::MAX, |attr| attr.span.start);
        let (docs, others): (Vec<&Comment>, Vec<&Comment>) = self
            .leading_of(id)
            .iter()
            .filter(|c| c.span.start < end)
            .partition(|c| self.comment_unit(c) == Unit::Doc);
        for comment in others.into_iter().chain(docs) {
            if self.emitted_comments.insert(comment.span.start) {
                self.emit_comment_line(comment, Spacing::KeepBlankLines, owner);
            }
        }
    }

    /// Emit `comment` on an indented line of its own, after the blank lines
    /// written above it unless `spacing` drops them.
    fn emit_on_own_line(&mut self, comment: &Comment, spacing: Spacing) {
        self.emit_comment_line(comment, spacing, Unit::Doc);
    }

    /// [`Self::emit_on_own_line`] for a comment ahead of `owner`. A doc
    /// comment's first line takes the blank lines `owner` would.
    fn emit_comment_line(&mut self, comment: &Comment, spacing: Spacing, owner: Unit) {
        let unit = self.comment_unit(comment);
        if spacing == Spacing::KeepBlankLines {
            let spaced_as = if unit == Unit::Doc && self.last_unit != Some(Unit::Doc) {
                owner
            } else {
                unit
            };
            self.emit_blank_lines_to(comment.span.line, spaced_as);
        }
        self.write_indent();
        self.emit_comment(comment);
        self.output.push('\n');
        self.last_unit = Some(unit);
    }

    fn comment_unit(&self, comment: &Comment) -> Unit {
        // After `//`, a text opening with `/` or `!` would read as a doc
        // comment again, so such a line keeps its kind.
        let rewritable = !comment.text.starts_with(['/', '!']);
        match comment.kind {
            CommentKind::DocLine if !rewritable => Unit::Doc,
            CommentKind::ModuleDoc if !rewritable => Unit::ModuleDoc,
            CommentKind::DocLine
                if self
                    .trivia
                    .is_some_and(|trivia| trivia.is_doc_line(comment.span.start)) =>
            {
                Unit::Doc
            }
            CommentKind::ModuleDoc if self.module_doc_lines.contains(&comment.span.start) => {
                Unit::ModuleDoc
            }
            CommentKind::Line
            | CommentKind::Block
            | CommentKind::DocLine
            | CommentKind::ModuleDoc => Unit::Comment,
        }
    }

    /// Emit `trivia.trailing_of(id)` after the node, inserting it
    /// *before* a trailing newline if the output already ended with one
    /// — keeping the comment glued to the node on the same line.
    fn emit_trailing_for(&mut self, id: AstId) {
        for comment in self.trailing_of(id) {
            if self.emitted_comments.insert(comment.span.start) {
                self.emit_at_line_end(comment);
            }
        }
    }

    /// Emit `comment` at the end of the last line written, ahead of its
    /// newline if it has one.
    fn emit_at_line_end(&mut self, comment: &Comment) {
        let ended = self.output.ends_with('\n');
        if ended {
            self.output.pop();
        }
        self.output.push_str("  ");
        self.emit_comment(comment);
        if ended {
            self.output.push('\n');
        }
    }

    /// Emit the pending comments in `end.end..hi` that start on `end`'s last
    /// line, save one the `next` entry follows on its line: the trivia map's rule.
    fn emit_line_end_comments(&mut self, end: Span, next: Option<Span>, hi: u32) {
        let hi = next.map_or(hi, |next| next.start);
        let on_line: Vec<Comment> = self
            .pending_comments(end.end, hi)
            .filter(|c| c.span.line == end.end_line())
            .filter(|c| next.is_none_or(|next| next.line != c.span.end_line()))
            .cloned()
            .collect();
        self.append_comments(&on_line);
    }

    /// Inline variant of [`Self::emit_trailing_for`], for a caller that ends
    /// the line itself.
    fn emit_trailing_for_inline(&mut self, id: AstId) {
        self.append_comments(self.trailing_of(id));
    }

    /// Append each comment not yet placed after two spaces, on the current line.
    fn append_comments(&mut self, comments: &[Comment]) {
        for comment in comments {
            if self.emitted_comments.insert(comment.span.start) {
                self.output.push_str("  ");
                self.emit_comment(comment);
            }
        }
    }

    /// Flush comments that fall inside a block but after its last
    /// statement (its `inner_tail`), each on its own indented line.
    fn emit_inner_tail_for(&mut self, id: AstId) {
        for comment in self.inner_tail_of(id) {
            if self.emitted_comments.insert(comment.span.start) {
                self.emit_on_own_line(comment, Spacing::KeepBlankLines);
            }
        }
    }

    fn emit_comment(&mut self, comment: &Comment) {
        let documents_nothing =
            matches!(comment.kind, CommentKind::DocLine | CommentKind::ModuleDoc)
                && self.comment_unit(comment) == Unit::Comment;
        if documents_nothing {
            self.output.push_str("//");
            self.output.push_str(&comment.text);
            return;
        }
        match comment.kind {
            CommentKind::Line => {
                self.output.push_str("//");
                self.output.push_str(&comment.text);
            }
            CommentKind::Block => {
                self.output.push_str("/*");
                self.output.push_str(&comment.text);
                self.output.push_str("*/");
            }
            CommentKind::DocLine => {
                self.output.push_str("///");
                self.output.push_str(&comment.text);
            }
            CommentKind::ModuleDoc => {
                self.output.push_str("//!");
                self.output.push_str(&comment.text);
            }
        }
    }
}

pub fn get_item_span(item: &Item) -> Span {
    match item {
        Item::Use(u) => u.span,
        Item::Function(f) => f.span,
        Item::Struct(s) => s.span,
        Item::Enum(e) => e.span,
        Item::Variant(v) => v.span,
        Item::Flags(f) => f.span,
        Item::Newtype(t) => t.span,
        Item::Impl(i) => i.span,
        Item::Trait(t) => t.span,
        Item::Interface(e) => e.span,
        Item::Resource(r) => r.span,
        Item::World(w) => w.span,
        Item::Test(t) => t.span,
        Item::Global(g) => g.span,
        Item::TupleTypeDecl(d) => d.span,
        Item::BuiltinTypeDecl(d) => d.span,
        Item::Error(e) => e.span,
    }
}

pub fn get_item_id(item: &Item) -> AstId {
    match item {
        Item::Use(u) => u.id,
        Item::Function(f) => f.id,
        Item::Struct(s) => s.id,
        Item::Enum(e) => e.id,
        Item::Variant(v) => v.id,
        Item::Flags(f) => f.id,
        Item::Newtype(t) => t.id,
        Item::Impl(i) => i.id,
        Item::Trait(t) => t.id,
        Item::Interface(e) => e.id,
        Item::Resource(r) => r.id,
        Item::World(w) => w.id,
        Item::Test(t) => t.id,
        Item::Global(g) => g.id,
        Item::TupleTypeDecl(d) => d.id,
        Item::BuiltinTypeDecl(d) => d.id,
        Item::Error(e) => e.id,
    }
}

/// The first source line of an item, its attributes included, so a doc comment
/// above an attribute does not grow a blank line on every formatting pass.
fn get_item_first_line(item: &Item) -> u32 {
    effective_start_line(item.attrs(), get_item_span(item).line)
}

fn get_stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Let(l) => l.span,
        Stmt::Expr(e) => e.span,
        Stmt::Return(r) => r.span,
        Stmt::TaskReturn(tr) => tr.span,
        Stmt::If(i) => i.span,
        Stmt::While(w) => w.span,
        Stmt::For(f) => f.span,
        Stmt::ForOf(f) => f.span,
        Stmt::Loop(l) => l.span,
        Stmt::Match(m) => m.span,
        Stmt::Break(b) => b.span,
        Stmt::Continue(c) => c.span,
        Stmt::Assert(a) => a.span,
        Stmt::LabeledBlock(lb) => lb.span,
        Stmt::Item(item) => item.span(),
        Stmt::Error(s) => s.span,
    }
}

fn block_single_expr(block: &Block) -> Option<&Expr> {
    if block.stmts.len() == 1
        && let Stmt::Expr(e) = &block.stmts[0]
    {
        return Some(&e.expr);
    }
    None
}

fn is_inline_safe_expr(expr: &Expr) -> bool {
    !matches!(
        expr,
        Expr::Block(_) | Expr::If(_) | Expr::Match(_) | Expr::Closure(_) | Expr::LabeledBlock(_)
    )
}

pub(crate) fn binary_op_str(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Mod => "%",
        BinaryOp::Eq => "==",
        BinaryOp::NotEq => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::LtEq => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::GtEq => ">=",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
    }
}

fn compound_op_str(op: CompoundAssignOp) -> &'static str {
    match op {
        CompoundAssignOp::Add => "+=",
        CompoundAssignOp::Sub => "-=",
        CompoundAssignOp::Mul => "*=",
        CompoundAssignOp::Div => "/=",
        CompoundAssignOp::Mod => "%=",
        CompoundAssignOp::BitAnd => "&=",
        CompoundAssignOp::BitOr => "|=",
        CompoundAssignOp::BitXor => "^=",
        CompoundAssignOp::Shl => "<<=",
        CompoundAssignOp::Shr => ">>=",
    }
}

fn unary_op_str(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Neg => "-",
        UnaryOp::Not => "!",
        UnaryOp::BitNot => "~",
        UnaryOp::Ref => "&",
        UnaryOp::MutRef => "&mut ",
        UnaryOp::Vouched => "vouched ",
        UnaryOp::Move => "move ",
    }
}

fn binary_op_precedence(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Or => 2,
        BinaryOp::And => 3,
        BinaryOp::Eq
        | BinaryOp::NotEq
        | BinaryOp::Lt
        | BinaryOp::LtEq
        | BinaryOp::Gt
        | BinaryOp::GtEq => 4,
        BinaryOp::BitOr => 5,
        BinaryOp::BitXor => 6,
        BinaryOp::BitAnd => 7,
        BinaryOp::Shl | BinaryOp::Shr => 8,
        BinaryOp::Add | BinaryOp::Sub => 9,
        BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => 10,
    }
}

/// Collect all operands of a same-op logical chain (flattens left- and right-associative trees).
fn collect_logical_chain_binary(b: &BinaryExpr) -> Vec<&Expr> {
    let mut parts = Vec::new();
    collect_logical_chain_expr(&b.left, b.op, &mut parts);
    collect_logical_chain_expr(&b.right, b.op, &mut parts);
    parts
}

fn collect_logical_chain_expr<'a>(expr: &'a Expr, op: BinaryOp, parts: &mut Vec<&'a Expr>) {
    match expr {
        Expr::Binary(inner) if inner.op == op => {
            collect_logical_chain_expr(&inner.left, op, parts);
            collect_logical_chain_expr(&inner.right, op, parts);
        }
        _ => parts.push(expr),
    }
}

/// The span start of the call whose `)` ends `expr`'s rendering, if a call
/// with arguments does. That call is the only one whose wrapping shortens the
/// line `expr` ends on, so it is the one a caller short of room forces. Follows
/// the right spine, where the rendering's last token is, and stops at an
/// operand the unparser would parenthesize: there the last token is the paren,
/// not the call.
fn tail_call_span_start(expr: &Expr) -> Option<u32> {
    match expr {
        Expr::Call(c) if !c.args.is_empty() => Some(c.span.start),
        Expr::MethodCall(m) if !m.args.is_empty() => Some(m.span.start),
        Expr::StaticMethodCall(s) if !s.args.is_empty() => Some(s.span.start),
        Expr::Binary(b) if !needs_parens(&b.right, b.op, false) => tail_call_span_start(&b.right),
        Expr::ComparisonChain(chain) => tail_call_span_start(&chain.comparisons.last()?.right),
        _ => None,
    }
}

/// Whether a `matches` scrutinee needs parentheses to re-parse as the same
/// tree. `matches` binds looser than every binary, `as`, and value-producing
/// unary operator (which therefore stay bare) and tighter than logical `!`,
/// comparison, `&&`/`||`, range, and assignment (which must be parenthesized).
/// A closure body greedily consumes the trailing `matches`, so it needs parens
/// too.
fn matches_scrutinee_needs_parens(expr: &Expr) -> bool {
    match expr {
        Expr::Unary(u) => u.op == UnaryOp::Not,
        Expr::Binary(b) => binary_op_precedence(b.op) <= 4,
        Expr::ComparisonChain(_)
        | Expr::Range(_)
        | Expr::Assign(_)
        | Expr::CompoundAssign(_)
        | Expr::Closure(_) => true,
        _ => false,
    }
}

/// Whether `expr` unparses to a form whose final surface token is a bare `as
/// T` cast — which, immediately left of `<`, re-parses as `T<...>` generic
/// args. Follows the right spine only where the unparser renders the operand
/// without its own wrapping parens; a wrapped operand ends in `)` and is
/// unambiguous. `unparse_unary` always parenthesizes a `Cast` / `Binary`
/// operand, so a unary can never expose a trailing cast.
fn ends_in_trailing_cast(expr: &Expr) -> bool {
    match expr {
        Expr::Cast(_) => true,
        Expr::Binary(b) => !needs_parens(&b.right, b.op, false) && ends_in_trailing_cast(&b.right),
        _ => false,
    }
}

/// Whether a chain operand needs parens: one whose unparse ends in a bare `as
/// T`, immediately left of the `<` that `next` carries, re-parses as `T<...>`
/// generic args (`x as T < y` → `x as T<y>`, `a - b as T < c`, `a < b as T < c`).
fn cast_before_lt(operand: &Expr, next: Option<&ChainedComparison>) -> bool {
    next.is_some_and(|c| c.op == BinaryOp::Lt) && ends_in_trailing_cast(operand)
}

/// Whether a closure body starts with `with`, which re-parses as the closure's
/// own effect row.
fn closure_body_needs_parens(expr: &Expr) -> bool {
    prints_first(expr, &|e| matches!(e, Expr::WithHandler(_)))
}

/// Whether an expression statement starts with `if`, `match`, a label or
/// `with`, which re-parses as that statement and ends it at its `}`, or with
/// the `{` of an anonymous struct literal, which no statement starts with. A
/// whole `with` is the statement `with` parses to.
fn expr_stmt_needs_parens(expr: &Expr) -> bool {
    !matches!(expr, Expr::WithHandler(_))
        && prints_first(expr, &|e| match e {
            Expr::If(_) | Expr::Match(_) | Expr::LabeledBlock(_) | Expr::WithHandler(_) => true,
            Expr::StructLiteral(s) => s.path.is_none(),
            _ => false,
        })
}

/// Whether `expr`, or the operand it prints first and bare, is one `opens`
/// picks. Descends the leftmost operand of each form that prints one bare;
/// exhaustive, so a new [`Expr`] is decided here rather than defaulted.
fn prints_first(expr: &Expr, opens: &impl Fn(&Expr) -> bool) -> bool {
    if opens(expr) {
        return true;
    }
    match expr {
        Expr::Binary(b) => !needs_parens(&b.left, b.op, true) && prints_first(&b.left, opens),
        Expr::Range(r) => prints_first(&r.start, opens),
        Expr::ComparisonChain(c) => {
            !cast_before_lt(&c.first, c.comparisons.first()) && prints_first(&c.first, opens)
        }
        Expr::Matches(m) => {
            !matches_scrutinee_needs_parens(&m.expr) && prints_first(&m.expr, opens)
        }
        Expr::Assign(a) => match &a.target {
            AssignTarget::Place(target) => prints_first(target, opens),
            AssignTarget::Destructuring { .. } => false,
        },
        Expr::CompoundAssign(c) => prints_first(&c.target, opens),
        Expr::TaggedTemplate(t) => prints_first(&t.tag, opens),
        Expr::Call(c) => prints_first_bare(&c.callee, OperandSlot::Callee, opens),
        Expr::MethodCall(m) => prints_first_bare(&m.receiver, OperandSlot::Postfix, opens),
        Expr::FieldAccess(f) => prints_first_bare(&f.expr, OperandSlot::Postfix, opens),
        Expr::Index(i) => {
            i.vouched.is_none() && prints_first_bare(&i.expr, OperandSlot::Postfix, opens)
        }
        Expr::TryOp(t) => prints_first_bare(&t.expr, OperandSlot::Postfix, opens),
        Expr::Cast(c) => prints_first_bare(&c.expr, OperandSlot::Cast, opens),
        // Everything else opens with a keyword, delimiter, or operator.
        Expr::WithHandler(_)
        | Expr::Ident(_)
        | Expr::Literal(_)
        | Expr::Unary(_)
        | Expr::StaticMethodCall(_)
        | Expr::Block(_)
        | Expr::If(_)
        | Expr::Match(_)
        | Expr::Closure(_)
        | Expr::TemplateString(_)
        | Expr::StructLiteral(_)
        | Expr::TupleLiteral(_)
        | Expr::TupleComprehension(_)
        | Expr::LabeledBlock(_)
        | Expr::Spread(..)
        | Expr::Error(_) => false,
    }
}

/// [`prints_first`] of an operand in `slot`, which prints first only bare.
fn prints_first_bare(operand: &Expr, slot: OperandSlot, opens: &impl Fn(&Expr) -> bool) -> bool {
    binds_tighter_than(operand, slot) && prints_first(operand, opens)
}

/// Whether the operand of the prefix operator `op` needs parens. Exhaustive, so
/// a new [`Expr`] is decided here rather than defaulted: a default once printed
/// `&(0..<5)` as `&0..<5`, a range of `&0`.
fn unary_operand_needs_parens(op: UnaryOp, expr: &Expr) -> bool {
    match expr {
        // Every binary operator, `as`, and `..<` bind looser than a prefix one.
        Expr::Binary(_)
        | Expr::Assign(_)
        | Expr::CompoundAssign(_)
        | Expr::ComparisonChain(_)
        | Expr::Cast(_)
        | Expr::Range(_) => true,
        // `matches` and logical `!` bind looser than the value-producing prefix
        // operators. `!` itself binds looser than `matches` and is
        // right-associative, so `!x matches { P }` and `!!x` need no parens.
        Expr::Matches(_) => op != UnaryOp::Not,
        Expr::Unary(inner) => inner.op == UnaryOp::Not && op != UnaryOp::Not,
        // Each opens with a keyword, delimiter, or operator, or is a postfix form.
        Expr::Ident(_)
        | Expr::Literal(_)
        | Expr::Call(_)
        | Expr::MethodCall(_)
        | Expr::StaticMethodCall(_)
        | Expr::FieldAccess(_)
        | Expr::Index(_)
        | Expr::TryOp(_)
        | Expr::Block(_)
        | Expr::If(_)
        | Expr::Match(_)
        | Expr::Closure(_)
        | Expr::TemplateString(_)
        | Expr::TaggedTemplate(_)
        | Expr::StructLiteral(_)
        | Expr::TupleLiteral(_)
        | Expr::TupleComprehension(_)
        | Expr::LabeledBlock(_)
        | Expr::WithHandler(_)
        | Expr::Spread(..)
        | Expr::Error(_) => false,
    }
}

/// The operator an operand is about to be joined to, ordered by how tightly it
/// binds. Each slot admits what the one above it does, and a little more.
#[derive(Clone, Copy)]
enum OperandSlot {
    /// Callee of `(args)`. Like [`Self::Postfix`], except that a field access
    /// re-parses as a method call, so `(v.f)(x)` keeps its parens.
    Callee,
    /// Base of `.field`, `[index]`, or `.method(args)`.
    Postfix,
    /// Operand of ` as T`, which binds looser than the postfix operators and
    /// tighter than every binary one.
    Cast,
}

/// Whether `expr` unparses tightly enough to sit in `slot` without parens.
///
/// Stated as what needs *no* parens, so a variant added to [`Expr`] later is
/// parenthesized until someone says it need not be. The four deny-lists this
/// replaces each silently admitted whatever nobody had written yet:
/// `(p as Point).x` lost its parens and re-parsed the field access into the
/// cast's type, and `(a < b < c).to_string()` read the call off `c`.
fn binds_tighter_than(expr: &Expr, slot: OperandSlot) -> bool {
    // A marked subscript opens with the prefix `vouched`.
    let marked = matches!(expr, Expr::Index(i) if i.vouched.is_some());
    let postfix = !marked
        && matches!(
            expr,
            Expr::Ident(_)
                | Expr::Literal(_)
                | Expr::Call(_)
                | Expr::MethodCall(_)
                | Expr::StaticMethodCall(_)
                | Expr::FieldAccess(_)
                | Expr::Index(_)
                | Expr::TryOp(_)
                | Expr::TemplateString(_)
                | Expr::TaggedTemplate(_)
                | Expr::StructLiteral(_)
                | Expr::TupleLiteral(_)
                | Expr::TupleComprehension(_)
                | Expr::Error(_)
        );
    // A block form — `{…}`, `LABEL: {…}`, `if`, `match` — is off that list by
    // its *opening*, not its closing `}`: starting a statement, the keyword or
    // brace reads as the statement itself and the postfix behind it has nothing
    // to attach to. Elsewhere the parens are redundant but harmless, so one rule
    // serves both positions.
    match slot {
        OperandSlot::Callee => postfix && !matches!(expr, Expr::FieldAccess(_)),
        OperandSlot::Postfix => postfix,
        // `a as T as U` is left-associative, and a value-producing unary binds
        // tighter than `as`. Logical `!` does not — it sits above `matches`, so
        // `!x as i32` reads as `!(x as i32)` and the operand keeps its parens.
        OperandSlot::Cast => {
            postfix
                || marked
                || matches!(expr, Expr::Cast(_))
                || matches!(expr, Expr::Unary(u) if u.op != UnaryOp::Not)
        }
    }
}

fn needs_parens(expr: &Expr, parent_op: BinaryOp, is_left: bool) -> bool {
    // A left operand of `<` whose unparse ends in a bare `as T` cast re-parses
    // the `<` as generic args (`x as T < y` → `x as T<y>`, and likewise
    // `a - b as T < c`), so it must be parenthesized. Covers a bare cast and a
    // cast reached through a higher-precedence operator's right spine.
    if is_left && parent_op == BinaryOp::Lt && ends_in_trailing_cast(expr) {
        return true;
    }
    match expr {
        Expr::Binary(inner) => {
            let inner_prec = binary_op_precedence(inner.op);
            let parent_prec = binary_op_precedence(parent_op);

            if inner_prec < parent_prec {
                return true;
            }
            // Comparison operators chain instead of associating: `a == b == c`
            // parses as the 3-way chain `(a == b) & (b == c)`, and mixing groups
            // (`a < b < c == d`) is a parse error. A comparison nested as
            // either operand of another comparison must keep its parens, or the
            // round-trip silently rewrites the meaning. The same-precedence arm
            // below would otherwise drop them for the left operand.
            if inner.op.is_comparison() && parent_op.is_comparison() {
                return true;
            }
            if inner_prec == parent_prec && !is_left {
                // Right-associative check for same precedence
                return true;
            }
            false
        }
        // A comparison chain (`a < b < c`) behaves like a comparison operand:
        // it must stay parenthesized inside any operator binding at least as
        // tightly as comparison, and inside another comparison (which would
        // extend or invalidate the chain). Only the looser-binding logical
        // `&&` / `||` can hold a bare chain.
        Expr::ComparisonChain(_) => !parent_op.is_short_circuit(),
        // A range or an assignment binds looser than every binary operator,
        // and a closure's expression body would take the operator after it.
        Expr::Range(_) | Expr::Assign(_) | Expr::CompoundAssign(_) | Expr::Closure(_) => true,
        // `matches` and logical `!` bind looser than the arithmetic, shift, and
        // bitwise operators (precedence >= 5 here) but tighter than comparison
        // and logical `&&`/`||`, so they need parens only inside the former.
        Expr::Matches(_) => binary_op_precedence(parent_op) >= 5,
        Expr::Unary(u) if u.op == UnaryOp::Not => binary_op_precedence(parent_op) >= 5,
        // The `is_left && parent_op == Lt` cast guard is handled up front (see
        // `ends_in_trailing_cast`), covering both a bare cast and a nested one.
        _ => false,
    }
}

/// Emit a struct-literal / struct-pattern field name. A name spelled as an
/// identifier, a keyword included, stays bare; any other is quoted, as JSON
/// compatibility allows, by the literal the source wrote where it wrote one.
fn format_field_name(name: &str, written: Option<&StrLit>) -> String {
    if is_valid_ident(name) {
        name.to_string()
    } else if let Some(written) = written {
        assert_eq!(written.value, name, "the literal spells the name");
        written.as_written()
    } else {
        quoted(name)
    }
}

/// Unparse one expression as a single line of source, keeping the parentheses
/// the parse needs.
pub fn unparse_expr_source(expr: &Expr) -> String {
    unparse_one_line(|u| u.unparse_expr(expr))
}

/// A `contract` clause as one line of source.
#[must_use]
pub fn unparse_contract_clause(clause: &AssertStmt) -> String {
    unparse_one_line(|u| u.unparse_contract_clause(clause))
}

/// [`unparse_contract_clause`] with each identifier `renames` lists written
/// under the name it gives.
#[must_use]
pub fn unparse_contract_clause_renamed(
    clause: &AssertStmt,
    renames: &IndexMap<AstId, String>,
) -> String {
    let unparser = Unparser {
        renames: Some(renames),
        ..Unparser::default()
    };
    unparse_one_line_with(unparser, |u| u.unparse_contract_clause(clause))
}

fn unparse_one_line(emit: impl FnOnce(&mut Unparser)) -> String {
    unparse_one_line_with(Unparser::new(), emit)
}

fn unparse_one_line_with<'a>(
    mut unparser: Unparser<'a>,
    emit: impl FnOnce(&mut Unparser<'a>),
) -> String {
    emit(&mut unparser);
    let mut out = String::with_capacity(unparser.output.len());
    let mut lines = unparser
        .output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    if let Some(first) = lines.next() {
        out.push_str(first);
        for line in lines {
            out.push(' ');
            out.push_str(line);
        }
    }
    out
}

/// A case path's turbofish sits on the prefix, so split at the last `::` and
/// answer `(prefix, case)`. On the whole name it re-parses as the ident's own.
fn prefix_turbofish_split(ident: &IdentExpr) -> Option<(&str, &str)> {
    ident
        .type_args_on_prefix
        .then(|| ident.name.rsplit_once("::"))
        .flatten()
}

fn unparse_expr_into(expr: &Expr, output: &mut String) {
    output.push_str(&unparse_expr_source(expr));
}

/// The struct literals in `expr` that no delimiter encloses. The parser lifts
/// its struct-literal restriction inside any `(`, `[` or `{`, so these are the
/// ones it would read the `{` of as the block that follows `expr`.
fn unenclosed_struct_literals(expr: &Expr, out: &mut IndexSet<AstId>) {
    let mut visit = |e: &Expr| unenclosed_struct_literals(e, out);
    match expr {
        Expr::StructLiteral(s) => {
            out.insert(s.id);
        }
        Expr::Binary(b) => {
            visit(&b.left);
            visit(&b.right);
        }
        Expr::ComparisonChain(chain) => {
            visit(&chain.first);
            chain.comparisons.iter().for_each(|c| visit(&c.right));
        }
        Expr::Range(r) => {
            visit(&r.start);
            visit(&r.end);
        }
        Expr::Assign(a) => {
            if let AssignTarget::Place(place) = &a.target {
                visit(place);
            }
            visit(&a.value);
        }
        Expr::CompoundAssign(a) => {
            visit(&a.target);
            visit(&a.value);
        }
        Expr::Unary(u) => visit(&u.expr),
        Expr::Cast(c) => visit(&c.expr),
        Expr::Call(c) => visit(&c.callee),
        Expr::MethodCall(m) => visit(&m.receiver),
        Expr::FieldAccess(f) => visit(&f.expr),
        Expr::Index(i) => visit(&i.expr),
        Expr::TryOp(q) => visit(&q.expr),
        Expr::Spread(inner, _) => visit(inner),
        Expr::TaggedTemplate(t) => visit(&t.tag),
        Expr::Matches(m) => visit(&m.expr),
        Expr::Closure(c) => visit(&c.body),
        Expr::WithHandler(w) => w.handlers.iter().for_each(|h| visit(&h.handler)),
        // Every part is inside a delimiter, or is a slot that restricts
        // struct literals itself (an `if` condition, a `match` scrutinee).
        Expr::Ident(_)
        | Expr::Literal(_)
        | Expr::StaticMethodCall(_)
        | Expr::Block(_)
        | Expr::If(_)
        | Expr::Match(_)
        | Expr::TemplateString(_)
        | Expr::TupleLiteral(_)
        | Expr::TupleComprehension(_)
        | Expr::LabeledBlock(_)
        | Expr::Error(_) => {}
    }
}

/// A let-chain operand, a `let`'s scrutinee included, is parenthesized as the
/// right operand of an `&&` would be: neither `&&` nor `||` may stand bare in
/// it.
fn chain_operand_needs_parens(expr: &Expr) -> bool {
    needs_parens(expr, BinaryOp::And, false)
}

/// How a pattern names the case `name` before its payload, if any: a bare name
/// would bind, so a case without a payload is `_::Case`, and `null` for an
/// `Option`'s `None`.
#[must_use]
pub fn case_pattern_head(name: &str, has_payload: bool, is_null: bool) -> String {
    if is_null {
        "null".to_string()
    } else if has_payload {
        name.to_string()
    } else {
        format!("_::{name}")
    }
}

/// One pattern as source.
#[must_use]
pub fn unparse_pattern_source(pattern: &Pattern) -> String {
    unparse_one_line(|u| u.unparse_pattern(pattern))
}

pub fn unparse_type_into(ty: &Type, output: &mut String) {
    match ty {
        Type::Named(n) => output.push_str(&n.name),
        Type::Generic(g) => {
            output.push_str(&g.name);
            delimited_into("<", ">", &g.args, output, unparse_type_into);
        }
        Type::Function(f) => unparse_fn_type_into(f, output),
        Type::Tuple(types) => {
            delimited_into("[", "]", types, output, unparse_type_into);
        }
        Type::Reference(inner) => {
            output.push('&');
            unparse_type_into(inner, output);
        }
        Type::MutReference(inner) => {
            output.push_str("&mut ");
            unparse_type_into(inner, output);
        }
        Type::TypePackSpread(spread) => {
            output.push_str("..");
            output.push_str(&spread.name);
        }
        Type::NamespacedGeneric(ng) => {
            output.push_str(&ng.namespace);
            output.push_str("::");
            output.push_str(&ng.name);
            if !ng.args.is_empty() {
                delimited_into("<", ">", &ng.args, output, unparse_type_into);
            }
        }
        Type::Infer(_) => output.push('_'),
        Type::Error(_) => output.push_str("<error>"),
    }
}

/// `#[name(args)]`, the one spelling every reader of an attribute shares.
fn unparse_attribute_into(attr: &Attribute, output: &mut String) {
    output.push_str("#[");
    unparse_attr_body_into(&attr.name, &attr.args, output);
    output.push(']');
}

/// `#![name(args)]` — the module's own, spelled by the same body.
fn unparse_inner_attribute_into(attr: &InnerAttribute, output: &mut String) {
    output.push_str("#![");
    unparse_attr_body_into(&attr.name, &attr.args, output);
    output.push(']');
}

fn unparse_attr_body_into(name: &str, args: &[AttrArg], output: &mut String) {
    output.push_str(name);
    if args.is_empty() {
        return;
    }
    delimited_into("(", ")", args, output, unparse_attr_arg_into);
}

fn unparse_attr_arg_into(arg: &AttrArg, output: &mut String) {
    match arg {
        AttrArg::Str(s) => output.push_str(&s.as_written()),
        AttrArg::Ident(word) => output.push_str(&word.name),
        AttrArg::Number(s) => output.push_str(s),
        AttrArg::KeyValue(k, v) => {
            output.push_str(k);
            output.push_str(" = ");
            output.push_str(&v.as_written());
        }
        AttrArg::KeyArray(k, vs) => {
            output.push_str(k);
            output.push_str(" = ");
            delimited_into("[", "]", vs, output, |v: &StrLit, out: &mut String| {
                out.push_str(&v.as_written());
            });
        }
        AttrArg::KeyIdentArray(k, vs) => {
            output.push_str(k);
            output.push_str(" = ");
            delimited_into("[", "]", vs, output, |v: &String, out: &mut String| {
                out.push_str(v);
            });
        }
        AttrArg::KeyNumber(k, v) => {
            output.push_str(k);
            output.push_str(" = ");
            output.push_str(v);
        }
        AttrArg::KeyIdent(k, v) => {
            output.push_str(k);
            output.push_str(" = ");
            output.push_str(v);
        }
    }
}

/// Signature-only unparsers for AST declarations.
///
/// These produce a single-line textual signature suitable for hover, completion
/// detail, document symbols, etc. — without emitting the body, attributes, or
/// surrounding indentation. They are stateless (no trivia attachment needed)
/// and match the canonical source syntax of the language.
pub fn unparse_function_signature(f: &Function) -> String {
    let mut out = String::new();
    unparse_function_signature_into(f, &mut out);
    out
}

/// A declaration's attributes, one rendered string each, with no allowlist: a
/// reader is shown what the source wrote, and a new attribute needs no change
/// here. They sit beside the signature rather than in it, which is one line.
#[must_use]
pub fn unparse_attributes(attrs: &[Attribute]) -> Vec<String> {
    attrs
        .iter()
        .map(|attr| {
            let mut out = String::new();
            unparse_attribute_into(attr, &mut out);
            out
        })
        .collect()
}

pub fn unparse_function_signature_into(f: &Function, output: &mut String) {
    function_decl_keyword_into(f, output);
    emit_kw_if_into(f.is_async, "async ", output);
    output.push_str("fn ");
    output.push_str(&f.name);
    unparse_generic_params_into(&f.type_params, output);
    delimited_into("(", ")", &f.params, output, unparse_param_into);
    if let Some(ret) = &f.return_type
        && !ret.is_unit()
    {
        output.push_str(" -> ");
        emit_kw_if_into(f.walks, "yield ", output);
        unparse_type_into(ret, output);
    }
    unparse_effects_clause_into(f, output);
}

/// Emit a function's `with` clause as the source wrote it.
fn unparse_effects_clause_into(f: &Function, output: &mut String) {
    if f.effects_source == EffectsSource::Pure {
        output.push_str(" with ()");
        return;
    }
    unparse_with_row_into(f.written_effects(), output);
}

/// Emit `[modifier ]<keyword> <name>[<generics>]` into `out`.
fn emit_decl_header(
    modifier: &str,
    keyword: &str,
    name: &str,
    type_params: &[GenericParam],
    out: &mut String,
) {
    out.push_str(modifier);
    out.push_str(keyword);
    out.push_str(name);
    unparse_generic_params_into(type_params, out);
}

pub fn unparse_variant_header(v: &VariantDecl) -> String {
    let mut out = String::new();
    emit_decl_header(
        &type_decl_keyword(v.visibility, v.is_export),
        if v.is_affine {
            "affine variant "
        } else {
            "variant "
        },
        &v.name,
        &v.type_params,
        &mut out,
    );
    out
}

pub fn unparse_flags_header(fl: &FlagsDecl) -> String {
    let mut out = String::new();
    emit_decl_header(
        &type_decl_keyword(fl.visibility, fl.is_export),
        "flags ",
        &fl.name,
        &[],
        &mut out,
    );
    out
}

pub fn unparse_trait_header(t: &TraitDecl) -> String {
    let mut out = String::new();
    emit_decl_header(
        &t.visibility.keyword(None),
        if t.is_affine {
            "affine trait "
        } else {
            "trait "
        },
        &t.name,
        &t.type_params,
        &mut out,
    );
    if !t.supertraits.is_empty() {
        out.push_str(": ");
        unparse_trait_bounds_into(&t.supertraits, &mut out);
    }
    unparse_trait_head_into(&t.head, &mut out);
    out
}

/// A trait's associated type as declared, without the `;`:
/// `affine type Buf<E: Elem>: Len`.
pub fn unparse_assoc_type_decl(decl: &AssociatedTypeDecl) -> String {
    let mut out = String::from(if decl.is_affine {
        "affine type "
    } else {
        "type "
    });
    out.push_str(&decl.name);
    unparse_generic_params_into(&decl.type_params, &mut out);
    if !decl.bounds.is_empty() {
        out.push_str(": ");
        unparse_trait_bounds_into(&decl.bounds, &mut out);
    }
    out
}

/// Render a struct as its full declaration with the field list inline:
/// `struct Point { x: i32, y: i32 }`. With `public_only`, non-public and
/// `__`-prefixed fields are hidden and summarized with `..` (for `wado doc`);
/// otherwise every field is shown as written (for editor hover).
pub fn unparse_struct_signature(s: &StructDecl, public_only: bool) -> String {
    let mut out = String::new();
    emit_decl_header(
        &type_decl_keyword(s.visibility, s.is_export),
        if s.is_affine {
            "affine struct "
        } else {
            "struct "
        },
        &s.name,
        &s.type_params,
        &mut out,
    );
    out.push(' ');
    let hidden = |f: &StructField| public_only && !f.visibility.is_public();
    let has_hidden = s.fields.iter().any(hidden);
    // `None` is the `..` standing for the hidden fields.
    let entries = s
        .fields
        .iter()
        .filter(|f| !hidden(f))
        .map(Some)
        .chain(has_hidden.then_some(None));
    out.braced(entries, |out, entry| {
        let Some(field) = entry else {
            out.push_str("..");
            return;
        };
        out.push_str(&field.name);
        out.push_str(": ");
        unparse_type_into(&field.ty, out);
    });
    out
}

/// Render an associated constant's signature (no value): `[pub ]const NAME: T`.
pub fn unparse_assoc_const_signature(c: &AssociatedConst) -> String {
    let mut out = String::new();
    emit_kw_if_into(c.visibility.is_public(), "pub ", &mut out);
    out.push_str("const ");
    out.push_str(&c.name);
    out.push_str(": ");
    unparse_type_into(&c.ty, &mut out);
    out
}

/// An `impl` block's head, up to its body: `impl<T: Eq> Eq for List<T>`.
pub fn unparse_impl_head(b: &ImplBlock) -> String {
    let mut out = String::from("impl");
    unparse_generic_params_into(&b.type_params, &mut out);
    out.push(' ');
    if let Some(trait_type) = &b.trait_type {
        unparse_type_into(trait_type, &mut out);
        out.push_str(" for ");
    }
    unparse_type_into(&b.ty, &mut out);
    out
}

/// Render an `impl` block as Wado with member **signatures** only, for type
/// overviews. Under `public_only` an inherent `impl` shows only `pub` members,
/// while a trait `impl`'s are always shown, being the trait's public surface.
/// Empty when nothing is visible, so the caller can drop the block. Each
/// method lists the `contract` clauses `contracts` answers for it.
pub fn unparse_impl_block_signature(
    b: &ImplBlock,
    public_only: bool,
    contracts: impl Fn(&Function) -> Vec<String>,
) -> String {
    let inherent = b.trait_type.is_none();
    let visible = |visibility| member_visible(public_only, inherent, visibility);

    let mut lines: Vec<String> = Vec::new();
    for c in &b.constants {
        if visible(c.visibility) {
            lines.push(unparse_assoc_const_signature(c));
        }
    }
    for m in &b.methods {
        if visible(m.visibility) {
            lines.push(unparse_function_signature(m));
            lines.extend(
                contracts(m)
                    .into_iter()
                    .map(|clause| format!("    {clause}")),
            );
        }
    }
    if lines.is_empty() {
        return String::new();
    }

    let mut out = unparse_impl_head(b);
    out.push_str(" {\n");
    for line in lines {
        out.push_str("    ");
        out.push_str(&line);
        out.push('\n');
    }
    out.push('}');
    out
}

/// Render an enum as its full declaration with the case list inline:
/// `enum Color { Red, Green, Blue }`.
pub fn unparse_enum_signature(e: &EnumDecl) -> String {
    let mut out = String::new();
    emit_decl_header(
        &type_decl_keyword(e.visibility, e.is_export),
        "enum ",
        &e.name,
        &e.type_params,
        &mut out,
    );
    out.push(' ');
    out.braced(&e.cases, |out, case| out.push_str(&case.name));
    out
}

pub fn unparse_newtype_signature(n: &Newtype) -> String {
    let mut out = String::new();
    emit_decl_header(
        &type_decl_keyword(n.visibility, n.is_export),
        "type ",
        &n.name,
        &n.type_params,
        &mut out,
    );
    out.push_str(" = ");
    unparse_type_into(&n.ty, &mut out);
    out
}

pub fn unparse_builtin_type_decl_signature(d: &BuiltinTypeDecl) -> String {
    let mut out = String::new();
    emit_decl_header(
        &d.visibility.keyword(None),
        "type ",
        &d.name,
        &d.type_params,
        &mut out,
    );
    out
}

pub fn unparse_global_signature(g: &GlobalDecl) -> String {
    let mut out = String::new();
    out.push_str(&g.visibility.keyword(None));
    out.push_str("global ");
    emit_kw_if_into(g.mutable, "mut ", &mut out);
    out.push_str(&g.name);
    out.push_str(": ");
    unparse_type_into(&g.ty, &mut out);
    out
}

/// `A + B<Item = i32>` — see [`Unparser::unparse_trait_bounds`].
fn unparse_trait_bounds_into(bounds: &[TraitBound], o: &mut String) {
    for (i, bound) in bounds.iter().enumerate() {
        if i > 0 {
            o.push_str(" + ");
        }
        if let Some(sig) = &bound.fn_signature {
            unparse_fn_type_into(sig, o);
        } else {
            o.push_str(&bound.written_name());
            unparse_bound_arguments_into(bound, o);
        }
    }
}

/// `<String, Output = T, Item: Ord>` — a bound's trait arguments, then what it
/// says of the trait's associated types in the order written, in one `<…>`.
pub(crate) fn unparse_bound_arguments_into(bound: &TraitBound, o: &mut String) {
    if bound.type_args.is_empty() && bound.assoc_types.is_empty() && bound.assoc_bounds.is_empty() {
        return;
    }
    o.push('<');
    let mut sep = "";
    for arg in &bound.type_args {
        o.push_str(sep);
        unparse_type_into(arg, o);
        sep = ", ";
    }
    let mut pins = bound.assoc_types.iter().peekable();
    let mut bounded = bound.assoc_bounds.iter().peekable();
    loop {
        let before = bounded.peek().map_or(u32::MAX, |next| next.span.start);
        if let Some(pin) = pins.next_if(|pin| pin.span.start <= before) {
            o.push_str(sep);
            o.push_str(&pin.name);
            o.push_str(" = ");
            unparse_type_into(&pin.ty, o);
        } else if let Some(assoc) = bounded.next() {
            o.push_str(sep);
            o.push_str(&assoc.name);
            o.push_str(": ");
            unparse_trait_bounds_into(&assoc.bounds, o);
        } else {
            break;
        }
        sep = ", ";
    }
    o.push('>');
}

pub fn unparse_generic_params_into(params: &[GenericParam], output: &mut String) {
    if written_params(params).next().is_none() {
        return;
    }
    delimited_into("<", ">", written_params(params), output, |param, o| {
        emit_kw_if_into(param.is_affine, "affine ", o);
        emit_kw_if_into(param.is_effect, "effect ", o);
        emit_kw_if_into(param.is_pack, "..", o);
        o.push_str(&param.name);
        if !param.bounds.is_empty() {
            o.push_str(": ");
            unparse_trait_bounds_into(&param.bounds, o);
        }
        if let Some(default_type) = &param.default {
            o.push_str(" = ");
            unparse_type_into(default_type, o);
        }
    });
}

pub fn unparse_param_into(param: &Param, output: &mut String) {
    if let Some(self_form) = self_param_shorthand(param) {
        output.push_str(self_form);
        return;
    }
    emit_kw_if_into(param.is_mut, "mut ", output);
    output.push_str(&param.name);
    output.push_str(": ");
    unparse_type_into(&param.ty, output);
    if let Some(default) = &param.default {
        output.push_str(" = ");
        unparse_expr_into(default, output);
    }
}

/// Returns the shorthand rendering (`self` / `&self` / `&mut self`) for a
/// receiver parameter, or `None` for a normal parameter.
fn self_param_shorthand(param: &Param) -> Option<&'static str> {
    match param.self_kind {
        SelfKind::Value => Some("self"),
        SelfKind::Ref => Some("&self"),
        SelfKind::MutRef => Some("&mut self"),
        SelfKind::None => None,
    }
}

/// Emit a trait head's `with` clause. An undecided head wrote none, so it
/// emits nothing.
pub fn unparse_trait_head_into(head: &TraitHead, output: &mut String) {
    match head {
        TraitHead::Undecided => {}
        TraitHead::Pure { .. } => output.push_str(" with ()"),
        TraitHead::Open { .. } => output.push_str(" with _"),
        TraitHead::Fixed { effects, .. } => unparse_with_row_into(effects, output),
    }
}

/// Emit a `with` row: one item goes bare, more than one is parenthesized.
/// An empty row emits nothing.
pub(crate) fn unparse_with_row_into<S: AsRef<str>>(items: &[S], output: &mut String) {
    match items {
        [] => {}
        [only] => {
            output.push_str(" with ");
            output.push_str(only.as_ref());
        }
        many => delimited_into(" with (", ")", many, output, |item, out| {
            out.push_str(item.as_ref());
        }),
    }
}

/// Emit a function type, its arrow omitted when the return is the unit type, as
/// a function declaration's is.
fn unparse_fn_type_into(sig: &FunctionType, output: &mut String) {
    output.push_str("fn");
    delimited_into("(", ")", &sig.params, output, unparse_type_into);
    if !sig.return_type.is_unit() {
        output.push_str(" -> ");
        unparse_type_into(&sig.return_type, output);
    }
    unparse_with_row_into(&sig.effects, output);
}

pub fn unparse_enum_case(enum_name: &str, case: &EnumCase) -> String {
    format!("{enum_name}::{}", case.name)
}

pub fn unparse_variant_case(variant_name: &str, case: &VariantCase) -> String {
    let mut out = format!("{variant_name}::{}", case.name);
    if let Some(payload) = &case.payload {
        out.push('(');
        unparse_type_into(payload, &mut out);
        out.push(')');
    }
    out
}

pub fn unparse_struct_field(struct_name: &str, field: &StructField) -> String {
    let mut out = format!("{struct_name}.{}: ", field.name);
    unparse_type_into(&field.ty, &mut out);
    out
}

use crate::lexer::is_valid_ident;
use crate::name::LocalMethodName;
use crate::tir::{
    FloatBound, InstancePattern, PatternLiteral, RangeBound, TirBinaryOp, TirBlock, TirEnum,
    TirExpr, TirExprKind, TirFlags, TirFunction, TirGlobal, TirLiteralPattern, TirLocal, TirModule,
    TirParam, TirPattern, TirStmt, TirStmtKind, TirStruct, TirUnaryOp, TypeId, receiver_value,
};
use crate::type_table::TypeTable;

/// Unparses TIR back to pseudo-Wado source code.
/// The output shows the code after monomorphization and lowering.
/// Note: Monomorphized names like `Box<i32>` are quoted to make the output parseable.
pub struct TirUnparser<'a> {
    type_table: &'a TypeTable,
    output: String,
    indent_level: usize,
    /// When true, suppress internal debug annotations (e.g.,
    /// `@capture[0]:n` becomes `n`). Used for closure source-form
    /// rendering exposed to user-facing inspect output. Default
    /// `false` keeps the debug-friendly form for TIR dumps.
    source_form: bool,
    /// Which locals of the function or closure body being printed are mutable,
    /// which a pattern binding states only through its local.
    mut_locals: Vec<bool>,
}

impl ListWriter for TirUnparser<'_> {
    fn output(&mut self) -> &mut String {
        &mut self.output
    }
}

impl<'a> TirUnparser<'a> {
    pub fn new(type_table: &'a TypeTable) -> Self {
        Self {
            type_table,
            output: String::new(),
            indent_level: 0,
            source_form: false,
            mut_locals: Vec::new(),
        }
    }

    /// Whether a pattern binds `local_index` mutably. A closure `synthesis/`
    /// builds lists no body locals, so none of its bindings is.
    fn binds_mut(&self, local_index: u32) -> bool {
        self.mut_locals
            .get(local_index as usize)
            .is_some_and(|m| *m)
    }

    /// Enable source-form rendering: suppresses internal annotations
    /// like `@capture[i]:` so the output reflects user-written names.
    fn source_form(mut self) -> Self {
        self.source_form = true;
        self
    }

    /// A type as source writes it in source form, and otherwise mangled, as the
    /// dump's function names and the WIR dump spell it.
    fn type_spelling(&self, id: TypeId) -> String {
        if self.source_form {
            self.type_table.name(id)
        } else {
            self.type_table.mangle_type_arg_for_generic(id)
        }
    }

    /// Quote an identifier if it contains characters that make it invalid Wado syntax.
    /// Valid Wado identifiers match /^[a-zA-Z_][a-zA-Z0-9_]*$/
    /// `::` is allowed as a namespace separator (each segment must be a valid identifier).
    /// Names with `<`, `>`, `,` (monomorphized), `^` (trait), `/`, `.` need quoting.
    fn quote_if_needed(name: &str) -> String {
        if name.split("::").all(is_valid_ident) {
            name.to_string()
        } else {
            format!("\"{name}\"")
        }
    }

    fn emit_kw_if(&mut self, cond: bool, kw: &str) {
        if cond {
            self.output.push_str(kw);
        }
    }

    /// Emit a turbofish `::<T1, T2, ...>` for a list of monomorphized type ids.
    fn unparse_type_args(&mut self, args: &[tir::TypeId]) {
        if args.is_empty() {
            return;
        }
        self.delimited("::<", ">", args, |s, t| {
            let name = s.type_spelling(*t);
            s.output.push_str(&name);
        });
    }

    /// Emit a `{ ... body ... }` block at one extra indent level.
    fn emit_indented_block<F>(&mut self, body: F)
    where
        F: FnOnce(&mut Self),
    {
        self.output.push_str(" {\n");
        self.indent_level += 1;
        body(self);
        self.indent_level -= 1;
        self.write_indent();
        self.output.push('}');
    }

    pub fn unparse(mut self, module: &TirModule) -> String {
        self.unparse_module(module);
        self.output
    }

    fn unparse_module(&mut self, module: &TirModule) {
        for g in &module.globals {
            self.unparse_tir_global(g);
            self.output.push('\n');
        }

        for s in &module.structs {
            self.unparse_struct(s);
            self.output.push('\n');
        }

        for e in &module.enums {
            self.unparse_enum(e);
            self.output.push('\n');
        }

        for f in &module.flags {
            self.unparse_flags_tir(f);
            self.output.push('\n');
        }

        for f_rc in &module.functions {
            let f = f_rc.borrow();
            self.unparse_function(&f);
            self.output.push('\n');
        }

        if let Some(data) = &module.data_section {
            self.output.push_str("__DATA__\n");
            self.output.push_str(data);
        }
    }

    fn unparse_tir_global(&mut self, g: &TirGlobal) {
        self.write_indent();
        self.emit_kw_if(g.visibility.is_public(), "pub ");
        self.output.push_str("global ");
        self.emit_kw_if(g.wado_mutable, "mut ");
        self.output.push_str(&g.name);
        self.output.push_str(": ");
        self.output.push_str(&self.type_spelling(g.ty));
        // A deferred global's slot holds a placeholder, and the declared value
        // is the `$init$` function below. Saying so keeps the placeholder from
        // reading as the value.
        self.output.push_str(if g.init.is_deferred() {
            " = deferred "
        } else {
            " = "
        });
        self.unparse_expr(g.init.slot_expr());
        self.output.push_str(";\n");
    }

    fn unparse_struct(&mut self, s: &TirStruct) {
        self.write_indent();
        self.emit_kw_if(s.visibility.is_public(), "pub ");
        self.output.push_str("struct ");
        self.output.push_str(&Self::quote_if_needed(&s.name));

        // Generic params (only present for unmonomorphized structs).
        if !s.type_params.is_empty() {
            self.delimited("<", ">", &s.type_params, |s, param| {
                s.output.push_str(&param.name);
                if !param.bounds.is_empty() {
                    s.output.push_str(": ");
                    s.output.push_str(&param.bounds.join(" + "));
                }
                if let Some(default_type) = param.default {
                    s.output.push_str(" = ");
                    let name = s.type_spelling(default_type);
                    s.output.push_str(&name);
                }
            });
        }

        self.emit_indented_block(|this| {
            for field in &s.fields {
                this.write_indent();
                this.output.push_str(&field.visibility.keyword(None));
                this.output.push_str(&field.name);
                this.output.push_str(": ");
                this.output.push_str(&this.type_spelling(field.type_id));
                this.output.push_str(",\n");
            }
        });
        self.output.push('\n');
    }

    fn unparse_enum(&mut self, e: &TirEnum) {
        self.write_indent();
        self.emit_kw_if(e.visibility.is_public(), "pub ");
        self.output.push_str("enum ");
        self.output.push_str(&e.name);
        self.emit_indented_block(|this| {
            for case in &e.cases {
                this.write_indent();
                this.output.push_str(&case.name);
                // Enum cases have no payload (unlike variant cases)
                this.output.push_str(",\n");
            }
        });
        self.output.push('\n');
    }

    fn unparse_flags_tir(&mut self, f: &TirFlags) {
        self.write_indent();
        self.emit_kw_if(f.visibility.is_public(), "pub ");
        self.output.push_str("flags ");
        self.output.push_str(&f.name);
        self.emit_indented_block(|this| {
            for member in &f.members {
                this.write_indent();
                this.output.push_str(&member.name);
                this.output.push_str(",  // 0x");
                this.output.push_str(&format!("{:x}", member.bitmask));
                this.output.push('\n');
            }
        });
        self.output.push('\n');
    }

    fn unparse_function(&mut self, f: &TirFunction) {
        self.mut_locals = f.locals.iter().map(|l| l.is_mut).collect();
        if let Some(attr) = inline_hint_attr(f.inline_hint) {
            self.write_indent();
            self.output.push_str(attr);
            self.output.push('\n');
        }
        for attr in f.declared.iter().flat_map(BuiltinFacts::written) {
            self.write_indent();
            self.output.push_str(&attr);
            self.output.push('\n');
        }
        self.write_indent();
        if f.is_export {
            self.output.push_str("export ");
        } else {
            self.emit_kw_if(f.visibility.is_public(), "pub ");
        }
        self.output.push_str("fn ");
        self.output.push_str(&Self::quote_if_needed(&f.name));

        // Generic params (only present for unmonomorphized functions).
        if !f.type_params.is_empty() {
            self.delimited("<", ">", &f.type_params, |s, param| {
                s.output.push_str(&param.name);
                if !param.bounds.is_empty() {
                    s.output.push_str(": ");
                    s.output.push_str(&param.bounds.join(" + "));
                }
                if let Some(default_type) = param.default {
                    s.output.push_str(" = ");
                    let name = s.type_spelling(default_type);
                    s.output.push_str(&name);
                }
            });
        }

        self.delimited("(", ")", &f.params, TirUnparser::unparse_param);

        if f.return_type != TypeTable::UNIT {
            self.output.push_str(" -> ");
            self.output.push_str(&self.type_spelling(f.return_type));
        }

        self.unparse_tir_with_clause(&f.effects);

        if let Some(body) = &f.body {
            self.emit_indented_block(|this| this.unparse_block(body));
            self.output.push('\n');
        } else {
            self.output.push_str(";\n");
        }
    }

    fn push_field_name(&mut self, object: TypeId, index: u32) {
        let name = self.type_table.field_name(object, index);
        self.output.push_str(&name);
    }

    fn unparse_tir_with_clause(&mut self, effects: &[EffectRef]) {
        let items: Vec<String> = effects.iter().map(|e| e.name().to_string()).collect();
        unparse_with_row_into(&items, &mut self.output);
    }

    fn unparse_param(&mut self, param: &TirParam) {
        self.output.push_str(&param.name);
        self.output.push_str(": ");
        self.output.push_str(&self.type_spelling(param.type_id));
    }

    fn unparse_block(&mut self, block: &TirBlock) {
        for stmt in &block.stmts {
            self.unparse_stmt(stmt);
        }
    }

    fn unparse_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let {
                name,
                is_mut,
                type_id,
                value,
                ..
            } => {
                self.write_indent();
                self.output.push_str("let ");
                if *is_mut {
                    self.output.push_str("mut ");
                }
                self.output.push_str(name);
                self.output.push_str(": ");
                self.output.push_str(&self.type_spelling(*type_id));
                if let Some(value) = value {
                    self.output.push_str(" = ");
                    self.unparse_expr(value);
                }
                self.output.push_str(";\n");
            }
            TirStmtKind::Expr(expr) => {
                self.write_indent();
                self.unparse_expr(expr);
                self.output.push_str(";\n");
            }
            TirStmtKind::Return { value } => {
                self.write_indent();
                self.output.push_str("return");
                if let Some(v) = value {
                    self.output.push(' ');
                    self.unparse_expr(v);
                }
                self.output.push_str(";\n");
            }
            TirStmtKind::Yield { value, leave } => {
                self.write_indent();
                self.output.push_str("yield ");
                self.unparse_expr(value);
                if leave.stmts.is_empty() {
                    self.output.push_str(";\n");
                } else {
                    self.output.push_str(" leave {\n");
                    self.indent_level += 1;
                    self.unparse_block(leave);
                    self.indent_level -= 1;
                    self.write_indent();
                    self.output.push_str("}\n");
                }
            }
            TirStmtKind::WalkLoop { call, lent, body } => {
                self.write_indent();
                self.output.push_str(&format!("for let #{lent} of "));
                self.unparse_expr(call);
                self.output.push_str(" {\n");
                self.indent_level += 1;
                self.unparse_block(body);
                self.indent_level -= 1;
                self.write_indent();
                self.output.push_str("}\n");
            }
            TirStmtKind::LeaveWalk { lent } => {
                self.write_indent();
                self.output.push_str(&format!("leave #{lent};\n"));
            }
            TirStmtKind::TaskReturn { value } => {
                self.write_indent();
                self.output.push_str("task return ");
                self.unparse_expr(value);
                self.output.push_str(";\n");
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.write_indent();
                self.output.push_str("if ");
                self.unparse_expr(condition);
                self.output.push_str(" {\n");
                self.indent_level += 1;
                self.unparse_block(then_block);
                self.indent_level -= 1;
                self.write_indent();
                self.output.push('}');
                if let Some(else_blk) = else_block {
                    self.output.push_str(" else {\n");
                    self.indent_level += 1;
                    self.unparse_block(else_blk);
                    self.indent_level -= 1;
                    self.write_indent();
                    self.output.push('}');
                }
                self.output.push('\n');
            }
            TirStmtKind::Loop { body } => {
                self.write_indent();
                self.output.push_str("loop {\n");
                self.indent_level += 1;
                self.unparse_block(body);
                self.indent_level -= 1;
                self.write_indent();
                self.output.push_str("}\n");
            }
            TirStmtKind::Break { label, value } => {
                self.write_indent();
                self.output.push_str("break");
                if let Some(lbl) = label {
                    self.output.push(' ');
                    self.output.push_str(lbl);
                    if let Some(val) = value {
                        self.output.push_str(": ");
                        self.unparse_expr(val);
                    }
                }
                self.output.push_str(";\n");
            }
            TirStmtKind::Continue => {
                self.write_indent();
                self.output.push_str("continue;\n");
            }
            TirStmtKind::LabeledBlock { label, block } => {
                self.write_indent();
                self.output.push_str(label);
                self.output.push_str(": {\n");
                self.indent_level += 1;
                self.unparse_block(block);
                self.indent_level -= 1;
                self.write_indent();
                self.output.push_str("}\n");
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                self.write_indent();
                self.output.push_str("let ");
                self.unparse_tir_pattern(pattern);
                self.output.push_str(" = ");
                self.unparse_expr(value);
                self.output.push_str(";\n");
            }
            TirStmtKind::VariadicForOf {
                iterable,
                binding_name,
                is_mut,
                body,
                by_ref,
                ..
            } => {
                self.write_indent();
                self.output.push_str("for let ");
                if *is_mut {
                    self.output.push_str("mut ");
                }
                self.output.push_str(binding_name);
                // `<variadic>` marks the compile-time-unrolled tuple loop;
                // `&` distinguishes by-reference (`&T_k`) from by-value binding.
                if *by_ref {
                    self.output.push_str(" of <variadic> &");
                } else {
                    self.output.push_str(" of <variadic> ");
                }
                self.unparse_expr(iterable);
                self.output.push_str(" {\n");
                self.indent_level += 1;
                for stmt in &body.stmts {
                    self.unparse_stmt(stmt);
                }
                self.indent_level -= 1;
                self.write_indent();
                self.output.push_str("}\n");
            }
        }
    }

    fn unparse_tir_pattern(&mut self, pattern: &TirPattern) {
        match pattern {
            TirPattern::Wildcard => self.output.push('_'),
            TirPattern::Binding {
                name, local_index, ..
            } => {
                if self.binds_mut(*local_index) {
                    self.output.push_str("mut ");
                }
                self.output.push_str(name);
            }
            TirPattern::Literal(lit) => emit_tir_literal_pattern(lit, &mut self.output),
            TirPattern::Tuple(patterns, has_rest) => {
                self.output.push('[');
                self.comma_sep(patterns, TirUnparser::unparse_tir_pattern);
                if *has_rest {
                    if !patterns.is_empty() {
                        self.output.push_str(", ");
                    }
                    self.output.push_str("..");
                }
                self.output.push(']');
            }
            TirPattern::Variant {
                enum_type,
                variant_name,
                bindings,
                payload_type,
                ..
            } => {
                let has_payload = *payload_type != TypeTable::UNIT;
                let is_null = !has_payload && self.type_table.as_option(*enum_type).is_some();
                self.output
                    .push_str(&case_pattern_head(variant_name, has_payload, is_null));
                if has_payload && bindings.is_empty() {
                    self.output.push_str("(_)");
                } else if has_payload {
                    self.delimited("(", ")", bindings, TirUnparser::unparse_tir_pattern);
                }
            }
            TirPattern::Enum { case_name, .. } => {
                self.output
                    .push_str(&case_pattern_head(case_name, false, false));
            }
            TirPattern::Struct {
                struct_type,
                fields,
                ..
            } => {
                self.braced(fields, |s, field| {
                    let field_name = s.type_table.field_name(*struct_type, field.field_index);
                    s.output.push_str(&field_name);
                    if !matches!(&field.pattern, TirPattern::Binding { name, local_index, .. }
                        if *name == field_name && !s.binds_mut(*local_index))
                    {
                        s.output.push_str(": ");
                        s.unparse_tir_pattern(&field.pattern);
                    }
                });
            }
            TirPattern::Or(alternatives) => {
                self.comma_sep_with(" | ", alternatives, TirUnparser::unparse_tir_pattern);
            }
            TirPattern::ConstantValue { expr } => {
                // A global's bare name would bind.
                if matches!(expr.kind, TirExprKind::GlobalVarGet { .. }) {
                    self.output.push_str("== ");
                }
                self.unparse_expr(expr);
            }
            TirPattern::Narrow { shown, .. } if self.source_form => self.output.push_str(shown),
            TirPattern::Narrow {
                name,
                type_id,
                test,
                ..
            } => {
                self.output.push_str(name.as_deref().unwrap_or("_"));
                self.output.push_str(": ");
                self.output.push_str(&self.type_spelling(*type_id));
                self.output.push_str(" && ");
                self.unparse_expr(test);
            }
            TirPattern::Range {
                start,
                end,
                inclusive,
                ..
            } => {
                self.output.push_str(&start.to_string());
                self.output.push_str(if *inclusive { "..=" } else { "..<" });
                self.output.push_str(&end.to_string());
            }
            TirPattern::PerInstance { pattern, .. } => {
                emit_instance_pattern(pattern, &mut self.output);
            }
        }
    }

    fn unparse_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::IntLiteral { repr, .. } => {
                self.output.push_str(repr);
            }
            TirExprKind::FloatLiteral { repr, .. } => {
                self.output.push_str(repr);
            }
            TirExprKind::BoolLiteral(b) => {
                self.output.push_str(if *b { "true" } else { "false" });
            }
            TirExprKind::CharLiteral(c) => {
                self.output.push_str(&quoted_char(*c));
            }
            TirExprKind::StringLiteral(s) => self.output.push_str(&quoted(s)),
            TirExprKind::BytesLiteral(bytes) => {
                self.output
                    .push_str(&format!("#include_bytes(/* {} bytes */)", bytes.len()));
            }
            TirExprKind::Null => {
                self.output.push_str("null");
            }
            TirExprKind::VariantConstruct {
                case_name, payload, ..
            } => {
                // Get the variant type name from the type_id
                let type_name = self.type_spelling(expr.type_id);
                self.output.push_str(&type_name);
                self.output.push_str("::");
                self.output.push_str(case_name);
                if let Some(payload_expr) = payload {
                    self.output.push('(');
                    self.unparse_expr(payload_expr);
                    self.output.push(')');
                }
            }
            TirExprKind::EnumConstruct { case_name, .. } => {
                // Get the enum type name from the type_id
                let type_name = self.type_spelling(expr.type_id);
                self.output.push_str(&type_name);
                self.output.push_str("::");
                self.output.push_str(case_name);
            }
            TirExprKind::Unit => {
                self.output.push_str("()");
            }
            TirExprKind::Local { name, .. } => {
                self.output.push_str(name);
            }
            TirExprKind::FuncRef {
                name,
                module_source,
                type_args,
                template: _,
            } => {
                // Source-form reproduces the name as written (bare); debug-form
                // qualifies every module the same way.
                if !self.source_form {
                    self.output.push_str(&module_source.to_string());
                    self.output.push_str("::");
                }
                self.output.push_str(name);
                if !type_args.is_empty() {
                    self.output.push_str("::<");
                    for (i, ty) in type_args.iter().enumerate() {
                        if i > 0 {
                            self.output.push_str(", ");
                        }
                        let name = self.type_spelling(*ty);
                        self.output.push_str(&name);
                    }
                    self.output.push('>');
                }
            }
            TirExprKind::GlobalVarGet {
                name,
                module_source,
            } => {
                if !self.source_form {
                    self.output.push_str(&module_source.to_string());
                    self.output.push_str("::");
                }
                self.output.push_str(name);
            }
            TirExprKind::GlobalVarSet {
                name,
                module_source,
                value,
            } => {
                if !self.source_form {
                    self.output.push_str(&module_source.to_string());
                    self.output.push_str("::");
                }
                self.output.push_str(name);
                self.output.push_str(" = ");
                self.unparse_expr(value);
            }
            TirExprKind::Capture { name, index } => {
                if self.source_form {
                    // Source-form: just the original name. The presence of
                    // a captures[...] header (rendered separately) already
                    // signals that the closure depends on captured locals.
                    self.output.push_str(name);
                } else {
                    // Debug-form: include capture index for TIR dumps.
                    self.output.push_str(&format!("@capture[{index}]:{name}"));
                }
            }
            TirExprKind::Binary { left, op, right } => {
                self.output.push('(');
                self.unparse_expr(left);
                self.output.push(' ');
                self.output.push_str(tir_binary_op_str(*op));
                self.output.push(' ');
                self.unparse_expr(right);
                self.output.push(')');
            }
            TirExprKind::Unary { op, expr: inner } => {
                // The source names a lent place bare.
                if !(self.source_form && *op == TirUnaryOp::Deref) {
                    self.output.push_str(tir_unary_op_str(*op));
                }
                self.unparse_expr(inner);
            }
            TirExprKind::Assign { target, value } => {
                self.unparse_expr(target);
                self.output.push_str(" = ");
                self.unparse_expr(value);
            }
            TirExprKind::Convert {
                expr: inner,
                target_type,
            } => {
                self.unparse_expr(inner);
                self.output.push_str(" as ");
                self.output.push_str(&self.type_spelling(*target_type));
            }
            TirExprKind::Reinterpret { expr: inner } => {
                self.unparse_expr(inner);
                self.output.push_str(" as ");
                self.output.push_str(&self.type_spelling(expr.type_id));
            }
            // A move is how the source reads the place, so it has no spelling.
            TirExprKind::Move { expr: inner } => self.unparse_expr(inner),
            // The conversion is implicit, so the source spells only the value.
            TirExprKind::ListViewOf { value, .. } | TirExprKind::Widen { value } => {
                self.unparse_expr(value);
            }
            TirExprKind::Call {
                func,
                type_args,
                args,
            } => {
                // A method still renders `recv.method(rest)` — this text is read
                // back by `Inspect` on a closure, so it stays source-shaped.
                let (receiver, rest) = args.split();
                if let Some(receiver) = receiver {
                    self.unparse_expr(receiver_value(&receiver.expr));
                    self.output.push('.');
                    // Name the resolved method (e.g. `Type::method`) so the
                    // output captures which impl was selected, spelled as
                    // source writes it — off the method's own structure, not
                    // by taking its mangled name back apart.
                    let displayed = func
                        .method_info
                        .as_ref()
                        .map_or_else(|| func.name.clone(), LocalMethodName::to_display_name);
                    self.output.push_str(&Self::quote_if_needed(&displayed));
                } else {
                    let func_name = func.name.clone();
                    let full_name = if self.source_form {
                        func_name
                    } else {
                        format!("{}::{func_name}", func.module_source)
                    };
                    self.output.push_str(&Self::quote_if_needed(&full_name));
                }
                self.unparse_type_args(type_args);
                let rest = self.shown(rest, |arg| arg.expr.type_id);
                self.delimited("(", ")", rest, |s, arg| s.unparse_expr(&arg.expr));
            }
            TirExprKind::CmRawCall { target, args } => {
                self.output.push_str("cm_raw_call ");
                self.output.push_str(&target.import_name());
                self.delimited("(", ")", args, TirUnparser::unparse_expr);
            }
            TirExprKind::FieldAccess {
                expr: inner,
                field_index,
            } => {
                self.unparse_expr(inner);
                self.output.push('.');
                self.push_field_name(inner.type_id, *field_index);
            }
            TirExprKind::Index { expr: array, index } => {
                self.unparse_expr(array);
                self.output.push('[');
                self.unparse_expr(index);
                self.output.push(']');
            }
            TirExprKind::Block(block) => {
                self.output.push_str("{\n");
                self.indent_level += 1;
                self.unparse_block(block);
                self.indent_level -= 1;
                self.write_indent();
                self.output.push('}');
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.output.push_str("if ");
                self.unparse_expr(condition);
                self.output.push_str(" {\n");
                self.indent_level += 1;
                self.unparse_block(then_branch);
                self.indent_level -= 1;
                self.write_indent();
                self.output.push('}');
                if let Some(else_blk) = else_branch {
                    self.output.push_str(" else {\n");
                    self.indent_level += 1;
                    self.unparse_block(else_blk);
                    self.indent_level -= 1;
                    self.write_indent();
                    self.output.push('}');
                }
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.output.push_str("match ");
                self.unparse_expr(scrutinee);
                self.emit_indented_block(|this| {
                    for arm in arms {
                        this.write_indent();
                        this.unparse_tir_pattern(&arm.pattern);
                        if let Some(guard) = &arm.guard {
                            this.output.push_str(" && ");
                            this.unparse_expr(guard);
                        }
                        this.output.push_str(" => ");
                        this.unparse_expr(&arm.body);
                        this.output.push_str(",\n");
                    }
                });
            }
            TirExprKind::StructLiteral {
                struct_type,
                struct_name,
                fields,
            } => {
                // Functor structs are rendered as `&Name { ... }` to mirror the
                // reference type that the elaborator attached.
                if matches!(self.type_table.get(expr.type_id), ResolvedType::Ref(_)) {
                    self.output.push('&');
                }
                self.output.push_str(struct_name);
                self.output.push(' ');
                self.braced(fields, |s, field| {
                    s.push_field_name(*struct_type, field.field_index);
                    s.output.push_str(": ");
                    s.unparse_expr(&field.value);
                });
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                self.delimited("[", "]", elements, TirUnparser::unparse_expr);
            }
            TirExprKind::TupleSpread { expr }
            | TirExprKind::TupleZip { expr }
            | TirExprKind::TupleLen { expr } => {
                self.output.push_str("[..");
                self.unparse_expr(expr);
                self.output.push(']');
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                binding_name,
                body,
                is_enumerate,
                ..
            } => {
                self.output.push_str("[for let ");
                self.output.push_str(binding_name);
                self.output.push_str(" of ");
                self.unparse_expr(iterable);
                if *is_enumerate {
                    self.output.push_str(".enumerate()");
                }
                self.output.push_str(" { ");
                self.unparse_expr(body);
                self.output.push_str(" }]<variadic>");
            }
            TirExprKind::TypePackExpansion { call_expr, .. } => {
                self.output.push_str("[..");
                self.unparse_expr(call_expr);
                self.output.push(']');
            }
            TirExprKind::Closure {
                params,
                body,
                captures,
                body_locals,
                ..
            } => {
                self.unparse_closure_form(params, body_locals, captures, body);
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.unparse_expr(callee);
                let args = self.shown(args, |arg| arg.type_id);
                self.delimited("(", ")", args, TirUnparser::unparse_expr);
            }
            TirExprKind::LabeledBlock { label, block, .. } => {
                self.output.push_str(label);
                self.output.push_str(": {\n");
                self.indent_level += 1;
                self.unparse_block(block);
                self.indent_level -= 1;
                self.write_indent();
                self.output.push('}');
            }

            // Lowered pattern matching nodes
            TirExprKind::VariantTag { expr } => {
                self.output.push_str("$variant_tag(");
                self.unparse_expr(expr);
                self.output.push(')');
            }
            TirExprKind::VariantTest {
                expr,
                case_index,
                case_name,
            } => {
                self.output.push_str("$variant_test(");
                self.unparse_expr(expr);
                self.output
                    .push_str(&format!(", case={case_index}, name={case_name})"));
            }
            TirExprKind::VariantPayload {
                expr, case_index, ..
            } => {
                self.output.push_str("$variant_payload(");
                self.unparse_expr(expr);
                self.output.push_str(&format!(", case={case_index})"));
            }
            TirExprKind::WithHandler { bindings, body, .. } => {
                self.output.push_str("with ");
                self.comma_sep(bindings, |s, binding| {
                    s.output.push_str(binding.effect.name());
                    s.output.push_str(" => ");
                    s.unparse_expr(&binding.handler);
                });
                self.output.push_str(" do ");
                self.unparse_block(body);
            }
            TirExprKind::ContextSlot { slot } => {
                self.output.push_str("$context_slot(");
                self.output.push_str(&format!("{slot})"));
            }
            TirExprKind::WithContext { installs, body } => {
                self.output.push_str("$with_context ");
                self.comma_sep(installs, |s, install| {
                    s.output.push_str(&format!("{} => ", install.slot));
                    s.unparse_expr(&install.record);
                });
                self.output.push_str(" do ");
                self.unparse_block(body);
            }
        }
    }

    fn write_indent(&mut self) {
        for _ in 0..self.indent_level {
            self.output.push_str("    ");
        }
    }

    /// What to print of a parameter or argument list: source form leaves out
    /// the handler context, which no source spells.
    fn shown<'p, P>(&self, list: &'p [P], ty: impl Fn(&P) -> TypeId) -> &'p [P] {
        if self.source_form {
            self.type_table.written_params(list, ty)
        } else {
            list
        }
    }

    /// Emit the closure literal form `|name: Type, ...| body` (with an
    /// optional ` captures[...]` clause) into the unparser's output.
    /// Shared by the `TirExprKind::Closure` arm and by
    /// [`unparse_tir_closure_source`].
    fn unparse_closure_form(
        &mut self,
        params: &[TirLocal],
        body_locals: &[TirLocal],
        captures: &[TirCapture],
        body: &TirExpr,
    ) {
        let params = self.shown(params, |param| param.type_id);
        self.delimited("|", "|", params, |s, param| {
            if param.is_mut {
                s.output.push_str("mut ");
            }
            s.output.push_str(&param.name);
            s.output.push_str(": ");
            let ty = s.type_spelling(param.type_id);
            s.output.push_str(&ty);
        });
        if !captures.is_empty() {
            self.output.push_str(" captures");
            self.delimited("[", "]", captures, |s, cap| s.output.push_str(&cap.name));
        }
        self.output.push(' ');
        let closure_mut_locals = params.iter().chain(body_locals).map(|l| l.is_mut).collect();
        let enclosing = std::mem::replace(&mut self.mut_locals, closure_mut_locals);
        self.unparse_expr(body);
        self.mut_locals = enclosing;
    }
}

fn emit_tir_literal_pattern(lit: &TirLiteralPattern, output: &mut String) {
    match lit {
        TirLiteralPattern::I128(v) => output.push_str(&v.to_string()),
        TirLiteralPattern::U128(v) => output.push_str(&v.to_string()),
        TirLiteralPattern::Bool(b) => output.push_str(if *b { "true" } else { "false" }),
        TirLiteralPattern::Char(c) => output.push_str(&quoted_char(*c)),
        TirLiteralPattern::String(s) => output.push_str(&quoted(s)),
        TirLiteralPattern::Null => output.push_str("null"),
    }
}

fn emit_pattern_literal(value: &PatternLiteral, output: &mut String) {
    match value {
        PatternLiteral::Int { shown, .. } => output.push_str(shown),
        PatternLiteral::Char(c) => output.push_str(&quoted_char(*c)),
        PatternLiteral::Bool(b) => output.push_str(if *b { "true" } else { "false" }),
    }
}

/// A literal or range pattern judged per instance, as written.
#[must_use]
pub fn unparse_instance_pattern(pattern: &InstancePattern) -> String {
    let mut output = String::new();
    emit_instance_pattern(pattern, &mut output);
    output
}

fn emit_instance_pattern(pattern: &InstancePattern, output: &mut String) {
    match pattern {
        InstancePattern::Literal(value) => emit_pattern_literal(value, output),
        InstancePattern::Float(FloatBound { shown, .. }) => output.push_str(shown),
        InstancePattern::Range {
            start,
            end,
            inclusive,
        } => {
            emit_range_bound(start, output);
            output.push_str(if *inclusive { "..=" } else { "..<" });
            emit_range_bound(end, output);
        }
    }
}

fn emit_range_bound(bound: &RangeBound, output: &mut String) {
    match bound {
        RangeBound::Discrete(value) => emit_pattern_literal(value, output),
        RangeBound::Float(FloatBound { shown, .. }) => output.push_str(shown),
    }
}

/// Map a TIR inline hint to its `#[inline...]` attribute, or `None` for the
/// default (no attribute).
fn inline_hint_attr(hint: tir::InlineHint) -> Option<&'static str> {
    match hint {
        tir::InlineHint::Auto => None,
        tir::InlineHint::Hint => Some("#[inline]"),
        tir::InlineHint::Always => Some("#[inline(always)]"),
        tir::InlineHint::Never => Some("#[inline(never)]"),
    }
}

fn tir_binary_op_str(op: TirBinaryOp) -> &'static str {
    match op {
        TirBinaryOp::Add => "+",
        TirBinaryOp::Sub => "-",
        TirBinaryOp::Mul => "*",
        TirBinaryOp::Div => "/",
        TirBinaryOp::Mod => "%",
        TirBinaryOp::Eq => "==",
        TirBinaryOp::NotEq => "!=",
        TirBinaryOp::Lt => "<",
        TirBinaryOp::LtEq => "<=",
        TirBinaryOp::Gt => ">",
        TirBinaryOp::GtEq => ">=",
        TirBinaryOp::And => "&&",
        TirBinaryOp::Or => "||",
        TirBinaryOp::BitAnd => "&",
        TirBinaryOp::BitOr => "|",
        TirBinaryOp::BitXor => "^",
        TirBinaryOp::Shl => "<<",
        TirBinaryOp::Shr => ">>",
        TirBinaryOp::NotIdentical => "!==",
    }
}

fn tir_unary_op_str(op: TirUnaryOp) -> &'static str {
    match op {
        TirUnaryOp::Neg => "-",
        TirUnaryOp::Not => "!",
        TirUnaryOp::BitNot => "~",
        TirUnaryOp::Ref => "&",
        TirUnaryOp::MutRef => "&mut ",
        TirUnaryOp::Deref => "*",
    }
}

/// Unparse a TIR closure as `|name: Type, …| body`, or `|…| captures[…] body`
/// when it captures. `lower::plan::closure` bakes the result into
/// `$Closure_N^Inspect::inspect` under the alternate flag. The `captures[…]` clause has no
/// surface syntax — closures capture implicitly — but is shown deliberately, so
/// only a non-capturing closure round-trips through the parser.
pub fn unparse_tir_closure_source(
    params: &[TirLocal],
    body_locals: &[TirLocal],
    captures: &[TirCapture],
    body: &TirExpr,
    type_table: &TypeTable,
) -> String {
    let mut unparser = TirUnparser::new(type_table).source_form();
    unparser.unparse_closure_form(params, body_locals, captures, body);
    unparser.output
}

/// Public function to unparse TIR module to pseudo-Wado source
pub fn unparse_tir(module: &TirModule) -> String {
    let type_table_ref = module.type_table.borrow();
    let unparser = TirUnparser::new(&type_table_ref);
    unparser.unparse(module)
}

/// Unparse a `FlatPackage` (flat TIR lists) to pseudo-Wado source
pub fn unparse_flat_package(package: &FlatPackage) -> String {
    let type_table_ref = package.type_table.borrow();
    let mut unparser = TirUnparser::new(&type_table_ref);

    // Globals
    for g in &package.globals {
        unparser.unparse_tir_global(g);
        unparser.output.push('\n');
    }

    // Structs
    for s in &package.structs {
        unparser.unparse_struct(s);
        unparser.output.push('\n');
    }

    // Enums
    for e in &package.enums {
        unparser.unparse_enum(e);
        unparser.output.push('\n');
    }

    // Flags
    for f in &package.flags {
        unparser.unparse_flags_tir(f);
        unparser.output.push('\n');
    }

    // Functions
    for f_rc in &package.functions {
        let f = f_rc.borrow();
        unparser.unparse_function(&f);
        unparser.output.push('\n');
    }

    unparser.output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_binary_op_str() {
        assert_eq!(binary_op_str(BinaryOp::Add), "+");
        assert_eq!(binary_op_str(BinaryOp::Eq), "==");
        assert_eq!(binary_op_str(BinaryOp::And), "&&");
    }

    #[test]
    fn test_compound_op_str() {
        assert_eq!(compound_op_str(CompoundAssignOp::Add), "+=");
        assert_eq!(compound_op_str(CompoundAssignOp::Div), "/=");
    }
}
