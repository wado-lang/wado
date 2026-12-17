// The parser implementation of Wado with recursive descent parser.
// This module must be synchronized with syntax.rs (canonical syntax definition).

use crate::ast::{
    AssertStmt, AssignExpr, AssignTarget, AssocTypeBound, AssociatedConst, AssociatedTypeBinding,
    AssociatedTypeDecl, AstId, AstIdSpace, AstVisitor, AttrArg, AttrEntry, AttrItem, AttrObject,
    AttrValue, Attribute, BinaryExpr, BinaryOp, Block, BreakStmt, BuiltinTypeDecl, CallExpr,
    CastExpr, ChainedComparison, ClosureExpr, ClosureParam, CmBoundary, CmImport,
    CmResourceLinearity, ComparisonChainExpr, CompoundAssignExpr, CompoundAssignOp, Condition,
    ConditionElement, ContinueStmt, EFFECT_HOLE, EXTERNREF_REPR, EffectHandlerBinding, EffectName,
    EffectsSource, EnumCase, EnumDecl, ErrorExpr, ErrorItem, ErrorStmt, ExportTarget, Expr,
    ExprStmt, FieldAccessExpr, FlagsDecl, FlagsVariant, ForOfStmt, ForStmt, FormatSpec, Function,
    FunctionType, GenericParam, GenericType, GlobalDecl, HandleClasses, IdentExpr, IfExpr,
    ImplBlock, ImportAttributes, IndexExpr, InnerAttribute, InterfaceDecl, Item, LabeledBlockExpr,
    LabeledBlockStmt, LetStmt, Literal, LiteralExpr, LoopStmt, MAX_GENERIC_PARAMS, MatchArm,
    MatchExpr, MatchesExpr, MethodCallExpr, Module, NamedType, NamespacedGenericType, Newtype,
    Param, PathScope, PathScopes, PathSegment, Pattern, RangeExpr, RangeKind, ResourceDecl,
    RestClause, RestClauseDecl, ReturnKeyword, ReturnStmt, ScopePath, SelfKind,
    StaticMethodCallExpr, Stmt, StrLit, StructDecl, StructField, StructLiteralExpr,
    StructLiteralField, StructLiteralSpread, StructPatternField, TaggedTemplateExpr,
    TaskReturnStmt, TemplatePart, TemplateStringExpr, TestDecl, TraitBound, TraitDecl, TraitHead,
    TryOpExpr, TupleComprehensionExpr, TupleLiteralExpr, TupleTypeDecl, Type, UnaryExpr, UnaryOp,
    UseDecl, UseItem, UseItemSimple, UseNameSpelling, VariantCase, VariantDecl, Visibility,
    WhileStmt, WithHandlerExpr, WorldDecl, WorldExport, WorldExportFn, WorldExportInterface,
    WorldImport, repeat_outside_signature,
};
use crate::attribute::{CANONICAL, CM, GENERATED, INTERNAL, TODO};
use crate::comment::{Comment, TriviaMap, doc_block};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::escape::{quoted, string_value};
use crate::lexer::{
    LexResult, MAX_NESTING, WILDCARD, defaults_to_float, is_binding_name, is_decimal_integer,
    lex_interpolation,
};
use crate::name::{contract_holder_name, namespaced_name, repeat_pack_name};
use crate::syntax::statement_keyword_name_message;
use crate::token::{Position, Quote, Span, TemplateTokenPart, Token, TokenKind, TokenKind as T};
use crate::{ast, format_spec, hashmap};
use std::sync::Arc;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// The second half of a `GtGt` split into two `>` for nested generics,
    /// until it is consumed. It is the current token meanwhile, so every
    /// lookahead and span reads it before `tokens[pos]`.
    pending_gt: Option<Token>,
    /// The half [`Self::advance`] last consumed, which it hands back.
    consumed_gt: Option<Token>,
    /// How many delimiters (`(`, `[`, `{`) the tokens consumed so far left open.
    delimiter_depth: u32,
    /// The [`Self::delimiter_depth`] at which a `{` is not read as a struct literal: a
    /// condition's own, where it opens the body that follows. A delimiter the
    /// condition opens lifts it, since no body can start inside one.
    struct_literals_restricted_at: Option<u32>,
    /// The text lexed, passed from the lexer.
    source: Arc<str>,
    /// Shebang line, passed from the lexer.
    shebang: Option<String>,
    /// Content of the __DATA__ section, passed from the lexer.
    data_section: Option<String>,
    /// Paths referenced by `#include_str` / `#include_bytes`, collected as they are parsed.
    include_paths: hashmap::IndexMap<String, Span>,
    /// Inner attributes parsed before items. Retained even if parsing fails later,
    /// so callers can check `has_todo()` after a parse error.
    parsed_inner_attributes: Vec<InnerAttribute>,
    /// Each `internal(…)` modifier's paths, collected as they are parsed.
    path_scopes: PathScopes,
    /// The [`crate::ast::AstIdSpace`] every id this parser allocates lives
    /// in. Fresh per top-level parser; template-interpolation sub-parsers
    /// inherit the parent's space (see `parse_interpolation_expr`) so a
    /// module's tree carries exactly one space.
    ast_id_space: AstIdSpace,
    /// Local half of the next [`AstId`] to allocate. Allocated densely
    /// starting from `0` in DFS parse order.
    next_ast_id: u32,
    /// Comments collected by the lexer, ordered by source position. The
    /// parser consumes them in lockstep with token consumption: at every
    /// `alloc_ast_id`, all still-unattached comments whose `span.start`
    /// precedes the next-to-consume token's start are attached to the new
    /// id's leading trivia. See [`crate::comment::TriviaMap`].
    comments: Vec<Comment>,
    /// Index of the next unattached comment in `comments`.
    comment_cursor: usize,
    /// Every comment the lexer read, ordered by position. Kept whether or not
    /// `comments` is, since a declaration's doc comment is part of the AST.
    source_comments: Arc<[Comment]>,
    /// The `{` tokens of the interpolations parsed so far, which the template
    /// token hides from `tokens` as it hides their comments.
    interpolation_braces: Vec<Span>,
    /// Trivia attached to AST nodes during parsing. Exposed via
    /// [`Parser::take_trivia`] for the formatter pipeline.
    trivia: TriviaMap,
    /// Syntax errors collected during error recovery. Drained via
    /// [`Parser::take_errors`] after [`Parser::parse`].
    errors: Vec<ParseError>,
    /// Span of every token read against its lexical class, in source order —
    /// an identifier read as a keyword, or a keyword read as a name. See
    /// [`crate::ast::Module::contextual_keywords`].
    contextual_keywords: Vec<Span>,
    /// Set by [`Parser::parse_expr_recovering`] for the duration of a
    /// statement-level expression. Enables operand-position recovery inside the
    /// binary / assignment parsers: a missing right operand becomes an
    /// [`Expr::Error`] placeholder so the partial expression (`a + <error>`) and
    /// its statement survive. A `checkpoint`/`restore` speculative path that
    /// reaches the recovery branch (a condition's operands do) drops what it
    /// recorded on `restore`, and the parse replacing it records it again, so
    /// a real parse error is never masked.
    recovering: bool,
    effect_hole: EffectHole,
    /// Inside a trait whose head is not `with ()`, where a method's own
    /// `with ()` says it is pure rather than nothing.
    pure_override_allowed: bool,
    bodies: Bodies,
    /// Each skipped body's block, the position of its `{`, and its
    /// [`Self::body_packs`].
    skipped: Vec<(AstId, usize, Option<Vec<String>>)>,
    /// The packs the `impl` or `trait` whose members are being read declares.
    /// A member's `..X` naming none of them, nor one of its own, repeats `X`.
    enclosing_packs: Vec<String>,
    /// The packs in scope while a function's body is read. A `..X` there names
    /// one of them: only a signature mints a repeat, which a call settles.
    body_packs: Option<Vec<String>>,
    /// How many expressions, types and patterns enclose the one being read,
    /// a template hole's parser counting from its template's.
    depth: u32,
}

/// Whether the parser reads function bodies.
#[derive(Clone, Copy, PartialEq)]
enum Bodies {
    Read,
    /// Skipped once the module turns out `#![generated]`.
    SkipIfGenerated,
    /// Each one an empty block, its tokens skipped to the matching `}`.
    Skipped,
}

/// Why a read of a condition's operands rolled back.
enum ConditionRetry {
    /// It holds no `let` and is not a whole plain condition at comparison
    /// precedence, so the expression parser reads it.
    Plain,
    /// A `let` came after operands already joined into a plain expression.
    Chain,
}

/// An operator binding looser than `||`, which a let-chain operand cannot hold
/// unparenthesized: a range or an assignment.
fn binds_looser_than_or(kind: &TokenKind) -> bool {
    range_kind(kind).is_some() || *kind == TokenKind::Eq || compound_assign_op(kind).is_some()
}

fn range_kind(kind: &TokenKind) -> Option<RangeKind> {
    match kind {
        TokenKind::DotDotLt => Some(RangeKind::Exclusive),
        TokenKind::DotDotEq => Some(RangeKind::Inclusive),
        _ => None,
    }
}

fn compound_assign_op(kind: &TokenKind) -> Option<CompoundAssignOp> {
    match kind {
        TokenKind::PlusEq => Some(CompoundAssignOp::Add),
        TokenKind::MinusEq => Some(CompoundAssignOp::Sub),
        TokenKind::StarEq => Some(CompoundAssignOp::Mul),
        TokenKind::SlashEq => Some(CompoundAssignOp::Div),
        TokenKind::PercentEq => Some(CompoundAssignOp::Mod),
        TokenKind::AmpEq => Some(CompoundAssignOp::BitAnd),
        TokenKind::PipeEq => Some(CompoundAssignOp::BitOr),
        TokenKind::CaretEq => Some(CompoundAssignOp::BitXor),
        TokenKind::ShlEq => Some(CompoundAssignOp::Shl),
        TokenKind::ShrEq => Some(CompoundAssignOp::Shr),
        _ => None,
    }
}

/// Where the parse stands on `with _`, which names an effect only inside a
/// signature and mints one parameter however often that signature writes it.
#[derive(Debug, Clone, Copy)]
enum EffectHole {
    /// Not in a signature, so `_` names no effect.
    Outside,
    /// In a signature that has not written one.
    Unwritten,
    /// In a signature, at the first `_` it wrote.
    Written(Span),
}

#[derive(Debug)]
pub struct ParseError {
    pub kind: ParseErrorKind,
    pub message: String,
    pub span: Span,
}

/// Which side of the context-free line a parse error falls on. The grammar the
/// highlighter is generated from must reject every `Syntax` error and may
/// accept a `Restriction`, which `check-grammar` holds it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// The tokens break the context-free syntax.
    Syntax,
    /// The tokens parse, but break a rule a context-free grammar over the same
    /// tokens cannot state, or states only by restating the expression or type
    /// grammar per context: a count or depth limit, what an identifier or a
    /// string spells where the grammar tests no predicate on it, or an
    /// expression or type allowed in one context and not another.
    Restriction,
}

impl ParseError {
    /// The diagnostic for this error, attributed to `file` when the caller
    /// knows one.
    pub fn diagnostic(&self, file: Option<&str>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            code: Code::InvalidSyntax,
            message: format!("parse error: {}", self.message),
            span: Some(DiagnosticSpan::from_span(&self.span, file)),
        }
    }
}

impl From<ParseError> for Diagnostic {
    fn from(e: ParseError) -> Self {
        e.diagnostic(None)
    }
}

type ParseResult<T> = Result<T, ParseError>;

/// Snapshot of [`Parser`] state captured by [`Parser::checkpoint`] for
/// speculative parses that may need to backtrack. Restored via
/// [`Parser::restore`].
#[derive(Debug, Clone, Copy)]
struct ParserCheckpoint {
    pos: usize,
    delimiter_depth: u32,
    comment_cursor: usize,
    next_ast_id: u32,
    pending_gt: Option<Span>,
    consumed_gt: Option<Span>,
    errors_len: usize,
    contextual_keywords_len: usize,
}

/// The path prefix a turbofish pins, in `Wrapper::<T>` or `geo::Wrapper::<T>`.
/// A namespace is as much qualification as a type spells, so no third segment.
struct TurbofishHead {
    namespace: Option<(String, Span)>,
    name: String,
    name_span: Span,
    /// The whole prefix, so a diagnostic points at `geo::Wrapper` and not `Wrapper`.
    span: Span,
}

/// The modifiers written before an item's keyword, each at the span it was
/// written: what [`Parser::reject_ignored_modifiers`] holds to the item.
struct ItemModifiers {
    visibility: Option<Span>,
    export: Option<Span>,
    /// `export(World::name)`, which names a function.
    export_mapping: bool,
    async_: Option<Span>,
    affine: Option<Span>,
}

/// Groups of comparison operators for chain validation
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComparisonChainGroup {
    /// < and <=
    Ascending,
    /// > and >=
    Descending,
    /// ==
    Equality,
    /// != (cannot be chained)
    NotEqual,
}

impl Parser {
    /// Parse a hand-built token stream, in a parse of its own. Used by tests;
    /// production sites that have a full [`crate::lexer::LexResult`] should call
    /// [`Parser::from_lex`] instead so shebang / data section / comments flow
    /// through, and so the ids and the spans name the same parse. The
    /// interpolation re-parser continues its parent's space through
    /// [`Parser::build`] rather than minting one here.
    pub fn new(tokens: Vec<Token>) -> Self {
        Self::build(
            AstIdSpace::next(),
            Arc::from(""),
            tokens,
            None,
            None,
            Arc::from([]),
            Vec::new(),
        )
    }

    /// Parse a complete [`crate::lexer::LexResult`], keeping the comment
    /// stream so the formatter / doc / dump paths can attach leading comments
    /// to AST nodes as ids are allocated. The lexer's errors are not consumed
    /// here — callers route them through [`crate::ParseResult::lex_errors`]
    /// so the wire format keeps the `lexer error:` prefix distinct from
    /// `parse error:`.
    pub fn from_lex(lex: LexResult) -> Self {
        Self::build(
            lex.space,
            lex.source,
            lex.tokens,
            lex.shebang,
            lex.data_section,
            Arc::from(lex.comments.as_slice()),
            lex.comments,
        )
    }

    /// Like [`Parser::from_lex`] but keeps no trivia. Used by the loader and
    /// other non-formatter paths where trivia is allocated then thrown away —
    /// clearing it up front skips the per-AST-id comment-cursor walk and
    /// `Comment::clone` into [`crate::comment::TriviaMap`].
    pub fn from_lex_no_trivia(lex: LexResult) -> Self {
        Self::build(
            lex.space,
            lex.source,
            lex.tokens,
            lex.shebang,
            lex.data_section,
            Arc::from(lex.comments),
            Vec::new(),
        )
    }

    fn build(
        ast_id_space: AstIdSpace,
        source: Arc<str>,
        tokens: Vec<Token>,
        shebang: Option<String>,
        data_section: Option<String>,
        source_comments: Arc<[Comment]>,
        comments: Vec<Comment>,
    ) -> Self {
        // Filter `TokenKind::Error` tokens at construction time so no parser
        // path can mistake one for an identifier or generate a duplicate
        // "expected …, found Error(...)" diagnostic. The lex error is already
        // surfaced through `ParseResult::lex_errors`; the parser has no use
        // for the recovery sentinel.
        let tokens: Vec<Token> = tokens
            .into_iter()
            .filter(|t| !matches!(t.kind, TokenKind::Error(_)))
            .collect();
        Self {
            tokens,
            pos: 0,
            pending_gt: None,
            consumed_gt: None,
            delimiter_depth: 0,
            struct_literals_restricted_at: None,
            source,
            shebang,
            data_section,
            include_paths: hashmap::IndexMap::default(),
            parsed_inner_attributes: Vec::new(),
            path_scopes: hashmap::IndexMap::default(),
            ast_id_space,
            next_ast_id: 0,
            comments,
            comment_cursor: 0,
            source_comments,
            interpolation_braces: Vec::new(),
            trivia: TriviaMap::new(),
            errors: Vec::new(),
            contextual_keywords: Vec::new(),
            recovering: false,
            effect_hole: EffectHole::Outside,
            pure_override_allowed: false,
            bodies: Bodies::Read,
            skipped: Vec::new(),
            enclosing_packs: Vec::new(),
            body_packs: None,
            depth: 0,
        }
    }

    /// Run `parse` one level deeper, refusing past [`MAX_NESTING`] levels.
    fn nested<T>(&mut self, parse: fn(&mut Self) -> ParseResult<T>) -> ParseResult<T> {
        if self.depth == MAX_NESTING {
            return Err(self.restriction_at_span(
                self.peek().span,
                &format!("code may nest at most {MAX_NESTING} levels deep"),
            ));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    /// Skip the function bodies of a `#![generated]` module: each parses as an
    /// empty block, for a caller that reads only declarations. A generated
    /// module is megabytes of bodies.
    #[must_use]
    pub fn skipping_generated_bodies(mut self) -> Self {
        self.bodies = Bodies::SkipIfGenerated;
        self
    }

    /// Whether the module is `#![generated]`, read from its inner attributes
    /// alone.
    pub fn declares_generated(mut self) -> bool {
        let _ = self.parse_inner_attributes();
        self.parsed_inner_attributes
            .iter()
            .any(|a| a.name == GENERATED)
    }

    /// Read into `module`, the parse's own, the bodies
    /// [`Self::skipping_generated_bodies`] skipped. The tokens are this parse's
    /// still, so nothing is lexed or parsed twice.
    pub fn read_skipped_bodies(&mut self, module: &mut Module) {
        assert!(
            self.skipped_bodies(),
            "only a parse that skipped reads back"
        );
        self.bodies = Bodies::Read;
        let mut read = hashmap::IndexMap::<AstId, Vec<Stmt>>::default();
        for (block, pos, packs) in std::mem::take(&mut self.skipped) {
            self.pos = pos;
            self.body_packs = packs;
            match self.parse_block() {
                Ok(body) => {
                    read.insert(block, body.stmts);
                }
                Err(e) => self.errors.push(e),
            }
        }
        self.body_packs = None;
        module.add_path_scopes(std::mem::take(&mut self.path_scopes));
        let functions = module.items.iter_mut().flat_map(|item| match item {
            Item::Function(func) => std::slice::from_mut(func),
            Item::Impl(decl) => &mut decl.methods[..],
            Item::Trait(decl) => &mut decl.methods[..],
            Item::Interface(decl) => &mut decl.methods[..],
            Item::Resource(decl) => &mut decl.methods[..],
            _ => &mut [],
        });
        for func in functions {
            if let Some(body) = &mut func.body
                && let Some(stmts) = read.swap_remove(&body.id)
            {
                // A body opens with its `contract` clauses, read with the head.
                body.stmts.extend(stmts);
            }
        }
        assert!(read.is_empty(), "every skipped body is a function's");
    }

    /// Whether [`Self::skipping_generated_bodies`] took effect.
    pub fn skipped_bodies(&self) -> bool {
        self.bodies == Bodies::Skipped
    }

    /// Drain the syntax errors collected during error recovery.
    pub fn take_errors(&mut self) -> Vec<ParseError> {
        std::mem::take(&mut self.errors)
    }

    /// Parse fail-fast: return the [`Module`] only if no syntax error was
    /// recovered, otherwise the first error. For callers that require a clean
    /// parse (stdlib loading, expression-snippet tests) and want the old
    /// `Result`-returning shape.
    pub fn parse_strict(&mut self) -> ParseResult<Module> {
        let module = self.parse();
        match self.take_errors().into_iter().next() {
            Some(e) => Err(e),
            None => Ok(module),
        }
    }

    /// Allocate a fresh [`AstId`], dense in `0..next_ast_id` and assigned in
    /// parse order within this parser's `ast_id_space`. Also attaches every
    /// not-yet-attached comment preceding the next token as leading trivia on
    /// the returned id: DFS parse order means the outermost node at a source
    /// position allocates first, so the comment lands where it belongs.
    fn alloc_ast_id(&mut self) -> AstId {
        let id = AstId::new(self.ast_id_space, self.next_ast_id);
        self.next_ast_id += 1;
        // Comment-stream lockstep: pure tokenisations skip the Vec
        // allocation entirely. Most AST nodes have no preceding
        // comments, so the empty-cursor check happens on the parser
        // hot path.
        if self.comment_cursor < self.comments.len() {
            let next_token_start = self
                .tokens
                .get(self.pos)
                .map(|t| t.span.start)
                .unwrap_or(u32::MAX);
            if self.comments[self.comment_cursor].span.start < next_token_start {
                let mut leading: Vec<Comment> = Vec::new();
                while self.comment_cursor < self.comments.len()
                    && self.comments[self.comment_cursor].span.start < next_token_start
                {
                    leading.push(self.comments[self.comment_cursor].clone());
                    self.comment_cursor += 1;
                }
                self.trivia.attach_leading(id, leading);
            }
        }
        id
    }

    /// The doc comment of the declaration whose first token, an attribute's
    /// included, is the current one: the `///` block between it and the
    /// token before, which a comment on that token's own line does not start.
    fn doc_comment_here(&mut self) -> Option<String> {
        let first = self.tokens.get(self.pos)?;
        let previous = self.pos.checked_sub(1).map(|p| self.tokens[p].span);
        let after = previous.map_or(0, |p| p.end);
        let to = self
            .source_comments
            .partition_point(|c| c.span.start < first.span.start);
        let before = &self.source_comments[..to];
        let from = before.partition_point(|c| {
            c.span.start < after || previous.is_some_and(|p| c.span.line == p.end_line)
        });
        self.trivia.mark_doc_lines(&before[from..]);
        doc_block(&before[from..], first.span.line)
    }

    /// Consume and return the parser's accumulated trivia. Call this once
    /// after `parse()` returns Ok so the formatter pipeline can read
    /// leading-comment attachments. Sets file-tail dangling comments to
    /// any unattached residue.
    pub fn take_trivia(&mut self) -> TriviaMap {
        let mut comments = std::mem::take(&mut self.comments);
        let dangling = comments.split_off(self.comment_cursor);
        self.comment_cursor = 0;
        let mut trivia = std::mem::take(&mut self.trivia);
        trivia.set_dangling(dangling);
        let mut open_braces = self.open_brace_tokens();
        open_braces.append(&mut self.interpolation_braces);
        open_braces.sort_by_key(|b| b.start);
        // A speculative branch that backtracked parsed its interpolations twice.
        open_braces.dedup_by_key(|b| b.start);
        trivia.set_open_braces(open_braces);
        trivia
    }

    /// Snapshot enough parser state to roll back a speculative parse without
    /// losing comments. A bare `self.pos = saved` would drop every comment the
    /// discarded branch consumed, attached to an id the unparser never visits.
    /// [`Parser::restore`] rewinds `comment_cursor` and `next_ast_id` and prunes
    /// the trivia allocated in between.
    fn checkpoint(&self) -> ParserCheckpoint {
        ParserCheckpoint {
            pos: self.pos,
            delimiter_depth: self.delimiter_depth,
            comment_cursor: self.comment_cursor,
            next_ast_id: self.next_ast_id,
            pending_gt: self.pending_gt.as_ref().map(|half| half.span),
            consumed_gt: self.consumed_gt.as_ref().map(|half| half.span),
            errors_len: self.errors.len(),
            contextual_keywords_len: self.contextual_keywords.len(),
        }
    }

    /// Record an identifier token the parse reads as a keyword: `test` in
    /// `test "…" { }`, `do`, `resume`, `task`, `trap`, `forward`.
    fn mark_contextual_keyword(&mut self, span: Span) {
        self.contextual_keywords.push(span);
    }

    /// Record the current token when it is a keyword the parse is about to read
    /// as a *name* (`type` in `let type = 1`). Call it immediately before
    /// consuming a name; a keyword no call covers keeps its lexical role.
    fn mark_keyword_name(&mut self) {
        let token = self.peek();
        if matches!(token.kind, TokenKind::Ident(_)) {
            return;
        }
        let span = token.span;
        self.contextual_keywords.push(span);
    }

    fn restore(&mut self, cp: ParserCheckpoint) {
        self.pos = cp.pos;
        self.delimiter_depth = cp.delimiter_depth;
        self.comment_cursor = cp.comment_cursor;
        self.trivia
            .discard_from(AstId::new(self.ast_id_space, cp.next_ast_id));
        self.next_ast_id = cp.next_ast_id;
        let half = |span| Token {
            kind: TokenKind::Gt,
            span,
        };
        self.pending_gt = cp.pending_gt.map(half);
        self.consumed_gt = cp.consumed_gt.map(half);
        // Drop errors recorded inside the speculative branch being rolled back.
        self.errors.truncate(cp.errors_len);
        // Likewise the keyword readings: the branch that replaces this one
        // decides again, and may read the same token as a name.
        self.contextual_keywords
            .truncate(cp.contextual_keywords_len);
        let rolled_back = AstId::new(self.ast_id_space, cp.next_ast_id);
        self.skipped.retain(|(block, ..)| *block < rolled_back);
        self.path_scopes.retain(|id, _| *id < rolled_back);
    }

    /// Returns true if the parsed inner attributes include `#![TODO]`.
    /// Valid even after a parse error: each inner attribute is recorded as it
    /// parses, so the valid ones survive a later malformed attribute or item.
    pub fn has_todo(&self) -> bool {
        self.parsed_inner_attributes.iter().any(|a| a.name == TODO)
    }

    /// Parse an expression with struct literals restricted. Used in contexts
    /// where the expression is followed by a block `{` (if/while/match conditions).
    fn parse_expr_no_struct_literal(&mut self) -> ParseResult<Expr> {
        self.restricting_struct_literals(Self::parse_expr)
    }

    /// Run `parse` with struct literals restricted at the current depth.
    fn restricting_struct_literals<T>(&mut self, parse: impl FnOnce(&mut Self) -> T) -> T {
        let saved = self
            .struct_literals_restricted_at
            .replace(self.delimiter_depth);
        let result = parse(self);
        self.struct_literals_restricted_at = saved;
        result
    }

    /// Whether a `{` here may not start a struct literal.
    fn struct_literals_restricted(&self) -> bool {
        self.struct_literals_restricted_at == Some(self.delimiter_depth)
    }

    /// Check if `Name {` should be parsed as a struct literal by looking at
    /// the content inside the braces. This avoids relying on naming conventions
    /// to distinguish struct literals from blocks.
    ///
    /// Returns true if the current `{` token is followed by content that looks
    /// like struct field syntax: `{ field: ... }`, `{ field, ... }`, `{ field }`,
    /// or `{ }` (empty struct).
    fn looks_like_struct_literal_content(&self) -> bool {
        let after_brace = &self.peek_nth(1).kind;

        // Empty struct: `Name { }`
        if matches!(after_brace, TokenKind::RBrace) {
            return true;
        }

        // Leading spread: `Name { ..base }`
        if matches!(after_brace, TokenKind::DotDot) {
            return true;
        }

        // First token must be a valid field name (identifier, keyword, or string literal)
        let is_string_lit = matches!(after_brace, TokenKind::StringLit { .. });
        if after_brace.as_ident_name().is_none()
            && after_brace.as_keyword_str().is_none()
            && !is_string_lit
        {
            return false;
        }

        // Check what follows the field name
        match &self.peek_nth(2).kind {
            // `{ field: value }` - but not `{ field:: ... }`
            TokenKind::Colon => !matches!(&self.peek_nth(3).kind, TokenKind::Colon),
            // `{ field, ... }` or `{ field }` - shorthand (not valid for string literal keys)
            TokenKind::Comma | TokenKind::RBrace => !is_string_lit,
            _ => false,
        }
    }

    /// Parse the token stream into a [`Module`]. Always succeeds: syntax
    /// errors are recovered and collected into `self.errors`, drained by
    /// [`Parser::take_errors`]. An unparsable item becomes an [`Item::Error`]
    /// node (see `Parser::recover_item`); a broken statement inside a block
    /// becomes a [`Stmt::Error`] placeholder (see `Parser::error_stmt`).
    pub fn parse(&mut self) -> Module {
        // `parse_inner_attributes` records each attribute as it parses, so a
        // malformed one only loses itself; the rest stay in the module.
        if let Err(e) = self.parse_inner_attributes() {
            self.errors.push(e);
        }
        let inner_attributes = self.parsed_inner_attributes.clone();
        if self.bodies == Bodies::SkipIfGenerated {
            self.bodies = if inner_attributes.iter().any(|a| a.name == GENERATED) {
                Bodies::Skipped
            } else {
                Bodies::Read
            };
        }

        let mut items = Vec::new();

        while !self.is_at_end() {
            let before = self.pos;
            match self.parse_item() {
                Ok(item) => items.push(item),
                Err(e) => {
                    self.errors.push(e);
                    items.push(self.recover_item(before));
                }
            }
        }

        let syntax_errors = self.errors.iter().map(|e| e.span).collect();
        let mut module = Module::with_metadata(
            Arc::clone(&self.source),
            items,
            inner_attributes,
            self.shebang.take(),
            self.data_section.take(),
            std::mem::take(&mut self.include_paths),
            self.ast_id_space,
            self.next_ast_id,
            syntax_errors,
            std::mem::take(&mut self.contextual_keywords),
        );
        module.add_path_scopes(std::mem::take(&mut self.path_scopes));
        module
    }

    /// `pub`, `internal`, `internal("./p", …)`, or none of them.
    fn parse_visibility(&mut self) -> ParseResult<Visibility> {
        if self.check(&TokenKind::Pub) {
            self.advance();
            return Ok(Visibility::Public);
        }
        if !self.check(&TokenKind::Internal) {
            return Ok(Visibility::Private);
        }
        let start = self.advance().span;
        if !self.check(&TokenKind::LParen) {
            return Ok(Visibility::Internal);
        }
        self.advance();
        // No comment is the scope's own: the unparser places the ones among
        // its paths by position, and any other belongs to the item.
        let id = AstId::new(self.ast_id_space, self.next_ast_id);
        self.next_ast_id += 1;
        let mut paths = Vec::new();
        loop {
            if !matches!(self.peek_kind(), TokenKind::StringLit { .. }) {
                return Err(self.error_at_span(
                    self.peek().span,
                    "`internal(…)` lists the paths of the modules it reaches, as string literals",
                ));
            }
            let span = self.peek().span;
            paths.push(ScopePath {
                path: self.take_string()?,
                span,
            });
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
            if self.check(&TokenKind::RParen) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RParen)?.span;
        self.path_scopes.insert(
            id,
            PathScope {
                paths,
                span: start.merge(&end),
            },
        );
        Ok(Visibility::Within(id))
    }

    /// True when the current token is a *hard* item keyword: a reserved word
    /// that can only begin a top-level item and never appears as an identifier
    /// or statement start. This is the safe sync set for *block* termination —
    /// a missing `}` is recovered by ending the block here. It deliberately
    /// excludes the contextual keywords `flags` and `type` (both valid as
    /// identifiers, e.g. `flags = flags | 1;` or `type` as a name), the
    /// attribute-start `#` (also begins `#include_str(...)`), and the
    /// contextual `test` keyword (an ordinary identifier, e.g. `test(1, 2)`).
    fn at_hard_item_keyword(&self) -> bool {
        matches!(
            self.peek_kind(),
            T::Use
                | T::Fn
                | T::Interface
                | T::Struct
                | T::Enum
                | T::Variant
                | T::Impl
                | T::Trait
                | T::Resource
                | T::World
                | T::Global
                | T::Pub
                | T::Export
                | T::Affine
        )
    }

    /// True when the current token starts a declaration valid *inside* a
    /// function body (`Stmt::Item`). Excludes the never-local keywords and any
    /// visibility prefix — a local item is always private, so a prefixed form
    /// falls through to the "probably a missing `}`" recovery. `flags` and `type`
    /// are contextual, so only `flags <IDENT>` / `type <IDENT>` count.
    fn at_local_item_start(&self) -> bool {
        self.local_item_starts_at(0)
    }

    /// [`Self::at_local_item_start`] asked `at` tokens ahead, so the same
    /// question answers the same way past a run of attributes.
    fn local_item_starts_at(&self, at: usize) -> bool {
        match self.peek_nth(at).kind {
            T::Struct | T::Enum | T::Variant | T::Impl | T::Trait | T::Affine => true,
            T::Flags | T::Type => matches!(self.peek_nth(at + 1).kind, TokenKind::Ident(_)),
            _ => false,
        }
    }

    /// True at the `#` of an attribute (`#[…]`), as opposed to a compile-time
    /// literal (`#file`).
    fn at_attribute(&self) -> bool {
        self.check(&TokenKind::Hash) && matches!(self.peek_nth(1).kind, TokenKind::LBracket)
    }

    /// How many tokens the attributes at the current position span, so a
    /// statement can dispatch on what they decorate without consuming them.
    fn attributes_end(&self) -> usize {
        let mut at = 0;
        while matches!(self.peek_nth(at).kind, TokenKind::Hash)
            && matches!(self.peek_nth(at + 1).kind, TokenKind::LBracket)
        {
            at += 1;
            let mut depth = 0;
            loop {
                match self.peek_nth(at).kind {
                    TokenKind::LBracket => depth += 1,
                    TokenKind::RBracket => depth -= 1,
                    TokenKind::Eof => return at,
                    _ => {}
                }
                at += 1;
                if depth == 0 {
                    break;
                }
            }
        }
        at
    }

    /// True `at` tokens ahead of a visibility modifier (`pub`/`internal`/
    /// `export`) followed by a local-item-start keyword — `pub struct` or
    /// `internal type Foo` in block position. A local item is always private
    /// (see `at_local_item_start`'s doc), so this shape is never valid; it
    /// exists only so `parse_stmt_in_block` can give it a dedicated error
    /// instead of the generic "expected `}`" recovery.
    fn visibility_prefixed_local_item_starts_at(&self, at: usize) -> bool {
        matches!(self.peek_nth(at).kind, T::Pub | T::Internal | T::Export)
            && self.local_item_starts_at(at + 1)
    }

    /// True when the current token can begin a top-level item. This is the sync
    /// set for the item-loop's panic-mode recovery, where (unlike inside a
    /// block) every item keyword — including the contextual `flags` / `type` /
    /// `test` and the attribute-start `#` — unambiguously starts the next item.
    fn at_item_start(&self) -> bool {
        if self.at_hard_item_keyword() || matches!(self.peek_kind(), T::Flags | T::Type | T::Hash) {
            return true;
        }
        matches!(self.peek_kind(), TokenKind::Ident(name) if name == "test")
    }

    /// Skip the unparsable token run starting at `before` up to (but not
    /// including) the next item-start token or EOF, and return an
    /// [`Item::Error`] covering it. Guarantees forward progress: if still at
    /// `before`, consume one token so the caller's loop cannot spin.
    fn recover_item(&mut self, before: usize) -> Item {
        let id = self.alloc_ast_id();
        let start = self.tokens[before].span;
        if self.pos == before {
            self.advance();
        }
        while !self.is_at_end() && !self.at_item_start() {
            self.advance();
        }
        let end = self.tokens[self.pos.saturating_sub(1)].span;
        Item::Error(ErrorItem {
            id,
            span: start.merge(&end),
        })
    }

    /// Skip tokens after a failed statement until a statement/block boundary:
    /// a `;` (consumed), or `}` / a hard item keyword / EOF (left in place).
    /// Guarantees forward progress.
    fn recover_in_block(&mut self, before: usize) {
        if self.pos == before {
            self.advance();
        }
        loop {
            if self.is_at_end() || self.check(&TokenKind::RBrace) || self.at_hard_item_keyword() {
                break;
            }
            if self.check(&TokenKind::Semicolon) {
                self.advance();
                break;
            }
            self.advance();
        }
    }

    // Token handling

    /// The current token. The second half of a split `>>` is a `>` of its
    /// own, so a lookahead taken between the halves sees it rather than the
    /// token after it.
    fn peek(&self) -> &Token {
        self.peek_nth(0)
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    /// Peek at the nth token ahead (0 = current, 1 = next, etc.)
    fn peek_nth(&self, n: usize) -> &Token {
        let idx = match (&self.pending_gt, n) {
            (Some(half), 0) => return half,
            (Some(_), n) => self.pos + n - 1,
            (None, n) => self.pos + n,
        };
        // Past the end is the last token, `Eof`.
        &self.tokens[idx.min(self.tokens.len() - 1)]
    }

    fn is_at_end(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn advance(&mut self) -> &Token {
        if let Some(half) = self.pending_gt.take() {
            return self.consumed_gt.insert(half);
        }
        self.consumed_gt = None;
        if !self.is_at_end() {
            self.pos += 1;
            match self.tokens[self.pos - 1].kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                    self.delimiter_depth += 1;
                }
                // Recovery may skip an opening delimiter its closing one follows.
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    self.delimiter_depth = self.delimiter_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
        &self.tokens[self.pos - 1]
    }

    /// The token last consumed: a half where a `>>` was split, since each half
    /// closes a list of its own.
    fn previous(&self) -> &Token {
        self.consumed_gt
            .as_ref()
            .unwrap_or(&self.tokens[self.pos - 1])
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(self.peek_kind()) == std::mem::discriminant(kind)
    }

    /// Check for `..` or `...` token (the latter will produce an error when consumed via `consume_dot_dot`).
    fn check_dot_dot_or_ellipsis(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::DotDot | TokenKind::DotDotDot)
    }

    /// Consume a `..` token. If `...` is found, emit a helpful error.
    fn consume_dot_dot(&mut self) -> ParseResult<Span> {
        if matches!(self.peek_kind(), TokenKind::DotDotDot) {
            return Err(
                self.error_at_span(self.peek().span, "unexpected `...`; did you mean `..`?")
            );
        }
        let span = self.peek().span;
        self.expect(&TokenKind::DotDot)?;
        Ok(span)
    }

    fn expect(&mut self, kind: &TokenKind) -> ParseResult<&Token> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(self.error_at_span(
                self.peek().span,
                &format!("expected {kind}, found {}", self.peek_kind()),
            ))
        }
    }

    /// Expect a > token for closing generic type arguments.
    /// Handles the case where >> is lexed as `GtGt` instead of two separate Gt tokens.
    /// This is necessary for nested generics like List<Tuple<String, String>>.
    fn expect_gt(&mut self) -> ParseResult<()> {
        // A `>` of its own, or the second half of a split `>>`.
        if self.check(&TokenKind::Gt) {
            self.advance();
            return Ok(());
        }

        // Check for GtGt (>>) - split it into two Gt tokens
        if self.check(&TokenKind::GtGt) {
            let span = self.advance().span;
            self.consumed_gt = Some(Token {
                kind: TokenKind::Gt,
                span: Span {
                    end: span.start + 1,
                    end_line: span.line,
                    end_column: span.column + 1,
                    ..span
                },
            });
            self.pending_gt = Some(Token {
                kind: TokenKind::Gt,
                span: Span {
                    start: span.start + 1,
                    column: span.column + 1,
                    ..span
                },
            });
            return Ok(());
        }

        Err(self.error_at_span(
            self.peek().span,
            &format!("expected `>`, found {}", self.peek_kind()),
        ))
    }

    /// A [`ParseErrorKind::Restriction`] at `span`.
    fn restriction_at_span(&self, span: Span, message: &str) -> ParseError {
        ParseError {
            kind: ParseErrorKind::Restriction,
            message: message.to_string(),
            span,
        }
    }

    /// A [`ParseErrorKind::Syntax`] at `span`.
    fn error_at_span(&self, span: Span, message: &str) -> ParseError {
        ParseError {
            kind: ParseErrorKind::Syntax,
            message: message.to_string(),
            span,
        }
    }

    /// Linearity is a property of the handle type, so it has one home: the
    /// `resource` declaration. Anything else carrying it is rejected.
    fn reject_resource_linearity(&self, attrs: &[Attribute]) -> ParseResult<()> {
        // The attribute is any identifier to a grammar.
        match attrs.iter().find(|a| a.cm_resource_linearity().is_some()) {
            Some(attr) => Err(self.restriction_at_span(
                attr.span,
                "#[cm(..., linearity=...)] declares a resource's linearity; \
                    it belongs on a `resource` declaration",
            )),
            None => Ok(()),
        }
    }

    /// Parse a comma-separated list of items until `terminator` is seen.
    /// Does NOT consume the terminator. Handles trailing commas.
    fn parse_comma_separated<T>(
        &mut self,
        terminator: &TokenKind,
        mut parse_item: impl FnMut(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<Vec<T>> {
        let mut items = Vec::new();
        if !self.check(terminator) {
            items.push(parse_item(self)?);
            while self.check(&TokenKind::Comma) {
                self.advance();
                if self.check(terminator) {
                    break;
                }
                items.push(parse_item(self)?);
            }
        }
        Ok(items)
    }

    /// Like [`parse_comma_separated`], but with element-local error recovery
    /// instead of aborting the whole list: a malformed element is reported,
    /// its tokens are skipped to the next `,` or `terminator`, and `make_error`
    /// supplies a placeholder node so the surviving elements keep their
    /// positions. Always returns (never `Err`), so one broken element no longer
    /// discards the enclosing call / literal.
    fn parse_comma_separated_recovering<T>(
        &mut self,
        terminator: &TokenKind,
        mut parse_item: impl FnMut(&mut Self) -> ParseResult<T>,
        mut make_error: impl FnMut(&mut Self, Span) -> T,
    ) -> Vec<T> {
        let mut items = Vec::new();
        if self.check(terminator) {
            return items;
        }
        loop {
            let before = self.pos;
            match parse_item(self) {
                Ok(item) => items.push(item),
                Err(e) => {
                    self.errors.push(e);
                    let span = self.sync_list_element(before, terminator);
                    items.push(make_error(self, span));
                }
            }
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
            if self.check(terminator) {
                break;
            }
        }
        items
    }

    /// Skip a malformed list element: advance until the next `,`, the list
    /// `terminator`, a closing delimiter, `;`, a hard item keyword, or EOF —
    /// whichever comes first — so the surrounding list can resume at a stable
    /// boundary. Returns the span covering the skipped run (anchored at the
    /// element's first token, `before`). Forward progress is guaranteed by the
    /// caller, which consumes the separating `,` on the next iteration.
    fn sync_list_element(&mut self, before: usize, terminator: &TokenKind) -> Span {
        while !self.is_at_end()
            && !self.check(&TokenKind::Comma)
            && !self.check(terminator)
            && !matches!(
                self.peek_kind(),
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace | TokenKind::Semicolon
            )
            && !self.at_hard_item_keyword()
        {
            self.advance();
        }
        self.skipped_span(before)
    }

    /// Build an [`Expr::Error`] placeholder spanning `span`, allocating a fresh
    /// [`AstId`] so the node participates in the dense id space like any other.
    fn error_expr(&mut self, span: Span) -> Expr {
        Expr::Error(ErrorExpr {
            id: self.alloc_ast_id(),
            span,
        })
    }

    /// Build a [`Stmt::Error`] placeholder spanning `span`, allocating a fresh
    /// [`AstId`] so the node participates in the dense id space like any other.
    fn error_stmt(&mut self, span: Span) -> Stmt {
        Stmt::Error(ErrorStmt {
            id: self.alloc_ast_id(),
            span,
        })
    }

    /// Span covering the recovery run `[before, self.pos)`. When nothing was
    /// skipped (`self.pos <= before`, i.e. the parse failed on the boundary
    /// token itself, as in `let x = ;`), this is the single `before` token's
    /// span — never the inverted `tokens[before]..tokens[before - 1]` that
    /// `Span::merge` would otherwise produce (it takes its start from the first
    /// argument and end from the second).
    fn skipped_span(&self, before: usize) -> Span {
        let start = self.tokens[before].span;
        if self.pos <= before {
            return start;
        }
        start.merge(&self.previous().span)
    }

    /// Parse an expression at statement granularity, recovering on failure by
    /// reporting, skipping to the next statement boundary, and returning an
    /// [`Expr::Error`] over the skipped run — so the enclosing statement survives
    /// and `let x = a + ;` still binds `x`. Call only from statement positions:
    /// it sets [`Parser::recovering`], which a backtracking caller must not.
    fn parse_expr_recovering(&mut self) -> Expr {
        let before = self.pos;
        let result = self.parse_expr_in_recovery();
        self.recover_expr(before, result)
    }

    /// [`Parser::parse_expr`] with operand-position recovery enabled inside the
    /// binary / assignment parsers for the duration of this statement-level
    /// expression. Saved / restored so nesting (a block expression statement
    /// inside this one) composes correctly.
    fn parse_expr_in_recovery(&mut self) -> ParseResult<Expr> {
        let prev = self.recovering;
        self.recovering = true;
        let result = self.parse_expr();
        self.recovering = prev;
        result
    }

    /// The expression parsed from `before`, or on failure an error placeholder
    /// over the tokens skipped to the next expression boundary.
    fn recover_expr(&mut self, before: usize, result: ParseResult<Expr>) -> Expr {
        match result {
            Ok(e) => e,
            Err(e) => {
                self.errors.push(e);
                let span = self.sync_expr_boundary(before);
                self.error_expr(span)
            }
        }
    }

    /// Skip a malformed operand: advance to the next `;`, `,`, an opening or
    /// closing delimiter (`{` / `}` / `)` / `]`), a hard item keyword, or EOF —
    /// none consumed — so recovery stays inside the current delimited context (a
    /// parenthesised sub-expression stops at its `)`, an argument stops at `,` /
    /// `)`). Stopping at `{` is essential: an operand never legitimately crosses
    /// a block-introducing brace, so a failed operand right before an
    /// `if`/`while`/`match` body (e.g. `if a + { … }`) must not swallow the
    /// block. Returns the span of the skipped run anchored at `before`. Used
    /// only for operand-position recovery, gated by [`Parser::recovering`].
    fn sync_operand_boundary(&mut self, before: usize) -> Span {
        while !self.is_at_end()
            && !matches!(
                self.peek_kind(),
                TokenKind::Semicolon
                    | TokenKind::Comma
                    | TokenKind::LBrace
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
            )
            && !self.at_hard_item_keyword()
        {
            self.advance();
        }
        self.skipped_span(before)
    }

    /// Skip a malformed statement-level expression: advance to the next `;`,
    /// `}`, hard item keyword, or EOF — none consumed — so the enclosing
    /// statement can still close on its terminator. Returns the span of the
    /// skipped run anchored at `before`. A boundary token already at `before`
    /// (e.g. `let x = ;`) yields an empty-run span and consumes nothing, so the
    /// statement parser keeps its `;`.
    fn sync_expr_boundary(&mut self, before: usize) -> Span {
        while !self.is_at_end()
            && !self.check(&TokenKind::Semicolon)
            && !self.check(&TokenKind::RBrace)
            && !self.at_hard_item_keyword()
        {
            self.advance();
        }
        self.skipped_span(before)
    }

    /// Consume the `,` separating two entries of an angle-bracket list.
    fn eat_angle_list_comma(&mut self) -> bool {
        if !self.check(&TokenKind::Comma) {
            return false;
        }
        self.advance();
        true
    }

    /// Parse a comma-separated type list inside angle brackets, the opening `<`
    /// already consumed, splitting `>>` for nested generics via `pending_gt`.
    /// Recovery is element-local: a malformed argument is reported, skipped to
    /// the next `,` or `>`, and replaced with a [`Type::Error`]. The closing `>`
    /// is still required, so the enclosing construct recovers at its own boundary.
    fn parse_type_args(&mut self) -> ParseResult<Vec<Type>> {
        let mut args = Vec::new();
        loop {
            let before = self.pos;
            match self.parse_type() {
                Ok(t) => args.push(t),
                Err(e) => {
                    self.errors.push(e);
                    let span = self.sync_type_arg_boundary(before);
                    args.push(Type::Error(span));
                }
            }
            if self.eat_angle_list_comma() {
                continue;
            }
            break;
        }
        self.expect_gt()?;
        Ok(args)
    }

    /// Skip a malformed type argument: advance to the next `,`, a closing angle
    /// bracket (`>` / `>>`), an outer closing delimiter, `;`, a hard item
    /// keyword, or EOF — none consumed — so the type-argument list can resume at
    /// a stable boundary. Returns the span of the skipped run anchored at
    /// `before`.
    fn sync_type_arg_boundary(&mut self, before: usize) -> Span {
        while !self.is_at_end()
            && !self.check(&TokenKind::Comma)
            && !matches!(
                self.peek_kind(),
                TokenKind::Gt
                    | TokenKind::GtGt
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Semicolon
            )
            && !self.at_hard_item_keyword()
        {
            self.advance();
        }
        self.skipped_span(before)
    }

    /// Parse a `+`-separated list of trait bounds: `Bound1 + Bound2 + ...`
    fn parse_trait_bounds(&mut self) -> ParseResult<Vec<TraitBound>> {
        let mut bounds = vec![self.parse_trait_bound()?];
        while self.check(&TokenKind::Plus) {
            self.advance();
            bounds.push(self.parse_trait_bound()?);
        }
        Ok(bounds)
    }

    /// Parse variant pattern bindings: `Name(pat1, pat2, ...)`
    /// Assumes the name has been consumed and current token is `(`.
    ///
    /// `name_id` / `name_span` identify the case-name identifier (the `Some`
    /// in `Some(x)`, or the `Some` part of `Option::Some(x)`). They are used
    /// by the elaborator to record use→def references for LSP navigation.
    fn parse_variant_pattern(
        &mut self,
        name: String,
        qualifier: Option<Type>,
        start_span: Span,
        name_id: AstId,
        name_span: Span,
    ) -> ParseResult<Pattern> {
        self.advance(); // consume (
        let bindings = self.parse_comma_separated_recovering(
            &TokenKind::RParen,
            Self::parse_pattern,
            |_, span| Pattern::Error(span),
        );
        let end_span = self.peek().span;
        self.expect(&TokenKind::RParen)?;
        Ok(Pattern::Variant {
            variant_name: name,
            variant_qualifier: qualifier,
            inferred_qualifier: None,
            name_id,
            name_span,
            bindings,
            span: start_span.merge(&end_span),
        })
    }

    fn parse_pattern_qualified_case_from_first_segment(
        &mut self,
        first_name: String,
        start_span: Span,
    ) -> ParseResult<Pattern> {
        let first_type = if self.check(&TokenKind::Lt) {
            self.advance();
            let args = self.parse_type_args()?;
            Type::Generic(GenericType {
                id: self.alloc_ast_id(),
                name: first_name,
                args,
                span: start_span,
            })
        } else {
            Type::Named(NamedType {
                id: self.alloc_ast_id(),
                name: first_name,
                span: start_span,
            })
        };

        self.expect(&TokenKind::ColonColon)?;
        let (second_name, second_span) = self.consume_member_name_with_span("identifier")?;
        let second_args = if self.check(&TokenKind::Lt) {
            self.advance();
            self.parse_type_args()?
        } else {
            Vec::new()
        };

        // Every segment after the second; the last names the case, the ones
        // before it extend the namespace (`ns::Interface::Type::Case`).
        let mut rest = Vec::new();
        while self.check(&TokenKind::ColonColon) {
            self.advance();
            rest.push(self.consume_member_name_with_span("identifier")?);
        }
        let (qualifier, case_name, case_span) = match (rest.pop(), first_type) {
            (None, first_type) => (first_type, second_name, second_span),
            (Some((case_name, case_span)), Type::Named(t))
                if rest.is_empty() || second_args.is_empty() =>
            {
                let mut namespace = t.name;
                let (mut name, mut name_span) = (second_name, second_span);
                for (segment, span) in rest {
                    namespace = namespaced_name(&namespace, &name);
                    (name, name_span) = (segment, span);
                }
                let qualifier = Type::NamespacedGeneric(Box::new(NamespacedGenericType {
                    id: self.alloc_ast_id(),
                    namespace,
                    name,
                    name_span,
                    args: second_args,
                    span: start_span,
                }));
                (qualifier, case_name, case_span)
            }
            (Some(_), _) => {
                return Err(self.error_at_span(start_span, "invalid qualified case pattern"));
            }
        };

        if self.check(&TokenKind::LBrace) {
            // `ns::Type { ... }` struct destructuring pattern: a qualified path
            // followed by struct-pattern braces. The qualified path is the
            // struct type name; the elaborator strips a namespace prefix when
            // matching (`Pattern::Struct` → `strip_ns_prefix`). Mirrors the
            // `ns::Type { ... }` struct *literal* path in the expression parser.
            let prefix = match &qualifier {
                Type::Named(t) => t.name.clone(),
                Type::Generic(g) => g.name.clone(),
                Type::NamespacedGeneric(n) => namespaced_name(&n.namespace, &n.name),
                _ => unreachable!("qualifier is always a named/generic path"),
            };
            let type_name = format!("{prefix}::{case_name}");
            return self.parse_struct_pattern_fields(Some(type_name));
        }
        let case_id = self.alloc_ast_id();
        if self.check(&TokenKind::LParen) {
            return self.parse_variant_pattern(
                case_name,
                Some(qualifier),
                start_span,
                case_id,
                case_span,
            );
        }
        let end_span = self.peek().span;
        Ok(Pattern::Variant {
            variant_name: case_name,
            variant_qualifier: Some(qualifier),
            inferred_qualifier: None,
            name_id: case_id,
            name_span: case_span,
            bindings: vec![],
            span: start_span.merge(&end_span),
        })
    }

    /// The constant `==` compares with: a bare or qualified path, with the
    /// span of its last segment.
    fn parse_constant_operand(&mut self) -> ParseResult<(Pattern, Span)> {
        let start_span = self.peek().span;
        let name = self.consume_ident()?;
        if !self.check(&TokenKind::Lt) && !self.check(&TokenKind::ColonColon) {
            let pattern = Pattern::Ident {
                id: self.alloc_ast_id(),
                name,
                span: start_span,
            };
            return Ok((pattern, start_span));
        }
        let operand = self.parse_pattern_qualified_case_from_first_segment(name, start_span)?;
        match operand {
            Pattern::Variant {
                ref bindings,
                name_span,
                ..
            } if bindings.is_empty() => Ok((operand, name_span)),
            _ => Err(self.error_at_span(start_span, "`==` takes the path of a constant")),
        }
    }

    fn consume_ident(&mut self) -> ParseResult<String> {
        self.consume_ident_with_span().map(|(name, _)| name)
    }

    /// Consume an identifier (or contextual keyword usable as an identifier) and
    /// return both the name and the span of the identifier token itself.
    ///
    /// Use this when recording `name_span` on AST declaration nodes. The token span
    /// is captured before the token is advanced past, so it accurately covers the
    /// identifier alone (not any surrounding item extent).
    fn consume_ident_with_span(&mut self) -> ParseResult<(String, Span)> {
        // Accept regular identifiers and contextual keywords (flags, type)
        if let Some(name) = self.peek_kind().as_ident_name() {
            let name = name.to_string();
            let span = self.peek().span;
            self.mark_keyword_name();
            self.advance();
            Ok((name, span))
        } else {
            Err(self.expected_name_error("identifier"))
        }
    }

    /// [`Self::consume_ident_with_span`], or the wildcard `_`.
    fn consume_ident_or_wildcard_with_span(&mut self) -> ParseResult<(String, Span)> {
        if self.check(&TokenKind::Underscore) {
            let span = self.advance().span;
            return Ok((WILDCARD.to_string(), span));
        }
        self.consume_ident_with_span()
    }

    /// "expected <what>" where a name goes, or why `_` is not one.
    fn expected_name_error(&self, what: &str) -> ParseError {
        if self.check(&TokenKind::Underscore) {
            return self.wildcard_name_error();
        }
        self.error_at_span(
            self.peek().span,
            &format!("expected {what}, found {}", self.peek_kind()),
        )
    }

    /// `.5` or `5.`: a `.` touching a decimal integer on one side only, which
    /// Wado does not read as a float. `float` is the literal it meant.
    fn bare_decimal_point_error(&self, float: String, dot: Span) -> ParseError {
        self.error_at_span(
            dot,
            &format!("a decimal point needs a digit on each side: write `{float}`"),
        )
    }

    fn wildcard_name_error(&self) -> ParseError {
        self.error_at_span(self.peek().span, "`_` is the wildcard, not a name")
    }

    fn consume_field_name(&mut self) -> ParseResult<String> {
        self.consume_member_name_with_span("field name")
            .map(|(name, _)| name)
    }

    /// Whether the token `n` ahead can name a member, as
    /// [`Self::consume_member_name_with_span`] reads one.
    fn member_name_at(&self, n: usize) -> bool {
        let kind = &self.peek_nth(n).kind;
        kind.as_ident_name().is_some() || kind.as_keyword_str().is_some()
    }

    /// A member's name: an identifier or a keyword. A member is always written
    /// after `::` or `.` (`E::else`, `x.match`), or in its declaration, so a
    /// keyword there is never read as one.
    fn consume_member_name_with_span(&mut self, what: &str) -> ParseResult<(String, Span)> {
        let span = self.peek().span;
        let name = if let Some(name) = self.peek_kind().as_ident_name() {
            name.to_string()
        } else if let Some(keyword) = self.peek_kind().as_keyword_str() {
            keyword.to_string()
        } else {
            return Err(self.expected_name_error(what));
        };
        self.mark_keyword_name();
        // `self` and `Self` lex as identifiers yet read as keywords wherever no
        // parse marks them, so a member they name is marked here.
        if matches!(name.as_str(), "self" | "Self") {
            self.mark_contextual_keyword(span);
        }
        self.advance();
        Ok((name, span))
    }

    // Parsing

    fn parse_item(&mut self) -> ParseResult<Item> {
        let doc = self.doc_comment_here();
        let mut item = self.parse_undocumented_item()?;
        let doc_slot = match &mut item {
            Item::Function(d) => &mut d.doc,
            Item::Interface(d) => &mut d.doc,
            Item::Struct(d) => &mut d.doc,
            Item::Enum(d) => &mut d.doc,
            Item::Variant(d) => &mut d.doc,
            Item::Flags(d) => &mut d.doc,
            Item::Newtype(d) => &mut d.doc,
            Item::Trait(d) => &mut d.doc,
            Item::Resource(d) => &mut d.doc,
            Item::Global(d) => &mut d.doc,
            Item::BuiltinTypeDecl(d) => &mut d.doc,
            Item::Use(_)
            | Item::TupleTypeDecl(_)
            | Item::Impl(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Error(_) => return Ok(item),
        };
        *doc_slot = doc;
        Ok(item)
    }

    fn parse_undocumented_item(&mut self) -> ParseResult<Item> {
        // Parse any leading attributes
        let attrs = self.parse_attributes()?;

        // `internal` and `pub` are mutually exclusive.
        // See docs/wep-2026-06-25-visibility-internal-pub-export.md.
        let vis_span = self.peek().span;
        let mut visibility = self.parse_visibility()?;
        let wrote_visibility = !matches!(visibility, Visibility::Private);
        let has_internal = visibility.is_internal();
        let has_pub = has_internal && self.check(&TokenKind::Pub);
        if has_pub {
            self.advance();
        }

        // `export` implies `pub` (a CM export is part of the public API).
        let export_span = self.check(&TokenKind::Export).then(|| self.advance().span);
        let has_export = export_span.is_some();
        let (export_fn_id, export_targets) = if has_export && self.check(&TokenKind::LParen) {
            let fn_id = self.alloc_ast_id();
            (Some(fn_id), self.parse_export_targets()?)
        } else {
            (None, Vec::new())
        };
        if has_internal && (has_pub || has_export) {
            return Err(self.error_at_span(
                vis_span,
                "`internal` cannot combine with `pub` or `export` \
                    (`export` already implies `pub`)",
            ));
        }

        if has_export {
            visibility = Visibility::Public;
        }

        let async_span = (has_export && self.check(&TokenKind::Async)).then(|| self.advance().span);
        let is_async = async_span.is_some();

        let affine_span = self.check(&TokenKind::Affine).then(|| self.advance().span);
        let is_affine = affine_span.is_some();
        self.reject_ignored_modifiers(&ItemModifiers {
            visibility: wrote_visibility.then_some(vis_span),
            export: export_span,
            export_mapping: !export_targets.is_empty(),
            async_: async_span,
            affine: affine_span,
        })?;

        if !self.check(&TokenKind::Resource) {
            self.reject_resource_linearity(&attrs)?;
        }

        // Check for contextual keyword "test" (identifier followed by string or block)
        if let TokenKind::Ident(name) = self.peek_kind()
            && name == "test"
        {
            return self.parse_test_decl(attrs).map(Item::Test);
        }

        // A local item in a function body is read as a module item is, and
        // what follows it in the body and the impl still sees the packs.
        let outer_packs = std::mem::take(&mut self.enclosing_packs);
        let outer_body_packs = self.body_packs.take();
        let item = match self.peek_kind() {
            TokenKind::Use => self
                .parse_use_decl(visibility, has_export, attrs)
                .map(Item::Use),
            TokenKind::Fn => {
                let id = export_fn_id.unwrap_or_else(|| self.alloc_ast_id());
                self.parse_function(id, visibility, has_export, is_async, attrs, false)
                    .map(|func| {
                        Item::Function(Function {
                            export_targets,
                            ..func
                        })
                    })
            }
            TokenKind::Interface => self
                .parse_interface_decl(visibility, attrs)
                .map(Item::Interface),
            TokenKind::Struct => self
                .parse_struct_decl(visibility, has_export, is_affine, attrs)
                .map(Item::Struct),
            TokenKind::Enum => self
                .parse_enum_decl(visibility, has_export, attrs)
                .map(Item::Enum),
            TokenKind::Variant => self
                .parse_variant_decl(visibility, has_export, is_affine, attrs)
                .map(Item::Variant),
            TokenKind::Flags => self
                .parse_flags_decl(visibility, has_export, attrs)
                .map(Item::Flags),
            TokenKind::Type => self.parse_type_decl(visibility, has_export, attrs),
            TokenKind::Impl => self.parse_impl_block(attrs).map(Item::Impl),
            TokenKind::Trait => self
                .parse_trait_decl(visibility, is_affine, attrs)
                .map(Item::Trait),
            TokenKind::Resource => self
                .parse_resource_decl(visibility, attrs)
                .map(Item::Resource),
            TokenKind::World => self.parse_world_decl(visibility, attrs).map(Item::World),
            TokenKind::Global => self.parse_global_decl(visibility, attrs).map(Item::Global),
            _ => Err(self.error_at_span(
                self.peek().span,
                &format!("expected item, found {}", self.peek_kind()),
            )),
        };
        self.enclosing_packs = outer_packs;
        self.body_packs = outer_body_packs;
        item
    }

    /// Refuses a modifier the item that follows would ignore: a modifier an
    /// item does not read must not read as one that took effect.
    fn reject_ignored_modifiers(&self, modifiers: &ItemModifiers) -> ParseResult<()> {
        const REFUSED_EXPORTS: [(TokenKind, &str); 6] = [
            (
                TokenKind::Global,
                "`export` cannot mark a `global`: the Component Model has no global to carry it",
            ),
            (
                TokenKind::Trait,
                "`export` cannot mark a `trait`: the Component Model has no traits, \
                 and `pub` publishes one to Wado packages",
            ),
            (
                TokenKind::Impl,
                "`export` cannot mark an `impl`: a method has no Component Model boundary",
            ),
            (
                TokenKind::World,
                "`export` cannot mark a `world`: a world declares what a component exports",
            ),
            (
                TokenKind::Resource,
                "`export` on a `resource` is not supported: a guest-backed resource does \
                 not cross a component boundary",
            ),
            (
                TokenKind::Interface,
                "`export` on an `interface` is not supported: a world exports an interface \
                 by naming it in its declaration",
            ),
        ];
        let is_test = matches!(self.peek_kind(), TokenKind::Ident(name) if name == "test");
        if let Some(span) = modifiers.affine
            && !matches!(
                self.peek_kind(),
                TokenKind::Struct | TokenKind::Variant | TokenKind::Trait
            )
        {
            return Err(self.error_at_span(
                span,
                "`affine` declares a `struct`, a `variant` or a `trait`",
            ));
        }
        if modifiers.export_mapping && !self.check(&TokenKind::Fn) {
            return Err(self.error_at_span(
                self.peek().span,
                "`export(…)` names the world export a function provides, \
                    so a `fn` must follow it",
            ));
        }
        if let Some(span) = modifiers.async_
            && !self.check(&TokenKind::Fn)
        {
            return Err(self.error_at_span(span, "`async` marks an `export fn` only"));
        }
        if let Some(span) = modifiers.export {
            if is_test {
                return Err(self.error_at_span(span, "`export` cannot mark a `test`"));
            }
            if let Some((_, reason)) = REFUSED_EXPORTS.iter().find(|(kind, _)| self.check(kind)) {
                return Err(self.error_at_span(span, reason));
            }
        }
        if let Some(span) = modifiers.visibility {
            if is_test {
                return Err(self.error_at_span(span, "a `test` takes no visibility"));
            }
            if self.check(&TokenKind::Impl) {
                return Err(self.error_at_span(
                    span,
                    "an `impl` takes no visibility: each member states its own",
                ));
            }
        }
        Ok(())
    }

    /// Parse test declaration: `[#[attr]] test "name" { ... }` or `[#[attr]] test { ... }`
    fn parse_test_decl(&mut self, attributes: Vec<Attribute>) -> ParseResult<TestDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        // Consume the "test" identifier (contextual keyword)
        self.mark_contextual_keyword(start_span);
        self.advance();

        // Optional test name (string literal)
        let name = if matches!(self.peek_kind(), TokenKind::StringLit { .. }) {
            Some(self.take_string()?)
        } else {
            None
        };

        // Parse body block
        let body = self.parse_block()?;
        let end_span = body.span;

        Ok(TestDecl {
            id,
            attributes,
            name,
            body,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse global variable declaration: `[pub] global [mut] name: Type = expr;`
    fn parse_global_decl(
        &mut self,
        visibility: Visibility,
        attributes: Vec<Attribute>,
    ) -> ParseResult<GlobalDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Global)?;

        // Optional mut
        let mutable = if self.check(&TokenKind::Mut) {
            self.advance();
            true
        } else {
            false
        };

        // Variable name
        let (name, name_span) = self.consume_ident_with_span()?;

        // Type annotation (required)
        self.expect(&TokenKind::Colon)?;
        let ty = self.parse_type()?;

        self.expect(&TokenKind::Eq)?;
        let initializer = self.parse_detached_expr(DetachedPosition::GlobalInitializer)?;

        let end_span = self.peek().span;
        self.expect(&TokenKind::Semicolon)?;

        Ok(GlobalDecl {
            id,
            name,
            name_span,
            ty,
            initializer,
            mutable,
            visibility,
            attributes,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    fn parse_attributes(&mut self) -> ParseResult<Vec<Attribute>> {
        let mut attrs = Vec::new();

        while self.check(&TokenKind::Hash) {
            // Check if this is an inner attribute (#![...]) - if so, stop
            if self.peek_nth(1).kind == TokenKind::Not {
                break;
            }
            attrs.push(self.parse_attribute()?);
        }

        Ok(attrs)
    }

    /// Parse inner attributes at the start of a module: `#![name]`
    /// Parse the run of `#![...]` inner attributes at the module start. Each
    /// attribute is recorded in `parsed_inner_attributes` as soon as it parses,
    /// so a later malformed attribute does not discard the valid ones already
    /// seen — `has_todo()` stays correct across recovery.
    fn parse_inner_attributes(&mut self) -> ParseResult<()> {
        while self.check(&TokenKind::Hash) && self.peek_nth(1).kind == TokenKind::Not {
            let attr = self.parse_inner_attribute()?;
            self.parsed_inner_attributes.push(attr);
        }
        Ok(())
    }

    /// Parse a single inner attribute: `#![name]`, `#![name("arg")]`, or
    /// `#![name(key = "value", other = "v")]`.
    fn parse_inner_attribute(&mut self) -> ParseResult<InnerAttribute> {
        let start_span = self.peek().span;
        self.expect(&TokenKind::Hash)?;
        self.expect(&TokenKind::Not)?;
        self.expect(&TokenKind::LBracket)?;

        // `#![internal("./p", …)]` bounds the module; the keyword names it.
        let name = if self.check(&TokenKind::Internal) {
            self.advance();
            INTERNAL.to_string()
        } else {
            self.consume_ident()?
        };

        let args = if self.check(&TokenKind::LParen) {
            self.advance();
            let args = self.parse_attr_arg_list()?;
            self.expect(&TokenKind::RParen)?;
            args
        } else {
            Vec::new()
        };

        self.expect(&TokenKind::RBracket)?;

        Ok(InnerAttribute {
            name,
            args,
            span: start_span,
        })
    }

    /// Consume the string literal the cursor is on, with its escapes resolved
    /// the way an expression's string literal has them resolved.
    fn take_string(&mut self) -> ParseResult<StrLit> {
        let token = self.advance().clone();
        let TokenKind::StringLit { raw, quote } = token.kind else {
            unreachable!("the caller matched a string literal")
        };
        // The lexer reported a text that denotes no string, which fails the
        // compile; the raw text stands in for it meanwhile.
        let value = string_value(&raw, quote).unwrap_or_else(|_| raw.clone());
        Ok(StrLit { value, raw, quote })
    }

    /// A field name, spelled as an identifier, a keyword, or a string literal
    /// for JSON compatibility. A literal comes back too, for printing it back.
    fn take_field_name(&mut self) -> ParseResult<(String, Option<StrLit>)> {
        if matches!(self.peek_kind(), TokenKind::StringLit { .. }) {
            let quoted = self.take_string()?;
            Ok((quoted.value.clone(), Some(quoted)))
        } else {
            Ok((self.consume_field_name()?, None))
        }
    }

    /// Check that a shorthand field, which reads or binds the variable of the
    /// field's name, names one a variable can take. `rest` is what the
    /// explicit form writes after the colon.
    fn check_shorthand_name(
        &self,
        name: &str,
        quoted: Option<&StrLit>,
        span: Span,
        rest: &str,
    ) -> ParseResult<()> {
        if is_binding_name(name) {
            return Ok(());
        }
        let written = quoted.map_or_else(|| name.to_string(), StrLit::as_written);
        let message = format!(
            "a shorthand field must name a variable, and `{name}` cannot; write `{written}: {rest}`"
        );
        // A keyword is a token of its own, but what a quoted name spells is not.
        Err(match quoted {
            Some(_) => self.restriction_at_span(span, &message),
            None => self.error_at_span(span, &message),
        })
    }

    /// Parse a comma-separated list of attribute arguments up to the closing
    /// delimiter. Shared between inner attributes (`#![...]`) and outer
    /// attributes (`#[...]`). Does not consume the closing `)`. An array holds
    /// parameter names where `names`, and text everywhere else.
    fn parse_attr_arg_list(&mut self) -> ParseResult<Vec<AttrArg>> {
        let mut args: Vec<AttrArg> = Vec::new();
        loop {
            // `as_ident_name`, so a contextual keyword can be a key.
            let key = self.peek_kind().as_ident_name().map(str::to_string);
            let arg = match (key, self.peek_kind().clone()) {
                (_, TokenKind::StringLit { .. }) => AttrArg::Str(self.take_string()?),
                (Some(value), _) => {
                    self.mark_keyword_name();
                    self.advance();
                    // Check if this identifier is followed by '=' making it a key=value pair
                    if self.check(&TokenKind::Eq) {
                        self.advance();
                        match self.peek_kind().clone() {
                            TokenKind::StringLit { .. } => {
                                AttrArg::KeyValue(value, self.take_string()?)
                            }
                            TokenKind::LBracket => {
                                self.advance();
                                // The first item decides: an array holds strings
                                // or identifiers, and the attribute's reader
                                // rejects the kind it does not take.
                                let names = self.peek_kind().as_ident_name().is_some();
                                let mut strings: Vec<StrLit> = Vec::new();
                                let mut idents: Vec<String> = Vec::new();
                                if !self.check(&TokenKind::RBracket) {
                                    loop {
                                        let kind = self.peek_kind().clone();
                                        match (&kind, kind.as_ident_name()) {
                                            (TokenKind::StringLit { .. }, _) if !names => {
                                                strings.push(self.take_string()?);
                                            }
                                            (_, Some(named)) if names => {
                                                idents.push(named.to_string());
                                                self.mark_keyword_name();
                                                self.advance();
                                            }
                                            _ => {
                                                let span = self.peek().span;
                                                let expected = if names {
                                                    "expected an identifier in attribute array"
                                                } else {
                                                    "expected string literal in attribute array"
                                                };
                                                return Err(self.error_at_span(span, expected));
                                            }
                                        }
                                        if self.check(&TokenKind::Comma) {
                                            self.advance();
                                            if self.check(&TokenKind::RBracket) {
                                                break;
                                            }
                                        } else {
                                            break;
                                        }
                                    }
                                }
                                self.expect(&TokenKind::RBracket)?;
                                if names {
                                    AttrArg::KeyIdentArray(value, idents)
                                } else {
                                    AttrArg::KeyArray(value, strings)
                                }
                            }
                            TokenKind::NumberLit(number) => {
                                self.advance();
                                AttrArg::KeyNumber(value, number)
                            }
                            TokenKind::Minus
                                if matches!(self.peek_nth(1).kind, TokenKind::NumberLit(_)) =>
                            {
                                self.advance();
                                let TokenKind::NumberLit(number) = self.peek_kind().clone() else {
                                    unreachable!("the lookahead saw a number");
                                };
                                self.advance();
                                AttrArg::KeyNumber(value, format!("-{number}"))
                            }
                            _ => {
                                // `negative = len` names something in the source,
                                // so it stays unquoted and keeps its own shape.
                                let Some(named) =
                                    self.peek_kind().as_ident_name().map(str::to_string)
                                else {
                                    let span = self.peek().span;
                                    return Err(self.error_at_span(
                                        span,
                                        "expected a string, a number, an array, or an identifier after `=`",
                                    ));
                                };
                                self.mark_keyword_name();
                                self.advance();
                                AttrArg::KeyIdent(value, named)
                            }
                        }
                    } else {
                        AttrArg::Ident(value)
                    }
                }
                (None, TokenKind::NumberLit(value)) => {
                    self.advance();
                    AttrArg::Number(value)
                }
                // `#[ambient(_)]`: every effect, as `with _` is every row.
                (None, TokenKind::Underscore) => {
                    self.advance();
                    AttrArg::Ident("_".to_string())
                }
                (None, _) => break,
            };
            args.push(arg);
            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        Ok(args)
    }

    fn parse_attribute(&mut self) -> ParseResult<Attribute> {
        let start_span = self.peek().span;
        self.expect(&TokenKind::Hash)?;
        self.expect(&TokenKind::LBracket)?;

        let name = self.consume_ident()?;

        let args = if self.check(&TokenKind::LParen) {
            self.advance();
            let args = self.parse_attr_arg_list()?;
            self.expect(&TokenKind::RParen)?;
            args
        } else {
            Vec::new()
        };

        self.expect(&TokenKind::RBracket)?;

        // Recorded, not returned: the attribute still parses, so the item does
        // not cascade into recovery errors.
        // Both rules hang on the attribute's name, which a grammar reads as
        // any identifier.
        if name == "serde" {
            self.errors
                .push(self.restriction_at_span(start_span, &serde_attr_advice(&args)));
        }

        let cm_boundary = parse_cm_boundary(&name, &args)
            .map_err(|message| self.restriction_at_span(start_span, &message))?;

        Ok(Attribute {
            name,
            args,
            cm_boundary,
            span: start_span,
        })
    }

    fn parse_resource_decl(
        &mut self,
        visibility: Visibility,
        attrs: Vec<Attribute>,
    ) -> ParseResult<ResourceDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Resource)?;
        let name_span = self.peek().span;
        let name = self.consume_ident()?;

        // Parse optional generic type parameters: `resource Future<T> { ... }`
        let type_params = self.parse_generic_params()?;

        let parent = if self.check(&TokenKind::Extends) {
            self.advance();
            let parent = self.parse_type()?;
            if self.check(&TokenKind::Comma) {
                let span = self.peek().span;
                return Err(self.error_at_span(span, "a resource extends a single parent"));
            }
            Some(parent)
        } else {
            None
        };

        // Either `resource Name;` (opaque) or `resource Name { ... }` (with methods)
        let (methods, end_span) = if self.check(&TokenKind::LBrace) {
            self.advance(); // consume '{'

            let mut methods = Vec::new();
            while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
                // Reuse effect method parser for resource methods
                methods.push(self.parse_interface_method()?);
            }

            let end = self.expect(&TokenKind::RBrace)?.span;
            (methods, end)
        } else {
            let end = self.expect(&TokenKind::Semicolon)?.span;
            (Vec::new(), end)
        };

        Ok(ResourceDecl {
            id,
            name,
            name_span,
            visibility,
            type_params,
            parent,
            attrs,
            methods,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse use declaration with ESM-like syntax:
    /// `use {items} from "source";`
    /// `use {items} from "source" with { version: "1.0" };`
    /// `use _ from "source";` (wildcard: load module without binding names)
    ///
    /// Items can be:
    /// - Simple: `name` or `name as alias`
    /// - Effect functions: `Effect::{func1, func2}` or `Effect::{func1 as alias}`
    /// - Wildcard: `_` (no braces needed)
    fn parse_use_decl(
        &mut self,
        visibility: Visibility,
        is_export: bool,
        attrs: Vec<Attribute>,
    ) -> ParseResult<UseDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Use)?;

        // Check for wildcard import: `use _ from "..."`
        let mut items_span = None;
        let modifier = if is_export {
            "export".to_string()
        } else {
            visibility
                .keyword(Some(&self.path_scopes))
                .trim_end()
                .to_string()
        };
        let items = if self.check(&TokenKind::Underscore) {
            let span = self.advance().span;
            if visibility.reaches_beyond_file() {
                self.errors.push(self.error_at_span(
                    span,
                    &format!("a wildcard import cannot be re-exported; drop `{modifier}`"),
                ));
            }
            vec![UseItem::Wildcard]
        }
        // Check for namespace import: `use name from "..."` (ident followed by `from`)
        else if matches!(self.peek_kind(), TokenKind::Ident(_))
            && matches!(self.peek_nth(1).kind, TokenKind::From)
        {
            let name_span = self.peek().span;
            let name = self.consume_ident()?;
            if visibility.reaches_beyond_file() {
                self.errors.push(self.error_at_span(
                    name_span,
                    &format!(
                        "a namespace cannot be re-exported: `{name}`; drop `{modifier}`, or \
                         re-export its members by name with `{modifier} use {{ ... }} from`"
                    ),
                ));
            }
            vec![UseItem::Namespace { name, name_span }]
        } else {
            // Parse items: `{...}`
            let lbrace_span = self.peek().span;
            self.expect(&TokenKind::LBrace)?;
            let items = self.parse_use_items()?;
            let rbrace_span = self.peek().span;
            self.expect(&TokenKind::RBrace)?;
            items_span = Some(lbrace_span.merge(&rbrace_span));
            items
        };

        // Expect `from`
        self.expect(&TokenKind::From)?;

        // Parse source string
        let source_span = self.peek().span;
        let source_id = self.alloc_ast_id();
        let source = self.consume_string()?;

        // Parse optional `with { ... }` attributes
        let attributes = if self.check(&TokenKind::With) {
            self.advance();
            Some(self.parse_import_attributes()?)
        } else {
            None
        };

        let semicolon = self.expect(&TokenKind::Semicolon)?;
        let end_span = semicolon.span;

        Ok(UseDecl {
            id,
            attrs,
            visibility,
            is_export,
            source,
            source_span,
            source_id,
            items,
            items_span,
            attributes,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse use items inside `{...}`
    fn parse_use_items(&mut self) -> ParseResult<Vec<UseItem>> {
        let mut items = vec![];

        if self.check(&TokenKind::RBrace) {
            return Ok(items);
        }

        loop {
            let name_span = self.peek().span;
            let item = if matches!(self.peek_kind(), TokenKind::StringLit { .. }) {
                self.parse_use_interface_name(name_span)?
            } else {
                let name = self.consume_ident()?;
                self.parse_use_item_after_ident(name, name_span)?
            };
            items.push(item);

            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance(); // consume comma
            if self.check(&TokenKind::RBrace) {
                break; // trailing comma allowed
            }
        }

        Ok(items)
    }

    /// `"ns:pkg/iface@ver" as Name`: an interface imported by its full name.
    fn parse_use_interface_name(&mut self, name_span: Span) -> ParseResult<UseItem> {
        let written = self.consume_string()?;
        let name = written.value.clone();
        let interface =
            CmImport::parse(&name).filter(|cm| cm.function.is_none() && !cm.interface.is_empty());
        let Some(interface) = interface else {
            return Err(self.restriction_at_span(
                name_span,
                &format!(
                    "a string-named import names an interface, as `\"ns:pkg/iface\"`; found `\"{name}\"`"
                ),
            ));
        };
        let (alias, local_span) = self.parse_use_alias(name_span)?;
        let Some(alias) = alias else {
            return Err(self.error_at_span(
                name_span,
                &format!(
                    "a string-named import takes `as`, as `\"{name}\" as Name`, since a string binds no name"
                ),
            ));
        };
        Ok(UseItem::Simple {
            id: self.alloc_ast_id(),
            name,
            spelling: UseNameSpelling::InterfaceName(interface, written),
            name_span,
            alias: Some(alias),
            local_span,
        })
    }

    /// The rest of a `use` item that starts with an identifier: `Effect::{...}`,
    /// or `name` with an optional `as alias`.
    fn parse_use_item_after_ident(
        &mut self,
        name: String,
        name_span: Span,
    ) -> ParseResult<UseItem> {
        if self.check(&TokenKind::ColonColon) {
            self.advance(); // consume `::`
            self.expect(&TokenKind::LBrace)?;
            let functions = self.parse_use_item_simple_list()?;
            let close = self.expect(&TokenKind::RBrace)?.span;
            return Ok(UseItem::InterfaceFunctions {
                id: self.alloc_ast_id(),
                interface_name: name,
                name_span,
                span: name_span.merge(&close),
                functions,
            });
        }
        let (alias, local_span) = self.parse_use_alias(name_span)?;
        Ok(UseItem::Simple {
            id: self.alloc_ast_id(),
            name,
            spelling: UseNameSpelling::Ident,
            name_span,
            alias,
            local_span,
        })
    }

    /// An optional `as alias`, with the span of the name the import binds.
    fn parse_use_alias(&mut self, name_span: Span) -> ParseResult<(Option<String>, Span)> {
        if !self.check(&TokenKind::As) {
            return Ok((None, name_span));
        }
        self.advance();
        let alias_span = self.peek().span;
        Ok((Some(self.consume_ident()?), alias_span))
    }

    /// Parse simple use items (name or name as alias) for use inside `Effect::`{...}
    fn parse_use_item_simple_list(&mut self) -> ParseResult<Vec<UseItemSimple>> {
        let mut items = vec![];

        if self.check(&TokenKind::RBrace) {
            return Ok(items);
        }

        loop {
            let name_span = self.peek().span;
            let name = self.consume_ident()?;
            let (alias, local_span) = self.parse_use_alias(name_span)?;
            items.push(UseItemSimple {
                id: self.alloc_ast_id(),
                name,
                name_span,
                alias,
                local_span,
            });

            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance(); // consume comma
            if self.check(&TokenKind::RBrace) {
                break; // trailing comma allowed
            }
        }

        Ok(items)
    }

    /// Parse import attributes: `{ type: "wasm", provider: "./impl.wado" }`
    ///
    /// Attribute values are a generic scalar/array/object tree. Any key parses
    /// here: the analyzer checks a clause's keys, and Kiln a generated one's.
    fn parse_import_attributes(&mut self) -> ParseResult<ImportAttributes> {
        let open = self.pos;
        let entries = self.parse_attr_object()?;
        Ok(ImportAttributes {
            entries,
            span: self.skipped_span(open),
        })
    }

    /// Parse `{ key: value, ... }`, each entry keeping the spans of its key and
    /// its value.
    fn parse_attr_object(&mut self) -> ParseResult<AttrObject> {
        self.expect(&TokenKind::LBrace)?;
        let entries = self.parse_comma_separated(&TokenKind::RBrace, |p| {
            let (key, key_span) = p.consume_ident_with_span()?;
            p.expect(&TokenKind::Colon)?;
            let AttrItem {
                span: value_span,
                value,
            } = p.parse_attr_item()?;
            Ok((
                key,
                AttrEntry {
                    key_span,
                    value_span,
                    value,
                },
            ))
        })?;
        self.expect(&TokenKind::RBrace)?;
        Ok(entries.into_iter().collect())
    }

    fn parse_attr_item(&mut self) -> ParseResult<AttrItem> {
        let before = self.pos;
        let value = self.parse_attr_value()?;
        Ok(AttrItem {
            span: self.skipped_span(before),
            value,
        })
    }

    /// Parse a single [`AttrValue`]: scalar, array, or nested object.
    fn parse_attr_value(&mut self) -> ParseResult<AttrValue> {
        let span = self.peek().span;
        // Handle unary minus on numeric literals (e.g. `-3`, `-1.5`).
        let negate = if matches!(self.peek_kind(), TokenKind::Minus) {
            self.advance();
            true
        } else {
            false
        };
        match self.peek_kind().clone() {
            TokenKind::StringLit { .. } => {
                if negate {
                    return Err(self.error_at_span(span, "cannot negate a string literal"));
                }
                let s = self.consume_string()?;
                Ok(AttrValue::String(s))
            }
            TokenKind::NumberLit(repr) => {
                self.advance();
                parse_attr_number(&repr, negate).map_err(|message| self.error_at_span(span, &message))
            }
            TokenKind::True => {
                if negate {
                    return Err(self.error_at_span(span, "cannot negate a boolean"));
                }
                self.advance();
                Ok(AttrValue::Bool(true))
            }
            TokenKind::False => {
                if negate {
                    return Err(self.error_at_span(span, "cannot negate a boolean"));
                }
                self.advance();
                Ok(AttrValue::Bool(false))
            }
            TokenKind::LBracket => {
                if negate {
                    return Err(self.error_at_span(span, "cannot negate an array"));
                }
                self.advance();
                let items =
                    self.parse_comma_separated(&TokenKind::RBracket, Self::parse_attr_item)?;
                self.expect(&TokenKind::RBracket)?;
                Ok(AttrValue::Array(items))
            }
            TokenKind::LBrace => {
                if negate {
                    return Err(self.error_at_span(span, "cannot negate an object"));
                }
                Ok(AttrValue::Object(self.parse_attr_object()?))
            }
            other => Err(self.error_at_span(
                span,
                &format!(
                    "expected attribute value (string, number, bool, array, or object), found {other}"
                ),
            )),
        }
    }

    fn consume_string(&mut self) -> ParseResult<StrLit> {
        match self.peek_kind() {
            TokenKind::StringLit { .. } => self.take_string(),
            _ => Err(self.error_at_span(self.peek().span, "expected string literal")),
        }
    }

    /// Parse a function whose `id` the caller allocated at the item's start,
    /// ahead of any prefix (`export(…)`) whose nodes would otherwise take the
    /// item's leading doc comment.
    fn parse_function(
        &mut self,
        id: AstId,
        visibility: Visibility,
        is_export: bool,
        is_async: bool,
        attrs: Vec<Attribute>,
        is_method: bool,
    ) -> ParseResult<Function> {
        let (mut func, contracts) = self
            .parse_function_and_contracts(id, visibility, is_export, is_async, attrs, is_method)?;
        if let Some(contract) = contracts.first() {
            let Some(body) = &mut func.body else {
                return Err(self.error_at_span(
                    contract.span(),
                    "a `contract` needs a body to check it in; one on a bodyless declaration is not supported",
                ));
            };
            body.stmts.splice(0..0, contracts);
        }
        Ok(func)
    }

    /// Parse a function as [`Self::parse_function`] does, handing back its
    /// `contract` clauses rather than opening its body with them.
    fn parse_function_and_contracts(
        &mut self,
        id: AstId,
        visibility: Visibility,
        is_export: bool,
        is_async: bool,
        attrs: Vec<Attribute>,
        is_method: bool,
    ) -> ParseResult<(Function, Vec<Stmt>)> {
        self.reject_resource_linearity(&attrs)?;
        let start_span = self.peek().span;
        self.expect(&TokenKind::Fn)?;

        let (name, name_span) = if is_method {
            self.consume_member_name_with_span("identifier")?
        } else {
            self.consume_ident_with_span()?
        };

        // Parse generic parameters like <T, U> or <T: Ord>
        let mut type_params = self.parse_generic_params()?;

        let held_hole = std::mem::replace(&mut self.effect_hole, EffectHole::Unwritten);
        let lparen_span = self.peek().span;
        self.expect(&TokenKind::LParen)?;
        let params = self.parse_param_list()?;
        let rparen_span = self.peek().span;
        self.expect(&TokenKind::RParen)?;
        let params_span = lparen_span.merge(&rparen_span);

        // A `self` receiver is only meaningful inside a method. A free function
        // spelling `self` is rejected here rather than silently accepted as a
        // value receiver on no receiver type.
        if !is_method && let Some(recv) = params.iter().find(|p| p.self_kind != SelfKind::None) {
            return Err(self.error_at_span(
                recv.span,
                "`self` is only allowed as the receiver of a method",
            ));
        }

        let return_type = self.parse_optional_return_type()?;
        let repeats = self.repeat_pack_params(&type_params, &params, return_type.as_ref());
        type_params.extend(repeats);
        self.bound_generic_params(&type_params, name_span)?;

        let pure_override = std::mem::take(&mut self.pure_override_allowed)
            && self.check(&TokenKind::With)
            && self.peek_nth(1).kind == TokenKind::LParen
            && self.peek_nth(2).kind == TokenKind::RParen;
        let effects = if pure_override {
            for _ in 0..3 {
                self.advance();
            }
            Vec::new()
        } else {
            self.parse_with_clause()?
        };

        // `with _` is sugar for `<effect E> with E`, so the signature carries
        // the parameter it stands for. One per function, as for a written one.
        if let Some(hole) = self.take_effect_hole_param(held_hole) {
            if let Some(declared) = type_params.iter().find(|p| p.is_effect) {
                return Err(self.error_at_span(
                    hole.span,
                    &format!(
                        "`with _` mints an effect parameter, and `{}` already declares one",
                        declared.name
                    ),
                ));
            }
            type_params.push(hole);
        }

        let packs = self
            .packs_in_scope(&type_params)
            .map(str::to_string)
            .collect();
        let outer_body_packs = self.body_packs.replace(packs);
        let contracts_and_body = self.parse_contracts_and_body();
        self.body_packs = outer_body_packs;
        let (contracts, body, decl_end_span) = contracts_and_body?;

        let span = match (&body, decl_end_span) {
            (Some(b), _) => start_span.merge(&b.span),
            (None, Some(end)) => start_span.merge(&end),
            (None, None) => start_span,
        };

        let func = Function {
            id,
            name,
            name_span,
            visibility,
            is_export,
            export_targets: Vec::new(),
            is_async,
            type_params,
            attrs,
            params,
            params_span,
            return_type,
            effects,
            effects_source: if pure_override {
                EffectsSource::Pure
            } else {
                EffectsSource::Written
            },
            holds_contracts_of: None,
            body,
            doc: None,
            span,
        };
        Ok((func, contracts))
    }

    /// A function's `contract` clauses and its body, `None` for a bodyless
    /// declaration, which also hands back where its `;` ends it.
    fn parse_contracts_and_body(
        &mut self,
    ) -> ParseResult<(Vec<Stmt>, Option<Block>, Option<Span>)> {
        let contracts = self.parse_contract_clauses()?;

        // Check for bodyless function declaration (compiler built-in /
        // trait-method signature) e.g., `pub fn stream_new() -> i64;`
        let mut decl_end_span = None;
        let body = if self.check(&TokenKind::Semicolon) {
            self.advance();
            // Span must cover through the terminating `;`, not just the `fn`
            // keyword line. The formatter's blank-line accounting keys off
            // `span.end_line()`; a single-line span would drift once the
            // signature is reflowed across multiple lines, manufacturing
            // blank lines between members on the next pass (idempotency
            // break). A function with a body already covers the full extent
            // via the block span below.
            decl_end_span = Some(self.tokens[self.pos.saturating_sub(1)].span);
            None
        } else if self.bodies == Bodies::Skipped {
            Some(self.skip_block()?)
        } else {
            Some(self.parse_block()?)
        };
        Ok((contracts, body, decl_end_span))
    }

    /// The hidden default method holding the `contract` clauses of the trait
    /// method `method`, whose `fn` is the token at `fn_pos`. It takes the
    /// method's parameters, read again from its head so that they are nodes of
    /// their own, and returns nothing: its body is the clauses.
    fn contract_holder(
        &mut self,
        method: &Function,
        fn_pos: usize,
        contracts: Vec<Stmt>,
    ) -> ParseResult<Function> {
        let end = self.checkpoint();
        self.pos = fn_pos;
        self.expect(&TokenKind::Fn)?;
        self.consume_member_name_with_span("identifier")?;
        let mut type_params = self.parse_generic_params()?;
        let held_hole = std::mem::replace(&mut self.effect_hole, EffectHole::Unwritten);
        let lparen_span = self.expect(&TokenKind::LParen)?.span;
        // The method's call site fills the defaults; the holder is only ever
        // called with every argument, so it keeps none to resolve twice.
        let params: Vec<Param> = self
            .parse_param_list()?
            .into_iter()
            .map(|param| Param {
                default: None,
                ..param
            })
            .collect();
        let rparen_span = self.expect(&TokenKind::RParen)?.span;
        self.effect_hole = held_hole;
        let next_ast_id = self.next_ast_id;
        self.restore(end);
        self.next_ast_id = next_ast_id;
        // The method's `with _` may sit past its parameters, so the holder takes
        // the parameter it minted rather than one its own read finds.
        if let Some(hole) = method.type_params.iter().find(|p| p.name == EFFECT_HOLE) {
            type_params.push(self.effect_hole_param(hole.span));
        }
        let repeats = self.repeat_pack_params(&type_params, &params, None);
        type_params.extend(repeats);

        let span = contracts
            .iter()
            .map(Stmt::span)
            .reduce(|a, b| a.merge(&b))
            .expect("a holder holds a clause");
        Ok(Function {
            id: self.alloc_ast_id(),
            name: contract_holder_name(&method.name),
            name_span: method.name_span,
            visibility: Visibility::Private,
            is_export: false,
            export_targets: Vec::new(),
            is_async: false,
            type_params,
            attrs: Vec::new(),
            params,
            params_span: lparen_span.merge(&rparen_span),
            return_type: None,
            effects: Vec::new(),
            effects_source: EffectsSource::Written,
            holds_contracts_of: Some(method.id),
            body: Some(Block {
                id: self.alloc_ast_id(),
                stmts: contracts,
                span,
            }),
            doc: None,
            span,
        })
    }

    /// The `contract condition, message` clauses after a signature, as the
    /// asserts they open the body with. `contract` is contextual: nothing else
    /// can follow a signature.
    fn parse_contract_clauses(&mut self) -> ParseResult<Vec<Stmt>> {
        let mut clauses = Vec::new();
        while matches!(self.peek_kind(), TokenKind::Ident(name) if name == "contract") {
            let start_span = self.peek().span;
            self.mark_contextual_keyword(start_span);
            let id = self.alloc_ast_id();
            self.advance();
            let condition = self.parse_expr_no_struct_literal()?;
            self.reject_escaping_jump(&condition, DetachedPosition::Contract);
            let message = if self.check(&TokenKind::Comma) {
                self.advance();
                let message = self.parse_expr_no_struct_literal()?;
                self.reject_escaping_jump(&message, DetachedPosition::Contract);
                Some(message)
            } else {
                None
            };
            let end_span = message
                .as_ref()
                .map_or_else(|| condition.span(), Expr::span);
            clauses.push(Stmt::Assert(Box::new(AssertStmt {
                id,
                condition,
                message,
                contract: true,
                span: start_span.merge(&end_span),
            })));
        }
        Ok(clauses)
    }

    /// An expression `position` evaluates apart from the code around it.
    fn parse_detached_expr(&mut self, position: DetachedPosition) -> ParseResult<Expr> {
        let expr = self.parse_expr()?;
        self.reject_escaping_jump(&expr, position);
        Ok(expr)
    }

    /// Reports a jump in `expr` that would leave it. The expression is
    /// evaluated where it is used, so such a jump would leave whatever code
    /// surrounds that use: the caller, a loop around the call, or no function
    /// at all.
    fn reject_escaping_jump(&mut self, expr: &Expr, position: DetachedPosition) {
        let mut finder = EscapingJump::default();
        finder.visit_expr(expr);
        if let Some((jump, span)) = finder.found {
            let message = format!(
                "`{jump}` cannot leave {}: it runs apart from the code around it",
                position.noun()
            );
            self.errors.push(self.restriction_at_span(span, &message));
        }
    }

    /// `(World::name, ns::World::name, …)` after `export`: the world exports
    /// the function provides.
    fn parse_export_targets(&mut self) -> ParseResult<Vec<ExportTarget>> {
        self.expect(&TokenKind::LParen)?;
        let targets = self.parse_comma_separated(&TokenKind::RParen, |p| {
            let start = p.peek().span;
            let mut segments = vec![p.consume_ident()?];
            while p.check(&TokenKind::ColonColon) {
                p.advance();
                segments.push(p.consume_ident()?);
            }
            let span = start.merge(&p.previous().span);
            if !(2..=3).contains(&segments.len()) {
                return Err(p.error_at_span(
                    span,
                    "an export target is `World::name` or `ns::World::name`",
                ));
            }
            let name = segments.pop().expect("two segments at least");
            let world = segments.pop().expect("two segments at least");
            let namespace = segments.pop();
            Ok(ExportTarget {
                id: p.alloc_ast_id(),
                namespace,
                world,
                name,
                span,
            })
        })?;
        self.expect(&TokenKind::RParen)?;
        if targets.is_empty() {
            return Err(self.error_at_span(
                self.previous().span,
                "`export(…)` names at least one world export",
            ));
        }
        Ok(targets)
    }

    fn parse_param_list(&mut self) -> ParseResult<Vec<Param>> {
        let params = self.parse_comma_separated(&TokenKind::RParen, Self::parse_param)?;
        if let Some(recv) = params
            .iter()
            .skip(1)
            .find(|p| p.self_kind != SelfKind::None)
        {
            return Err(self.error_at_span(recv.span, "`self` must be a method's first parameter"));
        }
        let mut seen_default = false;
        for p in &params {
            if p.default.is_some() {
                seen_default = true;
            } else if seen_default {
                return Err(self.error_at_span(
                    p.span,
                    &format!(
                        "parameter '{}' has no default — parameters without defaults cannot follow parameters with defaults",
                        p.name
                    ),
                ));
            }
        }
        Ok(params)
    }

    fn parse_param(&mut self) -> ParseResult<Param> {
        let id = self.alloc_ast_id();
        let attrs = self.parse_attributes()?;
        let start_span = self.peek().span;

        // Handle &self and &mut self for methods
        if self.check(&TokenKind::Ampersand) {
            self.advance();

            // Check for &mut self
            let is_mut = if self.check(&TokenKind::Mut) {
                self.advance();
                true
            } else {
                false
            };

            // Expect "self" identifier
            if let TokenKind::Ident(name) = self.peek_kind()
                && name == "self"
            {
                let self_span = self.peek().span;
                self.advance();
                let self_type = Type::Named(NamedType {
                    id: self.alloc_ast_id(),
                    name: "Self".to_string(),
                    span: start_span,
                });
                let ty = if is_mut {
                    Type::MutReference(Box::new(self_type))
                } else {
                    Type::Reference(Box::new(self_type))
                };
                return Ok(Param {
                    id,
                    attrs,
                    name: "self".to_string(),
                    name_span: self_span,
                    ty,
                    self_kind: if is_mut {
                        SelfKind::MutRef
                    } else {
                        SelfKind::Ref
                    },
                    is_mut: false,
                    default: None,
                    span: start_span.merge(&self_span),
                });
            }

            return Err(self.error_at_span(
                self.peek().span,
                "expected 'self' after '&' in method parameter",
            ));
        }

        // Bare `self` is a by-value receiver that transfers ownership. It is
        // legal only on a resource (checked later, semantically); `fn drop(self)`
        // and consuming `AsyncCall<T>` methods use it. The receiver never carries
        // a type annotation — `self: T` is rejected in favor of `self` / `&self`
        // / `&mut self`.
        if let TokenKind::Ident(name) = self.peek_kind()
            && name == "self"
        {
            if matches!(self.peek_nth(1).kind, TokenKind::Colon) {
                return Err(self.error_at_span(
                    self.peek().span,
                    "`self` cannot have a type annotation; write `self`, `&self`, or `&mut self`",
                ));
            }
            let self_span = self.peek().span;
            self.advance();
            let self_type = Type::Named(NamedType {
                id: self.alloc_ast_id(),
                name: "Self".to_string(),
                span: start_span,
            });
            return Ok(Param {
                id,
                attrs,
                name: "self".to_string(),
                name_span: self_span,
                ty: self_type,
                self_kind: SelfKind::Value,
                is_mut: false,
                default: None,
                span: start_span.merge(&self_span),
            });
        }

        let is_mut = if self.check(&TokenKind::Mut) {
            self.advance();
            true
        } else {
            false
        };

        let (name, name_span) = self.consume_ident_or_wildcard_with_span()?;
        self.expect(&TokenKind::Colon)?;
        let ty = self.parse_type()?;

        let default = if self.check(&TokenKind::Eq) {
            self.advance();
            Some(self.parse_detached_expr(DetachedPosition::DefaultValue)?)
        } else {
            None
        };

        // Through the last token consumed, never the child's span:
        // `Type::Function` reports only its first parameter type's span, and a
        // parameter that stops short loses everything past that point.
        Ok(Param {
            id,
            attrs,
            name,
            name_span,
            ty,
            self_kind: SelfKind::None,
            is_mut,
            default,
            span: start_span.merge(&self.previous().span),
        })
    }

    /// Diagnostic for a bare comma-separated effect row.
    const MULTI_EFFECT_NEEDS_PARENS: &'static str = "`with` takes one effect bare; parenthesize the row for more than one, \
         as in `with (A, B)`";

    /// Diagnostic for `with ()`.
    const EMPTY_EFFECT_ROW: &'static str =
        "`with ()` names no effect; drop the clause, or name the effects the row carries";

    /// Open a `with` row: `Some(true)` parenthesized, `Some(false)` bare,
    /// `None` when there is no `with`. One shape serves every position.
    fn open_with_row(&mut self) -> Option<bool> {
        if !self.check(&TokenKind::With) {
            return None;
        }
        self.advance();
        if self.check(&TokenKind::LParen) {
            self.advance();
            return Some(true);
        }
        Some(false)
    }

    /// Record a `with _` against the signature being parsed. Outside one there
    /// is no parameter to mint, so `_` names nothing.
    fn note_effect_hole(&mut self, span: Span) -> ParseResult<()> {
        match self.effect_hole {
            EffectHole::Outside => Err(self.error_at_span(
                span,
                "`with _` stands for an effect parameter, so it belongs in a declaration's signature",
            )),
            EffectHole::Unwritten => {
                self.effect_hole = EffectHole::Written(span);
                Ok(())
            }
            EffectHole::Written(_) => Ok(()),
        }
    }

    /// Take one effect name of a `with` row, noting it if it is the hole.
    fn consume_effect_name(&mut self) -> ParseResult<EffectName> {
        let (name, span) = self.consume_ident_or_wildcard_with_span()?;
        if name == EFFECT_HOLE {
            self.note_effect_hole(span)?;
        }
        Ok(self.effect_name(name, span))
    }

    fn effect_name(&mut self, name: String, span: Span) -> EffectName {
        EffectName {
            name,
            id: self.alloc_ast_id(),
            span,
        }
    }

    /// The effect parameter a signature's `with _` minted, if it carries one.
    /// `_` is its name, so the clause that asked for it already reads it.
    fn take_effect_hole_param(&mut self, held: EffectHole) -> Option<GenericParam> {
        let EffectHole::Written(span) = std::mem::replace(&mut self.effect_hole, held) else {
            return None;
        };
        Some(self.effect_hole_param(span))
    }

    /// Parse a `with (Effect1, Effect2)` row. Every member is an effect. The
    /// third result says the row was written bare, with no parentheses closing
    /// it.
    fn parse_effect_row(&mut self) -> ParseResult<(Vec<EffectName>, bool)> {
        let Some(parenthesized) = self.open_with_row() else {
            return Ok((Vec::new(), false));
        };

        let mut effects = Vec::new();
        if parenthesized && self.check(&TokenKind::RParen) {
            return Err(self.error_at_span(self.peek().span, Self::EMPTY_EFFECT_ROW));
        }
        loop {
            if parenthesized && self.check(&TokenKind::RParen) {
                break;
            }
            effects.push(self.consume_effect_name()?);
            if !parenthesized || !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }

        if parenthesized {
            self.expect(&TokenKind::RParen)?;
        }
        Ok((effects, !parenthesized))
    }

    /// Parse a declaration's `with` clause, where a comma after a bare effect is
    /// a missing paren; in type position it belongs to the enclosing list.
    fn parse_with_clause(&mut self) -> ParseResult<Vec<EffectName>> {
        let (effects, bare) = self.parse_effect_row()?;
        if bare && self.check(&TokenKind::Comma) {
            return Err(self.error_at_span(self.peek().span, Self::MULTI_EFFECT_NEEDS_PARENS));
        }
        Ok(effects)
    }

    /// Point a `type F = fn() with A, B;` at the parentheses it is missing.
    /// Only a caller whose type is followed by a terminator rather than a list
    /// may ask: elsewhere the comma is the enclosing list's.
    fn reject_bare_effect_row_after_type(&mut self, ty: &Type) -> ParseResult<()> {
        if !self.check(&TokenKind::Comma) {
            return Ok(());
        }
        let Type::Function(f) = ty else {
            return Ok(());
        };
        if f.effects.is_empty() {
            return Ok(());
        }
        Err(self.error_at_span(self.peek().span, Self::MULTI_EFFECT_NEEDS_PARENS))
    }

    /// Consume the `;` separating this statement from the next and return the
    /// span it ends at. A closing `}` separates just as well; nothing else
    /// does — there is no ASI.
    fn expect_stmt_separator(&mut self, fallback: Span) -> ParseResult<Span> {
        if self.check(&TokenKind::Semicolon) {
            return Ok(self.advance().span);
        }
        if self.check(&TokenKind::RBrace) {
            return Ok(fallback);
        }
        Err(self.error_at_span(
            self.peek().span,
            &format!("expected `;` or `}}`, found {}", self.peek_kind()),
        ))
    }

    fn parse_block(&mut self) -> ParseResult<Block> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::LBrace)?;

        let mut stmts = Vec::new();

        // Stop at a hard item keyword so a missing `}` closes the block instead
        // of swallowing the next item. The local-item checks win: `struct` and
        // friends are a valid `Stmt::Item` inside a block, and a `pub struct`
        // should reach `parse_stmt_in_block`'s "cannot be `pub`" error rather
        // than the generic "missing `}`" this loop would report.
        while !self.check(&TokenKind::RBrace)
            && !self.is_at_end()
            && (self.at_local_item_start()
                || self.visibility_prefixed_local_item_starts_at(0)
                || !self.at_hard_item_keyword())
        {
            // A lone `;` is an empty statement: no node, nothing to record.
            if self.check(&TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            let before = self.pos;
            match self.parse_stmt_in_block() {
                Ok(stmt) => stmts.push(stmt),
                Err(e) => {
                    // Replace the broken statement with a Stmt::Error placeholder
                    // and recover to the next boundary so the rest of the block,
                    // and any following items, still parse. The placeholder keeps
                    // a stable span/id for the skipped run so LSP queries over the
                    // surrounding healthy code are unaffected.
                    self.errors.push(e);
                    let start = self.tokens[before].span;
                    self.recover_in_block(before);
                    let end = self.tokens[self.pos.saturating_sub(1)].span;
                    stmts.push(self.error_stmt(start.merge(&end)));
                }
            }
        }

        // Close the block. A missing `}` is reported but recovered: the block
        // ends at the previous token so following items are unaffected.
        let end_span = if self.check(&TokenKind::RBrace) {
            self.advance().span
        } else {
            self.errors
                .push(self.error_at_span(self.peek().span, "expected `}`"));
            self.tokens[self.pos.saturating_sub(1)].span
        };

        Ok(Block {
            id,
            stmts,
            span: start_span.merge(&end_span),
        })
    }

    /// A block read as empty: `{`, then every token through its matching `}`.
    /// An interpolation's braces live inside its template token, so the
    /// braces in `tokens` balance in any well-formed body.
    fn skip_block(&mut self) -> ParseResult<Block> {
        let id = self.alloc_ast_id();
        self.skipped.push((id, self.pos, self.body_packs.clone()));
        let start_span = self.peek().span;
        self.expect(&TokenKind::LBrace)?;
        let mut depth = 1;
        while depth > 0 {
            if self.is_at_end() {
                return Err(self.error_at_span(self.peek().span, "expected `}`"));
            }
            match self.advance().kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => depth -= 1,
                _ => {}
            }
        }
        Ok(Block {
            id,
            stmts: Vec::new(),
            span: start_span.merge(&self.previous().span),
        })
    }

    /// Parse a statement inside a block, allowing optional semicolon for the final expression
    fn parse_stmt_in_block(&mut self) -> ParseResult<Stmt> {
        // Check for labeled block: `LABEL: { ... }`. A local `type Foo = Bar`
        // has no `:` and falls through to the item path below.
        if self.peek_kind().as_ident_name().is_some()
            && matches!(self.peek_nth(1).kind, TokenKind::Colon)
            && matches!(self.peek_nth(2).kind, TokenKind::LBrace)
        {
            return self.parse_labeled_block_stmt();
        }

        // Check for `task return expr;` — identifier "task" followed by keyword `return`
        if let TokenKind::Ident(name) = self.peek_kind()
            && name == "task"
            && matches!(self.peek_nth(1).kind, TokenKind::Return)
        {
            return self.parse_task_return_stmt();
        }

        // Attributes decorate what follows them, so every test below looks past
        // them at the statement they belong to. Without that a `#` in statement
        // position reads as a compile-time literal and the statement is a parse
        // error, which would make `#[allow(...)]` unwritable on these binders.
        let at = if self.at_attribute() {
            self.attributes_end()
        } else {
            0
        };

        // `pub struct`/`internal type Foo`/etc: give this shape a clear,
        // dedicated error instead of falling through to the generic
        // "expected `}`" the caller's recovery would otherwise report.
        if self.visibility_prefixed_local_item_starts_at(at) {
            let span = self.peek_nth(at).span;
            return Err(self.error_at_span(
                span,
                "a local item cannot be `pub`, `internal`, or `export`; \
                 it is always private to its enclosing function",
            ));
        }

        // A local type/impl declaration (`struct`/`enum`/`variant`/`flags`/
        // `type`/`impl`/`trait`). `parse_item` handles the full item grammar;
        // no visibility prefix precedes the keyword here (see
        // `at_local_item_start`'s doc), so the parsed item is always private.
        if self.local_item_starts_at(at) {
            return self.parse_item().map(|item| Stmt::Item(Box::new(item)));
        }

        if matches!(self.peek_nth(at).kind, TokenKind::Let) {
            return self.parse_let_stmt();
        }

        if self.at_resume() {
            return self.parse_resume_stmt();
        }

        match self.peek_kind() {
            TokenKind::Return => self.parse_return_stmt(),
            TokenKind::If => self.parse_if_stmt(),
            TokenKind::While => self.parse_while_stmt(),
            TokenKind::For => self.parse_for_stmt(),
            TokenKind::Loop => self.parse_loop_stmt(),
            TokenKind::Break => self.parse_break_stmt(),
            TokenKind::Continue => self.parse_continue_stmt(),
            TokenKind::Assert => self.parse_assert_stmt(),
            TokenKind::Match => self.parse_match_stmt(),
            TokenKind::With => self.parse_with_handler_stmt(),
            _ => self.parse_expr_stmt_in_block(),
        }
    }

    /// Parse a match statement. Its closing `}` ends the statement; a `;`
    /// after it is an empty statement the block loop skips.
    fn parse_match_stmt(&mut self) -> ParseResult<Stmt> {
        let expr = self.parse_match_expr()?;
        let Expr::Match(m) = expr else {
            unreachable!("parse_match_expr must return Expr::Match");
        };
        Ok(Stmt::Match(m))
    }

    /// Parse a `with E => h do { ... }` statement.
    ///
    /// The do-block's `}` ends the statement, as for `if` / `while` / `for` /
    /// `loop` / `match`. The expression is wrapped in a `Stmt::Expr` so the
    /// rest of the pipeline still sees a single `Expr::WithHandler`.
    fn parse_with_handler_stmt(&mut self) -> ParseResult<Stmt> {
        let id = self.alloc_ast_id();
        let expr = self.parse_with_handler_expr()?;
        let span = expr.span();
        Ok(Stmt::Expr(ExprStmt { id, expr, span }))
    }

    /// Parse an expression statement in a block, with optional trailing semicolon
    fn parse_expr_stmt_in_block(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        let expr = self.parse_expr_recovering();

        let end_span = self.expect_stmt_separator(expr.span())?;

        Ok(Stmt::Expr(ExprStmt {
            id,
            expr,
            span: start_span.merge(&end_span),
        }))
    }

    fn parse_labeled_block_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();

        self.mark_keyword_name();
        let label = self
            .advance()
            .kind
            .as_ident_name()
            .expect("parse_labeled_block_stmt called without identifier")
            .to_string();

        // Consume the colon
        self.expect(&TokenKind::Colon)?;

        // Parse the block
        let block = self.parse_block()?;
        let end_span = block.span;

        Ok(Stmt::LabeledBlock(LabeledBlockStmt {
            id,
            label,
            block,
            span: start_span.merge(&end_span),
        }))
    }

    fn parse_assert_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::Assert)?;

        let condition = self.parse_expr()?;

        // Check for optional message after comma
        let message = if self.check(&TokenKind::Comma) {
            self.advance(); // consume comma
            Some(self.parse_expr()?)
        } else {
            None
        };

        let semi_span = self.expect_stmt_separator(
            message
                .as_ref()
                .map_or_else(|| condition.span(), Expr::span),
        )?;

        Ok(Stmt::Assert(Box::new(AssertStmt {
            id,
            condition,
            message,
            contract: false,
            span: start_span.merge(&semi_span),
        })))
    }

    fn parse_let_stmt(&mut self) -> ParseResult<Stmt> {
        let mut stmt = self.parse_let_stmt_inner(true)?;
        let semi_span = self.expect_stmt_separator(stmt.span())?;
        if let Stmt::Let(ref mut l) = stmt {
            l.span = l.span.merge(&semi_span);
        }
        Ok(stmt)
    }

    /// Parse let statement without consuming trailing semicolon
    /// Used in for loop init: `for (let mut i = 0; ...)`
    fn parse_let_stmt_inner(&mut self, allow_else: bool) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        // Allocate the let-stmt id before descending into children so the
        // comments preceding `let`, those among its attributes included,
        // attach to the stmt itself rather than to its first child id.
        // Attributes allocate none, so the id comes after them, as an item's
        // does.
        let attrs = self.parse_attributes()?;
        let id = self.alloc_ast_id();

        self.expect(&TokenKind::Let)?;

        let is_mut = if self.check(&TokenKind::Mut) {
            self.advance();
            true
        } else {
            false
        };

        let pattern_start_span = self.peek().span;
        let name_span = pattern_start_span;
        let pattern = self.parse_pattern_of(Self::parse_pattern_atom_or_range_unascribed)?;
        let ty = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };

        let (value, end_span) = if self.check(&TokenKind::Eq) {
            self.advance();
            let v = self.parse_expr_recovering();
            let s = v.span();
            (Some(v), s)
        } else {
            // No initializer: type annotation is required
            if ty.is_none() {
                return Err(self.error_at_span(
                    self.peek().span,
                    "type annotation required for variable declaration without initializer",
                ));
            }
            // Use current position (before the semicolon) as end span
            (None, self.peek().span)
        };

        let (else_block, end_span) = if allow_else && self.check(&TokenKind::Else) {
            if value.is_none() {
                return Err(
                    self.error_at_span(self.peek().span, "`let ... else` requires an initializer")
                );
            }
            self.advance();
            let block = self.parse_block()?;
            let block_span = block.span;
            (Some(block), block_span)
        } else {
            (None, end_span)
        };

        Ok(Stmt::Let(Box::new(LetStmt {
            id,
            attrs,
            pattern,
            name_span,
            is_mut,
            ty,
            value,
            else_block,
            span: start_span.merge(&end_span),
        })))
    }

    fn parse_return_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::Return)?;

        let value = if self.check(&TokenKind::Semicolon) || self.check(&TokenKind::RBrace) {
            None
        } else {
            Some(self.parse_expr_recovering())
        };

        let end_span = self.expect_stmt_separator(value.as_ref().map_or(start_span, Expr::span))?;

        Ok(Stmt::Return(ReturnStmt {
            id,
            keyword: ReturnKeyword::Return,
            value,
            span: start_span.merge(&end_span),
        }))
    }

    /// Parse `task return expr;` — delivers the async task result without terminating the function.
    fn parse_task_return_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        // Consume the `task` identifier
        self.mark_contextual_keyword(start_span);
        self.advance();
        // Consume the `return` keyword
        self.expect(&TokenKind::Return)?;

        let value = self.parse_expr_recovering();

        let end_span = self.expect_stmt_separator(value.span())?;

        Ok(Stmt::TaskReturn(TaskReturnStmt {
            id,
            value,
            span: start_span.merge(&end_span),
        }))
    }

    fn parse_if_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        let (condition, then_block, else_block, span) =
            self.parse_if_parts(start_span, Self::parse_if_stmt)?;
        Ok(Stmt::If(Box::new(IfExpr {
            id,
            condition,
            then_block,
            else_block,
            span,
        })))
    }

    /// An `if`'s condition and blocks from its `if` on, and its span. An
    /// `else if` is a block holding the one statement `else_if` reads.
    fn parse_if_parts(
        &mut self,
        start_span: Span,
        else_if: fn(&mut Self) -> ParseResult<Stmt>,
    ) -> ParseResult<(Condition, Block, Option<Block>, Span)> {
        self.expect(&TokenKind::If)?;
        let condition = self.parse_condition(start_span)?;
        let then_block = self.parse_block()?;
        let else_block = if self.check(&TokenKind::Else) {
            self.advance();
            if self.check(&TokenKind::If) {
                let block_id = self.alloc_ast_id();
                let nested = else_if(self)?;
                let span = nested.span();
                Some(Block {
                    id: block_id,
                    stmts: vec![nested],
                    span,
                })
            } else {
                Some(self.parse_block()?)
            }
        } else {
            None
        };
        let end_span = else_block.as_ref().map_or(&then_block.span, |b| &b.span);
        let span = start_span.merge(end_span);
        Ok((condition, then_block, else_block, span))
    }

    /// Parse an `if`, `while` or `for` condition. Its operands are read at
    /// comparison precedence and split at `&&` and `||`, and a `let` among
    /// them makes a let chain. A read that cannot settle the condition is
    /// rolled back and done again by the parser it calls for.
    fn parse_condition(&mut self, start_span: Span) -> ParseResult<Condition> {
        let checkpoint = self.checkpoint();
        let retry = match self.parse_condition_operands(start_span, true)? {
            Ok(condition) => return Ok(condition),
            Err(retry) => retry,
        };
        self.restore(checkpoint);
        match retry {
            ConditionRetry::Plain => Ok(Condition::Expr(self.parse_expr_no_struct_literal()?)),
            ConditionRetry::Chain => match self.parse_condition_operands(start_span, false)? {
                Ok(condition) => Ok(condition),
                Err(_) => unreachable!("an unjoined read never asks to be retried"),
            },
        }
    }

    /// Read a condition's operands. While `join` holds and no `let` has
    /// appeared, they are joined as `parse_or_expr` joins them, each node's id
    /// allocated where it would allocate it, so a condition holding no `let`
    /// is read once. A `let` after a join asks for an unjoined read, and
    /// operands that are not a whole plain condition ask for the expression
    /// parser.
    fn parse_condition_operands(
        &mut self,
        start_span: Span,
        mut join: bool,
    ) -> ParseResult<Result<Condition, ConditionRetry>> {
        let mut elements = Vec::new();
        // `ands` is the run of `&&` being joined, `ors` the `||` chain of the
        // runs before it.
        let mut ands: Option<Expr> = None;
        let mut ors: Option<Expr> = None;
        let mut joined = false;
        let mut first_or = None;
        loop {
            if self.check(&TokenKind::Let) {
                if join {
                    if joined {
                        return Ok(Err(ConditionRetry::Chain));
                    }
                    elements.extend(ands.take().map(ConditionElement::Expr));
                    join = false;
                }
                self.advance();
                let elem_span = self.peek().span;
                let pattern = self.parse_pattern()?;
                self.expect(&TokenKind::Eq)?;
                let expr = self.parse_chain_operand()?;
                elements.push(ConditionElement::Let {
                    span: elem_span.merge(&expr.span()),
                    pattern: Box::new(pattern),
                    expr,
                });
            } else if join {
                let Ok(operand) = self.parse_chain_operand() else {
                    return Ok(Err(ConditionRetry::Plain));
                };
                ands = Some(match ands.take() {
                    Some(left) => {
                        joined = true;
                        self.join_binary(left, BinaryOp::And, operand)
                    }
                    None => operand,
                });
            } else {
                elements.push(ConditionElement::Expr(self.parse_chain_operand()?));
            }
            match self.peek_kind() {
                TokenKind::And => {}
                TokenKind::Or => {
                    first_or.get_or_insert(self.peek().span);
                    if join {
                        joined = true;
                        ors = Some(self.join_or_run(ors.take(), ands.take()));
                    }
                }
                _ => break,
            }
            self.advance();
        }

        if join {
            if !matches!(self.peek_kind(), TokenKind::LBrace | TokenKind::Semicolon) {
                return Ok(Err(ConditionRetry::Plain));
            }
            return Ok(Ok(Condition::Expr(self.join_or_run(ors, ands))));
        }
        if let Some(span) = first_or {
            return Err(self.error_at_span(
                span,
                "`||` cannot join the operands of a let chain; parenthesize it",
            ));
        }
        if binds_looser_than_or(self.peek_kind()) {
            return Err(self.error_at_span(
                self.peek().span,
                &format!(
                    "{} binds looser than a let-chain operand; parenthesize it",
                    self.peek_kind()
                ),
            ));
        }
        let end_span = elements.last().expect("a let chain has an element").span();
        Ok(Ok(Condition::LetChain {
            elements,
            span: start_span.merge(&end_span),
        }))
    }

    /// End a run of `&&` operands, joining it to the `||` chain before it.
    fn join_or_run(&mut self, ors: Option<Expr>, ands: Option<Expr>) -> Expr {
        let run = ands.expect("a run holds an operand");
        match ors {
            Some(left) => self.join_binary(left, BinaryOp::Or, run),
            None => run,
        }
    }

    fn join_binary(&mut self, left: Expr, op: BinaryOp, right: Expr) -> Expr {
        let span = left.span().merge(&right.span());
        Expr::Binary(Box::new(BinaryExpr {
            id: self.alloc_ast_id(),
            left,
            op,
            right,
            span,
        }))
    }

    /// One let-chain operand, a `let`'s scrutinee included, read at comparison
    /// precedence: `&&` separates operands, and a looser operator is written
    /// inside one by parenthesizing it. Struct literals are suppressed so that
    /// `{` is recognized as the then-block.
    fn parse_chain_operand(&mut self) -> ParseResult<Expr> {
        self.restricting_struct_literals(Self::parse_comparison_expr)
    }

    fn parse_while_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::While)?;
        let condition = self.parse_condition(start_span)?;

        let body = self.parse_block()?;
        let span = start_span.merge(&body.span);

        Ok(Stmt::While(Box::new(WhileStmt {
            id,
            condition,
            body,
            span,
        })))
    }

    /// Parse for loop: either C-style or for-of
    /// - C-style: `for (init; condition; update) { body }` or `for init; condition; update { body }`
    /// - For-of: `for let item of array { body }`
    fn parse_for_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::For)?;

        // Check for for-of syntax: `for let [mut] pattern of array { ... }`
        if self.check(&TokenKind::Let) {
            // Save full parser state for potential backtrack — `parse_pattern`
            // allocates AstIds and may consume comments via `alloc_ast_id`.
            let cp = self.checkpoint();

            self.advance(); // consume 'let'

            // Check for optional 'mut'
            let is_mut = self.check(&TokenKind::Mut);
            if is_mut {
                self.advance();
            }

            // Try to parse a let-pattern followed by 'of'
            let pattern = self.parse_pattern();
            if let Ok(binding) = pattern
                && matches!(self.peek_kind(), TokenKind::Of)
            {
                // This is a for-of loop
                self.advance(); // consume 'of'
                let iterable = self.parse_expr_no_struct_literal()?;
                let body = self.parse_block()?;
                let span = start_span.merge(&body.span);

                return Ok(Stmt::ForOf(Box::new(ForOfStmt {
                    id,
                    binding,
                    is_mut,
                    iterable,
                    body,
                    span,
                })));
            }

            // Not a for-of loop, backtrack and parse as C-style for
            self.restore(cp);
        }

        // Parentheses are optional for C-style for
        let has_parens = self.check(&TokenKind::LParen);
        if has_parens {
            self.advance();
        }

        // Parse init (optional): `let i = 0` or expression statement
        let init = if self.check(&TokenKind::Semicolon) {
            None
        } else if self.check(&TokenKind::Let) {
            // A for-loop initializer has no "rest of block" to guard, so
            // `let ... else` is not meaningful here.
            Some(Box::new(self.parse_let_stmt_inner(false)?))
        } else {
            let expr = self.parse_expr()?;
            Some(Box::new(Stmt::Expr(ExprStmt {
                id: self.alloc_ast_id(),
                expr,
                span: start_span,
            })))
        };
        self.expect(&TokenKind::Semicolon)?;

        // Parse condition (optional): `i < 10` or `let Some(x) = expr`
        let condition = if self.check(&TokenKind::Semicolon) {
            None
        } else {
            let condition_span = self.peek().span;
            Some(self.parse_condition(condition_span)?)
        };
        self.expect(&TokenKind::Semicolon)?;

        // Parse update (optional): `i = i + 1`
        // Without parens, update ends at `{`; with parens, it ends at `)`
        let update = if has_parens {
            if self.check(&TokenKind::RParen) {
                None
            } else {
                Some(self.parse_expr()?)
            }
        } else if self.check(&TokenKind::LBrace) {
            None
        } else {
            Some(self.parse_expr_no_struct_literal()?)
        };

        if has_parens {
            self.expect(&TokenKind::RParen)?;
        }

        let body = self.parse_block()?;
        let span = start_span.merge(&body.span);

        Ok(Stmt::For(Box::new(ForStmt {
            id,
            init,
            condition,
            update,
            body,
            span,
        })))
    }

    /// Parse infinite loop: `loop { body }`
    fn parse_loop_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::Loop)?;

        let body = self.parse_block()?;
        let span = start_span.merge(&body.span);

        Ok(Stmt::Loop(LoopStmt { id, body, span }))
    }

    /// Parse break statement: `break;`, `break ()`, `break label;`, or
    /// `break label: expr;`. An unlabeled break targets a loop, which yields no
    /// value, so `break ()` says what `break;` says and both parse to no value.
    fn parse_break_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::Break)?;

        // Check for an optional label, over the same names a labeled block
        // accepts. `tail_span` is the last token this break owns, so a `break`
        // ending a block without `;` does not stretch its span into the `}`.
        let (label, tail_span, value) = if let Some(name) = self.peek_kind().as_ident_name() {
            let name = name.to_string();
            self.mark_keyword_name();
            let label_tok_span = self.advance().span;
            // Check for colon followed by expression (break with value)
            if self.check(&TokenKind::Colon) {
                self.advance(); // consume ':'
                let expr = self.parse_expr()?;
                (Some(name), Some(label_tok_span), Some(Box::new(expr)))
            } else {
                // Just a label, no value
                (Some(name), Some(label_tok_span), None)
            }
        } else if self.check(&TokenKind::LParen)
            && matches!(self.peek_nth(1).kind, TokenKind::RParen)
        {
            let open = self.advance().span;
            let close = self.advance().span;
            (None, Some(open.merge(&close)), None)
        } else {
            // No label, no value
            (None, None, None)
        };

        let end_span = self.expect_stmt_separator(
            value
                .as_ref()
                .map(|v| v.span())
                .or(tail_span)
                .unwrap_or(start_span),
        )?;

        Ok(Stmt::Break(BreakStmt {
            id,
            label,
            value,
            span: start_span.merge(&end_span),
        }))
    }

    /// Parse continue statement: `continue;`
    fn parse_continue_stmt(&mut self) -> ParseResult<Stmt> {
        let span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::Continue)?;

        self.expect_stmt_separator(span)?;

        Ok(Stmt::Continue(ContinueStmt { id, span }))
    }

    fn parse_pattern(&mut self) -> ParseResult<Pattern> {
        self.parse_pattern_of(Self::parse_pattern_atom_or_range)
    }

    fn parse_pattern_of(
        &mut self,
        alternative: fn(&mut Self) -> ParseResult<Pattern>,
    ) -> ParseResult<Pattern> {
        let first = alternative(self)?;

        if self.check(&TokenKind::Pipe) {
            let mut alternatives = vec![first];
            while self.check(&TokenKind::Pipe) {
                self.advance();
                alternatives.push(alternative(self)?);
            }
            Ok(Pattern::Or(alternatives))
        } else {
            Ok(first)
        }
    }

    /// Parse an atom or range, optionally ascribed a type (`input: HtmlInputElement`).
    fn parse_pattern_atom_or_range(&mut self) -> ParseResult<Pattern> {
        let start_span = self.peek().span;
        let pattern = self.parse_pattern_atom_or_range_unascribed()?;
        if !self.check(&TokenKind::Colon) {
            return Ok(pattern);
        }
        self.advance();
        let ty = self.parse_type()?;
        let span = start_span.merge(&ty.span());
        Ok(Pattern::Typed {
            id: self.alloc_ast_id(),
            pattern: Box::new(pattern),
            ty,
            span,
        })
    }

    /// Parse an atom, optionally extended into a range (`a..=b` / `a..<b`).
    fn parse_pattern_atom_or_range_unascribed(&mut self) -> ParseResult<Pattern> {
        let start_span = self.peek().span;
        let first = self.parse_pattern_atom()?;

        let range_kind = match self.peek_kind() {
            TokenKind::DotDotLt => Some(RangeKind::Exclusive),
            TokenKind::DotDotEq => Some(RangeKind::Inclusive),
            _ => None,
        };
        if let Some(kind) = range_kind {
            self.advance();
            let end_span = self.peek().span;
            let end = self.parse_pattern_atom()?;
            let span = start_span.merge(&end_span);
            return Ok(Pattern::Range {
                start: Box::new(first),
                end: Box::new(end),
                kind,
                span,
            });
        }

        Ok(first)
    }

    fn parse_pattern_atom(&mut self) -> ParseResult<Pattern> {
        self.nested(Self::parse_pattern_atom_at_depth)
    }

    fn parse_pattern_atom_at_depth(&mut self) -> ParseResult<Pattern> {
        if self.check(&TokenKind::Mut) {
            let mut_span = self.peek().span;
            self.advance();
            let ident_span = self.peek().span;
            let name = self.consume_ident()?;
            return Ok(Pattern::MutIdent {
                id: self.alloc_ast_id(),
                name,
                span: mut_span.merge(&ident_span),
            });
        }
        if self.check(&TokenKind::LParen) {
            // Tuple pattern with parentheses: (a, b, c)
            self.advance();
            let patterns = self.parse_comma_separated_recovering(
                &TokenKind::RParen,
                Self::parse_pattern,
                |_, span| Pattern::Error(span),
            );
            self.expect(&TokenKind::RParen)?;
            Ok(Pattern::Tuple(patterns, false))
        } else if self.check(&TokenKind::LBracket) {
            // Tuple pattern with brackets: [a, b, c] or [a, b, ..]
            self.advance();
            let mut patterns = Vec::new();
            let mut has_rest = false;
            if !self.check(&TokenKind::RBracket) {
                if self.check_dot_dot_or_ellipsis() {
                    self.consume_dot_dot()?;
                    has_rest = true;
                    // Rest-only: [..] — consume and produce empty pattern list
                } else {
                    patterns.push(self.parse_pattern()?);
                    while self.check(&TokenKind::Comma) {
                        self.advance();
                        if self.check(&TokenKind::RBracket) {
                            break;
                        }
                        if self.check_dot_dot_or_ellipsis() {
                            self.consume_dot_dot()?;
                            has_rest = true;
                            if self.check(&TokenKind::Comma) {
                                self.advance();
                            }
                            break;
                        }
                        patterns.push(self.parse_pattern()?);
                    }
                }
            }
            self.expect(&TokenKind::RBracket)?;
            Ok(Pattern::Tuple(patterns, has_rest))
        } else if self.check(&TokenKind::LBrace) {
            // Unnamed struct pattern: { x, y }
            self.parse_struct_pattern_fields(None)
        } else if self.check(&TokenKind::Underscore) {
            let underscore = self.peek().span;
            self.advance();
            if !self.check(&TokenKind::ColonColon) {
                return Ok(Pattern::Wildcard);
            }
            self.advance();
            let (name, name_span) = self.consume_member_name_with_span("identifier")?;
            let name_id = self.alloc_ast_id();
            if !self.check(&TokenKind::LParen) {
                return Ok(Pattern::Variant {
                    variant_name: name,
                    variant_qualifier: None,
                    inferred_qualifier: Some(underscore),
                    name_id,
                    name_span,
                    bindings: Vec::new(),
                    span: underscore.merge(&name_span),
                });
            }
            let mut pattern =
                self.parse_variant_pattern(name, None, underscore, name_id, name_span)?;
            let Pattern::Variant {
                inferred_qualifier, ..
            } = &mut pattern
            else {
                unreachable!("`parse_variant_pattern` builds a `Variant`");
            };
            *inferred_qualifier = Some(underscore);
            Ok(pattern)
        } else if self.check(&TokenKind::EqEq) {
            let start = self.peek().span;
            self.advance();
            let (operand, end) = self.parse_constant_operand()?;
            let span = start.merge(&end);
            Ok(Pattern::Equal {
                operand: Box::new(operand),
                span,
            })
        } else if let Some(name) = self.peek_kind().as_ident_name() {
            // Accept identifiers and contextual keywords (flags, type) as pattern names.
            let name = name.to_string();
            let start_span = self.peek().span;
            self.mark_keyword_name();
            self.advance();
            if self.check(&TokenKind::Lt) || self.check(&TokenKind::ColonColon) {
                self.parse_pattern_qualified_case_from_first_segment(name, start_span)
            } else if self.check(&TokenKind::LParen) {
                // Variant with bindings: Some(x), just(n), etc.
                let name_id = self.alloc_ast_id();
                self.parse_variant_pattern(name, None, start_span, name_id, start_span)
            } else if self.check(&TokenKind::LBrace) {
                // Named struct pattern: Point { x, y }
                self.parse_struct_pattern_fields(Some(name))
            } else {
                Ok(Pattern::Ident {
                    id: self.alloc_ast_id(),
                    name,
                    span: start_span,
                })
            }
        } else if let TokenKind::NumberLit(repr) = self.peek_kind().clone() {
            // Literal pattern: 42 or 3.14
            self.advance();
            Ok(Pattern::Literal(Literal::Number(repr)))
        } else if let TokenKind::StringLit { raw, quote } = self.peek_kind().clone() {
            // Literal pattern: "hello"
            self.advance();
            Ok(Pattern::Literal(Literal::String(raw, quote)))
        } else if let TokenKind::CharLit(raw) = self.peek_kind().clone() {
            // Literal pattern: 'a'
            self.advance();
            Ok(Pattern::Literal(Literal::Char(raw)))
        } else if let TokenKind::ByteCharLit(raw) = self.peek_kind().clone() {
            // Literal pattern: b'a'
            self.advance();
            Ok(Pattern::Literal(Literal::Byte(raw)))
        } else if self.check(&TokenKind::True) {
            // Literal pattern: true
            self.advance();
            Ok(Pattern::Literal(Literal::Bool(true)))
        } else if self.check(&TokenKind::False) {
            // Literal pattern: false
            self.advance();
            Ok(Pattern::Literal(Literal::Bool(false)))
        } else if self.check(&TokenKind::Null) {
            // Literal pattern: null
            self.advance();
            Ok(Pattern::Literal(Literal::Null))
        } else if self.check(&TokenKind::Minus) {
            // Negative literal pattern: -42 or -3.14
            self.advance();
            if let TokenKind::NumberLit(repr) = self.peek_kind().clone() {
                self.advance();
                Ok(Pattern::Literal(Literal::Number(format!("-{repr}"))))
            } else {
                Err(self.error_at_span(
                    self.peek().span,
                    &format!(
                        "expected numeric literal after `-`, found {}",
                        self.peek_kind()
                    ),
                ))
            }
        } else {
            Err(self.error_at_span(
                self.peek().span,
                &format!("expected pattern, found {}", self.peek_kind()),
            ))
        }
    }

    /// Parse `{ field, field: pattern, .. }` for struct destructuring.
    /// The `{` token must be the current token.
    fn parse_struct_pattern_fields(&mut self, type_name: Option<String>) -> ParseResult<Pattern> {
        let type_name_id = type_name.as_ref().map(|_| self.alloc_ast_id());
        let start_span = self.peek().span;
        self.expect(&TokenKind::LBrace)?;

        let mut fields = Vec::new();
        let mut has_rest = false;

        if !self.check(&TokenKind::RBrace) {
            // Check for leading `..`
            if self.check_dot_dot_or_ellipsis() {
                self.consume_dot_dot()?;
                has_rest = true;
            } else {
                loop {
                    // Check for `..` (rest pattern)
                    if self.check_dot_dot_or_ellipsis() {
                        self.consume_dot_dot()?;
                        has_rest = true;
                        // Trailing comma after `..` is optional
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                        }
                        break;
                    }

                    // Alloc-at-start (like every other node) so a leading
                    // comment attaches here and allocation order matches the
                    // order `visit_pattern` walks.
                    let field_id = self.alloc_ast_id();
                    let field_span = self.peek().span;
                    let (field_name, quoted) = self.take_field_name()?;

                    // Check for `: pattern` (rename/nested)
                    let pattern = if self.check(&TokenKind::Colon) {
                        self.advance();
                        self.parse_pattern()?
                    } else {
                        // Shorthand: `{ x }` means `{ x: x }`
                        self.check_shorthand_name(
                            &field_name,
                            quoted.as_ref(),
                            field_span,
                            "name",
                        )?;
                        Pattern::Ident {
                            id: self.alloc_ast_id(),
                            name: field_name.clone(),
                            span: field_span,
                        }
                    };

                    fields.push(StructPatternField {
                        id: field_id,
                        field_name,
                        quoted,
                        pattern,
                        span: field_span,
                    });

                    if !self.check(&TokenKind::Comma) {
                        break;
                    }
                    self.advance();
                    if self.check(&TokenKind::RBrace) {
                        break;
                    }
                }
            }
        }

        let end_span = self.peek().span;
        self.expect(&TokenKind::RBrace)?;

        Ok(Pattern::Struct {
            type_name,
            type_name_id,
            fields,
            has_rest,
            span: start_span.merge(&end_span),
        })
    }

    // Expression parsing with precedence climbing

    fn parse_expr(&mut self) -> ParseResult<Expr> {
        self.parse_assignment_expr()
    }

    /// Parse assignment expression: `target = value` or `target op= value`
    /// Assignment has lowest precedence and is right-associative
    /// Compound assignments (+=, -=, *=, /=, %=) are desugared to `target = target op value`
    /// The left side of `=`: a tuple literal is a destructuring assignment's
    /// flat list of places, so it takes no rest and names at least one.
    fn assign_target(&mut self, target: Expr) -> AssignTarget {
        let Expr::TupleLiteral(tuple) = target else {
            return AssignTarget::Place(target);
        };
        if tuple.elements.is_empty() {
            self.errors.push(self.restriction_at_span(
                tuple.span,
                "a destructuring assignment names at least one target",
            ));
        }
        for place in &tuple.elements {
            if let Expr::Spread(_, span) = place {
                self.errors.push(self.restriction_at_span(
                    *span,
                    "a destructuring assignment takes no rest; name each target",
                ));
            }
        }
        let TupleLiteralExpr { elements, span, .. } = *tuple;
        AssignTarget::Destructuring {
            places: elements,
            span,
        }
    }

    fn parse_assignment_expr(&mut self) -> ParseResult<Expr> {
        let start_span = self.peek().span;
        let expr = self.parse_range_expr()?;

        // Check for simple assignment
        if self.check(&TokenKind::Eq) {
            self.advance();
            // Right-associative; recover a missing value operand in place.
            let value = self.parse_operand_or_recover(&mut Self::parse_assignment_expr)?;
            let span = start_span.merge(&value.span());
            return Ok(Expr::Assign(Box::new(AssignExpr {
                id: self.alloc_ast_id(),
                target: self.assign_target(expr),
                value,
                span,
            })));
        }

        if let Some(op) = compound_assign_op(self.peek_kind()) {
            self.advance();
            // Right-associative; recover a missing value operand in place.
            let value = self.parse_operand_or_recover(&mut Self::parse_assignment_expr)?;
            let value_span = value.span();

            return Ok(Expr::CompoundAssign(Box::new(CompoundAssignExpr {
                id: self.alloc_ast_id(),
                target: expr,
                op,
                value,
                span: start_span.merge(&value_span),
            })));
        }

        Ok(expr)
    }

    /// Parse range expression: `a..<b` or `a..=b`
    /// Range operators are non-associative and sit between logical OR and assignment.
    fn parse_range_expr(&mut self) -> ParseResult<Expr> {
        let left = self.parse_or_expr()?;

        if let Some(kind) = range_kind(self.peek_kind()) {
            let left_span = left.span();
            self.advance();
            let right = self.parse_or_expr()?;

            // Non-associative: reject `a..<b..<c`
            if range_kind(self.peek_kind()).is_some() {
                return Err(self.error_at_span(
                    self.peek().span,
                    "range operators are non-associative; use parentheses",
                ));
            }

            let span = left_span.merge(&right.span());
            return Ok(Expr::Range(Box::new(RangeExpr {
                id: self.alloc_ast_id(),
                start: left,
                end: right,
                kind,
                span,
            })));
        }

        Ok(left)
    }

    /// Consume the current token and produce an `Expr::Literal` with the given
    /// payload. Used for one-token literals (numbers, strings, booleans, etc.).
    fn consume_literal(&mut self, value: Literal, span: Span) -> Expr {
        self.advance();
        Expr::Literal(LiteralExpr {
            id: self.alloc_ast_id(),
            value,
            span,
        })
    }

    /// Parse a left-associative binary expression: `next (op next)*`.
    /// `classify` returns `Some(op)` if the current token starts an operator at this
    /// precedence level (and that single-token operator should be consumed), or `None`.
    fn parse_left_assoc_binary(
        &mut self,
        mut next: impl FnMut(&mut Self) -> ParseResult<Expr>,
        classify: impl Fn(&TokenKind) -> Option<BinaryOp>,
    ) -> ParseResult<Expr> {
        let mut left = next(self)?;
        while let Some(op) = classify(self.peek_kind()) {
            self.advance();
            let right = self.parse_operand_or_recover(&mut next)?;
            left = self.join_binary(left, op, right);
        }
        Ok(left)
    }

    /// Parse a right operand via `next`, recovering on failure when
    /// [`Parser::recovering`] is set: the error is reported, tokens are skipped
    /// to the current delimited context's boundary, and an [`Expr::Error`]
    /// placeholder is returned so the partial expression (`a + <error>`) and its
    /// statement survive. With recovery off (the default), the error propagates
    /// unchanged so a backtracking caller still sees it.
    fn parse_operand_or_recover(
        &mut self,
        next: &mut impl FnMut(&mut Self) -> ParseResult<Expr>,
    ) -> ParseResult<Expr> {
        let before = self.pos;
        match next(self) {
            Ok(e) => Ok(e),
            Err(e) if self.recovering => {
                self.errors.push(e);
                let span = self.sync_operand_boundary(before);
                Ok(self.error_expr(span))
            }
            Err(e) => Err(e),
        }
    }

    fn parse_or_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_and_expr, |k| match k {
            TokenKind::Or => Some(BinaryOp::Or),
            _ => None,
        })
    }

    fn parse_and_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_comparison_expr, |k| match k {
            TokenKind::And => Some(BinaryOp::And),
            _ => None,
        })
    }

    /// Parse comparison expressions with chaining support.
    /// All comparison operators (==, !=, <, <=, >, >=) are at the same precedence level.
    /// Chaining like `a < b < c` is preserved as `ComparisonChainExpr`.
    ///
    /// Chaining rules:
    /// - `<`/`<=` can only chain with `<`/`<=` (ascending)
    /// - `>`/`>=` can only chain with `>`/`>=` (descending)
    /// - `==` can only chain with `==`
    /// - `!=` cannot be chained at all
    fn parse_comparison_expr(&mut self) -> ParseResult<Expr> {
        let first = self.parse_not_expr()?;

        // Check if we have a comparison operator
        let first_op = match self.peek_kind() {
            TokenKind::EqEq => Some(BinaryOp::Eq),
            TokenKind::NotEq => Some(BinaryOp::NotEq),
            TokenKind::Lt => Some(BinaryOp::Lt),
            TokenKind::LtEq => Some(BinaryOp::LtEq),
            TokenKind::Gt => Some(BinaryOp::Gt),
            TokenKind::GtEq => Some(BinaryOp::GtEq),
            _ => None,
        };

        if first_op.is_none() {
            return Ok(first);
        }

        // Parse first comparison
        let first_op = first_op.unwrap();
        let first_op_span = self.peek().span;
        let first_span = first.span();
        self.advance();
        let second = self.parse_not_expr()?;

        // Collect comparisons
        let mut comparisons = vec![ChainedComparison {
            id: self.alloc_ast_id(),
            op: first_op,
            right: second.clone(),
            op_span: first_op_span,
        }];

        // Determine chain group from first operator
        let chain_group = Self::comparison_chain_group(first_op);

        // Check for chained comparisons (e.g., a < b < c)
        let mut current = second;
        loop {
            let next_op = match self.peek_kind() {
                TokenKind::EqEq => Some(BinaryOp::Eq),
                TokenKind::NotEq => Some(BinaryOp::NotEq),
                TokenKind::Lt => Some(BinaryOp::Lt),
                TokenKind::LtEq => Some(BinaryOp::LtEq),
                TokenKind::Gt => Some(BinaryOp::Gt),
                TokenKind::GtEq => Some(BinaryOp::GtEq),
                _ => break,
            };

            let next_op = next_op.unwrap();
            let next_op_span = self.peek().span;

            // Validate chain
            // Rule: != cannot be chained
            if first_op == BinaryOp::NotEq {
                return Err(self.error_at_span(
                    next_op_span,
                    "!= operator cannot be chained; use explicit && instead: `a != b && b != c`",
                ));
            }
            if next_op == BinaryOp::NotEq {
                return Err(self.error_at_span(
                    next_op_span,
                    "!= operator cannot be chained; use explicit && instead: `a != b && b != c`",
                ));
            }

            // Rule: operators must be in the same group
            let next_group = Self::comparison_chain_group(next_op);
            if chain_group != next_group {
                let msg = match (chain_group, next_group) {
                    (ComparisonChainGroup::Ascending, ComparisonChainGroup::Descending)
                    | (ComparisonChainGroup::Descending, ComparisonChainGroup::Ascending) => {
                        "cannot mix ascending (<, <=) and descending (>, >=) comparisons in a chain"
                    }
                    (ComparisonChainGroup::Equality, _) | (_, ComparisonChainGroup::Equality) => {
                        "cannot mix == with inequality operators in a comparison chain"
                    }
                    _ => "invalid comparison chain: operators must be in the same direction",
                };
                return Err(self.error_at_span(next_op_span, msg));
            }

            self.advance();
            let right = self.parse_not_expr()?;

            comparisons.push(ChainedComparison {
                id: self.alloc_ast_id(),
                op: next_op,
                right: right.clone(),
                op_span: next_op_span,
            });

            current = right;
        }

        // If only one comparison, return a simple binary expression
        if comparisons.len() == 1 {
            let cmp = comparisons.pop().unwrap();
            let merged_span = first_span.merge(&cmp.right.span());
            return Ok(Expr::Binary(Box::new(BinaryExpr {
                id: cmp.id,
                left: first,
                op: cmp.op,
                right: cmp.right,
                span: merged_span,
            })));
        }

        // Multiple comparisons: return a ComparisonChainExpr
        let full_span = first_span.merge(&current.span());
        Ok(Expr::ComparisonChain(Box::new(ComparisonChainExpr {
            id: self.alloc_ast_id(),
            first,
            comparisons,
            span: full_span,
        })))
    }

    /// Determine the chain group for a comparison operator
    fn comparison_chain_group(op: BinaryOp) -> ComparisonChainGroup {
        match op {
            BinaryOp::Lt | BinaryOp::LtEq => ComparisonChainGroup::Ascending,
            BinaryOp::Gt | BinaryOp::GtEq => ComparisonChainGroup::Descending,
            BinaryOp::Eq => ComparisonChainGroup::Equality,
            BinaryOp::NotEq => ComparisonChainGroup::NotEqual,
            _ => unreachable!("not a comparison operator"),
        }
    }

    /// Parse logical NOT (`!expr`). It sits just below `matches` and just above
    /// comparison, so `!x matches { P }` parses as `!(x matches { P })` — the
    /// "does not match" idiom — while a value-producing scrutinee (`*x`,
    /// `x as T`, `a + b`) binds into `matches` without parentheses. Wado's
    /// logical `!` is distinct from bitwise `~`, so it needs no tight unary
    /// precedence. Right-associative (`!!x` = `!(!x)`).
    fn parse_not_expr(&mut self) -> ParseResult<Expr> {
        if *self.peek_kind() == TokenKind::Not {
            let start_span = self.peek().span;
            self.advance();
            let expr = self.parse_not_expr()?;
            let span = start_span.merge(&expr.span());
            let id = self.alloc_ast_id();
            return Ok(Expr::Unary(Box::new(UnaryExpr {
                id,
                op: UnaryOp::Not,
                expr,
                span,
            })));
        }
        self.parse_matches_level_expr()
    }

    /// Parse the `matches` level: a scrutinee drawn from the binary/unary
    /// levels, optionally followed by one or more `matches { pattern }` tests
    /// (left-associative). `matches` binds looser than every binary, `as`, and
    /// the value-producing unary operators, and tighter than logical `!`.
    fn parse_matches_level_expr(&mut self) -> ParseResult<Expr> {
        let mut expr = self.parse_bitor_expr()?;
        while self.check(&TokenKind::Matches) {
            expr = self.parse_matches_expr(expr)?;
        }
        Ok(expr)
    }

    fn parse_bitor_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_bitxor_expr, |k| match k {
            TokenKind::Pipe => Some(BinaryOp::BitOr),
            _ => None,
        })
    }

    fn parse_bitxor_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_bitand_expr, |k| match k {
            TokenKind::Caret => Some(BinaryOp::BitXor),
            _ => None,
        })
    }

    fn parse_bitand_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_shift_expr, |k| match k {
            TokenKind::Ampersand => Some(BinaryOp::BitAnd),
            _ => None,
        })
    }

    fn parse_shift_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_additive_expr, |k| match k {
            TokenKind::LtLt => Some(BinaryOp::Shl),
            TokenKind::GtGt => Some(BinaryOp::Shr),
            _ => None,
        })
    }

    fn parse_additive_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_multiplicative_expr, |k| match k {
            TokenKind::Plus => Some(BinaryOp::Add),
            TokenKind::Minus => Some(BinaryOp::Sub),
            _ => None,
        })
    }

    fn parse_cast_expr(&mut self) -> ParseResult<Expr> {
        let mut expr = self.parse_unary_expr()?;
        while *self.peek_kind() == TokenKind::As {
            self.advance();
            let target_type = self.parse_type()?;
            // Span the operand through the target type, not just the `as` token,
            // so the target type node can't steal a trailing comment.
            let span = expr.span().merge(&target_type.span());
            expr = Expr::Cast(Box::new(CastExpr {
                id: self.alloc_ast_id(),
                expr,
                target_type,
                span,
            }));
        }
        Ok(expr)
    }

    fn parse_multiplicative_expr(&mut self) -> ParseResult<Expr> {
        self.parse_left_assoc_binary(Self::parse_cast_expr, |k| match k {
            TokenKind::Star => Some(BinaryOp::Mul),
            TokenKind::Slash => Some(BinaryOp::Div),
            TokenKind::Percent => Some(BinaryOp::Mod),
            _ => None,
        })
    }

    /// Every nested expression, a block's included, is reached through here.
    fn parse_unary_expr(&mut self) -> ParseResult<Expr> {
        self.nested(Self::parse_unary_expr_at_depth)
    }

    fn parse_unary_expr_at_depth(&mut self) -> ParseResult<Expr> {
        let start_span = self.peek().span;
        if self.check(&TokenKind::Ampersand) {
            self.advance();
            return self.parse_ref_expr_operand(start_span);
        }
        // `&&x` lexes as one `&&` token and means `&(&x)`.
        if self.check(&TokenKind::And) {
            self.advance();
            let expr = self.parse_ref_expr_operand(start_span)?;
            let span = start_span.merge(&expr.span());
            let id = self.alloc_ast_id();
            return Ok(Expr::Unary(Box::new(UnaryExpr {
                id,
                op: UnaryOp::Ref,
                expr,
                span,
            })));
        }

        // Logical `!` is handled at `parse_not_expr` (looser than `matches`),
        // not here — see the operator-precedence WEP.
        let op = match self.peek_kind() {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Tilde => Some(UnaryOp::BitNot),
            TokenKind::Star => Some(UnaryOp::Deref),
            TokenKind::Unchecked => Some(UnaryOp::Unchecked),
            _ => None,
        };

        if let Some(op) = op {
            let start_span = self.peek().span;
            self.advance();
            let mut expr = self.parse_unary_expr()?;
            // Span covers from operator to end of inner expression
            let span = start_span.merge(&expr.span());
            if op == UnaryOp::Unchecked
                && let Expr::Index(index) = &mut expr
                && index.unchecked.is_none()
            {
                index.unchecked = Some(span);
                return Ok(expr);
            }
            let id = self.alloc_ast_id();
            return Ok(Expr::Unary(Box::new(UnaryExpr { id, op, expr, span })));
        }

        self.parse_postfix_expr()
    }

    /// What follows a prefix `&`: an optional `mut`, then the operand.
    fn parse_ref_expr_operand(&mut self, start_span: Span) -> ParseResult<Expr> {
        let op = if self.check(&TokenKind::Mut) {
            self.advance();
            UnaryOp::MutRef
        } else {
            UnaryOp::Ref
        };
        let expr = self.parse_unary_expr()?;
        let span = start_span.merge(&expr.span());
        let id = self.alloc_ast_id();
        Ok(Expr::Unary(Box::new(UnaryExpr { id, op, expr, span })))
    }

    fn parse_postfix_expr(&mut self) -> ParseResult<Expr> {
        let mut expr = self.parse_primary_expr()?;

        loop {
            match self.peek_kind() {
                TokenKind::LParen => {
                    let callee_span = expr.span();
                    self.advance();
                    let (args, has_trailing_comma) = self.parse_arg_list()?;
                    let rparen_span = self.peek().span;
                    self.expect(&TokenKind::RParen)?;
                    let merged_span = callee_span.merge(&rparen_span);
                    expr = Expr::Call(Box::new(CallExpr {
                        id: self.alloc_ast_id(),
                        callee: expr,
                        type_args: vec![],
                        args,
                        has_trailing_comma,
                        span: merged_span,
                    }));
                }
                // Turbofish syntax for explicit type arguments: foo::<T>(x)
                // or as a bare value: `let f = foo::<T>;`.
                TokenKind::ColonColon => {
                    // Check if this is turbofish (:: followed by <)
                    // Peek at the token after ::
                    let checkpoint = self.checkpoint();
                    self.advance(); // consume ::
                    if self.check(&TokenKind::Lt) {
                        let callee_span = expr.span();
                        // One head carries one turbofish, whichever of the arms
                        // below consumes it: `Box::<i32>::<i64> { … }` would
                        // otherwise drop the first list on the way to the
                        // struct literal.
                        if let Expr::Ident(ident) = &expr
                            && !ident.type_args.is_empty()
                        {
                            return Err(self.error_at_span(
                                callee_span,
                                "turbofish type arguments already specified on this identifier",
                            ));
                        }
                        let type_args = self.parse_call_type_args()?;
                        if self.check(&TokenKind::LParen) {
                            // Call-site turbofish: foo::<T>(x)
                            self.advance(); // consume (
                            let (args, has_trailing_comma) = self.parse_arg_list()?;
                            let rparen_span = self.peek().span;
                            self.expect(&TokenKind::RParen)?;
                            let merged_span = callee_span.merge(&rparen_span);
                            expr = Expr::Call(Box::new(CallExpr {
                                id: self.alloc_ast_id(),
                                callee: expr,
                                type_args,
                                args,
                                has_trailing_comma,
                                span: merged_span,
                            }));
                        } else if self.check(&TokenKind::LBrace)
                            && !self.struct_literals_restricted()
                            && self.looks_like_struct_literal_content()
                            && let Expr::Ident(ident) = &expr
                        {
                            // `Box::<i32> { value: 1 }`. The primary parser
                            // leaves the `::<…>` to this loop for a bare `Name`
                            // and a `ns::Name` path alike, so both arrive here.
                            let head = (ident.name.clone(), type_args);
                            expr = self.parse_struct_literal(Some(head), callee_span)?;
                        } else if let Expr::Ident(ident) = &mut expr {
                            // Bare turbofish on an identifier: `foo::<T>` as a value.
                            // Attach the type args to the identifier and let the
                            // outer postfix loop continue (so `foo::<T>(x)` after a
                            // method-call chain still parses as a call below).
                            ident.type_args = type_args;
                            ident.span = callee_span.merge(&self.previous().span);
                        } else {
                            // Turbofish on a non-identifier expression with no call
                            // following — there is no expression form for this yet.
                            return Err(self.error_at_span(
                                self.peek().span,
                                "expected '(' after turbofish type arguments",
                            ));
                        }
                    } else {
                        // Not turbofish, backtrack
                        self.restore(checkpoint);
                        break;
                    }
                }
                TokenKind::Dot => {
                    let receiver_span = expr.span();
                    self.advance();
                    let field_span = self.peek().span;

                    // Support identifier and number literal for field access
                    // Integer literals are used for tuple field access: t.0, t.1, etc.
                    // Number literals like "0.0" after a dot are split into two field accesses.
                    let (field, second_field) = if let TokenKind::NumberLit(s) = self.peek_kind() {
                        // Check if it's a simple integer or contains a dot
                        if s.contains('.') {
                            // Handle cases like `t.0.0` where the lexer tokenizes "0.0" as a number
                            // Split the number literal into two field indices
                            let parts: Vec<&str> = s.split('.').collect();
                            if parts.len() == 2
                                && parts[0].chars().all(|c| c.is_ascii_digit())
                                && parts[1].chars().all(|c| c.is_ascii_digit())
                            {
                                let first = parts[0].to_string();
                                let second = parts[1].to_string();
                                self.advance();
                                (first, Some(second))
                            } else {
                                // Not a valid tuple field sequence
                                return Err(self.error_at_span(
                                    field_span,
                                    &format!("expected field name, found {}", self.peek_kind()),
                                ));
                            }
                        } else {
                            // Simple integer literal for tuple field access
                            let field_name = s.clone();
                            self.advance();
                            (field_name, None)
                        }
                    } else {
                        // Allow keywords as field names (unambiguous after dot)
                        let field = self.consume_field_name().map_err(|error| match &expr {
                            Expr::Literal(LiteralExpr {
                                value: Literal::Number(digits),
                                ..
                            }) if is_decimal_integer(digits)
                                && receiver_span.end == self.previous().span.start =>
                            {
                                self.bare_decimal_point_error(
                                    format!("{digits}.0"),
                                    self.previous().span,
                                )
                            }
                            _ => error,
                        })?;
                        (field, None)
                    };

                    // Check for method call with turbofish: obj.method::<T>(x)
                    if self.check(&TokenKind::ColonColon) {
                        self.advance(); // consume ::
                        if self.check(&TokenKind::Lt) {
                            let type_args = self.parse_call_type_args()?;
                            self.expect(&TokenKind::LParen)?;
                            let (args, has_trailing_comma) = self.parse_arg_list()?;
                            let rparen_span = self.peek().span;
                            self.expect(&TokenKind::RParen)?;
                            let merged_span = receiver_span.merge(&rparen_span);
                            expr = Expr::MethodCall(Box::new(MethodCallExpr {
                                id: self.alloc_ast_id(),
                                receiver: expr,
                                method: field,
                                method_id: self.alloc_ast_id(),
                                method_span: field_span,
                                type_args,
                                args,
                                has_trailing_comma,
                                span: merged_span,
                            }));
                        } else {
                            // :: not followed by <, this is an error
                            return Err(
                                self.error_at_span(self.peek().span, "expected '<' after '::'")
                            );
                        }
                    } else if self.check(&TokenKind::LParen) {
                        self.advance();
                        let (args, has_trailing_comma) = self.parse_arg_list()?;
                        let rparen_span = self.peek().span;
                        self.expect(&TokenKind::RParen)?;
                        let merged_span = receiver_span.merge(&rparen_span);
                        expr = Expr::MethodCall(Box::new(MethodCallExpr {
                            id: self.alloc_ast_id(),
                            receiver: expr,
                            method: field,
                            method_id: self.alloc_ast_id(),
                            method_span: field_span,
                            type_args: vec![],
                            args,
                            has_trailing_comma,
                            span: merged_span,
                        }));
                    } else {
                        let merged_span = receiver_span.merge(&field_span);
                        expr = Expr::FieldAccess(Box::new(FieldAccessExpr {
                            id: self.alloc_ast_id(),
                            expr,
                            field,
                            field_id: self.alloc_ast_id(),
                            field_span,
                            span: merged_span,
                        }));

                        // If we parsed a float literal as two fields (e.g., "0.0" -> "0", "0"),
                        // add the second field access
                        if let Some(second) = second_field {
                            let second_span = expr.span();
                            expr = Expr::FieldAccess(Box::new(FieldAccessExpr {
                                id: self.alloc_ast_id(),
                                expr,
                                field: second,
                                field_id: self.alloc_ast_id(),
                                field_span: second_span,
                                span: second_span,
                            }));
                        }
                    }
                }
                TokenKind::LBracket => {
                    let expr_span = expr.span();
                    self.advance();
                    let index = self.parse_expr()?;
                    let rbracket_span = self.peek().span;
                    self.expect(&TokenKind::RBracket)?;
                    let merged_span = expr_span.merge(&rbracket_span);
                    expr = Expr::Index(Box::new(IndexExpr {
                        id: self.alloc_ast_id(),
                        expr,
                        index,
                        span: merged_span,
                        unchecked: None,
                    }));
                }
                TokenKind::Question => {
                    let start_span = expr.span();
                    let question_token = self.advance();
                    let span = start_span.merge(&question_token.span);
                    let id = self.alloc_ast_id();
                    expr = Expr::TryOp(Box::new(TryOpExpr { id, expr, span }));
                }
                // A template literal directly after a path tags it. Whitespace
                // and comments never reach the token stream, so a byte gap is
                // the adjacency test; with a gap the literal is left for the
                // ordinary unexpected-token error.
                TokenKind::TemplateStringLit { .. }
                    if expr.span().end == self.peek().span.start =>
                {
                    if !matches!(expr, Expr::Ident(_)) {
                        return Err(self.error_at_span(
                            self.peek().span,
                            "a template tag must be a function name or a static method path",
                        ));
                    }
                    let template_token = self.advance();
                    let TokenKind::TemplateStringLit { parts, quote } = template_token.kind.clone()
                    else {
                        unreachable!("matched a template literal token")
                    };
                    let template_span = template_token.span;
                    let template = self.parse_template_string_parts(parts, quote, template_span)?;
                    let span = expr.span().merge(&template_span);
                    expr = Expr::TaggedTemplate(Box::new(TaggedTemplateExpr {
                        id: self.alloc_ast_id(),
                        tag: expr,
                        template,
                        span,
                    }));
                }
                _ => break,
            }
        }

        Ok(expr)
    }

    /// [`Self::parse_turbofish_path_tail`] on a bare head, with the `Ident` the
    /// backtrack leaves behind. `cp` sits just before the `::`.
    fn parse_generic_static_method_call_or_backtrack(
        &mut self,
        start_span: Span,
        name: String,
        cp: ParserCheckpoint,
    ) -> ParseResult<Expr> {
        let head = TurbofishHead {
            namespace: None,
            name: name.clone(),
            name_span: start_span,
            span: start_span,
        };
        if let Some(expr) = self.parse_turbofish_path_tail(head, cp)? {
            return Ok(expr);
        }
        Ok(Expr::Ident(IdentExpr {
            id: self.alloc_ast_id(),
            name,
            span: start_span,
            segments: Vec::new(),
            type_args: Vec::new(),
            type_args_on_prefix: false,
        }))
    }

    /// Parse what follows the turbofish in `Head::<Args>…`, positioned at the
    /// `<`: `::method(…)` as a static call, `::Case` as the qualified path with
    /// its arguments pinned. `None` where neither follows, parser restored
    /// to `cp` so the caller reads the path its own way.
    fn parse_turbofish_path_tail(
        &mut self,
        head: TurbofishHead,
        cp: ParserCheckpoint,
    ) -> ParseResult<Option<Expr>> {
        self.advance(); // consume <

        let mut type_args = Vec::new();
        // `Self = T`, which binds the receiver of a trait head. It closes the
        // list: the trait's own arguments are positional and come first.
        let mut self_type: Option<(Type, Span)> = None;
        let mut spec_ok = true;

        loop {
            let binds_self = self.peek().kind.as_ident_name() == Some("Self")
                && self.peek_nth(1).kind == TokenKind::Eq;
            if binds_self {
                let start = self.peek().span;
                self.advance(); // consume Self
                self.advance(); // consume =
                match self.parse_type() {
                    Ok(t) => self_type = Some((t, start)),
                    Err(_) => spec_ok = false,
                }
                break;
            }
            match self.parse_type() {
                Ok(t) => type_args.push(t),
                Err(_) => spec_ok = false,
            }
            if !(spec_ok && self.eat_angle_list_comma()) {
                break;
            }
        }
        if spec_ok {
            spec_ok = self.expect_gt().is_ok();
        }
        // The binding says the list is a turbofish, so nothing else it could
        // be is left to backtrack into.
        if let Some((_, span)) = &self_type
            && !(spec_ok && self.check(&TokenKind::ColonColon) && self.member_name_at(1))
        {
            return Err(self.error_at_span(
                *span,
                "a `Self` binding closes a trait's turbofish, and a method call follows it: `Trait::<Self = T>::method(…)`",
            ));
        }

        // A value, a struct literal's brace and a second turbofish all follow a
        // bare `Head::<…>`, and the postfix loop tells them apart — so each
        // backtracks from here rather than being named again.
        if !(spec_ok && self.check(&TokenKind::ColonColon) && self.member_name_at(1)) {
            self.restore(cp);
            return Ok(None);
        }

        self.advance(); // consume ::
        let (method, method_span) = self.consume_member_name_with_span("identifier")?;

        // Method-level turbofish: method::<U>(...)
        let method_type_args =
            if self.check(&TokenKind::ColonColon) && self.peek_nth(1).kind == TokenKind::Lt {
                self.advance(); // consume ::
                self.parse_call_type_args()?
            } else {
                Vec::new()
            };

        // `Head::<Args>::Case` with no call: the qualified path the untargeted
        // `Head::Case` produces, with the type args pinned on it. Only a call
        // takes a second turbofish, the static method's own.
        if !method_type_args.is_empty() && !self.check(&TokenKind::LParen) {
            let owner = match &head.namespace {
                Some((namespace, _)) => format!("{namespace}::{}", head.name),
                None => head.name.clone(),
            };
            return Err(self.error_at_span(
                head.span.merge(&method_span),
                &format!(
                    "type arguments on both `{owner}` and `{method}` need a static method call; a case takes them on one"
                ),
            ));
        }
        if !self.check(&TokenKind::LParen)
            && let Some((_, span)) = &self_type
        {
            return Err(self.error_at_span(
                *span,
                &format!("`{}::<Self = …>::{method}` needs a call", head.name),
            ));
        }
        if !self.check(&TokenKind::LParen) {
            let mut segments = Vec::new();
            if let Some((namespace, namespace_span)) = &head.namespace {
                segments.push(PathSegment {
                    id: self.alloc_ast_id(),
                    name: namespace.clone(),
                    span: *namespace_span,
                });
            }
            segments.push(PathSegment {
                id: self.alloc_ast_id(),
                name: head.name.clone(),
                span: head.name_span,
            });
            segments.push(PathSegment {
                id: self.alloc_ast_id(),
                name: method,
                span: method_span,
            });
            let name = segments
                .iter()
                .map(|segment| segment.name.as_str())
                .collect::<Vec<_>>()
                .join("::");
            return Ok(Some(Expr::Ident(IdentExpr {
                id: self.alloc_ast_id(),
                name,
                span: head.span.merge(&method_span),
                segments,
                type_args,
                type_args_on_prefix: true,
            })));
        }

        let target_type = self.turbofish_head_type(&head, type_args);
        self.expect(&TokenKind::LParen)?;
        let (args, has_trailing_comma) = self.parse_arg_list()?;
        let end_span = self.expect(&TokenKind::RParen)?.span;

        Ok(Some(Expr::StaticMethodCall(Box::new(
            StaticMethodCallExpr {
                id: self.alloc_ast_id(),
                target_type,
                self_type: self_type.map(|(ty, _)| ty),
                method,
                method_id: self.alloc_ast_id(),
                method_span,
                type_args: method_type_args,
                args,
                has_trailing_comma,
                span: head.span.merge(&end_span),
            },
        ))))
    }

    /// The type a turbofish head denotes, which is the one the equivalent
    /// annotation spells: `Wrapper<T>` bare, `geo::Wrapper<T>` namespaced.
    fn turbofish_head_type(&mut self, head: &TurbofishHead, args: Vec<Type>) -> Type {
        match &head.namespace {
            None => Type::Generic(GenericType {
                id: self.alloc_ast_id(),
                name: head.name.clone(),
                args,
                span: head.span,
            }),
            Some((namespace, _)) => Type::NamespacedGeneric(Box::new(NamespacedGenericType {
                id: self.alloc_ast_id(),
                namespace: namespace.clone(),
                name: head.name.clone(),
                name_span: head.name_span,
                args,
                span: head.span,
            })),
        }
    }

    /// Read a member name as the next segment of `segments`.
    fn consume_path_segment(
        &mut self,
        segments: &mut Vec<PathSegment>,
    ) -> ParseResult<(String, Span)> {
        let (name, span) = self.consume_member_name_with_span("identifier")?;
        segments.push(PathSegment {
            id: self.alloc_ast_id(),
            name: name.clone(),
            span,
        });
        Ok((name, span))
    }

    /// Parse a `name::seg::seg...` qualified path identifier. The leading `name`
    /// has already been consumed and `::` has just been consumed by the caller,
    /// so the parser is positioned at the first segment after that `::`.
    fn parse_qualified_path(&mut self, start_span: Span, name: String) -> ParseResult<Expr> {
        let mut segments = vec![PathSegment {
            id: self.alloc_ast_id(),
            name: name.clone(),
            span: start_span,
        }];
        let (first_seg_name, first_seg_span) = self.consume_path_segment(&mut segments)?;
        let mut qualified_name = format!("{name}::{first_seg_name}");
        let mut end_span = first_seg_span;
        // `geo::Wrapper::<i64>::make(…)`: the turbofish pins `geo::Wrapper`,
        // the type a namespace qualifies, which only the first segment can do.
        if self.check(&TokenKind::ColonColon) && self.peek_nth(1).kind == TokenKind::Lt {
            let cp = self.checkpoint();
            self.advance(); // consume ::
            let head = TurbofishHead {
                namespace: Some((name, start_span)),
                name: first_seg_name,
                name_span: first_seg_span,
                span: start_span.merge(&first_seg_span),
            };
            if let Some(expr) = self.parse_turbofish_path_tail(head, cp)? {
                return Ok(expr);
            }
        }
        while self.check(&TokenKind::ColonColon) && self.member_name_at(1) {
            self.advance(); // consume ::
            let (seg_name, seg_span) = self.consume_path_segment(&mut segments)?;
            qualified_name = format!("{qualified_name}::{seg_name}");
            end_span = seg_span;
        }
        let path_span = start_span.merge(&end_span);
        // `ns::Type { ... }` struct literal: a namespace-qualified path
        // followed by struct-literal braces. The qualified path is the type
        // name; the elaborator canonicalizes the `ns::` prefix at resolution
        // time (`resolve_struct_literal`). Restricted in the same contexts as
        // a bare-name struct literal (if/while/match conditions) to avoid the
        // `{`-introduces-a-block ambiguity.
        if self.check(&TokenKind::LBrace)
            && !self.struct_literals_restricted()
            && self.looks_like_struct_literal_content()
        {
            return self.parse_struct_literal(Some((qualified_name, Vec::new())), path_span);
        }
        Ok(Expr::Ident(IdentExpr {
            id: self.alloc_ast_id(),
            name: qualified_name,
            span: path_span,
            segments,
            type_args: Vec::new(),
            type_args_on_prefix: false,
        }))
    }

    /// `_::Case`: a case of the expected type, the `_` standing for the type
    /// the elaborator infers. The parser is positioned at the `_`.
    fn parse_inferred_case_path(&mut self, underscore: Span) -> ParseResult<Expr> {
        self.advance(); // consume _
        self.advance(); // consume ::
        let (case, case_span) = self.consume_member_name_with_span("identifier")?;
        Ok(Expr::Ident(IdentExpr {
            id: self.alloc_ast_id(),
            name: format!("{}::{case}", ast::INFERRED_QUALIFIER),
            span: underscore.merge(&case_span),
            segments: vec![
                PathSegment {
                    id: self.alloc_ast_id(),
                    name: ast::INFERRED_QUALIFIER.to_string(),
                    span: underscore,
                },
                PathSegment {
                    id: self.alloc_ast_id(),
                    name: case,
                    span: case_span,
                },
            ],
            type_args: Vec::new(),
            type_args_on_prefix: false,
        }))
    }

    fn parse_primary_expr(&mut self) -> ParseResult<Expr> {
        let start_span = self.peek().span;

        // Handle identifiers and contextual keywords (flags, type)
        if let Some(name) = self.peek_kind().as_ident_name() {
            if name == "resume" {
                return Err(self.error_at_span(
                    start_span,
                    "`resume` is a statement and has no value; write `resume value;` on its own",
                ));
            }
            let name = name.to_string();
            self.mark_keyword_name();
            self.advance();
            // Check for qualified name (Effect::function) or static method call
            if self.check(&TokenKind::ColonColon) {
                let cp = self.checkpoint();
                self.advance(); // consume ::

                if self.check(&TokenKind::Lt) {
                    return self
                        .parse_generic_static_method_call_or_backtrack(start_span, name, cp);
                }
                return self.parse_qualified_path(start_span, name);
            } else if self.check(&TokenKind::Colon) && self.peek_nth(1).kind == TokenKind::LBrace {
                // Labeled block expression: `label: { ... }`
                self.advance(); // consume ':'
                let block = self.parse_block()?;
                let end_span = block.span;
                return Ok(Expr::LabeledBlock(Box::new(LabeledBlockExpr {
                    id: self.alloc_ast_id(),
                    label: name,
                    block,
                    span: start_span.merge(&end_span),
                })));
            } else if self.check(&TokenKind::LBrace)
                && !self.struct_literals_restricted()
                && self.looks_like_struct_literal_content()
            {
                // Struct literal: `Name { field: value, ... }`
                // Detected by looking at content inside braces, not naming convention.
                // Restricted in contexts where a block follows the expression
                // (e.g., if/while/match conditions) to avoid ambiguity.
                return self.parse_struct_literal(Some((name, Vec::new())), start_span);
            }
            return Ok(Expr::Ident(IdentExpr {
                id: self.alloc_ast_id(),
                name,
                segments: Vec::new(),
                type_args: Vec::new(),
                type_args_on_prefix: false,
                span: start_span,
            }));
        }

        match self.peek_kind().clone() {
            TokenKind::NumberLit(repr) => {
                Ok(self.consume_literal(Literal::Number(repr), start_span))
            }
            TokenKind::StringLit { raw, quote } => {
                Ok(self.consume_literal(Literal::String(raw, quote), start_span))
            }
            TokenKind::ByteStringLit { raw, quote } => {
                Ok(self.consume_literal(Literal::Bytes(raw, quote), start_span))
            }
            TokenKind::ByteCharLit(raw) => Ok(self.consume_literal(Literal::Byte(raw), start_span)),
            TokenKind::TemplateStringLit { parts, quote } => {
                self.advance();
                let template = self.parse_template_string_parts(parts, quote, start_span)?;
                Ok(Expr::TemplateString(Box::new(template)))
            }
            TokenKind::True => Ok(self.consume_literal(Literal::Bool(true), start_span)),
            TokenKind::False => Ok(self.consume_literal(Literal::Bool(false), start_span)),
            TokenKind::Null => Ok(self.consume_literal(Literal::Null, start_span)),
            TokenKind::CharLit(raw) => Ok(self.consume_literal(Literal::Char(raw), start_span)),
            TokenKind::LParen => self.parse_paren_or_unit_expr(start_span),
            TokenKind::LBracket => {
                self.advance();
                self.parse_tuple_literal(start_span)
            }
            TokenKind::Pipe => self.parse_closure(),
            TokenKind::Or => self.parse_zero_arg_closure_expr(start_span),
            // A bare `{ ... }` implicit struct literal is restricted in the same
            // contexts as a named one (if/while/match conditions and scrutinees,
            // see the `Name {` case above): there the `{` introduces the body, so
            // it must not be eaten as an expression. Falling through to the
            // `_ => expected expression` arm leaves the `{` for the body parser
            // and lets operand recovery resync cleanly.
            TokenKind::LBrace if !self.struct_literals_restricted() => {
                self.parse_implicit_struct_literal_expr(start_span)
            }
            TokenKind::If => self.parse_if_expr(),
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::With => self.parse_with_handler_expr(),
            TokenKind::Hash => self.parse_compile_time_literal_expr(start_span),
            TokenKind::Matches => Err(self.error_at_span(
                start_span,
                "'matches' is an infix operator — write 'expr matches { pattern }' instead",
            )),
            TokenKind::Underscore
                if self.peek_nth(1).kind == TokenKind::ColonColon && self.member_name_at(2) =>
            {
                self.parse_inferred_case_path(start_span)
            }
            TokenKind::Underscore => Err(self.wildcard_name_error()),
            TokenKind::Dot
                if let TokenKind::NumberLit(digits) = &self.peek_nth(1).kind
                    && is_decimal_integer(digits)
                    && self.peek_nth(1).span.start == start_span.end =>
            {
                Err(self.bare_decimal_point_error(format!("0.{digits}"), start_span))
            }
            _ => Err(self.error_at_span(
                start_span,
                &format!("expected expression, found {}", self.peek_kind()),
            )),
        }
    }

    /// Parse `(expr)` or the unit literal `()`. The leading `(` has not been consumed.
    fn parse_paren_or_unit_expr(&mut self, start_span: Span) -> ParseResult<Expr> {
        self.advance(); // consume `(`
        if self.check(&TokenKind::RParen) {
            self.advance();
            return Ok(Expr::Literal(LiteralExpr {
                id: self.alloc_ast_id(),
                value: Literal::Unit,
                span: start_span,
            }));
        }
        let expr = self.parse_expr()?;
        let end_span = self.expect(&TokenKind::RParen)?.span;
        Ok(expr.with_span(start_span.merge(&end_span)))
    }

    /// Read the `with` row a closure would declare and report that the compiler
    /// carries none yet. The keyword here is always that row, never a handler
    /// body: a handler reaches the body through a block or parentheses.
    fn reject_closure_with_clause(&mut self) -> ParseResult<()> {
        if !self.check(&TokenKind::With) {
            return Ok(());
        }
        let span = self.peek().span;
        self.parse_with_clause()?;
        Err(self.error_at_span(
            span,
            "a closure cannot declare `with` yet: its effects are inferred from \
             the body. To make a handler the body, wrap it: \
             `|| (with H => h do { ... })`",
        ))
    }

    /// Parse `|| body` — a zero-parameter closure. `||` (logical-or token) has
    /// not been consumed; it is only a closure here because primary position has
    /// no left operand for the binary operator.
    fn parse_zero_arg_closure_expr(&mut self, start_span: Span) -> ParseResult<Expr> {
        self.advance(); // consume `||`
        let return_type = self.parse_optional_closure_return_type()?;
        self.reject_closure_with_clause()?;
        let body = if self.check(&TokenKind::LBrace) {
            let block = self.parse_block()?;
            Expr::Block(Box::new(block))
        } else {
            self.parse_expr()?
        };
        let body_span = body.span();
        Ok(Expr::Closure(Box::new(ClosureExpr {
            id: self.alloc_ast_id(),
            params: vec![],
            return_type,
            body,
            span: start_span.merge(&body_span),
        })))
    }

    /// Parse an implicit (untyped) struct literal `{ field: value, ... }`.
    /// The leading `{` has not been consumed; this method also rejects braces
    /// that don't look like a struct literal.
    fn parse_implicit_struct_literal_expr(&mut self, start_span: Span) -> ParseResult<Expr> {
        self.advance(); // consume `{`

        // `{ name :` / `{ name ,` / `{ name }`, and a key only a field can
        // take, a keyword or a string literal, before `:`.
        let next = &self.peek_nth(1).kind;
        let shorthand_or_key = self.peek_kind().as_ident_name().is_some()
            && matches!(
                next,
                TokenKind::Colon | TokenKind::Comma | TokenKind::RBrace
            );
        let key = (self.peek_kind().as_keyword_str().is_some()
            || matches!(self.peek_kind(), TokenKind::StringLit { .. }))
            && matches!(next, TokenKind::Colon);
        if shorthand_or_key || key {
            return self.parse_struct_literal(None, start_span);
        }

        // Empty struct literal `{}`.
        if self.check(&TokenKind::RBrace) {
            return self.parse_struct_literal(None, start_span);
        }

        // Leading spread: `{ ..base, "k": v }`
        if self.check(&TokenKind::DotDot) {
            return self.parse_struct_literal(None, start_span);
        }

        Err(self.error_at_span(
            start_span,
            "implicit struct literal requires field syntax: { field: value }",
        ))
    }

    /// Parse a `#name` compile-time literal: `#file`, `#line`, `#function`,
    /// `#data`, `#include_str("...")`, `#include_bytes("...")`. The leading `#`
    /// has not been consumed.
    fn parse_compile_time_literal_expr(&mut self, start_span: Span) -> ParseResult<Expr> {
        self.advance(); // consume `#`
        let TokenKind::Ident(raw_name) = self.peek_kind() else {
            return Err(self.error_at_span(
                start_span,
                "expected identifier after `#` for compile-time literal",
            ));
        };
        let name = raw_name.clone();
        let name_span = self.advance().span;

        if name == "include_str" || name == "include_bytes" {
            let is_str = name == "include_str";
            self.expect(&TokenKind::LParen)?;
            let path_span = self.peek().span;
            let path = match self.peek_kind() {
                TokenKind::StringLit { .. } => self.take_string()?,
                _ => {
                    return Err(self.error_at_span(
                        self.peek().span,
                        &format!("expected string literal path argument for `#{name}`"),
                    ));
                }
            };
            let close_span = self.expect(&TokenKind::RParen)?.span;
            self.include_paths
                .entry(path.value.clone())
                .or_insert(path_span);
            let value = if is_str {
                Literal::IncludeStr(path)
            } else {
                Literal::IncludeBytes(path)
            };
            return Ok(Expr::Literal(LiteralExpr {
                id: self.alloc_ast_id(),
                value,
                span: start_span.merge(&close_span),
            }));
        }

        let value = match name.as_str() {
            "file" => Literal::LocationFile,
            "line" => Literal::LocationLine,
            "function" => Literal::LocationFunction,
            "data" => Literal::DataSection,
            _ => {
                return Err(self.error_at_span(
                    start_span.merge(&name_span),
                    &format!(
                        "unknown compile-time literal `#{name}`, expected `#file`, `#line`, `#function`, `#data`, `#include_str`, or `#include_bytes`"
                    ),
                ));
            }
        };
        Ok(Expr::Literal(LiteralExpr {
            id: self.alloc_ast_id(),
            value,
            span: start_span.merge(&name_span),
        }))
    }

    /// Parse if expression: `if condition { expr } else { expr }`
    fn parse_if_expr(&mut self) -> ParseResult<Expr> {
        let start_span = self.peek().span;
        let (condition, then_block, else_block, span) = self.parse_if_parts(start_span, |p| {
            let expr = p.parse_if_expr()?;
            let span = expr.span();
            Ok(Stmt::Expr(ExprStmt {
                id: p.alloc_ast_id(),
                expr,
                span,
            }))
        })?;
        Ok(Expr::If(Box::new(IfExpr {
            id: self.alloc_ast_id(),
            condition,
            then_block,
            else_block,
            span,
        })))
    }

    /// Parse an effect handler installation:
    /// `with E1 => h1, E2 => h2 do { body }`, or `with &mut h do { body }` for a
    /// bundled handler used for every effect it implements. The `=>` reads as
    /// "case E is dispatched to expr", mirroring a match arm — it is not an
    /// assignment. See WEP 2026-04-11.
    fn parse_with_handler_expr(&mut self) -> ParseResult<Expr> {
        let start_span = self.peek().span;
        self.expect(&TokenKind::With)?;
        let id = self.alloc_ast_id();

        let mut handlers = Vec::new();
        loop {
            handlers.push(self.parse_effect_handler_binding()?);
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance(); // consume `,`
        }

        // `do` is a contextual keyword: lex returns it as an Ident.
        let is_do = matches!(
            self.peek_kind(),
            TokenKind::Ident(name) if name == "do"
        );
        if !is_do {
            return Err(self.error_at_span(
                self.peek().span,
                &format!(
                    "expected `do` after handler bindings, found {}",
                    self.peek_kind()
                ),
            ));
        }
        let do_span = self.peek().span;
        self.mark_contextual_keyword(do_span);
        self.advance();

        let body = self.parse_block()?;
        let span = start_span.merge(&body.span);

        Ok(Expr::WithHandler(Box::new(WithHandlerExpr {
            id,
            handlers,
            body,
            do_span,
            span,
        })))
    }

    /// Parse one binding inside a `with ... do` clause. Two shapes:
    /// - `Effect => handler_expr` — explicit effect on the LHS. The effect is
    ///   any type expression, so `Stdout => ...` and `Stream<u8> => ...` both
    ///   parse here. Later compiler phases decide which forms they support.
    /// - `handler_expr` (no `=>`) — bundled handler.
    fn parse_effect_handler_binding(&mut self) -> ParseResult<EffectHandlerBinding> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;

        // Speculatively try the explicit form. The LHS is a type, so we have
        // to commit to type parsing only if a `=>` follows; otherwise this is
        // a bundled handler whose expression starts with an identifier.
        if matches!(self.peek_kind(), TokenKind::Ident(_)) {
            let cp = self.checkpoint();
            if let Ok(ty) = self.parse_type() {
                if self.check(&TokenKind::FatArrow) {
                    self.advance(); // consume `=>`
                    // Handler expressions are parsed as unary expressions so
                    // we don't greedily consume the trailing `,` or `do`.
                    // Trade-off: cast / `if` / `match` expressions can't sit
                    // directly in handler position; wrap them in `()`.
                    let handler = self.parse_unary_expr()?;
                    let span = start_span.merge(&handler.span());
                    return Ok(EffectHandlerBinding {
                        id,
                        effect: Some(ty),
                        handler,
                        span,
                    });
                }
                // Looked like a type but no `=` followed — fall back to
                // bundled-handler parsing of the whole expression.
                self.restore(cp);
            } else {
                // parse_type rejected the prefix; treat as a bundled handler.
                self.restore(cp);
            }
        }

        // Bundled handler form: `with &mut value do { ... }`
        let handler = self.parse_unary_expr()?;
        let span = start_span.merge(&handler.span());
        Ok(EffectHandlerBinding {
            id,
            effect: None,
            handler,
            span,
        })
    }

    /// Whether the next token is the contextual keyword `resume`. The lexer
    /// hands it over as an identifier, and no name can spell it.
    fn at_resume(&self) -> bool {
        self.peek_kind().as_ident_name() == Some("resume")
    }

    /// Parse `resume value;`. Valid only inside an effect handler method body;
    /// the elaborator is responsible for that check.
    fn parse_resume_stmt(&mut self) -> ParseResult<Stmt> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        let value = self.parse_resume_value(true)?;
        let end_span = self.expect_stmt_separator(value.span())?;
        Ok(Stmt::Return(ReturnStmt {
            id,
            keyword: ReturnKeyword::Resume,
            value: Some(value),
            span: start_span.merge(&end_span),
        }))
    }

    /// Consume `resume` and the value it requires. `recovering` is what
    /// `return` does in the same position: a statement recovers from a broken
    /// value, a match arm does not.
    fn parse_resume_value(&mut self, recovering: bool) -> ParseResult<Expr> {
        let start_span = self.peek().span;
        self.mark_contextual_keyword(start_span);
        self.advance(); // consume `resume` ident
        let before = self.pos;
        let value_start = self.peek().span;
        let result = if recovering {
            self.parse_expr_in_recovery()
        } else {
            self.parse_expr()
        };
        match result {
            Err(err) if err.span.start == value_start.start => Err(self.error_at_span(
                start_span,
                &format!(
                    "`resume` takes a value; {}",
                    statement_keyword_name_message("resume")
                ),
            )),
            Err(err) if !recovering => Err(err),
            result => Ok(self.recover_expr(before, result)),
        }
    }

    /// Parse match expression: `match expr { pattern => body, ... }`
    fn parse_match_expr(&mut self) -> ParseResult<Expr> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::Match)?;

        // Parse scrutinee expression (no struct literals - ambiguous with match body braces)
        let scrutinee = self.parse_expr_no_struct_literal()?;

        // Expect opening brace
        self.expect(&TokenKind::LBrace)?;

        // Parse match arms
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) {
            let arm = self.parse_match_arm()?;
            arms.push(arm);

            // Trailing comma is optional
            if self.check(&TokenKind::Comma) {
                self.advance();
            }
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(Expr::Match(Box::new(MatchExpr {
            id,
            expr: scrutinee,
            arms,
            span: start_span.merge(&end_span),
        })))
    }

    /// Parse a single match arm: `pattern [&& guard] => body`
    fn parse_match_arm(&mut self) -> ParseResult<MatchArm> {
        let start_span = self.peek().span;
        // Allocate the arm's id before any child node, so leading
        // comments preceding the arm are pinned to `arm.id` rather
        // than leaking into the pattern's first descendant id.
        let id = self.alloc_ast_id();

        // Parse pattern
        let pattern = self.parse_pattern()?;

        // Check for optional guard: `&& guard_expr`
        let guard = if self.check(&TokenKind::And) {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };

        // Expect =>
        self.expect(&TokenKind::FatArrow)?;

        // Parse arm body - either a block, a return statement, or an expression
        let body = if self.check(&TokenKind::LBrace) {
            // Block body: `{ ... }`
            let block = self.parse_block()?;
            Expr::Block(Box::new(block))
        } else if self.check(&TokenKind::Return) || self.at_resume() {
            // `return expr` or `resume expr` as an arm, wrapped in a synthetic
            // block. The comma/closing brace terminates the arm; no semicolon
            // needed.
            let ret_start = self.peek().span;
            let (keyword, value) = if self.at_resume() {
                (ReturnKeyword::Resume, Some(self.parse_resume_value(false)?))
            } else {
                self.advance(); // consume 'return'
                let value = if self.check(&TokenKind::Comma) || self.check(&TokenKind::RBrace) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                (ReturnKeyword::Return, value)
            };
            let ret_end = value.as_ref().map_or(ret_start, Expr::span);
            let ret_span = ret_start.merge(&ret_end);
            let ret_stmt = Stmt::Return(ReturnStmt {
                id: self.alloc_ast_id(),
                keyword,
                value,
                span: ret_span,
            });
            let block_id = self.alloc_ast_id();
            Expr::Block(Box::new(Block {
                id: block_id,
                stmts: vec![ret_stmt],
                span: ret_span,
            }))
        } else {
            // Expression body: `expr`
            self.parse_expr()?
        };

        let end_span = body.span();
        Ok(MatchArm {
            id,
            pattern,
            guard,
            body,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse matches expression: `expr matches { pattern [&& guard] }`
    /// This is an infix operator that returns a boolean.
    fn parse_matches_expr(&mut self, expr: Expr) -> ParseResult<Expr> {
        let start_span = expr.span();
        self.expect(&TokenKind::Matches)?;

        // Expect opening brace
        self.expect(&TokenKind::LBrace)?;

        // Parse pattern
        let pattern = self.parse_pattern()?;

        // Check for optional guard: `&& guard_expr`
        let guard = if self.check(&TokenKind::And) {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };

        // Expect closing brace
        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(Expr::Matches(Box::new(MatchesExpr {
            id: self.alloc_ast_id(),
            expr,
            pattern,
            guard,
            span: start_span.merge(&end_span),
        })))
    }

    /// Parse tuple literal: `[expr, expr, ...]` or `[]`
    fn parse_tuple_literal(&mut self, start_span: Span) -> ParseResult<Expr> {
        if self.check(&TokenKind::For) {
            return self.parse_tuple_comprehension(start_span);
        }
        let elements = self.parse_comma_separated_recovering(
            &TokenKind::RBracket,
            Self::parse_tuple_element,
            Self::error_expr,
        );

        let end_token = self.expect(&TokenKind::RBracket)?;
        let end_span = end_token.span;

        Ok(Expr::TupleLiteral(Box::new(TupleLiteralExpr {
            id: self.alloc_ast_id(),
            elements,
            span: start_span.merge(&end_span),
        })))
    }

    /// Parse tuple comprehension: `[for let v of tuple { expr }]`.
    ///
    /// The braces hold one expression — the element's value — not a statement
    /// block: a comprehension produces a tuple, so every element has a value.
    fn parse_tuple_comprehension(&mut self, start_span: Span) -> ParseResult<Expr> {
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::For)?;
        self.expect(&TokenKind::Let)?;
        let binding = self.parse_pattern()?;
        self.expect(&TokenKind::Of)?;
        let iterable = self.parse_expr_no_struct_literal()?;
        self.expect(&TokenKind::LBrace)?;
        let body = self.parse_expr()?;
        self.expect(&TokenKind::RBrace)?;
        let end_span = self.expect(&TokenKind::RBracket)?.span;

        Ok(Expr::TupleComprehension(Box::new(TupleComprehensionExpr {
            id,
            binding,
            iterable,
            body,
            span: start_span.merge(&end_span),
        })))
    }

    /// Parse a tuple element: either a spread `..expr` or a regular expression.
    fn parse_tuple_element(&mut self) -> ParseResult<Expr> {
        if self.check_dot_dot_or_ellipsis() {
            let span = self.consume_dot_dot()?;
            let expr = self.parse_expr()?;
            return Ok(Expr::Spread(Box::new(expr), span));
        }
        self.parse_expr()
    }

    /// Parse argument list. Returns (args, `has_trailing_comma`).
    fn parse_arg_list(&mut self) -> ParseResult<(Vec<Expr>, bool)> {
        let args = self.parse_comma_separated_recovering(
            &TokenKind::RParen,
            Self::parse_expr,
            Self::error_expr,
        );
        // Detect trailing comma: pos moved past at least one comma, and we're at RParen
        let has_trailing_comma = !args.is_empty()
            && self.check(&TokenKind::RParen)
            && self.previous().kind == TokenKind::Comma;
        Ok((args, has_trailing_comma))
    }

    fn parse_closure(&mut self) -> ParseResult<Expr> {
        let start_span = self.peek().span;
        self.expect(&TokenKind::Pipe)?;

        let params = self.parse_comma_separated(&TokenKind::Pipe, Self::parse_closure_param)?;

        self.expect(&TokenKind::Pipe)?;

        let return_type = self.parse_optional_closure_return_type()?;

        self.reject_closure_with_clause()?;

        // Check for block body: |params| { ... }
        let body = if self.check(&TokenKind::LBrace) {
            let block = self.parse_block()?;
            Expr::Block(Box::new(block))
        } else {
            self.parse_expr()?
        };

        let body_span = body.span();
        Ok(Expr::Closure(Box::new(ClosureExpr {
            id: self.alloc_ast_id(),
            params,
            return_type,
            body,
            span: start_span.merge(&body_span),
        })))
    }

    /// Parse an optional `-> Type` closure return-type annotation, mirroring
    /// the function-signature form (`|x| -> i32 x + 1`, `|x| -> T { ... }`).
    /// `-> T` on a declaration, or `None` when absent — and for `-> ()`, whose
    /// canonical form is to write nothing. Matched on its two tokens rather
    /// than parsed and discarded, which would mint an `AstId` the canonical
    /// spelling does not have. A closure keeps its `-> ()`: `None` means
    /// "infer" there.
    fn parse_optional_return_type(&mut self) -> ParseResult<Option<ast::Type>> {
        if !self.check(&TokenKind::Arrow) {
            return Ok(None);
        }
        if matches!(self.peek_nth(1).kind, TokenKind::LParen)
            && matches!(self.peek_nth(2).kind, TokenKind::RParen)
        {
            self.advance();
            self.advance();
            self.advance();
            return Ok(None);
        }
        self.advance();
        Ok(Some(self.parse_type()?))
    }

    fn parse_optional_closure_return_type(&mut self) -> ParseResult<Option<ast::Type>> {
        if self.check(&TokenKind::Arrow) {
            self.advance();
            Ok(Some(self.parse_type()?))
        } else {
            Ok(None)
        }
    }

    fn parse_closure_param(&mut self) -> ParseResult<ClosureParam> {
        let id = self.alloc_ast_id();
        let attrs = self.parse_attributes()?;
        let is_mut = if self.check(&TokenKind::Mut) {
            self.advance();
            true
        } else {
            false
        };
        let (name, name_span) = self.consume_ident_or_wildcard_with_span()?;
        let ty = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        let default = if self.check(&TokenKind::Eq) {
            self.advance();
            // Stop at `|` so the closing pipe terminates the default, matching
            // the expectation that trivial defaults don't include bitwise-or.
            // Wrap complex defaults in parentheses when bit-or is needed.
            Some(self.parse_bitxor_expr()?)
        } else {
            None
        };
        Ok(ClosureParam {
            id,
            attrs,
            name,
            name_span,
            ty,
            is_mut,
            default,
        })
    }

    /// What follows a reference type's `&`: an optional `mut`, then the referent.
    fn parse_ref_type_referent(&mut self) -> ParseResult<Type> {
        let is_mut = self.check(&TokenKind::Mut);
        if is_mut {
            self.advance();
        }
        let inner = Box::new(self.parse_type()?);
        Ok(if is_mut {
            Type::MutReference(inner)
        } else {
            Type::Reference(inner)
        })
    }

    /// Parse a type or a type pack spread (`..T`) inside a tuple type.
    fn parse_type_or_pack(&mut self) -> ParseResult<Type> {
        if self.check_dot_dot_or_ellipsis() {
            self.consume_dot_dot()?;
            // The span starts at the name, not the `..`, as on every type node.
            let (name, span) = self.consume_ident_with_span()?;
            if let Some(packs) = &self.body_packs
                && !packs.contains(&name)
            {
                self.errors
                    .push(self.restriction_at_span(span, &repeat_outside_signature(&name)));
                return Ok(Type::Error(span));
            }
            let id = self.alloc_ast_id();
            return Ok(Type::TypePackSpread(NamedType { id, name, span }));
        }
        self.parse_type()
    }

    fn parse_type(&mut self) -> ParseResult<Type> {
        self.nested(Self::parse_type_at_depth)
    }

    fn parse_type_at_depth(&mut self) -> ParseResult<Type> {
        let start_span = self.peek().span;

        // Never type: !
        if self.check(&TokenKind::Not) {
            self.advance();
            let id = self.alloc_ast_id();
            return Ok(Type::Named(NamedType {
                id,
                name: "!".to_string(),
                span: start_span,
            }));
        }

        // Function type: fn(T1, T2) -> R   or   fn mut(T1, T2) -> R
        if self.check(&TokenKind::Fn) {
            return Ok(Type::Function(self.parse_fn_type(start_span)?));
        }

        if self.check(&TokenKind::Ampersand) {
            self.advance();
            return self.parse_ref_type_referent();
        }
        // `&&T` lexes as one `&&` token and means `& &T`.
        if self.check(&TokenKind::And) {
            self.advance();
            return Ok(Type::Reference(Box::new(self.parse_ref_type_referent()?)));
        }

        // Unit type: ()
        if self.check(&TokenKind::LParen) {
            self.advance();
            if self.check(&TokenKind::RParen) {
                self.advance();
                return Ok(Type::unit(self.alloc_ast_id(), start_span));
            }
            // Parenthesized type for grouping (not tuple in this case)
            let inner = self.parse_type()?;
            self.expect(&TokenKind::RParen)?;
            return Ok(inner);
        }

        // Tuple type: [] or [T1, T2, ...] or [i32, ..T, bool]
        if self.check(&TokenKind::LBracket) {
            self.advance();
            let types = self.parse_comma_separated_recovering(
                &TokenKind::RBracket,
                Self::parse_type_or_pack,
                |_, span| Type::Error(span),
            );
            self.expect(&TokenKind::RBracket)?;
            return Ok(Type::Tuple(types));
        }

        // Inference placeholder `_`: inferred inside a turbofish, resolved to
        // the unknown type elsewhere.
        if self.check(&TokenKind::Underscore) {
            if matches!(self.peek_nth(1).kind, TokenKind::ColonColon | TokenKind::Lt) {
                return Err(self.wildcard_name_error());
            }
            self.advance();
            return Ok(Type::Infer(start_span));
        }

        let name = self.consume_ident()?;

        // Check for namespaced type: namespace::type<T>, where the namespace may
        // itself be a path (`ns::Interface::Type`).
        if self.check(&TokenKind::ColonColon) {
            self.advance();
            let mut name = name;
            let (mut type_name, mut type_name_span) = self.consume_ident_with_span()?;
            while self.check(&TokenKind::ColonColon) {
                self.advance();
                name = namespaced_name(&name, &type_name);
                (type_name, type_name_span) = self.consume_ident_with_span()?;
            }

            // Namespaced generic type: namespace::type<T>
            if self.check(&TokenKind::Lt) {
                self.advance();
                let args = self.parse_type_args()?;
                // Span through the closing `>`; otherwise an inner type-arg node
                // to the right wins trailing-comment ownership (drops the comment).
                let end_span = self.previous().span;

                return Ok(Type::NamespacedGeneric(Box::new(NamespacedGenericType {
                    id: self.alloc_ast_id(),
                    namespace: name,
                    name: type_name,
                    name_span: type_name_span,
                    args,
                    span: start_span.merge(&end_span),
                })));
            } else {
                // Namespaced type without generics: namespace::type
                let end_span = self.previous().span;
                return Ok(Type::NamespacedGeneric(Box::new(NamespacedGenericType {
                    id: self.alloc_ast_id(),
                    namespace: name,
                    name: type_name,
                    name_span: type_name_span,
                    args: Vec::new(),
                    span: start_span.merge(&end_span),
                })));
            }
        }

        if self.check(&TokenKind::Lt) {
            self.advance();
            let args = self.parse_type_args()?;
            // Span through the closing `>` (see the namespaced case above).
            let end_span = self.previous().span;

            Ok(Type::Generic(GenericType {
                id: self.alloc_ast_id(),
                name,
                args,
                span: start_span.merge(&end_span),
            }))
        } else {
            Ok(Type::Named(NamedType {
                id: self.alloc_ast_id(),
                name,
                span: start_span,
            }))
        }
    }

    // Placeholder implementations for other declarations

    fn parse_interface_decl(
        &mut self,
        visibility: Visibility,
        attrs: Vec<Attribute>,
    ) -> ParseResult<InterfaceDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Interface)?;
        let (name, name_span) = self.consume_ident_with_span()?;
        self.expect(&TokenKind::LBrace)?;

        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            methods.push(self.parse_interface_method()?);
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(InterfaceDecl {
            id,
            name,
            name_span,
            visibility,
            attrs,
            methods,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse one member of an `interface` or `resource` block. An interface is
    /// a trait with a different dispatch story, so a member is parsed exactly
    /// as a trait method is: a signature terminated by `;`, or a signature
    /// followed by a block — the operation's default implementation.
    fn parse_interface_method(&mut self) -> ParseResult<Function> {
        let doc = self.doc_comment_here();
        // Attributes on the method (e.g. `#[cm("...")]`) carry through.
        let attrs = self.parse_attributes()?;

        let is_async = if self.check(&TokenKind::Async) {
            self.advance();
            true
        } else {
            false
        };

        // Visibility comes from the interface itself, and an operation is
        // never exported at the CM boundary on its own.
        let id = self.alloc_ast_id();
        let (func, contracts) = self.parse_function_and_contracts(
            id,
            Visibility::Private,
            false,
            is_async,
            attrs,
            true,
        )?;
        if let Some(clause) = contracts.first() {
            return Err(self.error_at_span(
                clause.span(),
                "an interface operation takes no `contract` clause yet",
            ));
        }
        Ok(Function { doc, ..func })
    }

    /// Parse generic type parameters: `<T>`, `<T, U>`, `<T: Ord>`, `<T: Ord + Clone>`, `<T = Default>`
    fn parse_generic_params(&mut self) -> ParseResult<Vec<GenericParam>> {
        if !self.check(&TokenKind::Lt) {
            return Ok(Vec::new());
        }

        self.advance(); // consume '<'

        let mut params = Vec::new();

        while !self.check(&TokenKind::Gt) && !self.is_at_end() {
            let attrs = self.parse_attributes()?;
            let start_span = self.peek().span;

            let is_affine = self.check(&TokenKind::Affine);
            if is_affine {
                self.advance();
            }

            // Parse effect parameter: `effect E`
            let is_effect = if self.check(&TokenKind::Effect) {
                self.advance();
                true
            } else {
                false
            };

            if is_affine && is_effect {
                return Err(self.error_at_span(
                    start_span,
                    "`affine` admits an affine type argument, so it marks no effect parameter",
                ));
            }

            // Parse type pack parameter: `..T`
            let is_pack = if self.check_dot_dot_or_ellipsis() {
                self.consume_dot_dot()?;
                true
            } else {
                false
            };

            if is_effect && is_pack {
                return Err(self.error_at_span(
                    start_span,
                    "a parameter cannot be both an effect and a type pack",
                ));
            }

            let (name, name_span) = if is_effect {
                self.consume_ident_or_wildcard_with_span()?
            } else {
                self.consume_ident_with_span()?
            };

            if is_effect && name == EFFECT_HOLE {
                return Err(self.error_at_span(
                    name_span,
                    "`_` is the effect parameter `with _` mints; name this one, or write `with _`",
                ));
            }

            if is_effect && self.check(&TokenKind::Colon) {
                return Err(self.error_at_span(
                    self.peek().span,
                    "an effect parameter stands for a row of effects, so it takes no bound",
                ));
            }

            // Parse optional trait bounds: `T: Ord`, `T: Ord + Clone`, `T: Builder<Output = T>`
            let bounds = if self.check(&TokenKind::Colon) {
                self.advance();
                self.parse_trait_bounds()?
            } else {
                Vec::new()
            };

            // Parse optional default type: `T = DefaultType`
            let default = if self.check(&TokenKind::Eq) {
                self.advance();
                Some(self.parse_type()?)
            } else {
                None
            };

            params.push(GenericParam {
                id: self.alloc_ast_id(),
                attrs,
                name,
                name_span,
                is_effect,
                is_affine,
                is_pack,
                bounds,
                default,
                span: start_span,
            });
            self.bound_generic_params(&params, start_span)?;

            if !self.eat_angle_list_comma() {
                break;
            }
        }

        self.expect_gt()?;
        Ok(params)
    }

    /// Refuse a list past [`MAX_GENERIC_PARAMS`]: unrolling keys a pack's
    /// element by its parameter's index (`TypeTable::pack_walk_slot`).
    fn bound_generic_params(&self, params: &[GenericParam], span: Span) -> ParseResult<()> {
        if params.len() > MAX_GENERIC_PARAMS {
            return Err(self.restriction_at_span(
                span,
                &format!("a declaration takes at most {MAX_GENERIC_PARAMS} type parameters"),
            ));
        }
        Ok(())
    }

    /// Parse a single trait bound:
    /// - `Ord` — simple
    /// - `Builder<Output = T, Error = E>` — with associated-type bindings
    /// - `fn(...) -> R` / `fn mut(...) -> R [with E | with (E1, E2)]` —
    ///   closure-type bound. In bound position `with` consumes a single
    ///   identifier by default; multiple effects require explicit
    ///   parens because comma already separates trait bounds.
    fn parse_trait_bound(&mut self) -> ParseResult<TraitBound> {
        let span = self.peek().span;

        // Closure-type bound: `fn(...)` or `fn mut(...)`.
        if self.check(&TokenKind::Fn) {
            let fn_signature = self.parse_fn_type(span)?;
            let bound_name = if fn_signature.is_mut { "FnMut" } else { "Fn" };
            return Ok(TraitBound {
                id: self.alloc_ast_id(),
                namespace: None,
                name: bound_name.to_string(),
                name_span: span,
                type_args: Vec::new(),
                assoc_types: Vec::new(),
                span,
                fn_signature: Some(fn_signature),
                resolved: None,
            });
        }

        let first = self.consume_ident()?;
        let (namespace, name, name_span) = if self.check(&TokenKind::ColonColon) {
            self.advance();
            let name_span = self.peek().span;
            (Some(first), self.consume_ident()?, name_span)
        } else {
            (None, first, span)
        };
        let mut type_args = Vec::new();
        let mut assoc_types = Vec::new();
        if self.check(&TokenKind::Lt) {
            self.advance();
            loop {
                if self.check(&TokenKind::Gt) {
                    break;
                }
                let arg_span = self.peek().span;
                // `Name =` binds an associated type; anything else is the
                // trait's own argument, positionally. A binding closes the
                // positional list, as a named argument does everywhere else.
                if self.peek_kind().as_ident_name().is_some()
                    && matches!(self.peek_nth(1).kind, TokenKind::Eq)
                {
                    let assoc_name = self.consume_ident()?;
                    self.advance();
                    assoc_types.push(AssocTypeBound {
                        id: self.alloc_ast_id(),
                        name: assoc_name,
                        ty: self.parse_type()?,
                        span: arg_span,
                    });
                } else if assoc_types.is_empty() {
                    type_args.push(self.parse_type()?);
                } else {
                    return Err(self.error_at_span(
                        arg_span,
                        "a trait argument cannot follow an associated type binding",
                    ));
                }
                if !self.eat_angle_list_comma() {
                    break;
                }
            }
            self.expect_gt()?;
        }
        Ok(TraitBound {
            id: self.alloc_ast_id(),
            namespace,
            name,
            name_span,
            type_args,
            assoc_types,
            span: span.merge(&name_span),
            fn_signature: None,
            resolved: None,
        })
    }

    /// Parse a `fn(...) -> R with E` / `fn mut(...)` type; `-> R` defaults to `()`.
    fn parse_fn_type(&mut self, start_span: Span) -> ParseResult<Box<FunctionType>> {
        self.expect(&TokenKind::Fn)?;
        let is_mut = if self.check(&TokenKind::Mut) {
            self.advance();
            true
        } else {
            false
        };
        self.expect(&TokenKind::LParen)?;
        let params = self.parse_comma_separated_recovering(
            &TokenKind::RParen,
            Self::parse_type,
            |_, span| Type::Error(span),
        );
        self.expect(&TokenKind::RParen)?;

        let return_type = if self.check(&TokenKind::Arrow) {
            self.advance();
            self.parse_type()?
        } else {
            Type::unit(self.alloc_ast_id(), start_span)
        };

        let (effects, _) = self.parse_effect_row()?;

        Ok(Box::new(FunctionType {
            is_mut,
            params,
            return_type,
            effects,
        }))
    }

    /// Parse type arguments for turbofish syntax: `<T1, T2, ...>`
    /// Used in function calls like `identity::<i32>(x)`
    fn parse_call_type_args(&mut self) -> ParseResult<Vec<Type>> {
        self.expect(&TokenKind::Lt)?;
        self.parse_type_args()
    }

    fn parse_struct_decl(
        &mut self,
        visibility: Visibility,
        is_export: bool,
        is_affine: bool,
        attrs: Vec<Attribute>,
    ) -> ParseResult<StructDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Struct)?;
        let (name, name_span) = self.consume_ident_with_span()?;

        // Parse generic parameters like <T, U>
        let type_params = self.parse_generic_params()?;

        self.expect(&TokenKind::LBrace)?;

        let fields = self.parse_struct_fields()?;

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(StructDecl {
            id,
            name,
            name_span,
            visibility,
            is_export,
            is_affine,
            type_params,
            fields,
            attrs,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    fn parse_struct_fields(&mut self) -> ParseResult<Vec<StructField>> {
        let mut fields = Vec::new();

        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            let doc = self.doc_comment_here();
            let attrs = self.parse_attributes()?;
            self.reject_resource_linearity(&attrs)?;
            let id = self.alloc_ast_id();
            let start_span = self.peek().span;
            let visibility = self.parse_visibility()?;
            // Allow keywords as field names (unambiguous in context)
            let name_span = self.peek().span;
            let name = self.consume_field_name()?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;

            let default = if self.check(&TokenKind::Eq) {
                self.advance();
                Some(self.parse_detached_expr(DetachedPosition::DefaultValue)?)
            } else {
                None
            };

            // Through the last token consumed, as a parameter does: a parent
            // shorter than its descendants breaks the AstId-keyed trivia
            // attribution that picks the outermost node ending on a line.
            let span = start_span.merge(&self.previous().span);

            fields.push(StructField {
                id,
                name,
                name_span,
                visibility,
                ty,
                attrs,
                default,
                doc,
                span,
            });

            if !self.check(&TokenKind::RBrace) {
                self.expect(&TokenKind::Comma)?;
            }
        }

        Ok(fields)
    }

    fn parse_enum_decl(
        &mut self,
        visibility: Visibility,
        is_export: bool,
        attrs: Vec<Attribute>,
    ) -> ParseResult<EnumDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Enum)?;
        let (name, name_span) = self.consume_ident_with_span()?;

        // Parse generic parameters like <T>
        let type_params = self.parse_generic_params()?;

        self.expect(&TokenKind::LBrace)?;

        let mut cases = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            cases.push(self.parse_enum_case()?);
            if !self.check(&TokenKind::RBrace) {
                self.expect(&TokenKind::Comma)?;
            }
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(EnumDecl {
            id,
            name,
            name_span,
            visibility,
            is_export,
            type_params,
            cases,
            attrs,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    fn parse_enum_case(&mut self) -> ParseResult<EnumCase> {
        let doc = self.doc_comment_here();
        let attrs = self.parse_attributes()?;
        self.reject_resource_linearity(&attrs)?;
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        let (name, name_span) = self.consume_member_name_with_span("identifier")?;

        // Enum cases have no payload (unlike variant cases)
        Ok(EnumCase {
            id,
            name,
            name_span,
            attrs,
            doc,
            span: start_span,
        })
    }

    /// Parse a flags declaration
    /// ```wado
    /// flags DescriptorFlags {
    ///     Read,
    ///     Write,
    /// }
    /// ```
    fn parse_flags_decl(
        &mut self,
        visibility: Visibility,
        is_export: bool,
        attrs: Vec<Attribute>,
    ) -> ParseResult<FlagsDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Flags)?;
        let (name, name_span) = self.consume_ident_with_span()?;

        self.expect(&TokenKind::LBrace)?;

        let mut flags = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            let flag_doc = self.doc_comment_here();
            let flag_attrs = self.parse_attributes()?;
            self.reject_resource_linearity(&flag_attrs)?;
            let flag_id = self.alloc_ast_id();
            let flag_span = self.peek().span;
            let (flag_name, flag_name_span) = self.consume_member_name_with_span("identifier")?;
            flags.push(FlagsVariant {
                id: flag_id,
                name: flag_name,
                name_span: flag_name_span,
                attrs: flag_attrs,
                doc: flag_doc,
                span: flag_span,
            });
            // Comma is optional for the last item
            if !self.check(&TokenKind::RBrace) {
                self.expect(&TokenKind::Comma)?;
            }
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(FlagsDecl {
            id,
            name,
            name_span,
            visibility,
            is_export,
            attributes: if attrs.is_empty() { None } else { Some(attrs) },
            flags,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse a variant declaration (tagged union with payloads)
    /// ```wado
    /// variant Option<T> {
    ///     Some(T),
    ///     None,
    /// }
    /// ```
    fn parse_variant_decl(
        &mut self,
        visibility: Visibility,
        is_export: bool,
        is_affine: bool,
        attrs: Vec<Attribute>,
    ) -> ParseResult<VariantDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Variant)?;
        let (name, name_span) = self.consume_ident_with_span()?;

        // Parse generic parameters like <T>
        let type_params = self.parse_generic_params()?;

        self.expect(&TokenKind::LBrace)?;

        let mut cases = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            cases.push(self.parse_variant_case()?);
            if !self.check(&TokenKind::RBrace) {
                self.expect(&TokenKind::Comma)?;
            }
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(VariantDecl {
            id,
            name,
            name_span,
            visibility,
            is_export,
            is_affine,
            type_params,
            cases,
            attrs,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    fn parse_variant_case(&mut self) -> ParseResult<VariantCase> {
        let doc = self.doc_comment_here();
        let attrs = self.parse_attributes()?;
        self.reject_resource_linearity(&attrs)?;
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        let (name, name_span) = self.consume_member_name_with_span("identifier")?;

        // Each variant case has exactly one payload type.
        // - Unit: `None` (no parentheses)
        // - Scalar: `Some(T)` (single type in parentheses)
        // - Tuple: `Rectangle([f64, f64])` (tuple type as single payload)
        // - Struct: `Named({ w: f64, h: f64 })` (struct type as single payload)
        // Span end: the closing `)` when present, else the case name. Using the
        // payload type's end instead would stop short of `)`, letting an inner
        // type node steal a trailing comment (see the generic-type span fix).
        let mut last_end = name_span;
        let payload = if self.check(&TokenKind::LParen) {
            self.advance();
            let payload_type = self.parse_type()?;
            // Reject implicit tuple expansion: `Name(T, U)` is now invalid
            if self.check(&TokenKind::Comma) {
                return Err(self.error_at_span(
                    self.peek().span,
                    "variant case payload must be a single type; use explicit tuple syntax like `Name([T, U])` for multiple values",
                ));
            }
            last_end = self.expect(&TokenKind::RParen)?.span;
            Some(payload_type)
        } else {
            None
        };

        let span = start_span.merge(&last_end);

        Ok(VariantCase {
            id,
            name,
            name_span,
            payload,
            attrs,
            doc,
            span,
        })
    }

    /// Parse a `type` declaration: a newtype (`type Name = T;`), a tuple
    /// type family declaration (`type [..T];`), or a named definition-less
    /// builtin type (`type Array<T>;`).
    fn parse_type_decl(
        &mut self,
        visibility: Visibility,
        is_export: bool,
        attrs: Vec<Attribute>,
    ) -> ParseResult<Item> {
        let start_span = self.peek().span;
        let id = self.alloc_ast_id();
        self.expect(&TokenKind::Type)?;

        // A name may bind generic parameters, with bounds the type grammar
        // cannot express, so it is read directly. Every other head — `()`,
        // `!`, `[..T]` — is an ordinary type.
        if self.peek_kind().as_ident_name().is_none() {
            let ty = self.parse_type()?;
            let end_span = self.expect(&TokenKind::Semicolon)?.span;
            let span = start_span.merge(&end_span);
            return match ty {
                head @ Type::Tuple(_) => Ok(Item::TupleTypeDecl(TupleTypeDecl {
                    id,
                    visibility,
                    attrs,
                    head,
                    span,
                })),
                Type::Named(head) => Ok(Item::BuiltinTypeDecl(BuiltinTypeDecl {
                    id,
                    name: head.name,
                    name_span: head.span,
                    visibility,
                    type_params: Vec::new(),
                    attrs,
                    doc: None,
                    span,
                })),
                other => Err(self.error_at_span(other.span(), "this type cannot be declared")),
            };
        }

        // `type Name<...>` is shared by the newtype form (`= T;`) and the
        // named definition-less builtin form (`;`).
        let (name, name_span) = self.consume_ident_with_span()?;
        let type_params = self.parse_generic_params()?;
        if self.check(&TokenKind::Semicolon) {
            let end_span = self.advance().span;
            return Ok(Item::BuiltinTypeDecl(BuiltinTypeDecl {
                id,
                name,
                name_span,
                visibility,
                type_params,
                attrs,
                doc: None,
                span: start_span.merge(&end_span),
            }));
        }
        self.expect(&TokenKind::Eq)?;
        let ty = self.parse_type()?;
        self.reject_bare_effect_row_after_type(&ty)?;
        // Span through the `;`, not just the `type` keyword, so the RHS type
        // node can't steal a trailing comment.
        let end_span = self.expect(&TokenKind::Semicolon)?.span;
        Ok(Item::Newtype(Newtype {
            id,
            name,
            name_span,
            visibility,
            is_export,
            type_params,
            ty,
            attrs,
            doc: None,
            span: start_span.merge(&end_span),
        }))
    }

    fn parse_impl_block(&mut self, block_attrs: Vec<Attribute>) -> ParseResult<ImplBlock> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Impl)?;

        // Parse generic parameters like <T> (Rust-style: impl<T: Ord> List<T>)
        let mut type_params = self.parse_generic_params()?;

        // Parse first type (could be trait name or target type)
        // Supports bounds on type args: impl List<T: Ord> { ... }
        let mut target_span = self.peek().span;
        let first_type = self.parse_impl_target_type(&mut type_params)?;

        // Check if this is `impl Trait for Type` or just `impl Type`
        let (trait_type, ty) = if self.check(&TokenKind::For) {
            self.advance(); // consume 'for'
            target_span = self.peek().span;
            let target_type = self.parse_impl_target_type(&mut type_params)?;
            (Some(first_type), target_type)
        } else {
            (None, first_type)
        };
        if let Type::Reference(inner) | Type::MutReference(inner) = &ty
            && matches!(**inner, Type::Reference(_) | Type::MutReference(_))
        {
            return Err(self.error_at_span(
                target_span,
                "an impl is written for a type or one reference to it, not a reference to a reference",
            ));
        }

        // `impl Trait for Type;` — synthesis request (compiler generates the body)
        if self.check(&TokenKind::Semicolon) {
            let end_span = self.advance().span;
            if trait_type.is_none() {
                return Err(self.error_at_span(
                    start_span.merge(&end_span),
                    "synthesis request requires a trait: `impl Trait for Type;`",
                ));
            }
            return Ok(ImplBlock {
                id,
                attrs: block_attrs,
                type_params,
                trait_type,
                ty,
                associated_types: Vec::new(),
                constants: Vec::new(),
                methods: Vec::new(),
                is_synthesize_request: true,
                written_out: false,
                rest: None,
                span: start_span.merge(&end_span),
            });
        }

        self.expect(&TokenKind::LBrace)?;
        self.enclosing_packs = pack_names(&type_params);

        let mut associated_types = Vec::new();
        let mut constants = Vec::new();
        let mut methods = Vec::new();
        let mut rest = None;
        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            // Effect-handler rest clause: `..trap` traps on any operation of
            // this effect the block leaves out, `..forward` delegates it to the
            // outer handler. Either must be the impl block's last item.
            if self.check_dot_dot_or_ellipsis() {
                let dot_span = self.consume_dot_dot()?;
                let kind = match self.peek_kind().as_ident_name() {
                    Some("trap") => RestClause::Trap,
                    Some("forward") => RestClause::Forward,
                    _ => {
                        return Err(self.error_at_span(
                            dot_span,
                            "bare `..` is no longer accepted; write `..trap` to trap on \
                             unimplemented operations, or `..forward` to delegate them to \
                             the outer handler",
                        ));
                    }
                };
                let keyword_span = self.peek().span;
                self.mark_contextual_keyword(keyword_span);
                self.advance();
                if self.check(&TokenKind::Semicolon) {
                    self.advance();
                }
                if !self.check(&TokenKind::RBrace) {
                    return Err(self.error_at_span(
                        dot_span,
                        "a rest clause must be the last item in the impl block",
                    ));
                }
                rest = Some(RestClauseDecl { kind, keyword_span });
                break;
            }

            let doc = self.doc_comment_here();
            let attrs = self.parse_attributes()?;

            // Check if this is an associated type binding: `type Name = Type;`
            if self.check(&TokenKind::Type) {
                // Alloc-at-start (like every other node) so a leading comment
                // attaches here, not to the inner type or the following item.
                let assoc_id = self.alloc_ast_id();
                let type_span = self.peek().span;
                self.advance();
                let name_span = self.peek().span;
                let assoc_name = self.consume_ident()?;
                let type_params = self.parse_generic_params()?;
                self.expect(&TokenKind::Eq)?;
                let assoc_ty = self.parse_type()?;
                let end = self.expect(&TokenKind::Semicolon)?.span;
                associated_types.push(AssociatedTypeBinding {
                    id: assoc_id,
                    attrs,
                    name: assoc_name,
                    name_span,
                    type_params,
                    ty: assoc_ty,
                    span: type_span.merge(&end),
                });
            } else {
                // Impl members carry the file-private / `internal` / `pub`
                // ladder. `export` is rejected with a clear message (a method has
                // no Component Model boundary) instead of the cryptic token error
                // the member parsers would otherwise produce.
                if self.check(&TokenKind::Export) {
                    return Err(self.error_at_span(
                        self.peek().span,
                        "`export` is not allowed on impl members; methods cannot be exported at the Component Model boundary",
                    ));
                }
                let member_vis = self.parse_visibility()?;

                // Check if this is an associated constant: `[pub] const NAME: Type = expr;`
                if self.check(&TokenKind::Const) {
                    // Alloc-at-start (like every other node) so a leading comment
                    // attaches here, not to the inner value or the following item.
                    let const_id = self.alloc_ast_id();
                    let const_span = self.peek().span;
                    self.advance();
                    let (const_name, const_name_span) =
                        self.consume_member_name_with_span("identifier")?;
                    self.expect(&TokenKind::Colon)?;
                    let const_ty = self.parse_type()?;
                    self.expect(&TokenKind::Eq)?;
                    let const_value =
                        self.parse_detached_expr(DetachedPosition::AssociatedConst)?;
                    let end = self.expect(&TokenKind::Semicolon)?.span;
                    constants.push(AssociatedConst {
                        id: const_id,
                        attrs,
                        name: const_name,
                        name_span: const_name_span,
                        visibility: member_vis,
                        ty: const_ty,
                        value: const_value,
                        doc,
                        span: const_span.merge(&end),
                    });
                } else {
                    let id = self.alloc_ast_id();
                    let method = self.parse_function(id, member_vis, false, false, attrs, true)?;
                    methods.push(Function { doc, ..method });
                }
            }
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(ImplBlock {
            id,
            attrs: block_attrs,
            type_params,
            trait_type,
            ty,
            associated_types,
            constants,
            methods,
            is_synthesize_request: false,
            written_out: false,
            rest,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse a type in impl block context, supporting bounds on generic type args.
    /// `impl List<T: Ord>` extracts T: Ord into `type_params` and returns Generic("List", [Named("T")]).
    /// `impl Foo<List<String>, V>` parses `List<String>` as a full nested generic type.
    /// Falls back to normal `parse_type()` for non-identifier starts (e.g., reference types).
    fn parse_impl_target_type(&mut self, type_params: &mut Vec<GenericParam>) -> ParseResult<Type> {
        // If not starting with an identifier, fall back to normal type parsing
        if !matches!(self.peek_kind(), TokenKind::Ident(_)) {
            return self.parse_type();
        }

        // Check if this is Ident < ... pattern where <...> may contain bounds or complex types.
        // If there's no <, use normal parse_type.
        if self.peek_nth(1).kind != TokenKind::Lt {
            return self.parse_type();
        }

        // We have Ident < ... - parse each type arg individually.
        // Each arg is either:
        //   - A bounded type param: `T: Ord` (ident followed by colon) → extract into type_params
        //   - A full type: `List<String>`, `i32`, `V`, etc. → parse with parse_type()
        //
        // Only bounded type params are added to type_params. Params without bounds are either
        // concrete types (like `i32` in `impl IndexValue<i32>`) or bare type params handled by
        // the elaborator. Adding bare params would shift the index of real type params, breaking
        // associated type resolution (e.g., `type Output = T` for `impl IndexValue<i32> for List<T>`).
        let start_span = self.peek().span;
        let name = self.consume_ident()?;
        self.advance(); // consume '<'

        let mut args: Vec<Type> = Vec::new();
        while !self.check(&TokenKind::Gt) && !self.is_at_end() {
            // Bounded type param: `ident : bounds`
            if matches!(self.peek_kind(), TokenKind::Ident(_))
                && self.peek_nth(1).kind == TokenKind::Colon
            {
                let param_span = self.peek().span;
                let (param_name, param_name_span) = self.consume_ident_with_span()?;
                self.advance(); // consume ':'
                let bounds = self.parse_trait_bounds()?;
                if !type_params.iter().any(|p| p.name == param_name) {
                    type_params.push(GenericParam {
                        id: self.alloc_ast_id(),
                        attrs: Vec::new(),
                        name: param_name.clone(),
                        name_span: param_name_span,
                        is_effect: false,
                        is_affine: false,
                        is_pack: false,
                        bounds,
                        default: None,
                        span: param_span,
                    });
                }
                args.push(Type::Named(NamedType {
                    id: self.alloc_ast_id(),
                    name: param_name,
                    span: param_span,
                }));
            } else {
                // Full type: bare ident, generic type like List<String>, reference, etc.
                args.push(self.parse_type()?);
            }

            if !self.eat_angle_list_comma() {
                break;
            }
        }

        self.expect_gt()?;
        let end_span = self.previous().span; // span of >

        Ok(Type::Generic(GenericType {
            id: self.alloc_ast_id(),
            name,
            args,
            span: start_span.merge(&end_span),
        }))
    }

    /// Parse a trait declaration, with or without a supertrait list
    /// (`trait Ord: Eq { … }`).
    fn parse_trait_decl(
        &mut self,
        visibility: Visibility,
        is_affine: bool,
        attrs: Vec<Attribute>,
    ) -> ParseResult<TraitDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::Trait)?;

        let (name, name_span) = self.consume_ident_with_span()?;

        // Parse generic parameters like <T>
        let mut type_params = self.parse_generic_params()?;

        let supertraits = if self.check(&TokenKind::Colon) {
            self.advance();
            let bounds = self.parse_trait_bounds()?;
            if let Some(bound) = bounds.iter().find(|b| !b.names_a_trait()) {
                return Err(self.error_at_span(
                    bound.span,
                    "a `fn` signature cannot be a supertrait: only a trait a type can implement",
                ));
            }
            bounds
        } else {
            Vec::new()
        };

        let head = self.parse_trait_head()?;
        if head.is_open() {
            type_params.push(self.effect_hole_param(head.span().unwrap_or(name_span)));
        }

        self.expect(&TokenKind::LBrace)?;
        self.enclosing_packs = pack_names(&type_params);

        let mut associated_types = Vec::new();
        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            let doc = self.doc_comment_here();
            let attrs = self.parse_attributes()?;

            // An associated type declaration: `type Name;`, `affine type Name;`
            // or `type Name: Bound1 + Bound2;`
            let assoc_is_affine = self.check(&TokenKind::Affine);
            if assoc_is_affine && !matches!(self.peek_nth(1).kind, TokenKind::Type) {
                return Err(self.error_at_span(
                    self.peek().span,
                    "`affine` in a trait marks an associated type: `affine type Name;`",
                ));
            }
            if self.check(&TokenKind::Type) || assoc_is_affine {
                let type_span = self.peek().span;
                let assoc_id = self.alloc_ast_id();
                if assoc_is_affine {
                    self.advance();
                }
                self.advance();
                let name_span = self.peek().span;
                let assoc_name = self.consume_ident()?;
                let type_params = self.parse_generic_params()?;
                let bounds = if self.check(&TokenKind::Colon) {
                    self.advance();
                    self.parse_trait_bounds()?
                } else {
                    Vec::new()
                };
                let end = self.expect(&TokenKind::Semicolon)?.span;
                associated_types.push(AssociatedTypeDecl {
                    id: assoc_id,
                    attrs,
                    name: assoc_name,
                    name_span,
                    is_affine: assoc_is_affine,
                    type_params,
                    bounds,
                    doc,
                    span: type_span.merge(&end),
                });
            } else {
                // Trait methods are not pub (visibility comes from trait itself)
                // Trait methods cannot be exported at the CM boundary.
                // Attributes (e.g. `#[compiler_item("...")]`) carry through so
                // the elaborator can register per-method compiler items.
                let id = self.alloc_ast_id();
                let fn_pos = self.pos;
                self.pure_override_allowed = !matches!(head, TraitHead::Pure { .. });
                let parsed = self.parse_function_and_contracts(
                    id,
                    Visibility::Private,
                    false,
                    false,
                    attrs,
                    true,
                );
                self.pure_override_allowed = false;
                let (mut method, contracts) = parsed?;
                // A method that declares nothing takes what the head says, at
                // sites of its own that the trait's scope answers.
                if method.effects.is_empty() && method.effects_source == EffectsSource::Written {
                    let inherited = head.inherited_effects(name_span);
                    if !inherited.is_empty() {
                        method.effects_source = EffectsSource::Inherited;
                    }
                    for (name, span) in inherited {
                        method.effects.push(self.effect_name(name, span));
                    }
                }
                let holder = (!contracts.is_empty())
                    .then(|| self.contract_holder(&method, fn_pos, contracts))
                    .transpose()?;
                method.doc = doc;
                methods.push(method);
                methods.extend(holder);
            }
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(TraitDecl {
            id,
            name,
            name_span,
            visibility,
            is_affine,
            head,
            type_params,
            supertraits,
            associated_types,
            methods,
            attrs,
            doc: None,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse the `with` clause on a trait head. `with ()` is the one place the
    /// empty row means something: every impl of this trait is pure.
    fn parse_trait_head(&mut self) -> ParseResult<TraitHead> {
        let start = self.peek().span;
        let Some(parenthesized) = self.open_with_row() else {
            return Ok(TraitHead::Undecided);
        };
        if parenthesized && self.check(&TokenKind::RParen) {
            let span = start.merge(&self.advance().span);
            return Ok(TraitHead::Pure { span });
        }

        let mut effects = Vec::new();
        loop {
            let (name, span) = self.consume_ident_or_wildcard_with_span()?;
            effects.push(self.effect_name(name, span));
            if !parenthesized || !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        let end = if parenthesized {
            self.expect(&TokenKind::RParen)?.span
        } else if self.check(&TokenKind::Comma) {
            return Err(self.error_at_span(self.peek().span, Self::MULTI_EFFECT_NEEDS_PARENS));
        } else {
            effects.last().map_or(start, |e| e.span)
        };
        let span = start.merge(&end);

        if effects.iter().any(|e| e.name == EFFECT_HOLE) {
            if effects.len() > 1 {
                return Err(self.error_at_span(
                    span,
                    "`with _` stands for every effect an impl declares, so it takes no row",
                ));
            }
            return Ok(TraitHead::Open { span });
        }
        Ok(TraitHead::Fixed { effects, span })
    }

    /// The packs a member declaring `declared` sees: its own, and the
    /// enclosing `impl`'s or `trait`'s.
    fn packs_in_scope<'a>(&'a self, declared: &'a [GenericParam]) -> impl Iterator<Item = &'a str> {
        self.enclosing_packs.iter().map(String::as_str).chain(
            declared
                .iter()
                .filter(|p| p.is_pack)
                .map(|p| p.name.as_str()),
        )
    }

    /// The packs a signature's `[..X]` mints, one per `X` that names no pack in
    /// scope: such a spread repeats `X`, and the minted pack is its length.
    fn repeat_pack_params(
        &mut self,
        declared: &[GenericParam],
        params: &[Param],
        return_type: Option<&Type>,
    ) -> Vec<GenericParam> {
        let mut repeated: Vec<(String, Span)> = Vec::new();
        for ty in params.iter().map(|p| &p.ty).chain(return_type) {
            for spread in ty.pack_spreads() {
                let name = &spread.name;
                let in_scope = self.packs_in_scope(declared).any(|p| p == name);
                if !in_scope && !repeated.iter().any(|(r, _)| r == name) {
                    repeated.push((name.clone(), spread.span));
                }
            }
        }
        repeated
            .into_iter()
            .map(|(element, span)| GenericParam {
                id: self.alloc_ast_id(),
                attrs: Vec::new(),
                name: repeat_pack_name(&element),
                name_span: span,
                is_effect: false,
                is_affine: false,
                is_pack: true,
                bounds: Vec::new(),
                default: None,
                span,
            })
            .collect()
    }

    /// The effect parameter a `with _` stands for, named `_` so the clause that
    /// asked for it reads it unchanged.
    fn effect_hole_param(&mut self, span: Span) -> GenericParam {
        GenericParam {
            id: self.alloc_ast_id(),
            attrs: Vec::new(),
            name: EFFECT_HOLE.to_string(),
            name_span: span,
            is_effect: true,
            is_affine: false,
            is_pack: false,
            bounds: Vec::new(),
            default: None,
            span,
        }
    }

    /// Parse a world declaration
    /// ```wado
    /// world CliCommand {
    ///     import Stdout {
    ///         write_via_stream,
    ///     }
    ///     export async fn run() -> Result<(), ()>;
    /// }
    /// ```
    fn parse_world_decl(
        &mut self,
        visibility: Visibility,
        attrs: Vec<Attribute>,
    ) -> ParseResult<WorldDecl> {
        let id = self.alloc_ast_id();
        let start_span = self.peek().span;
        self.expect(&TokenKind::World)?;
        let name_span = self.peek().span;
        let name = self.consume_ident()?;
        self.expect(&TokenKind::LBrace)?;

        let mut imports = Vec::new();
        let mut exports = Vec::new();

        while !self.check(&TokenKind::RBrace) && !self.is_at_end() {
            match self.peek_kind() {
                TokenKind::Import => {
                    imports.push(self.parse_world_import()?);
                }
                TokenKind::Export => {
                    exports.push(self.parse_world_export()?);
                }
                _ => {
                    return Err(self.error_at_span(
                        self.peek().span,
                        &format!(
                            "expected `import` or `export` in world declaration, found {}",
                            self.peek_kind()
                        ),
                    ));
                }
            }
        }

        let end_span = self.expect(&TokenKind::RBrace)?.span;

        Ok(WorldDecl {
            id,
            name,
            name_span,
            visibility,
            attrs,
            imports,
            exports,
            span: start_span.merge(&end_span),
        })
    }

    /// Parse a world import declaration (bare WIT-faithful form).
    /// ```wado
    /// import Stdout;
    /// ```
    fn parse_world_import(&mut self) -> ParseResult<WorldImport> {
        let start_span = self.peek().span;
        self.expect(&TokenKind::Import)?;
        let interface_name = self.consume_ident()?;
        let close_span = self.peek().span;
        self.expect(&TokenKind::Semicolon)?;

        Ok(WorldImport {
            interface_name,
            span: start_span.merge(&close_span),
        })
    }

    /// Parse a world export declaration.
    /// ```wado
    /// export Run;                                 // interface export
    /// export async fn run() -> Result<(), ()>;    // freestanding function export
    /// export fn get_version() -> string;
    /// ```
    fn parse_world_export(&mut self) -> ParseResult<WorldExport> {
        let start_span = self.peek().span;
        self.expect(&TokenKind::Export)?;

        // Distinguish interface export (`export Foo;`) from function export
        // (`export [async] fn ...;`). `async` and `fn` start function form;
        // a plain identifier starts interface form.
        if !self.check(&TokenKind::Async) && !self.check(&TokenKind::Fn) {
            let interface_name = self.consume_ident()?;
            let close_span = self.peek().span;
            self.expect(&TokenKind::Semicolon)?;
            return Ok(WorldExport::Interface(WorldExportInterface {
                interface_name,
                span: start_span.merge(&close_span),
            }));
        }

        let is_async = if self.check(&TokenKind::Async) {
            self.advance();
            true
        } else {
            false
        };

        self.expect(&TokenKind::Fn)?;
        let name = self.consume_ident()?;

        let _type_params = self.parse_generic_params()?;

        let lparen_span = self.peek().span;
        self.expect(&TokenKind::LParen)?;
        let params = self.parse_param_list()?;
        let rparen_span = self.peek().span;
        self.expect(&TokenKind::RParen)?;

        let return_type = self.parse_optional_return_type()?;

        let close_span = self.peek().span;
        self.expect(&TokenKind::Semicolon)?;

        Ok(WorldExport::Function(WorldExportFn {
            name,
            is_async,
            params,
            params_span: lparen_span.merge(&rparen_span),
            return_type,
            span: start_span.merge(&close_span),
        }))
    }

    /// Parse structured template token parts into AST template parts.
    fn parse_template_string_parts(
        &mut self,
        token_parts: Vec<TemplateTokenPart>,
        quote: Quote,
        span: Span,
    ) -> ParseResult<TemplateStringExpr> {
        let mut parts = Vec::new();

        for token_part in token_parts {
            match token_part {
                TemplateTokenPart::Literal(s) => {
                    parts.push(TemplatePart::String(s));
                }
                TemplateTokenPart::Interpolation {
                    expr,
                    format,
                    origin,
                } => {
                    // The specifier sits one `:` past the expression source the
                    // lexer split off, so its position follows from the origin.
                    let spec_origin = origin.advance(&expr).advance(":");
                    // The expression source is parsed as-is (trimmed of
                    // surrounding whitespace). Trimming moves the origin with
                    // it, or every span inside a `${ x }` would sit one column
                    // early.
                    let trimmed = expr.trim_start();
                    let expr_origin = origin.advance(&expr[..expr.len() - trimmed.len()]);
                    let parsed =
                        self.parse_interpolation_expr(trimmed.trim_end(), origin, expr_origin)?;
                    let format_spec = match format {
                        Some(spec) => {
                            self.check_format_spec(&spec, spec_origin)?;
                            Some(FormatSpec { spec })
                        }
                        None => None,
                    };
                    // `origin` is the interpolation's first content byte, so
                    // the `${` is the two bytes before it, on the same line.
                    let open = Span::new(
                        origin.offset.saturating_sub("${".len()),
                        origin.offset,
                        origin.line,
                        origin.column.saturating_sub("${".len()),
                    )
                    .in_space(self.ast_id_space);
                    parts.push(TemplatePart::Interpolation {
                        expr: Box::new(parsed),
                        format: format_spec,
                        open,
                    });
                }
            }
        }

        Ok(TemplateStringExpr {
            id: self.alloc_ast_id(),
            parts,
            quote,
            span,
        })
    }

    /// Reject a malformed format specifier. `origin` is where the specifier
    /// starts in the file, so the offset [`crate::format_spec`] reports lands on
    /// the offending character.
    fn check_format_spec(&mut self, spec: &str, origin: Position) -> ParseResult<()> {
        let Err(error) = format_spec::parse(spec) else {
            return Ok(());
        };
        let at = origin.advance(&spec[..error.offset]);
        let span = span_of(at, spec[error.offset..].chars().next(), self.ast_id_space);
        let message = format!("{error} in template string");
        Err(if error.too_large {
            self.restriction_at_span(span, &message)
        } else {
            self.error_at_span(span, &message)
        })
    }

    /// Parse an interpolation expression string.
    ///
    /// `origin` is where `expr_str`'s first byte sits in the file. The fragment
    /// is lexed on its own, so every span it produces is relative to it; each
    /// one is rebased before it can reach the AST, or a node inside `${…}`
    /// would carry an offset that indexes unrelated text and a column measured
    /// from the wrong place.
    ///
    /// `open` is where the introducing `${` ends — what an empty-expression
    /// error points at, having no text of its own to blame.
    fn parse_interpolation_expr(
        &mut self,
        expr_str: &str,
        open: Position,
        origin: Position,
    ) -> ParseResult<Expr> {
        if expr_str.is_empty() {
            return Err(self.error_at_span(
                span_of_open_brace(open, self.ast_id_space),
                "empty interpolation expression in template string",
            ));
        }

        let lex_result = lex_interpolation(expr_str, origin, self.ast_id_space);
        // Lex errors inside the interpolation surface alongside the outer
        // parser's diagnostics, at the offending byte rather than the whole
        // `{…}`.
        for e in &lex_result.errors {
            self.errors.push(self.error_at_span(
                e.span,
                &format!("error parsing template interpolation: {e}"),
            ));
        }

        // Continue the parent's `AstIdSpace` and dense local counter so
        // interpolation sub-expressions live in the parent module's id space
        // with unique locals (one module tree = one space). Building directly
        // in the parent's space avoids minting — and wasting — a fresh space
        // per interpolation.
        let mut parser = Parser::build(
            self.ast_id_space,
            Arc::clone(&self.source),
            lex_result.tokens,
            None,
            None,
            Arc::from(lex_result.comments.as_slice()),
            Vec::new(),
        );
        parser.next_ast_id = self.next_ast_id;
        parser.depth = self.depth;
        let expr = parser.parse_expr()?;
        self.next_ast_id = parser.next_ast_id;
        self.errors.append(&mut parser.errors);
        self.path_scopes.append(&mut parser.path_scopes);
        // An interpolation holds ordinary code, and its spans index the file,
        // so what it read as a keyword belongs to the enclosing module.
        self.contextual_keywords
            .append(&mut parser.contextual_keywords);
        // So do its includes, which the loader reads only through the module.
        for (path, span) in std::mem::take(&mut parser.include_paths) {
            self.include_paths.entry(path).or_insert(span);
        }
        // Its comments belong to the file too. The outer lex hides them behind
        // the template's single token, so without this they reach no trivia map
        // and the formatter drops them undetected. The second list is what a
        // nested interpolation absorbed in turn.
        self.absorb_comments(lex_result.comments);
        let nested = std::mem::take(&mut parser.comments);
        self.absorb_comments(nested);
        self.trivia
            .absorb_doc_lines(std::mem::take(&mut parser.trivia));
        self.interpolation_braces
            .append(&mut parser.open_brace_tokens());
        self.interpolation_braces
            .append(&mut parser.interpolation_braces);
        Ok(expr)
    }

    fn open_brace_tokens(&self) -> Vec<Span> {
        self.tokens
            .iter()
            .filter(|token| matches!(token.kind, TokenKind::LBrace))
            .map(|token| token.span)
            .collect()
    }

    /// Merge `comments` into this parse's stream, keeping it ordered by
    /// position. A comment already there — the same fragment re-parsed after a
    /// speculative branch backtracked — is skipped.
    fn absorb_comments(&mut self, comments: Vec<Comment>) {
        for comment in comments {
            let at = self
                .comments
                .partition_point(|c| c.span.start < comment.span.start);
            if self
                .comments
                .get(at)
                .is_some_and(|c| c.span.start == comment.span.start)
            {
                continue;
            }
            assert!(
                at >= self.comment_cursor,
                "an interpolation's comments sit inside the template token being parsed, \
                 so the cursor cannot have passed them",
            );
            self.comments.insert(at, comment);
        }
    }

    /// Parse a struct literal: `Point { x: 10, y: 20 }`, its shorthand, or the
    /// implicit `{ x: 10, y: 20 }`. `head` is the written name and the turbofish
    /// on it, and `None` for the implicit form.
    fn parse_struct_literal(
        &mut self,
        head: Option<(String, Vec<Type>)>,
        start_span: Span,
    ) -> ParseResult<Expr> {
        let (name, type_args) = head.map_or((None, Vec::new()), |(n, a)| (Some(n), a));

        // For named struct literals, the `{` comes after the name
        // For implicit struct literals, the `{` is already consumed
        if name.is_some() {
            self.expect(&TokenKind::LBrace)?;
        }

        let mut fields = Vec::new();
        let mut spreads: Vec<StructLiteralSpread> = Vec::new();
        let mut has_trailing_comma = false;

        if !self.check(&TokenKind::RBrace) {
            loop {
                // `..base` is accepted in any position; the elaborator applies
                // the position/dead-write rule per literal kind.
                if self.check(&TokenKind::DotDotDot) {
                    return Err(self
                        .error_at_span(self.peek().span, "unexpected `...`; did you mean `..`?"));
                }
                if self.check(&TokenKind::DotDot) {
                    let dotdot_span = self.peek().span;
                    self.advance();
                    let base = self.parse_expr()?;
                    let spread_span = dotdot_span.merge(&base.span());
                    spreads.push(StructLiteralSpread {
                        expr: Box::new(base),
                        field_pos: fields.len(),
                        span: spread_span,
                    });
                    if !self.check(&TokenKind::Comma) {
                        break;
                    }
                    self.advance(); // consume comma
                    if self.check(&TokenKind::RBrace) {
                        has_trailing_comma = true;
                        break;
                    }
                    continue;
                }

                let field_name_span = self.peek().span;
                let (field_name, quoted) = self.take_field_name()?;
                let field_name_id = self.alloc_ast_id();

                let (value, is_shorthand, field_span) = if self.check(&TokenKind::Colon) {
                    self.advance();
                    let value = self.parse_expr()?;
                    let span = field_name_span.merge(&value.span());
                    (value, false, span)
                } else {
                    // Shorthand: `{ x }` is equivalent to `{ x: x }`
                    self.check_shorthand_name(
                        &field_name,
                        quoted.as_ref(),
                        field_name_span,
                        "value",
                    )?;
                    (
                        Expr::Ident(IdentExpr {
                            id: self.alloc_ast_id(),
                            name: field_name.clone(),
                            segments: Vec::new(),
                            type_args: Vec::new(),
                            type_args_on_prefix: false,
                            span: field_name_span,
                        }),
                        true,
                        field_name_span,
                    )
                };

                fields.push(StructLiteralField {
                    name: field_name,
                    quoted,
                    name_id: field_name_id,
                    name_span: field_name_span,
                    value,
                    is_shorthand,
                    span: field_span,
                });

                if !self.check(&TokenKind::Comma) {
                    break;
                }
                self.advance(); // consume comma
                if self.check(&TokenKind::RBrace) {
                    has_trailing_comma = true;
                    break; // trailing comma allowed
                }
            }
        }

        let end_span = self.peek().span;
        self.expect(&TokenKind::RBrace)?;

        let (name_id, name_span) = if name.is_some() {
            (Some(self.alloc_ast_id()), Some(start_span))
        } else {
            (None, None)
        };

        Ok(Expr::StructLiteral(Box::new(StructLiteralExpr {
            id: self.alloc_ast_id(),
            name,
            name_id,
            name_span,
            type_args,
            fields,
            spreads,
            has_trailing_comma,
            span: start_span.merge(&end_span),
        })))
    }
}

/// The span of `ch` at `at` in `space`'s text; zero-width when there is no
/// character left to blame, so an error past the end of the text claims no byte.
fn span_of(at: Position, ch: Option<char>, space: AstIdSpace) -> Span {
    let width = ch.map_or(0, char::len_utf8);
    Span::with_end(
        at.offset,
        at.offset + width,
        at.line,
        at.column,
        at.line,
        at.column + usize::from(ch.is_some()),
    )
    .in_space(space)
}

/// The span of the `${` whose expression starts at `origin` — both ASCII, and
/// always on the expression's own line, so the opening column is two back.
fn span_of_open_brace(origin: Position, space: AstIdSpace) -> Span {
    assert!(
        origin.offset >= 2 && origin.column >= 3,
        "an interpolation origin always follows `${{`"
    );
    Span::with_end(
        origin.offset - 2,
        origin.offset,
        origin.line,
        origin.column - 2,
        origin.line,
        origin.column,
    )
    .in_space(space)
}

fn pack_names(params: &[GenericParam]) -> Vec<String> {
    params
        .iter()
        .filter(|p| p.is_pack)
        .map(|p| p.name.clone())
        .collect()
}

/// Populate `Attribute::cm_boundary` from the attribute name:
/// `#[canonical("namespace", "name")]` gives `Canonical`,
/// `#[cm("ns:pkg/iface[@v][#fn]")]` gives `Import`, and a `#[cm(…)]` that does
/// not parse as a full CM path gives `Name`. Anything else is `Ok(None)`; a
/// malformed argument count or type returns `Err` for the caller to report.
fn parse_cm_boundary(name: &str, args: &[AttrArg]) -> Result<Option<CmBoundary>, String> {
    if name == CANONICAL {
        let [namespace, function] = args else {
            return Err(format!(
                "#[canonical] expects exactly 2 string arguments (namespace, name), got {}",
                args.len()
            ));
        };
        let (AttrArg::Str(ns), AttrArg::Str(fname)) = (namespace, function) else {
            return Err("#[canonical] arguments must be string literals".to_string());
        };
        return Ok(Some(CmBoundary::Canonical {
            namespace: ns.value.clone(),
            name: fname.value.clone(),
        }));
    }
    if name == CM {
        let [path, fields @ ..] = args else {
            return Err("#[cm] expects a string argument".to_string());
        };
        let AttrArg::Str(s) = path else {
            return Err("#[cm] argument must be a string literal".to_string());
        };
        let mut linearity = None;
        let mut classes = None;
        let mut extern_handle = false;
        for field in fields {
            let AttrArg::KeyValue(key, value) = field else {
                return Err(
                    "#[cm] takes a path string followed by `key = \"value\"` fields".to_string(),
                );
            };
            match key.as_str() {
                "linearity" => {
                    let parsed = CmResourceLinearity::parse(value).ok_or_else(|| {
                        format!(
                            "unknown #[cm] linearity `{value}`; expected \"affine\" or \"unrestricted\""
                        )
                    })?;
                    if linearity.replace(parsed).is_some() {
                        return Err("#[cm] takes one `linearity` field".to_string());
                    }
                }
                "classes" => {
                    let parsed = HandleClasses::parse(value).ok_or_else(|| {
                        format!(
                            "#[cm] classes `{value}` is not `lo..=hi` with lo <= hi <= {}",
                            u16::MAX
                        )
                    })?;
                    if classes.replace(parsed).is_some() {
                        return Err("#[cm] takes one `classes` field".to_string());
                    }
                }
                "repr" => {
                    if value != EXTERNREF_REPR {
                        return Err(format!(
                            "unknown #[cm] repr `{value}`; expected \"{EXTERNREF_REPR}\""
                        ));
                    }
                    if std::mem::replace(&mut extern_handle, true) {
                        return Err("#[cm] takes one `repr` field".to_string());
                    }
                }
                _ => {
                    return Err(format!(
                        "unknown #[cm] field `{key}`; the fields are `linearity`, `repr` and `classes`"
                    ));
                }
            }
        }
        let unrestricted = linearity == Some(CmResourceLinearity::Unrestricted);
        if extern_handle && !unrestricted {
            return Err(
                "#[cm] `repr = \"externref\"` is reclaimed by the collector, with no drop to run; \
                 it needs `linearity = \"unrestricted\"` beside it"
                    .to_string(),
            );
        }
        if classes.is_some() && !extern_handle {
            return Err("#[cm] `classes` numbers the handles of an extern handle; \
                 it needs `repr = \"externref\"` beside it"
                .to_string());
        }
        if unrestricted && !extern_handle {
            return Err(
                "#[cm] `linearity = \"unrestricted\"` has no representation of its own; \
                 it needs `repr = \"externref\"` beside it"
                    .to_string(),
            );
        }
        return Ok(Some(match CmImport::parse(s) {
            Some(cm) => CmBoundary::Import(cm),
            None => CmBoundary::Name(s.value.clone()),
        }));
    }
    Ok(None)
}

fn parse_attr_number(repr: &str, negate: bool) -> Result<AttrValue, String> {
    // Strip numeric underscores for parsing; keep them in the original repr for errors.
    let cleaned: String = repr.chars().filter(|c| *c != '_').collect();
    if defaults_to_float(repr) {
        let f: f64 = cleaned
            .parse()
            .map_err(|_| format!("invalid numeric attribute value: {repr}"))?;
        let v = if negate { -f } else { f };
        Ok(AttrValue::Float(v))
    } else {
        let n: i64 = if let Some(hex) = cleaned
            .strip_prefix("0x")
            .or_else(|| cleaned.strip_prefix("0X"))
        {
            i64::from_str_radix(hex, 16)
        } else if let Some(oct) = cleaned
            .strip_prefix("0o")
            .or_else(|| cleaned.strip_prefix("0O"))
        {
            i64::from_str_radix(oct, 8)
        } else if let Some(bin) = cleaned
            .strip_prefix("0b")
            .or_else(|| cleaned.strip_prefix("0B"))
        {
            i64::from_str_radix(bin, 2)
        } else {
            cleaned.parse()
        }
        .map_err(|_| format!("invalid integer attribute value: {repr}"))?;
        let v = if negate { -n } else { n };
        Ok(AttrValue::Int(v))
    }
}

/// Why `#[serde(...)]` is refused, and what to write instead. `default` has no
/// `#[wire]` spelling: a field's own default value replaces it.
fn serde_attr_advice(args: &[AttrArg]) -> String {
    let is_default = |arg: &AttrArg| matches!(arg, AttrArg::Ident(name) if name == "default");
    let has_default = args.iter().any(is_default);
    let wire_args: Vec<String> = args
        .iter()
        .filter(|arg| !is_default(arg))
        .map(|arg| match arg {
            AttrArg::KeyValue(key, value) => {
                let key = match key.as_str() {
                    "rename_all" => "name_policy",
                    "rename" => "name",
                    other => other,
                };
                format!("{key} = {}", quoted(value))
            }
            AttrArg::Ident(name) => name.clone(),
            AttrArg::Str(value) => quoted(value),
            AttrArg::Number(value) => value.clone(),
            AttrArg::KeyArray(key, values) => {
                let items: Vec<String> = values.iter().map(|v| quoted(v)).collect();
                format!("{key} = [{}]", items.join(", "))
            }
            AttrArg::KeyIdentArray(key, named) => format!("{key} = [{}]", named.join(", ")),
            AttrArg::KeyIdent(key, named) => format!("{key} = {named}"),
            AttrArg::KeyNumber(key, number) => format!("{key} = {number}"),
        })
        .collect();

    let mut advice = String::from("`#[serde]` does not exist");
    if !has_default || !wire_args.is_empty() {
        let spelling = if wire_args.is_empty() {
            "#[wire]".to_string()
        } else {
            format!("#[wire({})]", wire_args.join(", "))
        };
        advice.push_str(&format!(
            "; use `{spelling}` (`rename_all` is `name_policy`, `rename` is `name`)"
        ));
    }
    if has_default {
        advice.push_str(
            "; `default` has no `#[wire]` spelling \u{2014} give the field a default value instead, e.g. `field: T = <value>`",
        );
    }
    advice
}

/// A position whose expression is evaluated apart from the code written
/// around it. The diagnostic names it.
#[derive(Debug, Clone, Copy)]
enum DetachedPosition {
    DefaultValue,
    GlobalInitializer,
    AssociatedConst,
    Contract,
}

impl DetachedPosition {
    fn noun(self) -> &'static str {
        match self {
            Self::DefaultValue => "a default value",
            Self::GlobalInitializer => "a global initializer",
            Self::AssociatedConst => "an associated constant",
            Self::Contract => "a contract clause",
        }
    }
}

/// Finds the first jump that lands outside the expression walked. A closure
/// is a function of its own, so the walk stops at one.
#[derive(Default)]
struct EscapingJump {
    loops: usize,
    labels: Vec<String>,
    found: Option<(&'static str, Span)>,
}

impl EscapingJump {
    fn in_loop(&mut self, body: &Block) {
        self.loops += 1;
        self.visit_block(body);
        self.loops -= 1;
    }

    fn in_label(&mut self, label: &str, body: &Block) {
        self.labels.push(label.to_string());
        self.visit_block(body);
        self.labels.pop();
    }
}

impl AstVisitor<'_> for EscapingJump {
    fn visit_stmt(&mut self, stmt: &Stmt) {
        if self.found.is_some() {
            return;
        }
        match stmt {
            Stmt::Return(ret) => self.found = Some((ret.keyword.as_str(), ret.span)),
            Stmt::TaskReturn(ret) => self.found = Some(("task return", ret.span)),
            Stmt::Break(brk) => {
                let lands_inside = match &brk.label {
                    Some(label) => self.labels.contains(label),
                    None => self.loops > 0,
                };
                if !lands_inside {
                    self.found = Some(("break", brk.span));
                }
            }
            Stmt::Continue(cont) if self.loops == 0 => self.found = Some(("continue", cont.span)),
            Stmt::While(w) => {
                self.visit_condition(&w.condition);
                self.in_loop(&w.body);
            }
            Stmt::For(f) => {
                if let Some(init) = &f.init {
                    self.visit_stmt(init);
                }
                if let Some(cond) = &f.condition {
                    self.visit_condition(cond);
                }
                if let Some(update) = &f.update {
                    self.visit_expr(update);
                }
                self.in_loop(&f.body);
            }
            Stmt::ForOf(f) => {
                self.visit_expr(&f.iterable);
                self.in_loop(&f.body);
            }
            Stmt::Loop(l) => self.in_loop(&l.body),
            Stmt::LabeledBlock(lb) => self.in_label(&lb.label, &lb.block),
            _ => ast::walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        if self.found.is_some() {
            return;
        }
        match expr {
            Expr::Closure(_) => {}
            Expr::TryOp(op) => self.found = Some(("?", op.span)),
            Expr::LabeledBlock(lb) => self.in_label(&lb.label, &lb.block),
            _ => ast::walk_expr(self, expr),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        AstVisitor, ConditionElement, EffectHandlerBinding, Item, Visibility,
        declared_handle_classes, declares_extern_handle, written_params,
    };
    use crate::lexer::lex;
    use crate::name::minted_name;
    use crate::token::widen;
    use crate::unparse::Unparser;
    use crate::{ast, format};
    use std::assert_matches;

    /// Parse helper for tests: maps the error-recovering parser back to a
    /// `Result` (first recovered error as `Err`) so existing `.unwrap()` /
    /// `.unwrap_err()` call sites keep working.
    fn parse(source: &str) -> ParseResult<Module> {
        let r = lex(source);
        assert!(
            r.errors.is_empty(),
            "lexer error in test input: {:?}",
            r.errors
        );
        let mut parser = Parser::from_lex_no_trivia(r);
        parser.parse_strict()
    }

    fn effect_names(effects: &[EffectName]) -> Vec<&str> {
        effects.iter().map(|e| e.name.as_str()).collect()
    }

    /// A let chain parses its `&&` operands twice; the scope the first try
    /// read is rolled back with it.
    #[test]
    fn a_rolled_back_parse_leaves_no_path_scope_behind() {
        let source = "fn f() -> bool {\n\
            if true && true && (|| { struct S { internal(\"./a.wado\") x: i32 } return true; })() \
            && let x = true { return x; }\n\
            return false;\n}\n";
        assert_eq!(parse(source).unwrap().path_scopes().len(), 1);
    }

    #[test]
    fn skipped_bodies_read_back_as_a_full_parse_reads_them() {
        let source = "#![generated(by = \"g\")]\n\
            fn half(n: i32) -> i32\n    contract n % 2 == 0\n{\n    return n / 2;\n}\n\
            struct P { x: i32 }\n\
            impl P {\n    fn get(&self) -> i32 { let y = { x: self.x } as P; return y.x; }\n}\n\
            trait T {\n    fn one(&self) -> i32 { return 1; }\n}\n\
            test { assert half(4) == 2; }\n";
        let unparse = |module: &Module| Unparser::new().unparse(module);
        let full = parse(source).unwrap();

        let mut parser = Parser::from_lex_no_trivia(lex(source)).skipping_generated_bodies();
        let mut skipped = parser.parse();
        assert!(parser.skipped_bodies());
        assert_ne!(unparse(&skipped), unparse(&full));
        parser.read_skipped_bodies(&mut skipped);

        assert!(parser.take_errors().is_empty());
        assert_eq!(unparse(&skipped), unparse(&full));
    }

    /// Parse helper that exposes the full recovery result: the (always
    /// produced) module plus every recovered syntax error.
    fn parse_recovering(source: &str) -> (Module, Vec<ParseError>) {
        let r = lex(source);
        assert!(
            r.errors.is_empty(),
            "lexer error in test input: {:?}",
            r.errors
        );
        let mut parser = Parser::from_lex_no_trivia(r);
        let module = parser.parse();
        let errors = parser.take_errors();
        (module, errors)
    }

    /// The second half of a split `>>` is the current token until consumed:
    /// every lookahead counts from it, and it spans its own character.
    #[test]
    fn test_a_pending_half_of_a_split_shift_is_the_current_token() {
        let mut parser = Parser::from_lex_no_trivia(lex("a >> b c"));
        parser.advance();
        parser.expect_gt().unwrap();
        assert_matches!(parser.peek_kind(), TokenKind::Gt);
        assert_eq!(parser.peek().span.column, 4);
        assert_matches!(&parser.peek_nth(1).kind, TokenKind::Ident(name) if name == "b");
        assert_matches!(&parser.peek_nth(2).kind, TokenKind::Ident(name) if name == "c");
        let consumed = parser.advance();
        assert_matches!(consumed.kind, TokenKind::Gt);
        assert_eq!(consumed.span.column, 4);
        assert_matches!(&parser.peek_nth(0).kind, TokenKind::Ident(name) if name == "b");
    }

    /// Each half of a split `>>` closes its own list, so the inner generic's
    /// span ends at the first `>`, not past the outer one's.
    #[test]
    fn test_an_inner_generic_ends_at_its_half_of_a_split_shift() {
        let src = "fn f(x: List<List<i32>>) {}\n";
        let module = parse(src).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected a function");
        };
        let Type::Generic(outer) = &func.params[0].ty else {
            panic!("expected a generic type");
        };
        let Type::Generic(inner) = &outer.args[0] else {
            panic!("expected a generic argument");
        };
        assert_eq!(&src[inner.span.range()], "List<i32>");
        assert_eq!(&src[outer.span.range()], "List<List<i32>>");
    }

    /// A parameter's span covers the whole parameter, and the parameter list's
    /// span its parentheses. Anything narrower and a position past the name —
    /// a trailing comment, an LSP query — falls outside the parameter it names.
    #[test]
    fn test_param_and_param_list_spans_cover_their_text() {
        let src = "fn f(a: i32, c: fn(i32) -> i32, mut b: String = s) {\n}\n";
        let module = parse(src).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected a function");
        };
        assert_eq!(
            &src[func.params_span.range()],
            "(a: i32, c: fn(i32) -> i32, mut b: String = s)"
        );
        let spans: Vec<&str> = func.params.iter().map(|p| &src[p.span.range()]).collect();
        assert_eq!(
            spans,
            vec!["a: i32", "c: fn(i32) -> i32", "mut b: String = s"]
        );
    }

    /// Extract the sole `return` expression from `fn r() -> bool { return EXPR; }`.
    fn return_expr(src: &str) -> Expr {
        let module = parse(src).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected a function");
        };
        let body = func.body.as_ref().expect("function body");
        let Some(Stmt::Return(ret)) = body.stmts.first() else {
            panic!("expected a return statement");
        };
        ret.value.clone().expect("return value")
    }

    /// A value-producing scrutinee (`*x`, `x as T`, `a + b`, `flags & MASK`)
    /// binds into `matches` without parentheses: `matches` is looser than the
    /// unary, `as`, and binary operators.
    #[test]
    fn test_matches_binds_looser_than_value_operators() {
        // `*x matches { P }` → `(*x) matches { P }`
        let e = return_expr("fn r() -> bool { return *x matches { 0 }; }");
        let Expr::Matches(m) = e else {
            panic!("expected Matches at the top, got {e:?}");
        };
        assert_matches!(
            &m.expr,
            Expr::Unary(u) if u.op == UnaryOp::Deref,
            "scrutinee should be the deref"
        );

        // `x as i32 matches { P }`, `a + b matches { P }`, `f & M matches { P }`
        for src in [
            "fn r() -> bool { return x as i32 matches { 0 }; }",
            "fn r() -> bool { return a + b matches { 0 }; }",
            "fn r() -> bool { return f & m matches { 0 }; }",
        ] {
            assert_matches!(
                return_expr(src),
                Expr::Matches(_),
                "expected Matches at the top for `{src}`"
            );
        }
    }

    /// `!x matches { P }` stays "does not match": `matches` binds tighter than
    /// logical `!`, so the `!` wraps the whole `matches`.
    #[test]
    fn test_not_match_idiom_preserved() {
        let e = return_expr("fn r() -> bool { return !x matches { 0 }; }");
        let Expr::Unary(u) = e else {
            panic!("expected a `!` unary at the top, got {e:?}");
        };
        assert_eq!(u.op, UnaryOp::Not);
        assert_matches!(&u.expr, Expr::Matches(_), "`!` should wrap the matches");
    }

    /// `!!x matches { P }` is right-associative on `!` and tighter on `matches`:
    /// `!(!(x matches { P }))`.
    #[test]
    fn test_double_not_matches() {
        let e = return_expr("fn r() -> bool { return !!x matches { 0 }; }");
        let Expr::Unary(outer) = e else {
            panic!("expected outer `!`, got {e:?}");
        };
        assert_eq!(outer.op, UnaryOp::Not);
        let Expr::Unary(inner) = &outer.expr else {
            panic!("expected inner `!`, got {:?}", outer.expr);
        };
        assert_eq!(inner.op, UnaryOp::Not);
        assert_matches!(&inner.expr, Expr::Matches(_), "innermost should be matches");
    }

    #[test]
    fn test_use_decl() {
        let module = parse(r#"use {println, Stdout} from "core:cli";"#).unwrap();
        assert_eq!(module.items.len(), 1);

        if let Item::Use(use_decl) = &module.items[0] {
            assert_eq!(use_decl.source, "core:cli");
            assert_eq!(use_decl.items.len(), 2);
            assert_matches!(
                &use_decl.items[0], UseItem::Simple { name, alias, .. } if name == "println" && alias.is_none()
            );
            assert_matches!(
                &use_decl.items[1], UseItem::Simple { name, alias, .. } if name == "Stdout" && alias.is_none()
            );
            assert!(use_decl.attributes.is_none());
        } else {
            panic!("expected use declaration");
        }
    }

    #[test]
    fn test_use_decl_with_alias() {
        let module = parse(r#"use {println as print} from "core:cli";"#).unwrap();

        if let Item::Use(use_decl) = &module.items[0] {
            assert_eq!(use_decl.source, "core:cli");
            assert_matches!(
                &use_decl.items[0], UseItem::Simple { name, alias, .. } if name == "println" && alias.as_deref() == Some("print")
            );
        } else {
            panic!("expected use declaration");
        }
    }

    #[test]
    fn test_use_decl_effect_functions() {
        let module = parse(r#"use {Stdout::{write_via_stream}} from "wasi:cli";"#).unwrap();

        if let Item::Use(use_decl) = &module.items[0] {
            assert_eq!(use_decl.source, "wasi:cli");
            assert_eq!(use_decl.items.len(), 1);
            if let UseItem::InterfaceFunctions {
                interface_name,
                functions,
                ..
            } = &use_decl.items[0]
            {
                assert_eq!(interface_name, "Stdout");
                assert_eq!(functions.len(), 1);
                assert_eq!(functions[0].name, "write_via_stream");
            } else {
                panic!("expected InterfaceFunctions");
            }
        } else {
            panic!("expected use declaration");
        }
    }

    #[test]
    fn test_use_decl_with_attributes() {
        let module = parse(r#"use {Stdout} from "wasi:cli" with { version: "0.3.0" };"#).unwrap();

        if let Item::Use(use_decl) = &module.items[0] {
            assert_eq!(use_decl.source, "wasi:cli");
            assert!(use_decl.attributes.is_some());
            let attrs = use_decl.attributes.as_ref().unwrap();
            assert_eq!(attrs.version(), Some("0.3.0".to_string()));
        } else {
            panic!("expected use declaration");
        }
    }

    #[test]
    fn test_use_decl_namespace() {
        let module = parse(r#"use utils from "./utils.wado";"#).unwrap();

        if let Item::Use(use_decl) = &module.items[0] {
            assert_eq!(use_decl.source, "./utils.wado");
            assert_eq!(use_decl.items.len(), 1);
            assert_matches!(&use_decl.items[0], UseItem::Namespace { name, .. } if name == "utils");
        } else {
            panic!("expected use declaration");
        }
    }

    #[test]
    fn test_simple_function() {
        let module = parse("fn run() { }").unwrap();
        assert_eq!(module.items.len(), 1);

        if let Item::Function(func) = &module.items[0] {
            assert_eq!(func.name, "run");
            assert!(func.params.is_empty());
            assert!(func.return_type.is_none());
            assert!(func.effects.is_empty(), "{:?}", func.effects);
        } else {
            panic!("expected function");
        }
    }

    #[test]
    fn test_function_with_effects() {
        let module = parse("fn run() with Stdout { }").unwrap();

        if let Item::Function(func) = &module.items[0] {
            assert_eq!(effect_names(&func.effects), ["Stdout"]);
        } else {
            panic!("expected function");
        }
    }

    /// The clause the `with` row no longer carries: every member is an effect.
    #[test]
    fn with_row_rejects_a_stores_clause() {
        assert!(parse("fn store(data: &Data) with stores[data] { }").is_err());
        assert!(parse("fn store(data: &Data) with (Stdout, stores[data]) { }").is_err());
        assert!(parse("fn apply(f: fn(&Data) with stores[0]) { }").is_err());
    }

    #[test]
    fn test_fn_type_with_effect_in_param_list() {
        // `fn(T) -> T with E` inside a parameter list must not consume the next parameter
        let module =
            parse("fn apply<T>(f: fn(T) -> T with Stdout, x: T) -> T with Stdout { return f(x); }")
                .unwrap();
        if let Item::Function(func) = &module.items[0] {
            assert_eq!(func.params.len(), 2);
            assert_eq!(func.params[0].name, "f");
            assert_eq!(func.params[1].name, "x");
            if let Type::Function(ft) = &func.params[0].ty {
                assert_eq!(effect_names(&ft.effects), ["Stdout"]);
            } else {
                panic!("expected function type for param f");
            }
        } else {
            panic!("expected function");
        }
    }

    #[test]
    fn test_function_call() {
        let module = parse(r#"fn run() { println("hello"); }"#).unwrap();

        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().expect("function should have body");
            assert_eq!(body.stmts.len(), 1);
            if let Stmt::Expr(expr_stmt) = &body.stmts[0]
                && let Expr::Call(call) = &expr_stmt.expr
                && let Expr::Ident(ident) = &call.callee
            {
                assert_eq!(ident.name, "println");
            }
        }
    }

    #[test]
    fn test_world_decl() {
        let source = r"
            world CliCommand {
                import Stdout;

                export async fn run() -> Result<(), ()>;
            }
        ";

        let module = parse(source).unwrap();
        assert_eq!(module.items.len(), 1);

        if let Item::World(world) = &module.items[0] {
            assert_eq!(world.name, "CliCommand");
            assert_eq!(world.imports.len(), 1);
            assert_eq!(world.exports.len(), 1);

            // Check import
            let import = &world.imports[0];
            assert_eq!(import.interface_name, "Stdout");

            // Check export
            let WorldExport::Function(export) = &world.exports[0] else {
                panic!("expected function export");
            };
            assert_eq!(export.name, "run");
            assert!(export.is_async);
            assert!(export.params.is_empty());
            assert!(export.return_type.is_some());
        } else {
            panic!("expected world declaration");
        }
    }

    #[test]
    fn test_world_interface_export() {
        let source = r"
            world Service {
                import Stdout;

                export Handler;
            }
        ";

        let module = parse(source).unwrap();
        if let Item::World(world) = &module.items[0] {
            assert_eq!(world.name, "Service");
            assert_eq!(world.exports.len(), 1);
            let WorldExport::Interface(iface) = &world.exports[0] else {
                panic!("expected interface export");
            };
            assert_eq!(iface.interface_name, "Handler");
        } else {
            panic!("expected world declaration");
        }
    }

    #[test]
    fn test_world_multiple_imports_exports() {
        let source = r"
            world TestWorld {
                import Stdout;
                import Stderr;
                import Environment;

                export async fn run() -> Result<(), ()>;
                export fn get_version() -> string;
            }
        ";

        let module = parse(source).unwrap();

        if let Item::World(world) = &module.items[0] {
            assert_eq!(world.name, "TestWorld");
            assert_eq!(world.imports.len(), 3);
            assert_eq!(world.exports.len(), 2);

            assert_eq!(world.imports[2].interface_name, "Environment");

            let WorldExport::Function(sync_export) = &world.exports[1] else {
                panic!("expected function export");
            };
            assert_eq!(sync_export.name, "get_version");
            assert!(!sync_export.is_async);
        } else {
            panic!("expected world declaration");
        }
    }

    #[test]
    fn test_effect_with_async_method() {
        let source = r"
            interface Http {
                async fn get(url: String) -> Response;
                fn status() -> i32;
            }
        ";

        let module = parse(source).unwrap();

        if let Item::Interface(effect) = &module.items[0] {
            assert_eq!(effect.name, "Http");
            assert_eq!(effect.methods.len(), 2);

            // First method is async
            assert!(effect.methods[0].is_async);
            assert_eq!(effect.methods[0].name, "get");

            // Second method is sync
            assert!(!effect.methods[1].is_async);
            assert_eq!(effect.methods[1].name, "status");
        } else {
            panic!("expected interface declaration");
        }
    }

    #[test]
    fn test_effect_with_cm_attribute() {
        let source = r#"
            pub interface Stdout {
                #[cm("wasi:cli/stdout@0.3.0-rc-2025-09-16#write-via-stream")]
                async fn write_via_stream(data: Stream<u8>) -> Result<(), ErrorCode>;
            }
        "#;

        let module = parse(source).unwrap();

        if let Item::Interface(effect) = &module.items[0] {
            assert_eq!(effect.name, "Stdout");
            assert!(effect.visibility.is_public());
            assert_eq!(effect.methods.len(), 1);

            let method = &effect.methods[0];
            assert!(method.is_async);
            assert_eq!(method.name, "write_via_stream");
            assert_eq!(method.attrs.len(), 1);

            let attr = &method.attrs[0];
            assert_eq!(attr.name, "cm");
            let cm = attr.as_cm_import().expect("cm boundary import");
            assert_eq!(cm.namespace, "wasi");
            assert_eq!(cm.package, "cli");
            assert_eq!(cm.interface, "stdout");
            assert_eq!(cm.function.as_deref(), Some("write-via-stream"));
        } else {
            panic!("expected interface declaration");
        }
    }

    #[test]
    fn resource_declares_a_parent() {
        let source = r#"
            #[cm("wado-lang:web/node", linearity="unrestricted", repr="externref")]
            pub resource Node extends EventTarget {}
        "#;
        let module = parse(source).unwrap();
        let Item::Resource(decl) = &module.items[0] else {
            panic!("expected resource declaration");
        };
        let Some(Type::Named(parent)) = &decl.parent else {
            panic!("expected a named parent, got {:?}", decl.parent);
        };
        assert_eq!(parent.name, "EventTarget");
    }

    #[test]
    fn resource_without_extends_has_no_parent() {
        let module = parse("pub resource Node {}").unwrap();
        let Item::Resource(decl) = &module.items[0] else {
            panic!("expected resource declaration");
        };
        assert!(decl.parent.is_none());
    }

    #[test]
    fn resource_takes_a_single_parent() {
        let err = parse("resource Node extends A, B {}").unwrap_err();
        assert!(
            err.message.contains("single") || err.message.contains("one parent"),
            "expected a single-parent error, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_carries_a_resource_linearity() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="externref")]
            pub resource Element {}
        "#;
        let module = parse(source).unwrap();
        let Item::Resource(decl) = &module.items[0] else {
            panic!("expected resource declaration");
        };
        let attr = &decl.attrs[0];
        assert_eq!(
            attr.cm_resource_linearity(),
            Some(CmResourceLinearity::Unrestricted)
        );
        let cm = attr.as_cm_import().expect("cm boundary import");
        assert_eq!(cm.interface, "element");
    }

    #[test]
    fn cm_attribute_linearity_defaults_to_none() {
        let source = r#"
            #[cm("wasi:http/types@0.3.0#request")]
            pub resource Request {}
        "#;
        let module = parse(source).unwrap();
        let Item::Resource(decl) = &module.items[0] else {
            panic!("expected resource declaration");
        };
        assert_eq!(decl.attrs[0].cm_resource_linearity(), None);
    }

    #[test]
    fn cm_attribute_rejects_an_unknown_linearity() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="extern-handle")]
            pub resource Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("affine") && err.message.contains("unrestricted"),
            "expected the allowed values in the message, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_linearity_is_rejected_on_every_other_site() {
        for source in [
            "struct S { #[cm(\"a:b/c\", linearity=\"affine\")] f: i32 }",
            "enum E { #[cm(\"a:b/c\", linearity=\"affine\")] Case }",
            "variant V { #[cm(\"a:b/c\", linearity=\"affine\")] Case(i32) }",
            "resource R { #[cm(\"a:b/c\", linearity=\"affine\")] fn m(&self); }",
            "flags F { #[cm(\"a:b/c\", linearity=\"affine\")] A }",
            "#[cm(\"a:b/c\", linearity=\"affine\")] test \"t\" { assert true; }",
        ] {
            let err = parse(source).unwrap_err();
            assert!(
                err.message.contains("`resource` declaration"),
                "expected a placement error for {source}, got: {}",
                err.message
            );
        }
    }

    #[test]
    fn cm_attribute_rejects_a_repeated_linearity_field() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="externref", linearity="affine")]
            pub resource Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("one `linearity` field"),
            "a second value must not be silently dropped, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_rejects_an_unknown_field() {
        let source = r#"
            #[cm("wado-lang:web/element", backing="unrestricted")]
            pub resource Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("backing"),
            "expected the unknown field named, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_carries_handle_classes() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="externref", classes="2..=4")]
            pub resource Element {}
        "#;
        let module = parse(source).unwrap();
        let Item::Resource(decl) = &module.items[0] else {
            panic!("expected resource declaration");
        };
        assert_eq!(
            declared_handle_classes(&decl.attrs),
            Some(HandleClasses { lo: 2, hi: 4 })
        );
    }

    #[test]
    fn cm_attribute_rejects_malformed_classes() {
        for classes in ["4..=2", "1..3", "0..=65536", "a..=b", "", "1..=1..=2"] {
            let source = format!(
                "#[cm(\"wado-lang:web/element\", linearity=\"unrestricted\", repr=\"externref\", classes=\"{classes}\")]\n\
                 pub resource Element {{}}"
            );
            let err = parse(&source).unwrap_err();
            assert!(
                err.message.contains("lo..=hi"),
                "expected `{classes}` rejected, got: {}",
                err.message
            );
        }
    }

    #[test]
    fn cm_attribute_classes_need_an_extern_handle() {
        for linearity in ["", ", linearity=\"affine\""] {
            let source = format!(
                "#[cm(\"wado-lang:web/element\"{linearity}, classes=\"0..=0\")]\n\
                 pub resource Element {{}}"
            );
            let err = parse(&source).unwrap_err();
            assert!(
                err.message.contains("`classes`") && err.message.contains("repr = \"externref\""),
                "expected classes without an extern handle rejected, got: {}",
                err.message
            );
        }
    }

    #[test]
    fn cm_attribute_carries_an_extern_handle_repr() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="externref")]
            pub resource Element {}
            #[cm("wasi:http/types@0.3.0#request")]
            pub resource Request {}
        "#;
        let module = parse(source).unwrap();
        let declared: Vec<bool> = module
            .items
            .iter()
            .map(|item| match item {
                Item::Resource(decl) => declares_extern_handle(&decl.attrs),
                _ => panic!("expected resource declaration"),
            })
            .collect();
        assert_eq!(declared, [true, false]);
    }

    #[test]
    fn cm_attribute_rejects_an_unknown_repr() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="i32")]
            pub resource Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("`i32`") && err.message.contains("\"externref\""),
            "expected the allowed value in the message, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_repr_needs_an_unrestricted_resource() {
        for linearity in ["", ", linearity=\"affine\""] {
            let source = format!(
                "#[cm(\"wado-lang:web/element\"{linearity}, repr=\"externref\")]\n\
                 pub resource Element {{}}"
            );
            let err = parse(&source).unwrap_err();
            assert!(
                err.message.contains("repr = \"externref\"")
                    && err.message.contains("linearity = \"unrestricted\""),
                "expected an extern handle that is not unrestricted rejected, got: {}",
                err.message
            );
        }
    }

    #[test]
    fn cm_attribute_unrestricted_needs_a_repr() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted")]
            pub resource Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("linearity = \"unrestricted\"")
                && err.message.contains("repr = \"externref\""),
            "expected an unrestricted resource with no representation rejected, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_rejects_a_repeated_repr() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="externref", repr="externref")]
            pub resource Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("one `repr` field"),
            "a second repr must not be silently dropped, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_rejects_repeated_classes() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="externref", classes="0..=1", classes="0..=2")]
            pub resource Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("one `classes` field"),
            "a second range must not be silently dropped, got: {}",
            err.message
        );
    }

    #[test]
    fn cm_attribute_linearity_belongs_on_a_resource() {
        let source = r#"
            #[cm("wado-lang:web/element", linearity="unrestricted", repr="externref")]
            pub struct Element {}
        "#;
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("`resource` declaration"),
            "expected a placement error, got: {}",
            err.message
        );
    }

    #[test]
    fn test_canonical_attribute_populates_cm_boundary() {
        let source = r#"
            #[canonical("wasi", "stream-new")]
            pub fn stream_new() -> i64;
        "#;
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function declaration");
        };
        assert_eq!(func.attrs.len(), 1);
        let attr = &func.attrs[0];
        assert_eq!(attr.name, "canonical");
        let Some(CmBoundary::Canonical { namespace, name }) = attr.cm_boundary.as_ref() else {
            panic!("expected CmBoundary::Canonical, got {:?}", attr.cm_boundary);
        };
        assert_eq!(namespace, "wasi");
        assert_eq!(name, "stream-new");
        assert!(attr.as_cm_import().is_none());
    }

    #[test]
    fn test_canonical_attribute_with_wrong_arg_count_errors() {
        let err = parse(
            r#"
            #[canonical("only-one-arg")]
            pub fn bad();
        "#,
        )
        .unwrap_err();
        assert!(
            err.message
                .contains("#[canonical] expects exactly 2 string arguments"),
            "unexpected error: {}",
            err.message
        );
    }

    #[test]
    fn test_canonical_attribute_with_non_string_arg_errors() {
        let err = parse(
            r#"
            #[canonical(default, "foo")]
            pub fn bad();
        "#,
        )
        .unwrap_err();
        assert!(
            err.message
                .contains("#[canonical] arguments must be string literals"),
            "unexpected error: {}",
            err.message
        );
    }

    #[test]
    fn test_cm_attribute_with_no_args_errors() {
        let err = parse(
            r"
            pub interface Foo {
                #[cm]
                async fn bar();
            }
        ",
        )
        .unwrap_err();
        assert!(
            err.message.contains("#[cm] expects a string argument"),
            "unexpected error: {}",
            err.message
        );
    }

    #[test]
    fn test_cm_attribute_with_multiple_args_errors() {
        let err = parse(
            r#"
            pub interface Foo {
                #[cm("a", "b")]
                async fn bar();
            }
        "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("followed by `key = \"value\"` fields"),
            "unexpected error: {}",
            err.message
        );
    }

    #[test]
    fn test_cm_attribute_with_simple_name_populates_name_variant() {
        let source = r#"
            pub variant Op {
                #[cm("byte-start")]
                ByteStart,
            }
        "#;
        let module = parse(source).unwrap();
        let Item::Variant(variant) = &module.items[0] else {
            panic!("expected variant declaration");
        };
        let case = &variant.cases[0];
        let attr = &case.attrs[0];
        assert_eq!(attr.name, "cm");
        let Some(CmBoundary::Name(s)) = attr.cm_boundary.as_ref() else {
            panic!("expected CmBoundary::Name, got {:?}", attr.cm_boundary);
        };
        assert_eq!(s, "byte-start");
        assert!(attr.as_cm_import().is_none());
        assert_eq!(attr.cm_identifier().as_deref(), Some("byte-start"));
    }

    #[test]
    fn test_export_with_params() {
        let source = r"
            world TestWorld {
                export fn process(input: String, count: i32) -> Result<String, Error>;
            }
        ";

        let module = parse(source).unwrap();

        if let Item::World(world) = &module.items[0] {
            assert_eq!(world.exports.len(), 1);
            let WorldExport::Function(export) = &world.exports[0] else {
                panic!("expected function export");
            };
            assert_eq!(export.name, "process");
            assert!(!export.is_async);
            assert_eq!(export.params.len(), 2);
            assert_eq!(export.params[0].name, "input");
            assert_eq!(export.params[1].name, "count");
        } else {
            panic!("expected world declaration");
        }
    }

    #[test]
    fn test_bodyless_function_declaration() {
        // Bodyless functions are compiler built-ins
        let source = r"
            pub fn stream_new() -> i64;
            pub fn stream_write(tx: i32, ptr: i32, len: i32) -> i32;
            fn internal_helper();
        ";

        let module = parse(source).unwrap();
        assert_eq!(module.items.len(), 3);

        // First function: pub fn stream_new() -> i64;
        if let Item::Function(func) = &module.items[0] {
            assert_eq!(func.name, "stream_new");
            assert!(func.visibility.is_public());
            assert!(func.params.is_empty());
            assert!(func.return_type.is_some());
            assert!(func.body.is_none(), "bodyless function should have no body");
        } else {
            panic!("expected function");
        }

        // Second function: pub fn stream_write(tx: i32, ptr: i32, len: i32) -> i32;
        if let Item::Function(func) = &module.items[1] {
            assert_eq!(func.name, "stream_write");
            assert!(func.visibility.is_public());
            assert_eq!(func.params.len(), 3);
            assert!(func.return_type.is_some());
            assert!(func.body.is_none(), "bodyless function should have no body");
        } else {
            panic!("expected function");
        }

        // Third function: fn internal_helper();
        if let Item::Function(func) = &module.items[2] {
            assert_eq!(func.name, "internal_helper");
            assert!(!func.visibility.is_public());
            assert!(func.params.is_empty());
            assert!(func.return_type.is_none());
            assert!(func.body.is_none(), "bodyless function should have no body");
        } else {
            panic!("expected function");
        }
    }

    #[test]
    fn test_visibility_ladder_parsing() {
        let module =
            parse("internal fn a() {}\npub fn b() {}\nfn c() {}\nexport fn d() {}").unwrap();
        let vis = |i: usize| match &module.items[i] {
            Item::Function(f) => (f.visibility, f.is_export),
            _ => panic!("expected function"),
        };
        assert_eq!(vis(0), (Visibility::Internal, false));
        assert_eq!(vis(1), (Visibility::Public, false));
        assert_eq!(vis(2), (Visibility::Private, false));
        assert_eq!(vis(3), (Visibility::Public, true));
    }

    #[test]
    fn test_internal_pub_conflict_is_a_parse_error() {
        assert!(
            parse("internal pub fn x() {}").is_err(),
            "`internal` must not combine with `pub`"
        );
        assert!(
            parse("internal export fn x() {}").is_err(),
            "`internal` must not combine with `export`"
        );
    }

    #[test]
    fn test_internal_impl_member_parses_as_internal_visibility() {
        let module =
            parse("struct S { v: i32 }\nimpl S { internal fn h() -> i32 { return 1 } }").unwrap();
        let impl_block = module
            .items
            .iter()
            .find_map(|it| match it {
                Item::Impl(b) => Some(b),
                _ => None,
            })
            .expect("impl block");
        assert_eq!(impl_block.methods[0].visibility, Visibility::Internal);
    }

    #[test]
    fn test_export_on_impl_member_is_a_parse_error() {
        let export_err =
            parse("struct S { v: i32 }\nimpl S { export fn h() -> i32 { return 1 } }").unwrap_err();
        assert!(
            export_err.message.contains("cannot be exported"),
            "`export` on an impl member should be a targeted error, got: {}",
            export_err.message
        );
    }

    #[test]
    fn test_function_with_body_still_works() {
        // Make sure regular functions with bodies still parse correctly
        let source = r#"
            pub fn hello() -> string {
                return "hello";
            }
        "#;

        let module = parse(source).unwrap();
        assert_eq!(module.items.len(), 1);

        if let Item::Function(func) = &module.items[0] {
            assert_eq!(func.name, "hello");
            assert!(func.body.is_some(), "function with body should have body");
            let body = func.body.as_ref().unwrap();
            assert_eq!(body.stmts.len(), 1);
        } else {
            panic!("expected function");
        }
    }

    #[test]
    fn test_c_style_for_loop() {
        let source = r#"
            fn test() {
                for (let mut i = 0; i < 10; i = i + 1) {
                    println("hello");
                }
            }
        "#;

        let module = parse(source).unwrap();
        assert_eq!(module.items.len(), 1);

        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().expect("function should have body");
            assert_eq!(body.stmts.len(), 1);

            if let Stmt::For(for_stmt) = &body.stmts[0] {
                // Check init
                assert!(for_stmt.init.is_some());
                if let Stmt::Let(let_stmt) = for_stmt.init.as_ref().unwrap().as_ref() {
                    if let Pattern::Ident { name, .. } = &let_stmt.pattern {
                        assert_eq!(name, "i");
                    } else {
                        panic!("expected ident pattern");
                    }
                    assert!(let_stmt.is_mut);
                }

                // Check condition
                assert!(for_stmt.condition.is_some());

                // Check update
                assert!(for_stmt.update.is_some());

                // Check body
                assert_eq!(for_stmt.body.stmts.len(), 1);
            } else {
                panic!("expected for statement");
            }
        } else {
            panic!("expected function");
        }
    }

    #[test]
    fn test_for_loop_empty_parts() {
        // Test for loop with empty parts: for (;;) { }
        let source = r#"
            fn test() {
                for (;;) {
                    println("infinite");
                }
            }
        "#;

        let module = parse(source).unwrap();

        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            if let Stmt::For(for_stmt) = &body.stmts[0] {
                assert!(for_stmt.init.is_none());
                assert!(for_stmt.condition.is_none());
                assert!(for_stmt.update.is_none());
            } else {
                panic!("expected for statement");
            }
        }
    }

    /// Every span inside a `${…}` must index the file, not the fragment the
    /// parser re-lexes it from. Positions on the fragment's first line are what
    /// break first — the later lines start at column 1 in both — so the check
    /// covers a single-line interpolation, a leading-space one, and a
    /// multi-line one at once.
    #[test]
    fn interpolation_spans_index_the_file() {
        let source =
            "fn f() {\n    let s = `a: ${alpha} b: ${ beta } c: ${\n        gamma\n    }`;\n}\n";
        let module = parse(source).unwrap();

        let mut idents = ident_positions(source);
        for item in &module.items {
            idents.visit_item(item);
        }

        assert_eq!(
            idents.found,
            vec![
                ("alpha".to_string(), 2, 19),
                ("beta".to_string(), 2, 32),
                ("gamma".to_string(), 3, 9),
            ]
        );
    }

    /// Collects each identifier as the text its span slices out of `source`,
    /// plus the line and column it reports. Slicing is the point: a span that
    /// does not index the file names the wrong text, or none at all.
    struct IdentPositions<'a> {
        source: &'a str,
        found: Vec<(String, u32, u32)>,
    }

    impl AstVisitor<'_> for IdentPositions<'_> {
        fn visit_expr(&mut self, expr: &Expr) {
            if let Expr::Ident(ident) = expr {
                let span = ident.span;
                self.found.push((
                    self.source[span.range()].to_string(),
                    span.line,
                    span.column,
                ));
            }
            ast::walk_expr(self, expr);
        }
    }

    fn ident_positions(source: &str) -> IdentPositions<'_> {
        IdentPositions {
            source,
            found: Vec::new(),
        }
    }

    /// A template nested inside an interpolation is scanned by the same
    /// fragment lexer as the interpolation holding it, so the position *it*
    /// records for its own interpolations is fragment-relative too and has to
    /// be rebased along with the spans. Rebasing only the spans left this case
    /// pointing into unrelated text.
    #[test]
    fn nested_interpolation_spans_index_the_file() {
        let source = "fn f(c: bool) {\n    let s = `${ if c { `${inner}` } else { `x` } }`;\n}\n";
        let module = parse(source).unwrap();

        let mut idents = ident_positions(source);
        for item in &module.items {
            idents.visit_item(item);
        }

        assert_eq!(
            idents.found,
            vec![("c".to_string(), 2, 20), ("inner".to_string(), 2, 27)]
        );
    }

    #[test]
    fn test_assert_simple() {
        let source = r"
            fn test() {
                assert x > 0;
            }
        ";

        let module = parse(source).unwrap();

        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            if let Stmt::Assert(assert_stmt) = &body.stmts[0] {
                // Check that condition is parsed
                assert_matches!(assert_stmt.condition, Expr::Binary(_));
                // Check that message is None
                assert!(assert_stmt.message.is_none());
            } else {
                panic!("expected assert statement");
            }
        }
    }

    #[test]
    fn test_assert_with_message() {
        let source = r#"
            fn test() {
                assert x > 0, "x must be positive";
            }
        "#;

        let module = parse(source).unwrap();

        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            if let Stmt::Assert(assert_stmt) = &body.stmts[0] {
                // Check that condition is parsed
                assert_matches!(assert_stmt.condition, Expr::Binary(_));
                // Check that message is present and is a string literal
                assert!(assert_stmt.message.is_some());
                if let Some(Expr::Literal(lit)) = &assert_stmt.message {
                    assert_matches!(&lit.value, Literal::String(s, _) if s == "x must be positive");
                } else {
                    panic!("expected string literal message");
                }
            } else {
                panic!("expected assert statement");
            }
        }
    }

    #[test]
    fn test_assert_with_template_message() {
        let source = r"
            fn test() {
                assert x > 0, `x must be positive, got ${x}`;
            }
        ";

        let module = parse(source).unwrap();

        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            if let Stmt::Assert(assert_stmt) = &body.stmts[0] {
                // Check that condition is parsed
                assert_matches!(assert_stmt.condition, Expr::Binary(_));
                // Check that message is a template string
                assert!(assert_stmt.message.is_some());
                assert_matches!(assert_stmt.message.as_ref(), Some(Expr::TemplateString(_)));
            } else {
                panic!("expected assert statement");
            }
        }
    }

    /// A malformed format specifier is a syntax error, and the span points at
    /// the offending character rather than at the whole template.
    #[test]
    fn test_template_format_spec_errors_are_reported_precisely() {
        // `blamed` is located in the source, so the expected column cannot
        // drift with the prefix's length.
        let cases: [(&str, &str, &str); 4] = [
            ("`ab${x:zz}`", "unknown format specifier `z`", "zz}`"),
            ("`ab${x:5:8}`", "unknown format specifier `:`", ":8}`"),
            ("`ab${x:.}`", "expected digits after `.`", "}`"),
            ("`ab${x:}`", "empty format specifier", "}`"),
        ];
        for (template, expected, blamed) in cases {
            let source = format!("fn f() {{ let x = 1; let s = {template}; }}");
            let (_, errors) = parse_recovering(&source);
            let hit = errors
                .iter()
                .find(|e| e.message.contains(expected))
                .unwrap_or_else(|| panic!("{template}: no `{expected}` in {errors:?}"));
            let want = source.find(blamed).expect("blamed substring");
            assert_eq!(
                hit.span.range().start,
                want,
                "{template}: span {:?}",
                hit.span
            );
            assert_eq!(
                widen(hit.span.column),
                want + 1,
                "{template}: span {:?}",
                hit.span
            );
        }
    }

    /// The compiler's own namespace needs no reservation rule: no Wado
    /// identifier starts with the `$` a minted name does, so a pass that knows a
    /// synthesised block by its label cannot be fooled by a written one, and a
    /// synthesised local or function can never shadow one an author wrote.
    #[test]
    fn test_internal_prefix_is_unwritable() {
        let source = format!("fn f() {{ {}: {{}} }}", minted_name("tmpl", 0));
        assert!(!lex(&source).errors.is_empty(), "{source} must not lex");

        // Every label the source *can* spell is its own, `__` included.
        for source in [
            "fn f() { outer: { break outer; } }",
            "fn f() { __tmpl: { break __tmpl; } }",
            "fn f() { let x = __tmpl: { break __tmpl: 1; }; }",
        ] {
            let (_, errors) = parse_recovering(source);
            assert!(errors.is_empty(), "{source}: {errors:?}");
        }
    }

    /// An empty interpolation points at the `${` that opens it.
    #[test]
    fn test_template_empty_interpolation_span() {
        let source = "fn f() { let s = `ab${}cd`; }";
        let (_, errors) = parse_recovering(source);
        let hit = errors
            .iter()
            .find(|e| e.message.contains("empty interpolation expression"))
            .unwrap_or_else(|| panic!("no empty-interpolation error in {errors:?}"));
        let want = source.find("${}").expect("interpolation");
        assert_eq!(hit.span.range(), want..want + 2, "span {:?}", hit.span);
    }

    /// A path directly before a template literal tags it; the tag may be
    /// qualified, and the template keeps its holes.
    #[test]
    fn test_tagged_template_parses() {
        let module = parse("fn f() { let a = sql`x ${y} z`; let b = String::format`q`; }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected a function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Let(a) = &body.stmts[0] else {
            panic!("expected a let");
        };
        let tag_name = |value: &Option<Expr>| {
            let Some(Expr::TaggedTemplate(tagged)) = value else {
                panic!("expected a tagged template, got {value:?}");
            };
            let Expr::Ident(ident) = &tagged.tag else {
                panic!("expected a path tag, got {:?}", tagged.tag);
            };
            (ident.name.clone(), tagged.template.parts.len())
        };
        assert_eq!(tag_name(&a.value), ("sql".to_string(), 3));
        let Stmt::Let(b) = &body.stmts[1] else {
            panic!("expected a let");
        };
        assert_eq!(tag_name(&b.value), ("String::format".to_string(), 1));
    }

    /// Whitespace or a comment between the path and the backtick is a gap:
    /// the literal is then an unexpected token, as it was before tags.
    #[test]
    fn test_tagged_template_needs_adjacency() {
        for source in [
            "fn f() { let a = sql `x`; }",
            "fn f() { let a = sql/**/`x`; }",
        ] {
            let err = parse(source).expect_err(source);
            assert!(
                err.message.contains("expected `;`"),
                "{source}: {}",
                err.message
            );
        }
    }

    /// Only a path tags; a call result or a field access does not.
    #[test]
    fn test_tagged_template_rejects_non_path() {
        for source in ["fn f() { let a = g()`x`; }", "fn f() { let a = o.g`x`; }"] {
            let err = parse(source).expect_err(source);
            assert!(
                err.message.contains("a template tag must be"),
                "{source}: {}",
                err.message
            );
        }
    }

    /// Every specifier the stdlib and fixtures rely on keeps parsing.
    #[test]
    fn test_template_format_specs_accepted() {
        for spec in [
            "?", "#?", "x", "#010X", "*^10.2", "+08", ".2f", "0.2f", "-<8", "<15e", " 5 ",
        ] {
            let source = format!("fn f() {{ let x = 1; let s = `${{x:{spec}}}`; }}");
            let (_, errors) = parse_recovering(&source);
            assert!(errors.is_empty(), "spec `{spec}`: {errors:?}");
        }
    }

    #[test]
    fn test_module_data_section() {
        let source = r#"fn main() { }
__DATA__
{"exit": 0, "stdout": "Hello\n"}"#;

        let module = parse(source).unwrap();

        // Should have parsed the function
        assert_eq!(module.items.len(), 1);
        assert_matches!(&module.items[0], Item::Function(f) if f.name == "main");

        // Should have captured the data section
        let data = module.data_section().unwrap();
        assert!(data.contains("\"exit\": 0"));
        assert!(data.contains("\"stdout\": \"Hello\\n\""));
    }

    #[test]
    fn test_module_no_data_section() {
        let source = "fn main() { }";

        let module = parse(source).unwrap();
        assert!(module.data_section().is_none());
    }

    #[test]
    fn test_module_data_section_preserves_content() {
        let source = r#"fn run() { }
__DATA__
line 1
line 2
{
  "key": "value"
}"#;

        let module = parse(source).unwrap();
        let data = module.data_section().unwrap();

        assert!(data.starts_with("line 1"));
        assert!(data.contains("line 2"));
        assert!(data.contains("\"key\": \"value\""));
    }

    fn parse_expr_from(source: &str) -> Expr {
        let wrapped = format!("fn __test__() {{ {source}; }}");
        let module = parse(&wrapped).unwrap();
        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            if let Stmt::Expr(expr_stmt) = &body.stmts[0] {
                return expr_stmt.expr.clone();
            }
        }
        panic!("failed to parse expression");
    }

    fn parse_pattern_from(source: &str) -> Pattern {
        let wrapped = format!("fn __test__() {{ if let {source} = x {{}} }}");
        let module = parse(&wrapped).unwrap();
        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            if let Stmt::If(if_stmt) = &body.stmts[0]
                && let Condition::LetChain { elements, .. } = &if_stmt.condition
                && let ConditionElement::Let { pattern, .. } = &elements[0]
            {
                return (**pattern).clone();
            }
        }
        panic!("failed to parse pattern from: {source}");
    }

    #[test]
    fn test_comma_separated_trailing_comma() {
        // Trailing comma in arg list
        let module = parse("fn run() { foo(1, 2, 3,); }").unwrap();
        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            if let Stmt::Expr(expr_stmt) = &body.stmts[0]
                && let Expr::Call(call) = &expr_stmt.expr
            {
                assert_eq!(call.args.len(), 3);
                assert!(call.has_trailing_comma);
            } else {
                panic!("expected call expression");
            }
        }
    }

    #[test]
    fn test_comma_separated_empty() {
        // Empty param list
        let module = parse("fn foo() {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            assert!(func.params.is_empty());
        }
    }

    #[test]
    fn test_param_list_trailing_comma() {
        // A `fn(...) with E` parameter type ends its effect list at the
        // enclosing list's terminator, not just before a following `ident:`.
        // The formatter emits exactly this shape when it folds a signature.
        for (source, params) in [
            ("fn f(x: i32, y: i32,) {}", 2),
            ("fn f(x: i32, mut g: fn mut() -> i32,) {}", 2),
            (
                "fn f<effect E>(x: i32, mut g: fn mut() with E,) with E {}",
                2,
            ),
            // A parenthesized row ends before the comma, so nothing has to
            // look past it.
            (
                "fn f<effect E>(mut g: fn mut() with (E, Stdout),) with (E, Stdout) {}",
                1,
            ),
        ] {
            let module = parse(source).unwrap_or_else(|e| panic!("{source}: {e:?}"));
            let Item::Function(func) = &module.items[0] else {
                panic!("{source}: expected a function");
            };
            assert_eq!(func.params.len(), params, "{source}");
        }
    }

    #[test]
    fn test_param_list_effect_list_still_takes_several_effects() {
        let module = parse("fn f(mut g: fn mut() with (Stdout, Stderr)) {}").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected a function");
        };
        assert_eq!(func.params.len(), 1);
    }

    /// Bare, the row is one effect, so the comma starts a parameter — and
    /// `Stderr` has no type.
    #[test]
    fn test_param_list_bare_row_ends_at_the_comma() {
        assert!(parse("fn f(mut g: fn mut() with Stdout, Stderr) {}").is_err());
    }

    #[test]
    fn test_comma_separated_single_item() {
        let module = parse("fn foo(x: i32) {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            assert_eq!(func.params.len(), 1);
            assert_eq!(func.params[0].name, "x");
        }
    }

    #[test]
    fn test_type_args_nested_generics() {
        // List<List<i32>> should parse correctly (>> splitting)
        let module = parse("fn foo(x: List<List<i32>>) {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            let ty = &func.params[0].ty;
            if let Type::Generic(g) = ty {
                assert_eq!(g.name, "List");
                assert_eq!(g.args.len(), 1);
                if let Type::Generic(inner) = &g.args[0] {
                    assert_eq!(inner.name, "List");
                } else {
                    panic!("expected inner generic type");
                }
            } else {
                panic!("expected generic type");
            }
        }
    }

    #[test]
    fn test_turbofish_nested_generics() {
        // Turbofish with nested generics tests >> splitting in parse_call_type_args.
        // Use a simpler case: Result::<i32, String>::Ok(1)
        let module = parse("fn run() { Result::<i32, String>::Ok(1); }").unwrap();
        if let Item::Function(func) = &module.items[0] {
            let body = func.body.as_ref().unwrap();
            // Just verify it parses without error (the >> splitting works)
            assert!(!body.stmts.is_empty());
        }
    }

    #[test]
    fn test_trait_bounds_multiple() {
        let module = parse("fn foo<T: Ord + Clone>() {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            assert_eq!(func.type_params.len(), 1);
            assert_eq!(func.type_params[0].bounds.len(), 2);
            assert_eq!(func.type_params[0].bounds[0].name, "Ord");
            assert_eq!(func.type_params[0].bounds[1].name, "Clone");
        }
    }

    #[test]
    fn test_trait_bounds_with_assoc_type() {
        let module = parse("fn foo<T: Container<Item = i32>>() {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            let bound = &func.type_params[0].bounds[0];
            assert_eq!(bound.name, "Container");
            assert_eq!(bound.assoc_types.len(), 1);
            assert_eq!(bound.assoc_types[0].name, "Item");
        }
    }

    #[test]
    fn test_pattern_case_insensitive_variant_with_bindings() {
        // Both uppercase and lowercase identifiers followed by ( should parse as variant patterns
        let upper = parse_pattern_from("Some(x)");
        let lower = parse_pattern_from("some(x)");
        assert_matches!(
            &upper, Pattern::Variant { variant_name, bindings, .. }
            if variant_name == "Some" && bindings.len() == 1
        );
        assert_matches!(
            &lower, Pattern::Variant { variant_name, bindings, .. }
            if variant_name == "some" && bindings.len() == 1
        );
    }

    #[test]
    fn test_pattern_bare_identifier_always_ident() {
        // A bare identifier binds, whatever its case.
        let upper = parse_pattern_from("None");
        let lower = parse_pattern_from("none");
        assert_matches!(&upper, Pattern::Ident { name, .. } if name == "None");
        assert_matches!(&lower, Pattern::Ident { name, .. } if name == "none");
    }

    #[test]
    fn test_pattern_struct_case_insensitive() {
        // Both cases followed by { should parse as struct patterns
        let upper = parse_pattern_from("Point { x, y }");
        let lower = parse_pattern_from("point { x, y }");
        assert_matches!(&upper, Pattern::Struct { type_name: Some(n), .. } if n == "Point");
        assert_matches!(&lower, Pattern::Struct { type_name: Some(n), .. } if n == "point");
    }

    #[test]
    fn test_pattern_variant_multiple_bindings() {
        let pat = parse_pattern_from("Pair(a, b)");
        if let Pattern::Variant {
            variant_name,
            bindings,
            ..
        } = &pat
        {
            assert_eq!(variant_name, "Pair");
            assert_eq!(bindings.len(), 2);
        } else {
            panic!("expected variant pattern");
        }
    }

    #[test]
    fn test_pattern_variant_trailing_comma() {
        let pat = parse_pattern_from("Some(x,)");
        if let Pattern::Variant {
            variant_name,
            bindings,
            ..
        } = &pat
        {
            assert_eq!(variant_name, "Some");
            assert_eq!(bindings.len(), 1);
        } else {
            panic!("expected variant pattern");
        }
    }

    #[test]
    fn test_pattern_variant_namespaced_qualifier() {
        let pat = parse_pattern_from("shapes::Shape::Circle(r)");
        if let Pattern::Variant {
            variant_name,
            variant_qualifier,
            bindings,
            ..
        } = &pat
        {
            assert_eq!(variant_name, "Circle");
            assert_eq!(bindings.len(), 1);
            assert_matches!(
                variant_qualifier,
                Some(Type::NamespacedGeneric(ns))
                    if ns.namespace == "shapes" && ns.name == "Shape" && ns.args.is_empty()
            );
        } else {
            panic!("expected variant pattern");
        }
    }

    #[test]
    fn test_pattern_variant_generic_qualifier() {
        let pat = parse_pattern_from("Result<i32, String>::Ok(v)");
        if let Pattern::Variant {
            variant_name,
            variant_qualifier,
            bindings,
            ..
        } = &pat
        {
            assert_eq!(variant_name, "Ok");
            assert_eq!(bindings.len(), 1);
            assert_matches!(
                variant_qualifier,
                Some(Type::Generic(g)) if g.name == "Result" && g.args.len() == 2
            );
        } else {
            panic!("expected variant pattern");
        }
    }

    #[test]
    fn test_closure_params_trailing_comma() {
        let expr = parse_expr_from("|x: i32, y: i32,| x + y");
        assert_matches!(&expr, Expr::Closure(c) if c.params.len() == 2);
    }

    #[test]
    fn test_tuple_type_empty() {
        let module = parse("fn foo() -> [] {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            let ret = func.return_type.as_ref().unwrap();
            assert_matches!(ret, Type::Tuple(types) if types.is_empty());
        }
    }

    #[test]
    fn test_tuple_type_trailing_comma() {
        let module = parse("fn foo(x: [i32, String,]) {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            if let Type::Tuple(types) = &func.params[0].ty {
                assert_eq!(types.len(), 2);
            } else {
                panic!("expected tuple type");
            }
        }
    }

    #[test]
    fn test_fn_type_trailing_comma() {
        let module = parse("fn foo(f: fn(i32, i32,) -> i32) {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            if let Type::Function(ft) = &func.params[0].ty {
                assert_eq!(ft.params.len(), 2);
            } else {
                panic!("expected function type");
            }
        }
    }

    #[test]
    fn test_effect_method_with_generics() {
        // Ensure effect methods with generic parameters parse correctly
        // (previously used a naive skip that could break on nested <>)
        let source = r"
            interface Store {
                fn get<K>(key: K) -> String;
            }
        ";
        let module = parse(source).unwrap();
        if let Item::Interface(effect) = &module.items[0] {
            assert_eq!(effect.methods.len(), 1);
            assert_eq!(effect.methods[0].name, "get");
        }
    }

    #[test]
    fn test_namespaced_generic_type() {
        let module = parse("fn foo(x: core::Result<i32, String>) {}").unwrap();
        if let Item::Function(func) = &module.items[0] {
            if let Type::NamespacedGeneric(ng) = &func.params[0].ty {
                assert_eq!(ng.namespace, "core");
                assert_eq!(ng.name, "Result");
                assert_eq!(ng.args.len(), 2);
            } else {
                panic!("expected namespaced generic type");
            }
        }
    }

    #[test]
    fn test_impl_block_bounded_type_params() {
        let source = "impl List<T: Ord> { fn sort(&mut self) {} }";
        let module = parse(source).unwrap();
        if let Item::Impl(impl_block) = &module.items[0] {
            assert_eq!(impl_block.type_params.len(), 1);
            assert_eq!(impl_block.type_params[0].name, "T");
            assert_eq!(impl_block.type_params[0].bounds.len(), 1);
            assert_eq!(impl_block.type_params[0].bounds[0].name, "Ord");
        }
    }

    #[test]
    fn test_trait_decl_associated_type_bounds() {
        let source = r"
            trait Container {
                type Item: Eq + Ord;
                fn get(&self) -> Self::Item;
            }
        ";
        let module = parse(source).unwrap();
        if let Item::Trait(trait_decl) = &module.items[0] {
            assert_eq!(trait_decl.associated_types.len(), 1);
            assert_eq!(trait_decl.associated_types[0].bounds.len(), 2);
            assert_eq!(trait_decl.associated_types[0].bounds[0].name, "Eq");
            assert_eq!(trait_decl.associated_types[0].bounds[1].name, "Ord");
        }
    }

    #[test]
    fn test_empty_tuple_literal() {
        let expr = parse_expr_from("[]");
        assert_matches!(&expr, Expr::TupleLiteral(t) if t.elements.is_empty());
    }

    #[test]
    fn test_tuple_literal_trailing_comma() {
        let expr = parse_expr_from("[1, 2, 3,]");
        assert_matches!(&expr, Expr::TupleLiteral(t) if t.elements.len() == 3);
    }

    #[test]
    fn test_inner_attribute_generated_bare() {
        let module = parse("#![generated]\n").unwrap();
        assert!(module.has_generated());
        assert_eq!(module.inner_attributes().len(), 1);
        assert!(module.inner_attributes()[0].args.is_empty());
    }

    #[test]
    fn test_inner_attribute_generated_key_value_metadata() {
        let source = r#"#![generated(by = "tool", sources = ["a.wit", "b.wit"])]
"#;
        let module = parse(source).unwrap();
        assert!(module.has_generated());
        assert_eq!(module.generated_meta("by"), Some("tool"));
        // List values are exposed via generated_meta_array.
        let sources = module.generated_meta_array("sources").unwrap();
        let owned: Vec<&str> = sources.iter().map(StrLit::as_str).collect();
        assert_eq!(owned, vec!["a.wit", "b.wit"]);
        // Unknown keys return None.
        assert_eq!(module.generated_meta("unknown"), None);
        assert!(module.generated_meta_array("unknown").is_none());
    }

    #[test]
    fn test_inner_attribute_generated_single_source_array() {
        // A single source file is still expressed as an array literal for
        // uniformity: `sources = ["a.wit"]`.
        let source = r#"#![generated(by = "tool", sources = ["a.wit"])]
"#;
        let module = parse(source).unwrap();
        let sources = module.generated_meta_array("sources").unwrap();
        assert_eq!(sources, &[StrLit::new("a.wit")]);
    }

    #[test]
    fn test_inner_attribute_generated_round_trips_through_unparse() {
        let source = r#"#![generated(by = "tool", sources = ["a.wit", "b.wit"])]
"#;
        let module = parse(source).unwrap();
        let formatted = format(source).unwrap();
        // The attribute must round-trip unchanged through the formatter.
        assert!(
            formatted.starts_with(r#"#![generated(by = "tool", sources = ["a.wit", "b.wit"])]"#,),
            "formatted output did not preserve metadata: {formatted}",
        );
        // Metadata is also queryable after unparse+reparse.
        let reparsed = parse(&formatted).unwrap();
        assert_eq!(reparsed.generated_meta("by"), Some("tool"));
        let written = [StrLit::new("a.wit"), StrLit::new("b.wit")];
        assert_eq!(reparsed.generated_meta_array("sources").unwrap(), &written);
        // Sanity: the original module still works too.
        assert_eq!(module.generated_meta_array("sources").unwrap(), &written);
    }

    /// Extract the substring covered by `span` (byte offsets).
    fn slice<'a>(source: &'a str, span: &Span) -> &'a str {
        &source[span.range()]
    }

    #[test]
    fn function_name_span_covers_identifier_only() {
        let source = "fn greet() {}";
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(slice(source, &func.name_span), "greet");
        assert_eq!(func.name_span.line, 1);
        assert_eq!(func.name_span.column, 4);
        assert_eq!(func.name_span.end_column, 9);
    }

    #[test]
    fn param_name_span_covers_identifier_only() {
        let source = "fn add(a: i32, b: i32) -> i32 { return a + b; }";
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(slice(source, &func.params[0].name_span), "a");
        assert_eq!(slice(source, &func.params[1].name_span), "b");
    }

    #[test]
    fn self_param_name_span_covers_self_token() {
        let source = "impl Point { fn get(&self) -> i32 { return 0; } }";
        let module = parse(source).unwrap();
        let Item::Impl(imp) = &module.items[0] else {
            panic!("expected impl");
        };
        let m = &imp.methods[0];
        assert_eq!(slice(source, &m.params[0].name_span), "self");
    }

    #[test]
    fn struct_and_field_name_spans() {
        let source = "struct Point { x: i32, y: i32 }";
        let module = parse(source).unwrap();
        let Item::Struct(s) = &module.items[0] else {
            panic!("expected struct");
        };
        assert_eq!(slice(source, &s.name_span), "Point");
        assert_eq!(slice(source, &s.fields[0].name_span), "x");
        assert_eq!(slice(source, &s.fields[1].name_span), "y");
    }

    #[test]
    fn enum_case_name_span() {
        let source = "enum Color { Red, Green, Blue }";
        let module = parse(source).unwrap();
        let Item::Enum(e) = &module.items[0] else {
            panic!("expected enum");
        };
        assert_eq!(slice(source, &e.name_span), "Color");
        assert_eq!(slice(source, &e.cases[0].name_span), "Red");
        assert_eq!(slice(source, &e.cases[1].name_span), "Green");
        assert_eq!(slice(source, &e.cases[2].name_span), "Blue");
    }

    #[test]
    fn variant_and_case_name_spans() {
        let source = "variant Shape { Circle(f64), Point }";
        let module = parse(source).unwrap();
        let Item::Variant(v) = &module.items[0] else {
            panic!("expected variant");
        };
        assert_eq!(slice(source, &v.name_span), "Shape");
        assert_eq!(slice(source, &v.cases[0].name_span), "Circle");
        assert_eq!(slice(source, &v.cases[1].name_span), "Point");
    }

    #[test]
    fn flags_and_member_name_spans() {
        let source = "flags Perms { Read, Write }";
        let module = parse(source).unwrap();
        let Item::Flags(f) = &module.items[0] else {
            panic!("expected flags");
        };
        assert_eq!(slice(source, &f.name_span), "Perms");
        assert_eq!(slice(source, &f.flags[0].name_span), "Read");
        assert_eq!(slice(source, &f.flags[1].name_span), "Write");
    }

    #[test]
    fn trait_name_span() {
        let source = "trait Greet { fn greet(&self) -> i32; }";
        let module = parse(source).unwrap();
        let Item::Trait(t) = &module.items[0] else {
            panic!("expected trait");
        };
        assert_eq!(slice(source, &t.name_span), "Greet");
        assert_eq!(slice(source, &t.methods[0].name_span), "greet");
    }

    #[test]
    fn newtype_name_span() {
        let source = "type Meters = f64;";
        let module = parse(source).unwrap();
        let Item::Newtype(n) = &module.items[0] else {
            panic!("expected newtype");
        };
        assert_eq!(slice(source, &n.name_span), "Meters");
    }

    #[test]
    fn definition_less_type_decl_accepts_any_type_head() {
        for (source, expected) in [
            ("internal type i32;", "i32"),
            ("internal type ();", "()"),
            ("internal type !;", "!"),
        ] {
            let module = parse(source).unwrap_or_else(|e| panic!("{source}: {e:?}"));
            let Item::BuiltinTypeDecl(d) = &module.items[0] else {
                panic!("{source}: expected a builtin type decl");
            };
            assert_eq!(d.name, expected);
        }
    }

    #[test]
    fn tuple_family_decl_still_parses() {
        let module = parse("internal type [..T];").unwrap();
        assert_matches!(&module.items[0], Item::TupleTypeDecl(_));
    }

    #[test]
    fn global_name_span() {
        let source = "global PI: f64 = 3.14;";
        let module = parse(source).unwrap();
        let Item::Global(g) = &module.items[0] else {
            panic!("expected global");
        };
        assert_eq!(slice(source, &g.name_span), "PI");
    }

    #[test]
    fn generic_param_name_span() {
        let source = "fn identity<T>(x: T) -> T { return x; }";
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(slice(source, &func.type_params[0].name_span), "T");
    }

    #[test]
    fn closure_param_name_span() {
        // Wrap the closure in a function body so it parses as a module-level item.
        let source = "fn test() { let f = |x: i32| x + 1; }";
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Let(let_stmt) = &body.stmts[0] else {
            panic!("expected let stmt");
        };
        let Some(Expr::Closure(c)) = let_stmt.value.as_ref() else {
            panic!("expected closure expression");
        };
        assert_eq!(slice(source, &c.params[0].name_span), "x");
    }

    #[test]
    fn let_stmt_name_span_for_ident_pattern() {
        let source = "fn test() { let foo = 1; }";
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Let(let_stmt) = &body.stmts[0] else {
            panic!("expected let stmt");
        };
        assert_eq!(slice(source, &let_stmt.name_span), "foo");
    }

    fn binding_effect_name(b: &EffectHandlerBinding) -> Option<&str> {
        match b.effect.as_ref()? {
            Type::Named(t) => Some(t.name.as_str()),
            Type::Generic(t) => Some(t.name.as_str()),
            _ => None,
        }
    }

    #[test]
    fn parse_with_handler_explicit_effect() {
        let expr = parse_expr_from("with Stdout => &mut mock do { println(\"hi\"); }");
        let Expr::WithHandler(w) = expr else {
            panic!("expected WithHandler, got {expr:?}");
        };
        assert_eq!(w.handlers.len(), 1);
        let binding = &w.handlers[0];
        assert_eq!(binding_effect_name(binding), Some("Stdout"));
        // Handler must be a `&mut <expr>` unary expression.
        assert_matches!(binding.handler, Expr::Unary(_));
        // Body has one statement.
        assert_eq!(w.body.stmts.len(), 1);
    }

    #[test]
    fn parse_with_handler_multiple_handlers() {
        let expr = parse_expr_from("with Stdout => &mut s, Stderr => &mut e do { f(); }");
        let Expr::WithHandler(w) = expr else {
            panic!("expected WithHandler");
        };
        assert_eq!(w.handlers.len(), 2);
        assert_eq!(binding_effect_name(&w.handlers[0]), Some("Stdout"));
        assert_eq!(binding_effect_name(&w.handlers[1]), Some("Stderr"));
    }

    #[test]
    fn parse_with_handler_generic_effect() {
        // Generic effect names (`Stream<u8>`) must parse cleanly; later
        // compiler phases decide whether to support them.
        let expr = parse_expr_from("with Stream<u8> => &mut cm do { f(); }");
        let Expr::WithHandler(w) = expr else {
            panic!("expected WithHandler");
        };
        assert_eq!(w.handlers.len(), 1);
        let Some(Type::Generic(generic)) = w.handlers[0].effect.as_ref() else {
            panic!("expected generic effect type");
        };
        assert_eq!(generic.name, "Stream");
        assert_eq!(generic.args.len(), 1);
    }

    #[test]
    fn parse_with_handler_bundled() {
        let expr = parse_expr_from("with &mut bundle do { run(); }");
        let Expr::WithHandler(w) = expr else {
            panic!("expected WithHandler");
        };
        assert_eq!(w.handlers.len(), 1);
        assert!(w.handlers[0].effect.is_none());
    }

    /// A block's last statement may drop its `;`, whatever kind it is.
    #[test]
    fn parse_trailing_semicolon_is_optional_for_every_statement() {
        for source in [
            "fn f() { let x = 1 }",
            "fn f() { assert true }",
            "fn f() -> i32 { return 1 }",
            "fn f() { loop { break } }",
            "fn f() { loop { continue } }",
            "fn f() { g() }",
        ] {
            assert!(
                parse(source).is_ok(),
                "{source} should parse without the trailing `;`"
            );
        }
    }

    #[test]
    fn parse_empty_statements_are_allowed() {
        for source in [
            "fn f() { ; }",
            "fn f() { let x = 1;; }",
            "fn f() { ;;; let x = 1; ;; }",
            "fn f() { if true { }; }",
        ] {
            assert!(parse(source).is_ok(), "{source} should parse");
        }
    }

    /// An empty statement carries no meaning, so it leaves no node behind and
    /// the formatter drops it.
    #[test]
    fn parse_empty_statements_leave_no_node() {
        let module = parse("fn f() { ;; let x = 1; ;; }").unwrap();
        let Item::Function(f) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(f.body.as_ref().unwrap().stmts.len(), 1);
    }

    #[test]
    fn parse_missing_separator_between_statements_is_rejected() {
        for source in ["fn f() { let x = 1 let y = 2 }", "fn f() { g() h() }"] {
            assert!(
                parse(source).is_err(),
                "{source} must not parse: a newline does not separate statements"
            );
        }
    }

    /// One effect goes bare; more than one needs parentheses. Same rule in
    /// every position, so a comma after a bare effect is the enclosing list's.
    #[test]
    fn parse_with_row_bare_single_effect() {
        let module = parse("fn f() with E { }").unwrap();
        let Item::Function(f) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(effect_names(&f.effects), ["E"]);
    }

    #[test]
    fn parse_with_row_parenthesized_single_effect() {
        let module = parse("fn f() with (E) { }").unwrap();
        let Item::Function(f) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(effect_names(&f.effects), ["E"]);
    }

    #[test]
    fn parse_with_row_parenthesized_multiple_effects() {
        let module = parse("fn f() with (E, Stdout) { }").unwrap();
        let Item::Function(f) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(effect_names(&f.effects), ["E", "Stdout"]);
    }

    #[test]
    fn parse_with_row_bare_comma_is_rejected() {
        let err = parse("fn f() with E, Stdout { }").unwrap_err();
        assert!(
            err.message.contains("parenthes"),
            "the diagnostic must point at the missing parentheses, got {:?}",
            err.message
        );
    }

    /// Accepting `with ()` would let the formatter delete a written clause.
    #[test]
    fn parse_with_row_empty_parens_are_rejected() {
        for source in [
            "fn f() with () { }",
            "fn f(g: fn() with ()) { }",
            "fn f<F: fn() with ()>(g: F) { }",
        ] {
            let err = parse(source).unwrap_err();
            assert!(
                err.message.contains("names no effect"),
                "{source}: {:?}",
                err.message
            );
        }
    }

    /// A type alias's row is followed by `;`, never a list.
    #[test]
    fn parse_with_row_bare_comma_in_a_type_alias_is_rejected() {
        let err = parse("type F = fn() with A, B;").unwrap_err();
        assert!(
            err.message.contains("parenthes"),
            "the diagnostic must point at the missing parentheses, got {:?}",
            err.message
        );
    }

    /// The same comma inside a parameter list belongs to the list —
    /// `fn(fn() with E, Stdout)` is a two-parameter function type.
    #[test]
    fn parse_with_row_bare_comma_in_a_fn_type_stays_the_list_separator() {
        let module = parse("type F = fn(fn() with E, Stdout);").unwrap();
        let Item::Newtype(n) = &module.items[0] else {
            panic!("expected a type alias");
        };
        let Type::Function(f) = &n.ty else {
            panic!("expected a fn type");
        };
        assert_eq!(f.params.len(), 2);
    }

    /// The comma after a bare effect ends the row and belongs to the list.
    #[test]
    fn parse_with_row_in_fn_type_yields_the_comma_to_the_param_list() {
        let module = parse("fn f(g: fn() with E, x: T) { }").unwrap();
        let Item::Function(f) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(f.params.len(), 2);
    }

    #[test]
    fn parse_with_row_in_fn_type_parenthesized() {
        let module = parse("fn f(g: fn() with (E, Stdout), x: T) { }").unwrap();
        let Item::Function(f) = &module.items[0] else {
            panic!("expected function");
        };
        assert_eq!(f.params.len(), 2);
        let Type::Function(ft) = &f.params[0].ty else {
            panic!("expected a fn type");
        };
        assert_eq!(effect_names(&ft.effects), ["E", "Stdout"]);
    }

    #[test]
    fn parse_resume_statement() {
        let module = parse("fn f() -> i32 { resume 42; }").unwrap();
        let Item::Function(f) = &module.items[0] else {
            panic!("expected function");
        };
        let Stmt::Return(r) = &f.body.as_ref().unwrap().stmts[0] else {
            panic!("expected a return statement");
        };
        assert_eq!(r.keyword, ReturnKeyword::Resume);
        assert_matches!(r.value, Some(Expr::Literal(_)));
    }

    #[test]
    fn parse_impl_block_rest_pattern() {
        let source = r"
            impl Foo for Bar {
                fn op(&self) -> i32 { return 1; }
                ..trap
            }
        ";
        let module = parse(source).unwrap();
        let Item::Impl(impl_block) = &module.items[0] else {
            panic!("expected impl block");
        };
        assert_eq!(impl_block.rest.map(|r| r.kind), Some(RestClause::Trap));
        assert_eq!(impl_block.methods.len(), 1);
    }

    #[test]
    fn parse_impl_block_forward_rest() {
        let source = r"
            impl Foo for Bar {
                fn op(&self) -> i32 { return 1; }
                ..forward
            }
        ";
        let module = parse(source).unwrap();
        let Item::Impl(impl_block) = &module.items[0] else {
            panic!("expected impl block");
        };
        assert_eq!(impl_block.rest.map(|r| r.kind), Some(RestClause::Forward));
        assert_eq!(impl_block.methods.len(), 1);
    }

    #[test]
    fn parse_impl_block_rest_only() {
        let source = r"
            impl Foo for Bar {
                ..forward
            }
        ";
        let module = parse(source).unwrap();
        let Item::Impl(impl_block) = &module.items[0] else {
            panic!("expected impl block");
        };
        assert_eq!(impl_block.rest.map(|r| r.kind), Some(RestClause::Forward));
        assert!(impl_block.methods.is_empty());
    }

    /// `AstSpans::overrides` keys on this span's byte start, so a shift stops
    /// the highlighter colouring the word without failing a `kind` assertion.
    #[test]
    fn rest_clause_keyword_span_covers_the_word() {
        for (source, kind, word) in [
            ("impl Foo for Bar { ..trap }", RestClause::Trap, "trap"),
            (
                "impl Foo for Bar { ..forward }",
                RestClause::Forward,
                "forward",
            ),
        ] {
            let module = parse(source).unwrap();
            let Item::Impl(impl_block) = &module.items[0] else {
                panic!("expected impl block");
            };
            let rest = impl_block.rest.expect("a rest clause");
            assert_eq!(rest.kind, kind);
            assert_eq!(&source[rest.keyword_span.range()], word);
        }
    }

    #[test]
    fn parse_impl_block_bare_rest_rejected() {
        let source = r"
            impl Foo for Bar {
                fn op(&self) -> i32 { return 1; }
                ..
            }
        ";
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("bare `..` is no longer accepted"),
            "unexpected error message: {}",
            err.message
        );
    }

    #[test]
    fn parse_impl_block_no_rest() {
        let source = r"
            impl Foo for Bar {
                fn op(&self) -> i32 { return 1; }
            }
        ";
        let module = parse(source).unwrap();
        let Item::Impl(impl_block) = &module.items[0] else {
            panic!("expected impl block");
        };
        assert_eq!(impl_block.rest.map(|r| r.kind), None);
    }

    #[test]
    fn parse_impl_block_rest_must_be_last() {
        let source = r"
            impl Foo for Bar {
                ..trap
                fn op(&self) -> i32 { return 1; }
            }
        ";
        let err = parse(source).unwrap_err();
        assert!(
            err.message.contains("must be the last item"),
            "unexpected error message: {}",
            err.message
        );
    }

    #[test]
    fn span_end_column_tracks_multi_line_token() {
        // A multi-line block comment followed by a token: the token's end_column
        // should reflect the post-token cursor on the correct line.
        let source = "fn a() {\n    return 1;\n}";
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        // The function span spans line 1..line 3; end_column points at column of
        // first char past the closing brace.
        assert_eq!(func.span.line, 1);
        assert_eq!(func.span.end_line, 3);
        assert_eq!(func.span.end_column, 2); // column after `}` on line 3
    }

    #[test]
    fn return_with_value_no_semicolon_at_block_end() {
        let module = parse("fn f() -> i32 { return 1 }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        assert_eq!(body.stmts.len(), 1);
        assert_matches!(&body.stmts[0], Stmt::Return(r) if r.value.is_some());
    }

    #[test]
    fn bare_return_no_semicolon_at_block_end() {
        let module = parse("fn f() { return }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        assert_eq!(body.stmts.len(), 1);
        assert_matches!(&body.stmts[0], Stmt::Return(r) if r.value.is_none());
    }

    #[test]
    fn break_no_semicolon_at_block_end() {
        let module = parse("fn f() { loop { break } }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Loop(loop_stmt) = &body.stmts[0] else {
            panic!("expected loop");
        };
        assert_eq!(loop_stmt.body.stmts.len(), 1);
        let Stmt::Break(brk) = &loop_stmt.body.stmts[0] else {
            panic!("expected break");
        };
        assert!(brk.label.is_none());
        assert!(brk.value.is_none());
    }

    #[test]
    fn break_label_no_semicolon_at_block_end() {
        let module = parse("fn f() { loop { break done } }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Loop(loop_stmt) = &body.stmts[0] else {
            panic!("expected loop");
        };
        let Stmt::Break(brk) = &loop_stmt.body.stmts[0] else {
            panic!("expected break");
        };
        assert_eq!(brk.label.as_deref(), Some("done"));
        assert!(brk.value.is_none());
        // Span must NOT extend past the label into the `}`
        assert!(brk.span.end_column <= loop_stmt.body.span.end_column);
    }

    #[test]
    fn break_label_with_value_no_semicolon_at_block_end() {
        let module = parse("fn f() { loop { break done: 42 } }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Loop(loop_stmt) = &body.stmts[0] else {
            panic!("expected loop");
        };
        let Stmt::Break(brk) = &loop_stmt.body.stmts[0] else {
            panic!("expected break");
        };
        assert_eq!(brk.label.as_deref(), Some("done"));
        assert!(brk.value.is_some());
    }

    #[test]
    fn continue_no_semicolon_at_block_end() {
        let module = parse("fn f() { loop { continue } }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Loop(loop_stmt) = &body.stmts[0] else {
            panic!("expected loop");
        };
        assert_eq!(loop_stmt.body.stmts.len(), 1);
        assert_matches!(&loop_stmt.body.stmts[0], Stmt::Continue(_));
    }

    #[test]
    fn task_return_no_semicolon_at_block_end() {
        let module = parse("fn f() { task return 42 }").unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        assert_eq!(body.stmts.len(), 1);
        assert_matches!(&body.stmts[0], Stmt::TaskReturn(_));
    }

    #[test]
    fn break_label_span_does_not_include_rbrace() {
        // Regression: `break label }` used to include `}` in the span
        // because the label token's span wasn't saved.
        let source = "fn f() { loop { break done } }";
        let module = parse(source).unwrap();
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let body = func.body.as_ref().unwrap();
        let Stmt::Loop(loop_stmt) = &body.stmts[0] else {
            panic!("expected loop");
        };
        let Stmt::Break(brk) = &loop_stmt.body.stmts[0] else {
            panic!("expected break");
        };
        // "break done" occupies columns 17..26 (1-indexed). The span
        // must end at the label, not at the `}` which is at column 28.
        assert!(
            brk.span.end_column < 28,
            "break span should not include `}}`: end_column={}",
            brk.span.end_column
        );
    }

    fn fn_name(item: &Item) -> Option<&str> {
        match item {
            Item::Function(f) => Some(&f.name),
            _ => None,
        }
    }

    #[test]
    fn recovery_collects_multiple_top_level_errors() {
        // Two broken items between two valid ones: each error is collected,
        // and the surrounding functions survive. The garbage tokens (`)` `]`)
        // lex fine but can't begin an item.
        let (module, errors) = parse_recovering("fn a() {}\n) ) )\nfn b() {}\n] ] ]\nfn c() {}\n");
        assert!(
            errors.len() >= 2,
            "expected >= 2 recovered errors, got {}",
            errors.len()
        );
        let names: Vec<&str> = module.items.iter().filter_map(fn_name).collect();
        assert!(
            names.contains(&"a") && names.contains(&"b") && names.contains(&"c"),
            "all valid functions should survive recovery, got {names:?}",
        );
        assert!(module.has_syntax_errors());
    }

    #[test]
    fn recovery_missing_brace_keeps_following_item() {
        // `f` is missing its closing brace; `g` must still parse as a full item.
        let (module, errors) = parse_recovering(
            "fn f() -> i32 {\n    let x: i32 = 1;\n    return x;\n\nfn g() -> i32 {\n    return 2;\n}\n",
        );
        assert!(!errors.is_empty(), "missing brace should be reported");
        let names: Vec<&str> = module.items.iter().filter_map(fn_name).collect();
        assert!(
            names.contains(&"g"),
            "function g should survive the missing brace in f, got {names:?}",
        );
    }

    #[test]
    fn block_termination_ignores_contextual_keywords() {
        // `flags` and `type` are item keywords but also valid identifiers; a
        // statement using them must not trip block-termination recovery. This
        // well-formed function must parse with zero errors.
        let (_module, errors) = parse_recovering(
            "fn f(mut flags: i32) -> i32 {\n    flags = flags | 1;\n    let type: i32 = flags;\n    return type;\n}\n",
        );
        assert!(
            errors.is_empty(),
            "contextual keywords in statements must not trigger recovery: {errors:?}",
        );
    }

    /// The parse records its reading because nothing downstream can re-derive
    /// it: `type Alias` and `let type` put the same token in the same shape.
    #[test]
    fn contextual_keyword_readings_are_recorded() {
        let source = concat!(
            "type Alias = i32;\n",
            "fn from(v: i32) -> Alias {\n",
            "    let type = v;\n",
            "    return type;\n",
            "}\n",
            "test \"t\" {\n",
            "    let _ = 1;\n",
            "}\n",
        );
        let module = parse(source).expect("parse");
        let read: Vec<(usize, &str)> = module
            .contextual_keywords()
            .iter()
            .map(|span| (span.range().start, &source[span.range()]))
            .collect();
        assert_eq!(
            read,
            vec![
                (source.find("fn from").unwrap() + 3, "from"),
                (source.find("let type").unwrap() + 4, "type"),
                (source.find("return type").unwrap() + 7, "type"),
                (source.find("test \"t\"").unwrap(), "test"),
            ],
            "the `type` of `type Alias` is the only occurrence read as a keyword",
        );
    }

    #[test]
    fn recovery_terminates_on_garbage() {
        // A stream of stray-but-lexable tokens must not hang; it yields >= 1
        // error and at least one Item::Error. (Reaching the assertions proves
        // termination.)
        let (module, errors) = parse_recovering(") ] } ) ] } , , =\n");
        assert!(!errors.is_empty());
        assert!(
            module.items.iter().any(|i| matches!(i, Item::Error(_))),
            "garbage should produce an Item::Error",
        );
    }

    #[test]
    fn recovery_block_internal_error_has_no_item_error() {
        // A broken statement inside an otherwise valid function: the item shape
        // is intact (no Item::Error), but the syntax error is still recorded.
        let (module, errors) =
            parse_recovering("fn f() -> i32 {\n    let x: i32 = ;\n    return 0;\n}\n");
        assert!(
            !errors.is_empty(),
            "block-internal error should be reported"
        );
        assert!(
            module.has_syntax_errors(),
            "module must remember the block-internal syntax error",
        );
        assert!(
            !module.items.iter().any(|i| matches!(i, Item::Error(_))),
            "a recovered statement should not produce an Item::Error",
        );
    }

    #[test]
    fn recovery_block_internal_error_keeps_stmt_error_and_following_stmts() {
        // A statement whose *form* is broken — here a `let` with no pattern,
        // which is not expression-recoverable — becomes a Stmt::Error
        // placeholder; the statements before and after it survive intact.
        let (module, _errors) = parse_recovering(
            "fn f() -> i32 {\n    let a: i32 = 1;\n    let = 5;\n    return a;\n}\n",
        );
        let func = module
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => Some(f),
                _ => None,
            })
            .expect("fn f should survive recovery");
        let stmts = &func.body.as_ref().expect("fn f has a body").stmts;
        assert!(
            stmts.iter().any(|s| matches!(s, Stmt::Error(_))),
            "the broken statement should leave a Stmt::Error placeholder, got {stmts:?}",
        );
        assert!(
            stmts.iter().any(|s| matches!(s, Stmt::Let(_))),
            "the let before the broken statement survives",
        );
        assert!(
            stmts.iter().any(|s| matches!(s, Stmt::Return(_))),
            "the return after the broken statement survives",
        );
    }

    #[test]
    fn recovery_tuple_type_keeps_following_elements() {
        // A broken element inside a tuple type becomes a Type::Error placeholder
        // and the surrounding element types survive. `%` cannot start a type.
        let (module, errors) =
            parse_recovering("fn f(x: [i32, %, bool]) -> i32 {\n    return 0;\n}\n");
        assert!(!errors.is_empty(), "broken type element should be reported");
        let func = module
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => Some(f),
                _ => None,
            })
            .expect("fn f should survive recovery");
        let Type::Tuple(elems) = &func.params[0].ty else {
            panic!("expected a tuple type, got {:?}", func.params[0].ty);
        };
        assert_eq!(elems.len(), 3, "all three type slots survive");
        assert_matches!(elems[1], Type::Error(_), "middle type is a placeholder");
    }

    #[test]
    fn recovery_generic_type_argument_keeps_following_args() {
        // A broken generic type argument becomes a Type::Error placeholder and
        // the surrounding arguments survive, with the closing `>` still
        // consumed. `%` cannot start a type.
        let (module, errors) =
            parse_recovering("fn f(x: Map<i32, %, bool>) -> i32 {\n    return 0;\n}\n");
        assert!(
            !errors.is_empty(),
            "broken type argument should be reported"
        );
        let func = module
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => Some(f),
                _ => None,
            })
            .expect("fn f should survive recovery");
        let Type::Generic(g) = &func.params[0].ty else {
            panic!("expected a generic type, got {:?}", func.params[0].ty);
        };
        assert_eq!(g.name, "Map");
        assert_eq!(g.args.len(), 3, "all three type-argument slots survive");
        assert_matches!(
            g.args[1],
            Type::Error(_),
            "the broken middle type argument is a placeholder",
        );
    }

    #[test]
    fn recovery_tuple_pattern_keeps_following_bindings() {
        // A broken element inside a tuple pattern becomes a Pattern::Error
        // placeholder and the surrounding bindings survive. `%` cannot start a
        // pattern.
        let (module, errors) =
            parse_recovering("fn f() -> i32 {\n    let (a, %, c) = t;\n    return 0;\n}\n");
        assert!(
            !errors.is_empty(),
            "broken pattern element should be reported"
        );
        let func = module
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => Some(f),
                _ => None,
            })
            .expect("fn f should survive recovery");
        let let_stmt = func
            .body
            .as_ref()
            .unwrap()
            .stmts
            .iter()
            .find_map(|s| match s {
                Stmt::Let(l) => Some(l),
                _ => None,
            })
            .expect("the let statement survives");
        let Pattern::Tuple(elems, _) = &let_stmt.pattern else {
            panic!("expected a tuple pattern, got {:?}", let_stmt.pattern);
        };
        assert_eq!(elems.len(), 3, "all three pattern slots survive");
        assert_matches!(
            elems[1],
            Pattern::Error(_),
            "broken middle pattern is a placeholder",
        );
    }

    #[test]
    fn speculative_parse_does_not_leak_errors() {
        // Valid input that exercises checkpoint/restore (struct-literal vs block
        // disambiguation in an `if` condition) must parse with zero errors.
        let (_module, errors) = parse_recovering(
            "fn f(p: Point) -> i32 {\n    if p.x > 0 {\n        return 1;\n    }\n    return 0;\n}\n",
        );
        assert!(
            errors.is_empty(),
            "speculative backtracking must not leak errors: {errors:?}",
        );
    }

    #[test]
    fn recovery_resyncs_to_every_item_keyword() {
        // Guards `at_item_start` against drifting from `parse_item`: a leading
        // garbage token forces recovery, and each item kind that follows must
        // still parse (i.e. its start token is in the recovery sync set). If a
        // new item keyword is added to `parse_item` without updating
        // `at_item_start`, recovery would swallow it and this test fails.
        let item_sources = [
            "use { x } from \"core:cli\";",
            "fn a() {}",
            "interface I { fn m(); }",
            "struct S { x: i32 }",
            "enum E { A, B }",
            "variant V { A(i32), B }",
            "flags F { A, B }",
            "type T = i32;",
            "impl S {}",
            "trait Tr {}",
            "resource R {}",
            "world W {}",
            "global G: i32 = 0;",
            "test \"t\" {}",
            "pub fn b() {}",
        ];
        for src in item_sources {
            let full = format!("] {src}\n");
            let (module, errors) = parse_recovering(&full);
            assert!(!errors.is_empty(), "leading `]` should error: {src}");
            let recovered = module.items.iter().any(|i| !matches!(i, Item::Error(_)));
            assert!(
                recovered,
                "recovery must re-sync to and parse the item: {src}",
            );
        }
    }

    #[test]
    fn has_todo_survives_a_failing_later_inner_attribute() {
        // `#![TODO]` parses fine but the next inner attribute is malformed. The
        // valid `#![TODO]` must not be discarded by recovery, so has_todo() and
        // the module's inner attributes still see it.
        let r = lex("#![TODO]\n#![wasm_module(\n");
        assert!(
            r.errors.is_empty(),
            "lexer error in test input: {:?}",
            r.errors
        );
        let mut parser = Parser::from_lex_no_trivia(r);
        let module = parser.parse();
        assert!(
            !parser.take_errors().is_empty(),
            "malformed attr is an error"
        );
        assert!(parser.has_todo(), "has_todo() must still see #![TODO]");
        assert!(
            module.has_todo(),
            "module must retain #![TODO] despite the later failure",
        );
    }

    /// Navigate to the statements of `fn f`'s body.
    fn fn_f_stmts(module: &Module) -> &[Stmt] {
        module
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => f.body.as_ref(),
                _ => None,
            })
            .expect("fn f should survive recovery")
            .stmts
            .as_slice()
    }

    #[test]
    fn recovery_operand_before_if_body_does_not_swallow_block() {
        // `let y = if a + { 1 } else { 2 };` — the right operand of `+` is
        // missing right before the `if` body. Operand recovery must stop at the
        // body-introducing `{` (not skip into the block), so the `if` keeps both
        // branch blocks and, crucially, the following `return y;` survives.
        // Without the body-brace stop the recovery swallowed the block and
        // collapsed the rest of the function body.
        let (module, errors) = parse_recovering(
            "fn f() -> i32 {\n    let y = if a + { 1 } else { 2 };\n    return y;\n}\n",
        );
        assert!(!errors.is_empty(), "missing operand should be reported");
        let stmts = fn_f_stmts(&module);
        assert!(
            stmts.iter().any(|s| matches!(s, Stmt::Return(_))),
            "`return y;` must survive recovery, got {stmts:?}",
        );
    }

    #[test]
    fn recovery_placeholder_spans_are_not_inverted() {
        // A recovery that consumes no tokens (the parse failed on the boundary
        // token itself, e.g. `let x = ;`) must still produce a forward span,
        // never the inverted `end < start` that `tokens[before]..tokens[before-1]`
        // would yield.
        fn assert_forward(span: Span) {
            assert!(
                (span.end_line, span.end_column) >= (span.line, span.column),
                "inverted span: {span:?}",
            );
        }

        // Expr::Error from an empty let initializer (operand at the boundary).
        let (m, _) = parse_recovering("fn f() -> i32 {\n    let x = ;\n    return 0;\n}\n");
        let Some(Stmt::Let(l)) = fn_f_stmts(&m).iter().find(|s| matches!(s, Stmt::Let(_))) else {
            panic!("let survives");
        };
        let Some(Expr::Error(e)) = &l.value else {
            panic!("initializer is Expr::Error, got {:?}", l.value);
        };
        assert_forward(e.span);

        // Expr::Error from an empty call argument between two commas.
        let (m, _) = parse_recovering("fn f() -> i32 {\n    return g(1, , 3);\n}\n");
        let Expr::Error(e) = &single_return_call(&m).args[1] else {
            panic!("middle arg is Expr::Error");
        };
        assert_forward(e.span);

        // Type::Error from an empty generic type argument between two commas.
        let (m, _) = parse_recovering("fn f(x: Map<i32, , bool>) -> i32 {\n    return 0;\n}\n");
        let func = m
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => Some(f),
                _ => None,
            })
            .unwrap();
        let Type::Generic(g) = &func.params[0].ty else {
            panic!("param type is generic");
        };
        let Type::Error(span) = g.args[1] else {
            panic!("middle type arg is Type::Error, got {:?}", g.args[1]);
        };
        assert_forward(span);
    }

    #[test]
    fn recovery_let_initializer_keeps_binding() {
        // `let x = ;` — the missing initializer becomes an Expr::Error, but the
        // `let` survives as a proper binding (so LSP still sees `x`), and the
        // following statement parses.
        let (module, errors) =
            parse_recovering("fn f() -> i32 {\n    let x = ;\n    return 0;\n}\n");
        assert!(!errors.is_empty(), "missing initializer should be reported");
        let stmts = fn_f_stmts(&module);
        let let_stmt = stmts
            .iter()
            .find_map(|s| match s {
                Stmt::Let(l) => Some(l),
                _ => None,
            })
            .expect("the let binding survives");
        assert_matches!(
            &let_stmt.pattern, Pattern::Ident { name, .. } if name == "x",
            "the binding name is preserved",
        );
        assert_matches!(
            let_stmt.value,
            Some(Expr::Error(_)),
            "the missing initializer is an Expr::Error placeholder",
        );
        assert!(
            stmts.iter().any(|s| matches!(s, Stmt::Return(_))),
            "the following return survives",
        );
    }

    #[test]
    fn recovery_let_initializer_with_partial_expr_keeps_binding() {
        // `let x = a + ;` — a binary expression with a missing right operand.
        // Operand-position recovery keeps the partial structure `a + <error>`
        // (the right operand is an Expr::Error) and the binding survives.
        let (module, errors) =
            parse_recovering("fn f() -> i32 {\n    let x = a + ;\n    return 0;\n}\n");
        assert!(!errors.is_empty(), "missing operand should be reported");
        let stmts = fn_f_stmts(&module);
        let let_stmt = stmts
            .iter()
            .find_map(|s| match s {
                Stmt::Let(l) => Some(l),
                _ => None,
            })
            .expect("the let binding survives");
        let Some(Expr::Binary(bin)) = &let_stmt.value else {
            panic!("expected a binary expression, got {:?}", let_stmt.value);
        };
        assert_matches!(
            bin.right,
            Expr::Error(_),
            "the missing right operand is an Expr::Error placeholder",
        );
    }

    #[test]
    fn recovery_return_value_keeps_statement() {
        // `return a + ;` — the return survives, keeping the partial `a + <error>`.
        // `resume` is the same statement and recovers the same way.
        for keyword in [ReturnKeyword::Return, ReturnKeyword::Resume] {
            let source = format!("fn f() -> i32 {{\n    {} a + ;\n}}\n", keyword.as_str());
            let (module, errors) = parse_recovering(&source);
            assert!(!errors.is_empty());
            let stmts = fn_f_stmts(&module);
            let ret = stmts
                .iter()
                .find_map(|s| match s {
                    Stmt::Return(r) => Some(r),
                    _ => None,
                })
                .expect("the return statement survives");
            assert_eq!(ret.keyword, keyword);
            let Some(Expr::Binary(bin)) = &ret.value else {
                panic!("expected a binary expression, got {:?}", ret.value);
            };
            assert_matches!(bin.right, Expr::Error(_));
        }
    }

    #[test]
    fn recovery_operand_skips_garbage_run_in_partial_expr() {
        // `a + % b;` — the right operand of `+` cannot start at `%` (modulo is
        // binary-only, never a prefix). Recovery skips the garbage run `% b` to
        // the statement boundary and substitutes an Expr::Error, so the
        // statement and the following one survive.
        let (module, errors) =
            parse_recovering("fn f() -> i32 {\n    a + % b;\n    return 0;\n}\n");
        assert!(!errors.is_empty());
        let stmts = fn_f_stmts(&module);
        assert!(
            stmts.iter().any(|s| matches!(
                s,
                Stmt::Expr(e) if matches!(&e.expr, Expr::Binary(b) if matches!(b.right, Expr::Error(_)))
            )),
            "the broken statement keeps `a + <error>`, got {stmts:?}",
        );
        assert!(
            stmts.iter().any(|s| matches!(s, Stmt::Return(_))),
            "the following return survives",
        );
    }

    #[test]
    fn recovery_expr_statement_keeps_following_statements() {
        // `a + ;` as an expression statement becomes a Stmt::Expr wrapping a
        // binary expression whose right operand is an Expr::Error; the following
        // statement still parses.
        let (module, errors) = parse_recovering("fn f() -> i32 {\n    a + ;\n    return 0;\n}\n");
        assert!(!errors.is_empty());
        let stmts = fn_f_stmts(&module);
        assert!(
            stmts.iter().any(|s| matches!(
                s,
                Stmt::Expr(e) if matches!(&e.expr, Expr::Binary(b) if matches!(b.right, Expr::Error(_)))
            )),
            "the broken expression statement survives as Stmt::Expr(Binary{{.., Error}})",
        );
        assert!(
            stmts.iter().any(|s| matches!(s, Stmt::Return(_))),
            "the following return survives",
        );
    }

    /// Navigate to the single `return <call>;` in `fn f`'s body.
    fn single_return_call(module: &Module) -> &CallExpr {
        let func = module
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => Some(f),
                _ => None,
            })
            .expect("fn f should survive recovery");
        let body = func.body.as_ref().expect("fn f has a body");
        let ret = body
            .stmts
            .iter()
            .find_map(|s| match s {
                Stmt::Return(r) => r.value.as_ref(),
                _ => None,
            })
            .expect("return statement survives");
        match ret {
            Expr::Call(c) => c,
            other => panic!("expected a call, got {other:?}"),
        }
    }

    #[test]
    fn recovery_call_arg_keeps_following_arguments() {
        // A broken middle argument becomes an Expr::Error; the call keeps all
        // three argument slots and the enclosing statement is not dropped.
        let (module, errors) = parse_recovering("fn f() -> i32 {\n    return g(1, %, 3);\n}\n");
        assert!(!errors.is_empty(), "broken argument should be reported");
        let call = single_return_call(&module);
        assert_eq!(call.args.len(), 3, "all three argument slots survive");
        assert_matches!(
            call.args[0],
            Expr::Literal(_),
            "first argument is unaffected",
        );
        assert_matches!(
            call.args[1],
            Expr::Error(_),
            "broken middle argument is an Expr::Error placeholder",
        );
        assert_matches!(
            call.args[2],
            Expr::Literal(_),
            "argument after the broken one still parses",
        );
        assert!(module.has_syntax_errors());
    }

    #[test]
    fn recovery_call_arg_skips_garbage_run() {
        // A multi-token garbage element is skipped to the next comma, leaving a
        // single Expr::Error placeholder, and the following argument survives.
        // `%` lexes cleanly but cannot start an expression.
        let (module, errors) = parse_recovering("fn f() -> i32 {\n    return g(% % %, 7);\n}\n");
        assert!(!errors.is_empty(), "garbage argument should be reported");
        let call = single_return_call(&module);
        assert_eq!(call.args.len(), 2, "two argument slots survive");
        assert_matches!(call.args[0], Expr::Error(_));
        assert_matches!(call.args[1], Expr::Literal(_));
    }

    #[test]
    fn recovery_array_element_keeps_following_elements() {
        // A broken element inside an array/tuple literal becomes a placeholder
        // and the surrounding elements survive.
        let (module, errors) = parse_recovering("fn f() -> i32 {\n    return [1, %, 3];\n}\n");
        assert!(!errors.is_empty(), "broken element should be reported");
        let func = module
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "f" => Some(f),
                _ => None,
            })
            .expect("fn f should survive recovery");
        let ret = func
            .body
            .as_ref()
            .unwrap()
            .stmts
            .iter()
            .find_map(|s| match s {
                Stmt::Return(r) => r.value.as_ref(),
                _ => None,
            });
        let Some(Expr::TupleLiteral(t)) = ret else {
            panic!("expected a tuple/array literal, got {ret:?}");
        };
        assert_eq!(t.elements.len(), 3, "all three element slots survive");
        assert_matches!(t.elements[1], Expr::Error(_));
    }

    fn first_let_stmt(module: &Module) -> &LetStmt {
        let Item::Function(func) = &module.items[0] else {
            panic!("expected function");
        };
        let Stmt::Let(let_stmt) = &func.body.as_ref().unwrap().stmts[0] else {
            panic!("expected let stmt");
        };
        let_stmt
    }

    #[test]
    fn let_else_parses_else_block() {
        let source = "fn f() { let Some(x) = opt else { return; }; }";
        let module = parse(source).unwrap();
        let let_stmt = first_let_stmt(&module);
        assert_matches!(let_stmt.pattern, Pattern::Variant { .. });
        let else_block = let_stmt
            .else_block
            .as_ref()
            .expect("let ... else should carry an else block");
        assert_matches!(else_block.stmts[0], Stmt::Return(_));
    }

    #[test]
    fn let_else_requires_initializer() {
        let source = "fn f() { let x: i32 else { return; }; }";
        let result = parse(source);
        assert!(
            result.is_err(),
            "let ... else without an initializer must fail to parse"
        );
    }

    #[test]
    fn plain_let_has_no_else_block() {
        let source = "fn f() { let x = 1; }";
        let module = parse(source).unwrap();
        assert!(first_let_stmt(&module).else_block.is_none());
    }

    fn parse_trait(source: &str) -> TraitDecl {
        let module = parse(source).unwrap();
        let Item::Trait(decl) = &module.items[0] else {
            panic!("expected a trait declaration");
        };
        decl.clone()
    }

    #[test]
    fn trait_supertrait_clause_parses() {
        let decl = parse_trait("trait Ord: Eq { fn cmp(&self) -> i32; }");
        let names: Vec<&str> = decl.supertraits.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Eq"]);
    }

    #[test]
    fn trait_supertrait_clause_takes_a_bound_list() {
        let decl = parse_trait("trait Circle: Shape + Display<Item = i32> {}");
        let names: Vec<&str> = decl.supertraits.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Shape", "Display"]);
        let assoc = &decl.supertraits[1].assoc_types;
        assert_eq!(assoc.len(), 1);
        assert_eq!(assoc[0].name, "Item");
    }

    #[test]
    fn trait_supertrait_clause_follows_generic_params() {
        let decl = parse_trait("trait Sink<T>: Collect<Item = T> {}");
        assert_eq!(written_params(&decl.type_params).count(), 1);
        let names: Vec<&str> = decl.supertraits.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Collect"]);
    }

    #[test]
    fn trait_without_supertraits_has_an_empty_clause() {
        assert!(
            parse_trait("trait Shape { fn area(&self) -> i32; }")
                .supertraits
                .is_empty()
        );
    }

    #[test]
    fn trait_supertrait_clause_rejects_a_fn_bound() {
        let err = parse("trait Apply: fn(i32) -> i32 {}")
            .expect_err("a callable signature is not a trait a type can implement");
        assert!(
            err.message.contains("supertrait"),
            "unexpected message: {}",
            err.message
        );
    }

    fn parse_interface(source: &str) -> InterfaceDecl {
        let module = parse(source).unwrap();
        let Item::Interface(decl) = &module.items[0] else {
            panic!("expected an interface declaration");
        };
        decl.clone()
    }

    #[test]
    fn interface_method_parses_without_a_body() {
        let decl = parse_interface("interface Log { fn emit(message: String); }");
        assert_eq!(decl.methods.len(), 1);
        assert_eq!(decl.methods[0].name, "emit");
        assert!(decl.methods[0].body.is_none());
    }

    #[test]
    fn interface_method_parses_with_a_default_body() {
        let decl = parse_interface(
            "interface Log {
                fn enabled(level: i32) -> bool;
                fn emit(message: String) { log_stderr(message); }
            }",
        );
        assert_eq!(decl.methods.len(), 2);
        assert!(decl.methods[0].body.is_none());
        assert_eq!(decl.methods[1].name, "emit");
        assert!(
            decl.methods[1].body.is_some(),
            "a default body makes the operation optional for a handler"
        );
    }

    #[test]
    fn interface_method_parses_the_whole_trait_member_grammar() {
        // The grammar is the trait grammar, so a `with` clause and type
        // parameters parse here rather than erroring out of the parser. Both
        // are then rejected by the elaborator with a diagnostic that says why
        // (`reject_unsupported_operation_clauses`) — the parser's job is to
        // read the member, not to decide what dispatch can honour.
        let decl = parse_interface("interface Run { fn go<T>(v: T) -> T with Stdout; }");
        let method = &decl.methods[0];
        assert_eq!(method.type_params.len(), 1);
        assert_eq!(effect_names(&method.effects), ["Stdout"]);
    }
}
