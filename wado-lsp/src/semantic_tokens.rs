use indexmap::{IndexMap, IndexSet};
use wado_compiler::ast::{self, AstId, AstVisitor, Expr, Item, Type};
use wado_compiler::lexer::{lex, lex_interpolation};
use wado_compiler::module_source::ModuleSource;
use wado_compiler::semantics::Semantics;
use wado_compiler::symbol::{Symbol, SymbolKind};
use wado_compiler::syntax::KeywordCategory;
use wado_compiler::token::{Position, Span, TemplateTokenPart, Token, TokenKind};

use crate::text::{LineIndex, PositionEncoding};

/// LSP semantic token type indices — positions into [`TOKEN_TYPES`], the
/// legend the server advertises at `initialize`. The correspondence is
/// asserted by `legend_matches_token_type_indices`.
///
/// Indices `0..=13` are append-only history: keep them stable so the legend
/// stays comparable across versions. New kinds (`14..`) map Wado-specific
/// declarations onto standard LSP scopes that ship in common themes.
pub mod token_type {
    pub const NAMESPACE: u32 = 0;
    pub const TYPE: u32 = 1;
    pub const TYPE_PARAMETER: u32 = 2;
    pub const PARAMETER: u32 = 3;
    pub const VARIABLE: u32 = 4;
    pub const PROPERTY: u32 = 5;
    pub const ENUM_MEMBER: u32 = 6;
    pub const FUNCTION: u32 = 7;
    pub const METHOD: u32 = 8;
    pub const KEYWORD: u32 = 9;
    pub const COMMENT: u32 = 10;
    pub const STRING: u32 = 11;
    pub const NUMBER: u32 = 12;
    pub const OPERATOR: u32 = 13;
    pub const STRUCT: u32 = 14;
    pub const ENUM: u32 = 15;
    pub const INTERFACE: u32 = 16;
    pub const CLASS: u32 = 17;
}

/// Token type legend for LSP capability declaration.
pub const TOKEN_TYPES: &[&str] = &[
    "namespace",
    "type",
    "typeParameter",
    "parameter",
    "variable",
    "property",
    "enumMember",
    "function",
    "method",
    "keyword",
    "comment",
    "string",
    "number",
    "operator",
    "struct",
    "enum",
    "interface",
    "class",
];

/// LSP semantic token modifier bits — bit `n` is [`TOKEN_MODIFIERS`]`[n]`.
/// Asserted by `legend_matches_token_modifier_bits`.
pub mod token_modifier {
    pub const DECLARATION: u32 = 1 << 0;
    pub const DEFINITION: u32 = 1 << 1;
    pub const READONLY: u32 = 1 << 2;
    pub const DEFAULT_LIBRARY: u32 = 1 << 3;
}

/// Token modifier legend for LSP capability declaration.
pub const TOKEN_MODIFIERS: &[&str] = &["declaration", "definition", "readonly", "defaultLibrary"];

/// A language constant: `true` / `false` / `null` / `self`, the words
/// `wado_compiler::syntax` files under [`KeywordCategory::Constant`].
///
/// LSP has no `constant` token type. `variable` + `readonly` +
/// `defaultLibrary` is its standard spelling for one, and is what editors map
/// onto a constant scope — matching the `constant.language.wado` the
/// `TextMate` grammar gives the same words.
const CONSTANT: (u32, u32) = (
    token_type::VARIABLE,
    token_modifier::READONLY | token_modifier::DEFAULT_LIBRARY,
);

/// A keyword, real or contextual.
const KEYWORD: (u32, u32) = (token_type::KEYWORD, 0);

/// A classified token keyed by byte span — the classification before LSP's
/// wire constraints narrow it. See [`classify_all`].
#[derive(Debug, Clone, Copy)]
pub struct ClassifiedToken {
    pub span: Span,
    pub token_type: u32,
    pub modifiers: u32,
}

/// A semantic token with absolute position (before delta encoding).
#[derive(Debug, Clone)]
pub struct SemanticToken {
    pub line: u32,
    pub start_char: u32,
    pub length: u32,
    pub token_type: u32,
    pub modifiers: u32,
}

/// Compute semantic tokens for a Wado source string.
///
/// When `sem` is `Some`, identifiers are classified by their resolved symbol
/// kind (variable / parameter / function / type / …) — accurate even where the
/// lexer-and-AST heuristics would misclassify (e.g. a bare function reference
/// with no trailing `(`). Tokens that do not resolve to a symbol, and every
/// token when `sem` is `None` (loader failed, so no semantics), fall back to
/// the heuristic classifier so highlighting degrades gracefully rather than
/// disappearing.
///
/// The returned tokens carry `start_char` as a 0-based **codepoint** column
/// (matching `Span::column - 1` from the lexer) and `length` as a codepoint
/// count. [`delta_encode`] later converts both into the negotiated LSP
/// position encoding.
///
/// Multi-line tokens are dropped: LSP semantic tokens MUST NOT span lines, so
/// a block comment or a multi-line string is left to the editor's syntactic
/// highlighter rather than half-encoded. That is a wire constraint, not a
/// classification verdict — [`classify_all`] keeps them.
pub fn compute(source: &str, sem: Option<&Semantics>) -> Vec<SemanticToken> {
    classify_all(source, sem)
        .into_iter()
        .filter(|token| token.span.line == token.span.end_line)
        .map(|token| SemanticToken {
            line: token.span.line.saturating_sub(1),
            start_char: token.span.column.saturating_sub(1),
            length: source
                .get(token.span.range())
                .map(|text| text.chars().count() as u32)
                .unwrap_or(0),
            token_type: token.token_type,
            modifiers: token.modifiers,
        })
        .collect()
}

/// Classify every token in `source`, keyed by byte span and in source order.
///
/// The classification [`compute`] narrows to what the LSP wire accepts. Use
/// this where the whole verdict matters — comparing the compiler's own
/// highlighting against another implementation's, where a dropped multi-line
/// token reads as a disagreement.
pub fn classify_all(source: &str, sem: Option<&Semantics>) -> Vec<ClassifiedToken> {
    // Resilient: malformed input yields recovery tokens, which classify as plain.
    let lex_result = lex(source);
    let tokens = lex_result.tokens;
    let comments = lex_result.comments;

    // Reuse the snapshot's parse when there is one, so the common path does not
    // lex and parse the entry source twice.
    let snapshot_ast = sem.and_then(|s| s.modules.get(&s.entry_module_source));
    let owned_parse = snapshot_ast.is_none().then(|| wado_compiler::parse(source));
    let ast = snapshot_ast
        .or_else(|| owned_parse.as_ref().map(|p| &p.ast))
        .expect("snapshot AST or freshly parsed AST is present");
    let ast_spans = collect_ast_spans(ast);

    // One linear pass, so per-token classification is a lookup rather than a
    // positional AST search.
    let sem_classes = sem.map(|s| build_semantic_classes(s, &ast_spans));

    let mut result = Vec::new();
    for i in 0..tokens.len() {
        classify_into(&tokens, i, &ast_spans, sem_classes.as_ref(), &mut result);
    }
    for comment in &comments {
        result.push(ClassifiedToken {
            span: comment.span,
            token_type: token_type::COMMENT,
            modifiers: 0,
        });
    }
    // A `__DATA__` tail is not Wado, so no token carries it. Muting it says so.
    // In an editor the run spans lines and `compute` drops it, leaving the
    // `TextMate` grammar's embedded-JSON highlighting in place.
    if let Some(span) = lex_result.data_section_span {
        result.push(ClassifiedToken {
            span,
            token_type: token_type::COMMENT,
            modifiers: 0,
        });
    }

    result.sort_by_key(|token| token.span.start);
    result
}

/// Classify one token into `out`. A template literal expands into several;
/// everything else contributes at most one.
fn classify_into(
    tokens: &[Token],
    index: usize,
    ast_spans: &AstSpans,
    sem_classes: Option<&IndexMap<u32, (u32, u32)>>,
    out: &mut Vec<ClassifiedToken>,
) {
    let token = &tokens[index];
    if let TokenKind::TemplateStringLit { parts, .. } = &token.kind {
        expand_template(token, parts, ast_spans, sem_classes, out);
        return;
    }
    if let Some((token_type, modifiers)) = classify_token(tokens, index, ast_spans, sem_classes) {
        out.push(ClassifiedToken {
            span: token.span,
            token_type,
            modifiers,
        });
    }
}

/// Split a template literal, which reaches the classifier as a single token —
/// so without this `${count + 1}` is string, left to the editor's syntactic
/// highlighter.
///
/// Everything outside an interpolation is string, a `:spec` tail mutes as a
/// comment, and the expression classifies like any other code:
/// [`wado_compiler::lexer::lex_interpolation`] is the call the parser makes to
/// build the AST, so the spans already sit on the file and the symbol map,
/// keyed by byte start, resolves them for free.
fn expand_template(
    token: &Token,
    parts: &[TemplateTokenPart],
    ast_spans: &AstSpans,
    sem_classes: Option<&IndexMap<u32, (u32, u32)>>,
    out: &mut Vec<ClassifiedToken>,
) {
    let (mut cursor, end) = token.span.bounds();
    for part in parts {
        let (Some((expr_start, expr_end)), TemplateTokenPart::Interpolation { expr, origin, .. }) =
            (part.expr_bounds(), part)
        else {
            continue;
        };
        push_run(out, cursor, expr_start, token_type::STRING);
        let inner = lex_interpolation(expr, *origin, token.span.space);
        for i in 0..inner.tokens.len() {
            // A template nested in this one expands the same way.
            classify_into(&inner.tokens, i, ast_spans, sem_classes, out);
        }
        // `${ /* why */ x }` — the lexer keeps comments out of the token
        // stream, so without this the comment falls through every span.
        for comment in &inner.comments {
            out.push(ClassifiedToken {
                span: comment.span,
                token_type: token_type::COMMENT,
                modifiers: 0,
            });
        }
        cursor = expr_end;
        // Left to the token stream the `>` in `${x:>8}` would colour as an
        // operator, which is what the `TextMate` grammar — regex-only, so it
        // cannot parse a specifier — still does.
        if let Some((spec_start, spec_end)) = part.format_bounds() {
            push_run(out, spec_start, spec_end, token_type::COMMENT);
            cursor = spec_end;
        }
    }
    push_run(out, cursor, end, token_type::STRING);
}

/// Emit a run of one class, unless it is empty — an interpolation can sit
/// flush against the one before it (`${a}${b}`), and against the backtick.
fn push_run(out: &mut Vec<ClassifiedToken>, from: Position, to: Position, class: u32) {
    if from.offset >= to.offset {
        return;
    }
    out.push(ClassifiedToken {
        span: from.span_to(to),
        token_type: class,
        modifiers: 0,
    });
}

/// Delta-encode semantic tokens for LSP response.
///
/// The tokens emitted by [`compute`] carry 0-based codepoint positions
/// and codepoint lengths — matching the compiler's `Span` semantics.
/// The LSP wire format expects positions and lengths in the negotiated
/// encoding's code units; re-encoding happens here.
pub fn delta_encode(
    tokens: &[SemanticToken],
    source: &str,
    encoding: PositionEncoding,
) -> Vec<u32> {
    let lines = LineIndex::new(source);

    let mut data = Vec::with_capacity(tokens.len() * 5);
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;

    for token in tokens {
        let start_char = lines.to_character(token.line, token.start_char, encoding);
        let end_char = lines.to_character(token.line, token.start_char + token.length, encoding);
        let length_in_encoding = end_char.saturating_sub(start_char);

        let delta_line = token.line - prev_line;
        let delta_start = if delta_line == 0 {
            start_char - prev_start
        } else {
            start_char
        };

        data.push(delta_line);
        data.push(delta_start);
        data.push(length_in_encoding);
        data.push(token.token_type);
        data.push(token.modifiers);

        prev_line = token.line;
        prev_start = start_char;
    }
    data
}

// --- AST-based span collection ---

/// Per-identifier classification the lexer alone cannot produce, collected in
/// one [`AstVisitor`] pass over the entry module.
#[derive(Default)]
struct AstSpans {
    /// byte start -> token type for identifiers the AST classifies: type
    /// names, type parameters, and the contextual keywords.
    map: IndexMap<u32, u32>,
    /// `AstId` of every function / closure parameter binding. A resolved
    /// `Variable` symbol whose definition id is in this set is a parameter
    /// (the symbol table records no parameter/local distinction, so it is
    /// recovered structurally here). Declaration and use sites share the
    /// binding's definition id, so one set covers both.
    param_ids: IndexSet<AstId>,
    /// byte start of every field name. A field name outranks symbol resolution
    /// rather than being refined by it: the shorthand `{ state }` resolves to
    /// the binding it reads, which would colour it `variable` wherever a
    /// snapshot exists.
    field_names: IndexSet<u32>,
    /// byte start of every token the parse read against its lexical class: an
    /// identifier read as a keyword (`test "…" { }`), or a keyword read as a
    /// name (`let type = 1`, `E::self`). Every other token is what it lexes as.
    contextual: IndexSet<u32>,
}

impl AstSpans {
    fn insert(&mut self, start: u32, token_type: u32) {
        self.map.insert(start, token_type);
    }

    fn get(&self, start: u32) -> Option<u32> {
        self.map.get(&start).copied()
    }

    fn mark_param(&mut self, id: AstId) {
        self.param_ids.insert(id);
    }

    fn is_param(&self, id: AstId) -> bool {
        self.param_ids.contains(&id)
    }

    fn mark_field_name(&mut self, start: u32) {
        self.field_names.insert(start);
    }

    fn is_field_name(&self, start: u32) -> bool {
        self.field_names.contains(&start)
    }

    fn is_contextual(&self, start: u32) -> bool {
        self.contextual.contains(&start)
    }
}

/// Collect the AST-derived classifications for `module`.
///
/// Traversal is [`AstVisitor`]'s, so a node a later AST change adds is reached
/// by construction rather than silently skipped.
fn collect_ast_spans(module: &ast::Module) -> AstSpans {
    let mut collector = SpanCollector::default();
    // Only the parse tells a contextual keyword's two readings apart:
    // `let type = 1` and `type Alias = i32;` spell that token the same.
    collector.spans.contextual = module
        .contextual_keywords()
        .iter()
        .map(|span| span.start)
        .collect();
    for item in &module.items {
        collector.visit_item(item);
    }
    collector.spans
}

#[derive(Default)]
struct SpanCollector {
    spans: AstSpans,
}

impl SpanCollector {
    /// Every key of an attribute object and of the objects nested in it, under
    /// an array element as much as under another key.
    fn mark_attr_keys(&mut self, object: &ast::AttrObject) {
        for entry in object.values() {
            self.mark_field_name(entry.key_span);
            self.mark_attr_value(&entry.value);
        }
    }

    fn mark_attr_value(&mut self, value: &ast::AttrValue) {
        match value {
            ast::AttrValue::Object(nested) => self.mark_attr_keys(nested),
            ast::AttrValue::Array(items) => {
                for item in items {
                    self.mark_attr_value(&item.value);
                }
            }
            ast::AttrValue::String(_)
            | ast::AttrValue::Int(_)
            | ast::AttrValue::Float(_)
            | ast::AttrValue::Bool(_) => {}
        }
    }

    fn mark_field_name(&mut self, span: Span) {
        self.spans.mark_field_name(span.start);
    }
}

impl AstVisitor<'_> for SpanCollector {
    fn visit_item(&mut self, item: &Item) {
        // Attribute keys are not expressions, so no other walk reaches them.
        if let Item::Use(decl) = item
            && let Some(attributes) = &decl.attributes
        {
            self.mark_attr_keys(&attributes.entries);
        }
        if let Item::Struct(def) = item {
            for field in &def.fields {
                self.mark_field_name(field.name_span);
            }
        }
        ast::walk_item(self, item);
    }

    fn visit_function(&mut self, func: &ast::Function) {
        for param in &func.params {
            self.spans.mark_param(param.id);
        }
        ast::walk_function(self, func);
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Closure(c) => {
                for param in &c.params {
                    self.spans.mark_param(param.id);
                }
            }
            Expr::StructLiteral(literal) => {
                for field in &literal.fields {
                    self.mark_field_name(field.name_span);
                }
            }
            Expr::FieldAccess(access) => self.mark_field_name(access.field_span),
            _ => {}
        }
        ast::walk_expr(self, expr);
    }

    fn visit_pattern(&mut self, pat: &ast::Pattern) {
        // A field's span starts at its name, in `x: inner` as much as `x`.
        if let ast::Pattern::Struct { fields, .. } = pat {
            for field in fields {
                self.mark_field_name(field.span);
            }
        }
        ast::walk_pattern(self, pat);
    }

    fn visit_generic_params(&mut self, params: &[ast::GenericParam]) {
        for param in params {
            // `name_span`, not `span`: a pack parameter's `span` starts at its
            // `..`, and classification keys on the identifier's own offset.
            self.spans
                .insert(param.name_span.start, token_type::TYPE_PARAMETER);
        }
        ast::walk_generic_params(self, params);
    }

    fn visit_trait_bounds(&mut self, bounds: &[ast::TraitBound]) {
        for bound in bounds {
            // Both segments of `ns::Trait`, as for a namespaced type.
            self.spans.insert(bound.span.start, token_type::TYPE);
            self.spans.insert(bound.name_span.start, token_type::TYPE);
            // `Output` in `Builder<Output = T>` and `Builder<Output: Eq>`
            // names an associated type.
            let pinned = bound.assoc_types.iter().map(|assoc| assoc.span);
            for span in pinned.chain(bound.assoc_bounds.iter().map(|assoc| assoc.span)) {
                self.spans.insert(span.start, token_type::TYPE);
            }
        }
        ast::walk_trait_bounds(self, bounds);
    }

    fn visit_type(&mut self, ty: &Type) {
        match ty {
            Type::Named(t) => self.spans.insert(t.span.start, token_type::TYPE),
            Type::Generic(t) => self.spans.insert(t.span.start, token_type::TYPE),
            // Both segments sit in a type position. The head is not knowably a
            // namespace (`ns::Value` and `Self::Item` parse to the same node),
            // so the symbol map refines it where it resolves one, and `type`
            // beats the `enumMember` the `::` heuristic would otherwise land on.
            Type::NamespacedGeneric(t) => {
                self.spans.insert(t.span.start, token_type::TYPE);
                self.spans.insert(t.name_span.start, token_type::TYPE);
            }
            Type::TypePackSpread(spread) => self.spans.insert(spread.span.start, token_type::TYPE),
            Type::Function(_)
            | Type::Tuple(_)
            | Type::Reference(_)
            | Type::MutReference(_)
            | Type::Infer(_)
            | Type::Error(_) => {}
        }
        ast::walk_type(self, ty);
    }

    /// An effect reads as its declaration does: `effect E` is a type.
    fn visit_effect_name(&mut self, effect: &ast::EffectName) {
        self.spans.insert(effect.span.start, token_type::TYPE);
    }
}

// --- Lexer token classification ---

/// The class of one token, or `None` where nothing should be coloured.
///
/// A contextual keyword takes the reading the parse gave it, which only the
/// parse can answer: `type Alias = i32;` and `let type = 1;` spell the same
/// token in the same position, and no AST node records the reading.
/// `Module::contextual_keywords` holds every token read against its lexical
/// class, and it is checked before the keyword category.
///
/// `self` and `Self` lex as identifiers and are keywords everywhere but a
/// member's name (`self.self`, `E::Self`), which the parse marks contextual.
/// Otherwise `self` would resolve to its parameter binding and colour as a
/// parameter.
fn classify_token(
    tokens: &[Token],
    index: usize,
    ast_spans: &AstSpans,
    sem_classes: Option<&IndexMap<u32, (u32, u32)>>,
) -> Option<(u32, u32)> {
    let token = &tokens[index];
    if token.kind == TokenKind::Eof || token.span.start == token.span.end {
        return None;
    }

    let class = match token.kind.keyword_category() {
        // A keyword token the parse read as a name (`let type = 1`). It lexes
        // as a keyword, so nothing else would reach the identifier path.
        Some(_) if ast_spans.is_contextual(token.span.start) => {
            classify_name(tokens, index, ast_spans, sem_classes)
        }

        // Keywords, coloured by their editorial category rather than by being
        // keyword *tokens*: `true` / `false` / `null` are constants and
        // `matches` is an operator.
        Some(category) => classify_keyword(category),

        None => match &token.kind {
            // Keywords wherever they are not a member's name, which colours as
            // the member.
            TokenKind::Ident(name) if name == "self" || name == "Self" => {
                if ast_spans.is_contextual(token.span.start) {
                    classify_name(tokens, index, ast_spans, sem_classes)
                } else if name == "self" {
                    CONSTANT
                } else {
                    KEYWORD
                }
            }

            // The mirror case: `test`, `do`, `resume`, `yield`, `task`, `trap`
            // and `forward` lex as identifiers and are read as keywords here.
            TokenKind::Ident(_) if ast_spans.is_contextual(token.span.start) => KEYWORD,

            TokenKind::Ident(_) => classify_name(tokens, index, ast_spans, sem_classes),

            // Literals
            TokenKind::NumberLit(_) => (token_type::NUMBER, 0),
            TokenKind::StringLit { .. }
            | TokenKind::ByteStringLit { .. }
            | TokenKind::TemplateStringLit { .. }
            | TokenKind::ByteCharLit(_)
            | TokenKind::CharLit(_) => (token_type::STRING, 0),

            // Operators (the highlightable subset; the registry's
            // `is_highlight_operator` flag excludes punctuation-like tokens).
            k if k.is_highlight_operator() => (token_type::OPERATOR, 0),

            // Punctuation — skip (don't emit semantic tokens for brackets, commas, etc.)
            _ => return None,
        },
    };
    Some(class)
}

/// The class of a name, in precedence order: a field name, then the resolved
/// symbol class from `sem_classes`, then the lexer/AST heuristics.
///
/// A field name comes first because the shorthand `{ state }` resolves to the
/// binding it reads: deferring to the symbol would colour it `variable` with a
/// snapshot and `property` without.
fn classify_name(
    tokens: &[Token],
    index: usize,
    ast_spans: &AstSpans,
    sem_classes: Option<&IndexMap<u32, (u32, u32)>>,
) -> (u32, u32) {
    let start = tokens[index].span.start;
    if ast_spans.is_field_name(start) {
        return (token_type::PROPERTY, 0);
    }
    sem_classes
        .and_then(|classes| classes.get(&start).copied())
        .unwrap_or_else(|| classify_ident(tokens, index, ast_spans))
}

/// Build the `byte start → (token type, modifiers)` classification map for
/// every identifier the semantics can resolve, in one linear pass.
///
/// Declarations come from [`Semantics::iter_symbols`] (tagged
/// `declaration`/`definition`); use sites come from
/// [`Semantics::iter_references`] (classified by the symbol they point at).
/// Both key on the byte start of the name span, which equals the lexer
/// token's `span.start`, so [`classify_token`] resolves identifiers with a
/// single map lookup. Tokens absent from the map (field access, unresolved
/// method receivers, …) fall back to the heuristic classifier.
fn build_semantic_classes(sem: &Semantics, ast_spans: &AstSpans) -> IndexMap<u32, (u32, u32)> {
    let entry = &sem.entry_module_source;
    let mut classes: IndexMap<u32, (u32, u32)> = IndexMap::default();

    // Declaration sites: the binding's own name span.
    for (id, symbol) in sem.iter_symbols() {
        if sem.module_of_id(id) != Some(entry) {
            continue;
        }
        let Some(span) = sem.name_span_of(id) else {
            continue;
        };
        let (token_type, mut modifiers) = classify_symbol(symbol, id, ast_spans, sem, entry);
        modifiers |= token_modifier::DECLARATION | token_modifier::DEFINITION;
        classes.insert(span.start, (token_type, modifiers));
    }

    // Use sites: every recorded use→def edge, classified by the def symbol.
    for (use_id, def_id) in sem.iter_references() {
        if sem.module_of_id(use_id) != Some(entry) {
            continue;
        }
        let (Some(symbol), Some(span)) = (sem.symbol_at(def_id), sem.span_of_id(use_id)) else {
            continue;
        };
        classes.insert(
            span.start,
            classify_symbol(symbol, def_id, ast_spans, sem, entry),
        );
    }

    classes
}

/// Map a resolved symbol to its LSP token type and the modifiers implied by
/// the symbol itself (e.g. `readonly` for an immutable binding). The
/// `declaration` modifier is added by the caller for declaration sites.
fn classify_symbol(
    symbol: &Symbol,
    def_id: AstId,
    ast_spans: &AstSpans,
    sem: &Semantics,
    entry: &ModuleSource,
) -> (u32, u32) {
    let mut modifiers = 0;
    let token_type = match &symbol.kind {
        SymbolKind::Function(_) => token_type::FUNCTION,
        SymbolKind::Struct(_) => token_type::STRUCT,
        SymbolKind::Enum(_) | SymbolKind::Flags(_) | SymbolKind::Variant(_) => token_type::ENUM,
        SymbolKind::Effect(_) | SymbolKind::Trait(_) => token_type::INTERFACE,
        SymbolKind::Resource(_) => token_type::CLASS,
        SymbolKind::Newtype(_) | SymbolKind::BuiltinType | SymbolKind::World(_) => token_type::TYPE,
        SymbolKind::Variable(v) => {
            if !v.is_mut {
                modifiers |= token_modifier::READONLY;
            }
            // The symbol table records no parameter/local distinction, so a
            // same-module definition id in the parameter set marks parameters.
            if sem.module_of_id(def_id) == Some(entry) && ast_spans.is_param(def_id) {
                token_type::PARAMETER
            } else {
                token_type::VARIABLE
            }
        }
        SymbolKind::Global(g) => {
            if !g.is_mut {
                modifiers |= token_modifier::READONLY;
            }
            token_type::VARIABLE
        }
    };
    (token_type, modifiers)
}

/// The class a keyword's editorial category implies. `Constant` and `Operator`
/// exist in the registry precisely because those words must not be coloured as
/// keywords.
fn classify_keyword(category: KeywordCategory) -> (u32, u32) {
    match category {
        KeywordCategory::Control
        | KeywordCategory::StorageType
        | KeywordCategory::StorageModifier
        | KeywordCategory::Other => KEYWORD,
        KeywordCategory::Constant => CONSTANT,
        KeywordCategory::Operator => (token_type::OPERATOR, 0),
    }
}

/// Classify an identifier using AST type spans + lexer context heuristics.
fn classify_ident(tokens: &[Token], index: usize, ast_spans: &AstSpans) -> (u32, u32) {
    let token = &tokens[index];

    // 1. Check AST classification (types, type parameters)
    if let Some(tt) = ast_spans.get(token.span.start) {
        return (tt, 0);
    }

    // 2. Look at previous token for declaration context
    if let Some(prev) = prev_significant(tokens, index) {
        match &prev.kind {
            TokenKind::Fn => return (token_type::FUNCTION, 0),
            TokenKind::Struct
            | TokenKind::Enum
            | TokenKind::Variant
            | TokenKind::Trait
            | TokenKind::Interface
            | TokenKind::Type
            | TokenKind::Flags
            | TokenKind::Resource
            | TokenKind::World
            | TokenKind::Effect => return (token_type::TYPE, 0),
            TokenKind::Dot => {
                if calls(tokens, index) {
                    return (token_type::METHOD, 0);
                }
                return (token_type::PROPERTY, 0);
            }
            TokenKind::ColonColon => {
                if calls(tokens, index) {
                    return (token_type::FUNCTION, 0);
                }
                // More path after it: a middle segment like `B` in `A::B::C`.
                if follows(tokens, index, 1, &TokenKind::ColonColon) {
                    return (token_type::TYPE, 0);
                }
                return (token_type::ENUM_MEMBER, 0);
            }
            _ => {}
        }
    }

    // 3. A call. A `::` onto a name is a path instead, classified in step 2.
    if calls(tokens, index) {
        return (token_type::FUNCTION, 0);
    }

    // 4. Default to variable
    (token_type::VARIABLE, 0)
}

fn prev_significant(tokens: &[Token], index: usize) -> Option<&Token> {
    if index > 0 {
        Some(&tokens[index - 1])
    } else {
        None
    }
}

/// Whether the token `ahead` positions past `index` is of `kind`, counting
/// from 1 for the next one.
fn follows(tokens: &[Token], index: usize, ahead: usize, kind: &TokenKind) -> bool {
    tokens
        .get(index + ahead)
        .is_some_and(|t| std::mem::discriminant(&t.kind) == std::mem::discriminant(kind))
}

/// Whether the name at `index` is called: `f(`, a tag directly before a
/// template literal, or `f::<T>(` past a turbofish. `::<` opens
/// `Opt::<i32>::None` too, so the `(` must follow the close.
fn calls(tokens: &[Token], index: usize) -> bool {
    if follows(tokens, index, 1, &TokenKind::LParen) {
        return true;
    }
    if tokens.get(index + 1).is_some_and(|t| {
        matches!(t.kind, TokenKind::TemplateStringLit { .. })
            && t.span.start == tokens[index].span.end
    }) {
        return true;
    }
    if !follows(tokens, index, 1, &TokenKind::ColonColon)
        || !follows(tokens, index, 2, &TokenKind::Lt)
    {
        return false;
    }
    // `<` never opens a comparison in type-argument position, so nesting is
    // decidable by counting. A `>>` closes two levels: the lexer emits one
    // token for the pair that `List<List<i32>>` ends on.
    let mut depth = 0usize;
    for (at, token) in tokens.iter().enumerate().skip(index + 2) {
        depth = match token.kind {
            TokenKind::Lt => depth + 1,
            TokenKind::Gt => depth.saturating_sub(1),
            TokenKind::GtGt => depth.saturating_sub(2),
            _ => continue,
        };
        if depth == 0 {
            return follows(tokens, at, 1, &TokenKind::LParen);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::in_memory_host;
    use crate::text::line_without_terminator;

    /// Build a `Semantics` snapshot for `source` so the semantic
    /// classification path can be exercised in unit tests.
    fn sem_of(source: &str) -> Semantics {
        let host = in_memory_host(&[("/test.wado", source)]);
        futures::executor::block_on(wado_compiler::semantics(source, &host, Some("/test.wado")))
    }

    /// Every `token_type` constant indexes its own name in the legend.
    ///
    /// A constant one slot off still compiles and still carries *a* type
    /// through every behavioural test; it shows up only as wrongly coloured
    /// code in the editor.
    #[test]
    fn legend_matches_token_type_indices() {
        let expected = [
            (token_type::NAMESPACE, "namespace"),
            (token_type::TYPE, "type"),
            (token_type::TYPE_PARAMETER, "typeParameter"),
            (token_type::PARAMETER, "parameter"),
            (token_type::VARIABLE, "variable"),
            (token_type::PROPERTY, "property"),
            (token_type::ENUM_MEMBER, "enumMember"),
            (token_type::FUNCTION, "function"),
            (token_type::METHOD, "method"),
            (token_type::KEYWORD, "keyword"),
            (token_type::COMMENT, "comment"),
            (token_type::STRING, "string"),
            (token_type::NUMBER, "number"),
            (token_type::OPERATOR, "operator"),
            (token_type::STRUCT, "struct"),
            (token_type::ENUM, "enum"),
            (token_type::INTERFACE, "interface"),
            (token_type::CLASS, "class"),
        ];
        assert_eq!(
            expected.len(),
            TOKEN_TYPES.len(),
            "every legend entry needs a named constant (and vice versa)",
        );
        for (index, name) in expected {
            assert_eq!(
                TOKEN_TYPES.get(index as usize),
                Some(&name),
                "token type {index} should be {name:?}",
            );
        }
    }

    /// Each modifier constant is one bit, positioned at its legend name.
    #[test]
    fn legend_matches_token_modifier_bits() {
        let expected = [
            (token_modifier::DECLARATION, "declaration"),
            (token_modifier::DEFINITION, "definition"),
            (token_modifier::READONLY, "readonly"),
            (token_modifier::DEFAULT_LIBRARY, "defaultLibrary"),
        ];
        assert_eq!(expected.len(), TOKEN_MODIFIERS.len());
        for (bit, name) in expected {
            assert_eq!(
                bit.count_ones(),
                1,
                "{name} must be a single bit, got {bit}"
            );
            assert_eq!(
                TOKEN_MODIFIERS.get(bit.trailing_zeros() as usize),
                Some(&name),
                "modifier bit {bit} should be {name:?}",
            );
        }
    }

    #[test]
    fn test_empty_source() {
        let tokens = compute("", None);
        assert!(tokens.is_empty());
    }

    #[test]
    fn test_keyword_classification() {
        let tokens = compute("fn foo() {}", None);
        // `fn` should be keyword
        assert_eq!(tokens[0].token_type, token_type::KEYWORD);
        // `foo` should be function
        assert_eq!(tokens[1].token_type, token_type::FUNCTION);
    }

    #[test]
    fn test_type_annotation() {
        let tokens = compute("fn foo(x: i32) {}", None);
        // `i32` at char 10 should be TYPE (from AST NamedType span)
        let i32_token = tokens.iter().find(|t| t.start_char == 10).unwrap();
        assert_eq!(i32_token.token_type, token_type::TYPE);
        // `x` at char 7 should be VARIABLE under the heuristic path (no
        // separate parameter detection without semantics).
        let x_token = tokens.iter().find(|t| t.start_char == 7).unwrap();
        assert!(
            x_token.token_type == token_type::VARIABLE
                || x_token.token_type == token_type::PARAMETER
        );
    }

    #[test]
    fn test_string_literal() {
        let tokens = compute("let s = \"hello\";", None);
        let string_token = tokens.iter().find(|t| t.token_type == token_type::STRING);
        assert!(string_token.is_some());
    }

    #[test]
    fn semantic_parameter_classification() {
        // With semantics, both the declaration and the use site of a
        // parameter resolve to PARAMETER — the heuristic path cannot tell a
        // parameter use from any other variable.
        let src = "fn foo(x: i32) -> i32 { return x; }";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));

        // `x` parameter declaration at char 7.
        let decl = tokens.iter().find(|t| t.start_char == 7).unwrap();
        assert_eq!(decl.token_type, token_type::PARAMETER);
        assert_ne!(decl.modifiers & token_modifier::DECLARATION, 0);
        assert_ne!(decl.modifiers & token_modifier::READONLY, 0);

        // `x` use site inside `return x` — not a declaration.
        let use_site = tokens
            .iter()
            .find(|t| t.token_type == token_type::PARAMETER && t.start_char != 7)
            .unwrap();
        assert_eq!(use_site.modifiers & token_modifier::DECLARATION, 0);
    }

    #[test]
    fn semantic_function_reference_without_call() {
        // A bare function reference (no trailing `(`) is the canonical case
        // the heuristic gets wrong — it would classify `g` as a variable.
        let src = "fn g() {}\nfn f() { let h = g; }";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));

        // `g` on the second line, used as a value (line 1, after `= `).
        let g_ref = tokens
            .iter()
            .find(|t| t.line == 1 && t.token_type == token_type::FUNCTION && t.start_char > 10)
            .unwrap();
        assert_eq!(g_ref.token_type, token_type::FUNCTION);
    }

    #[test]
    fn semantic_local_is_readonly_unless_mut() {
        let src = "fn f() { let a = 1; let mut b = 2; }";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));

        // `a` is an immutable local → VARIABLE + readonly + declaration.
        let a = tokens.iter().find(|t| t.start_char == 13).unwrap();
        assert_eq!(a.token_type, token_type::VARIABLE);
        assert_ne!(a.modifiers & token_modifier::READONLY, 0);
        assert_ne!(a.modifiers & token_modifier::DECLARATION, 0);

        // `b` is `let mut` → not readonly.
        let b = tokens
            .iter()
            .find(|t| t.token_type == token_type::VARIABLE && t.start_char > 25)
            .unwrap();
        assert_eq!(b.modifiers & token_modifier::READONLY, 0);
    }

    #[test]
    fn semantic_struct_is_struct_kind() {
        let src = "struct Point { x: i32 }\nfn f() { let p = Point { x: 1 }; }";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));

        // `Point` in the struct literal on line 1 resolves to a struct symbol.
        let point_use = tokens
            .iter()
            .find(|t| t.line == 1 && t.token_type == token_type::STRUCT)
            .unwrap();
        assert_eq!(point_use.token_type, token_type::STRUCT);
    }

    #[test]
    fn falls_back_to_heuristics_without_semantics() {
        // No semantics: a bare function reference degrades to VARIABLE rather
        // than disappearing. This pins the graceful-degradation contract.
        let src = "fn g() {}\nfn f() { let h = g; }";
        let tokens = compute(src, None);
        let g_ref = tokens.iter().find(|t| t.line == 1 && t.start_char > 10);
        assert!(g_ref.is_some(), "identifier must still be classified");
    }

    #[test]
    fn multi_line_tokens_are_skipped() {
        // A partially encoded token renders worse than none.
        let src = "fn f() {\n    /* multi\n    line */\n    let _ = 1;\n}\n";
        let tokens = compute(src, None);
        // "Must not span lines", expressed against a start and a length.
        let line_lengths: Vec<u32> = src
            .split_inclusive('\n')
            .map(|l| line_without_terminator(l).chars().count() as u32)
            .collect();
        for tok in &tokens {
            let line_len = line_lengths
                .get(tok.line as usize)
                .copied()
                .unwrap_or_else(|| panic!("token on a line past EOF: {tok:?}"));
            assert!(
                tok.start_char + tok.length <= line_len,
                "token runs past the end of line {}: {tok:?} (line is {line_len} codepoints)",
                tok.line,
            );
        }
        assert!(
            tokens.iter().all(|t| t.token_type != token_type::COMMENT),
            "multi-line block comment must be skipped, not partially encoded",
        );
        // Sanity: the single-line tokens around the comment still made it through.
        assert!(
            tokens.iter().any(|t| t.token_type == token_type::KEYWORD),
            "non-comment tokens around the multi-line comment must still appear",
        );
    }

    /// Classification of the token whose text is `needle` on line `line`.
    fn kind_of(tokens: &[SemanticToken], src: &str, line: u32, needle: &str) -> u32 {
        let text = src.split_inclusive('\n').nth(line as usize).expect("line");
        let col = text.find(needle).expect("needle on line") as u32;
        tokens
            .iter()
            .find(|t| t.line == line && t.start_char == col)
            .unwrap_or_else(|| panic!("no token for {needle:?} at {line}:{col}"))
            .token_type
    }

    #[test]
    fn resource_method_signature_types_are_types() {
        // Asserted without semantics: only the AST walk can classify these, so
        // the symbol map cannot mask a regression.
        let src = "resource R {\n    fn m(&self, count: Wide) -> Tall;\n}\nfn run() {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "Wide"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 1, "Tall"), token_type::TYPE);
    }

    /// No symbol resolves a literal's field name, so the AST alone settles it.
    #[test]
    fn struct_literal_field_names_are_properties() {
        let src = "struct Gen {\n    state: i32,\n}\nfn run() {\n    let g = Gen {\n        state: 1,\n    };\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 5, "state"), token_type::PROPERTY);
    }

    /// Attribute keys are not expressions, so only the `use` item's own walk
    /// reaches them — the nested ones included.
    #[test]
    fn import_attribute_keys_are_properties() {
        let src = "use { f } from \"./m.wado\"\n    with {\n        generator: {\n            module: \"lib:gale\",\n        },\n    };\nfn run() {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 2, "generator"), token_type::PROPERTY);
        assert_eq!(kind_of(&tokens, src, 3, "module"), token_type::PROPERTY);
    }

    #[test]
    fn import_attribute_keys_under_an_array_are_properties() {
        let src = "use { f } from \"./m.wado\"\n    with {\n        options: {\n            rules: [\n                { name: \"expr\" },\n            ],\n        },\n    };\nfn run() {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 4, "name"), token_type::PROPERTY);
    }

    #[test]
    fn a_shorthand_struct_literal_field_is_a_property() {
        let src = "struct Gen {\n    state: i32,\n}\nfn run() {\n    let state = 1;\n    let g = Gen {\n        state,\n    };\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 6, "state"), token_type::PROPERTY);
    }

    #[test]
    fn a_struct_pattern_field_is_a_property() {
        let src = "fn run() {\n    let p = { x: 1, y: 2 };\n    let {\n        x,\n        y: renamed,\n    } = p;\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 3, "x"), token_type::PROPERTY);
        assert_eq!(kind_of(&tokens, src, 4, "y"), token_type::PROPERTY);
    }

    #[test]
    fn a_closure_type_bound_signature_is_types() {
        let src =
            "effect E {\n    fn e();\n}\nfn apply<\n    T: fn(i32) -> f64 with E,\n>(f: T) {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 4, "i32"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 4, "f64"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 4, "E"), token_type::TYPE);
    }

    /// An effect named in a `with` clause reads as the type its declaration
    /// does — on the function's own clause and inside an `fn(…) with E` type.
    #[test]
    fn an_effect_named_in_a_with_clause_is_a_type() {
        let src = "effect E {\n    fn f();\n}\nfn run<\n    T,\n>(\n    body: &mut fn() -> T with E,\n) -> T with E {\n    return body();\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 6, "E"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 7, "E"), token_type::TYPE);
    }

    /// `Opt::<i32>::None` is a path, not a call. Its arguments are types, and
    /// its head is no callee: only the `(` a turbofish closes onto says which.
    #[test]
    fn a_path_prefix_turbofish_argument_is_a_type() {
        let src = "variant Opt<V> {\n    None,\n    Some(V),\n}\nfn run() {\n    let b = Opt::<i32>::None;\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 5, "i32"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 5, "Opt"), token_type::VARIABLE);
    }

    /// The same path one segment in: a `::` before the name makes it a path
    /// middle, and the turbofish after it still does not make it a callee.
    #[test]
    fn a_path_middle_before_a_turbofish_is_not_a_function() {
        let src = "fn run() {\n    let b = ns::Opt::<i32>::None;\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "Opt"), token_type::TYPE);
    }

    /// Without the semantics a declaration's keyword says what its name is.
    #[test]
    fn an_interface_declares_a_type() {
        let src = "interface Log {}\ninterface from {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 0, "Log"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 1, "from"), token_type::TYPE);
    }

    /// `Output` names an associated type in `Builder<Output = T>` and in
    /// `Builder<Output: Eq>`.
    #[test]
    fn an_associated_type_binding_is_a_type() {
        for src in [
            "fn f<\n    B: Builder<Output = i32>,\n>() {}\n",
            "fn f<\n    B: Builder<Output: Eq>,\n>() {}\n",
        ] {
            let tokens = compute(src, None);
            assert_eq!(kind_of(&tokens, src, 1, "Output"), token_type::TYPE);
        }
    }

    /// A type pack's member sits in a type position and is one — at its
    /// declaration, where the `..` starts the parameter's span, as much as at
    /// its use.
    #[test]
    fn a_type_pack_spread_member_is_a_type() {
        let src = "fn f<\n    ..T,\n>(\n    items: [..T],\n) {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "T"), token_type::TYPE_PARAMETER);
        assert_eq!(kind_of(&tokens, src, 3, "T"), token_type::TYPE);
    }

    /// Both segments of `ns::Value` are in a type position. The head is not
    /// knowably a namespace — `Self::Item` parses the same — so it takes the
    /// class the position gives it rather than the one resolution would.
    #[test]
    fn a_namespaced_type_is_a_type_on_both_segments() {
        let src = "fn f(\n    v: ns::Value,\n) {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "ns"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 1, "Value"), token_type::TYPE);
    }

    #[test]
    fn a_namespaced_bound_is_a_type_on_both_segments() {
        let src = "fn f<\n    T: geo::Show,\n>(t: &T) {}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "geo"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 1, "Show"), token_type::TYPE);
    }

    /// The bound's reference to its trait sits on the trait's name, so the
    /// namespace keeps the class its position gives it.
    #[test]
    fn a_resolved_namespaced_bound_is_an_interface_after_a_type() {
        let lib = "pub trait Show {\n    fn show(&self) -> i32;\n}\n";
        let src = "use geo from \"./lib.wado\";\nfn f<\n    T: geo::Show,\n>(t: &T) {}\n";
        let host = in_memory_host(&[("./lib.wado", lib), ("/test.wado", src)]);
        let sem =
            futures::executor::block_on(wado_compiler::semantics(src, &host, Some("/test.wado")));
        assert!(sem.is_complete());
        let tokens = compute(src, Some(&sem));
        assert_eq!(kind_of(&tokens, src, 2, "geo"), token_type::TYPE);
        assert_eq!(kind_of(&tokens, src, 2, "Show"), token_type::INTERFACE);
    }

    /// `::<` is a turbofish, so the name before it is the callee, not the
    /// middle of a path like `A::B::C`.
    #[test]
    fn a_turbofish_callee_is_a_function_not_a_path_middle() {
        let src = "fn run() {\n    let x = builtin::array_new::<u8>(1);\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "array_new"), token_type::FUNCTION);
    }

    /// An unqualified callee carries its turbofish the same way, with no `.`
    /// or `::` ahead of it to classify it first.
    #[test]
    fn a_turbofish_call_on_a_bare_name_is_a_function() {
        let src = "fn identity<T>(x: T) -> T {\n    return x;\n}\nfn run() {\n    let n = identity::<i32>(1);\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 4, "identity"), token_type::FUNCTION);
    }

    /// A `::` onto a name is a path, not a call: the head stays a plain name.
    #[test]
    fn a_path_head_is_not_a_function() {
        let src = "fn run() {\n    let x = builtin::array_new::<u8>(1);\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "builtin"), token_type::VARIABLE);
    }

    /// The same turbofish after a `.`: type arguments do not make a call a
    /// field read.
    #[test]
    fn a_turbofish_method_call_is_a_method() {
        let src = "fn run() {\n    let d = \"h\".bytes().collect::<List<u8>>();\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "collect"), token_type::METHOD);
    }

    #[test]
    fn test_block_closure_parameter_is_a_parameter() {
        let src =
            "fn run() {}\ntest \"t\" {\n    let g = |count: i32| count;\n    let _ = g(1);\n}\n";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        assert_eq!(kind_of(&tokens, src, 2, "count"), token_type::PARAMETER);
    }

    #[test]
    fn struct_field_default_expression_is_walked() {
        let src = "struct S { n: i32 = C }\nglobal C: i32 = 1;\nfn run() {}\n";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        assert_eq!(kind_of(&tokens, src, 0, "i32"), token_type::TYPE);
    }

    #[test]
    fn contextual_keyword_test_is_a_keyword() {
        // `test` / `do` / `resume` lex as identifiers (they are contextual),
        // so only the AST can say they are keywords.
        let src = "fn run() {}\ntest \"t\" {\n    let _ = 1;\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "test"), token_type::KEYWORD);
    }

    #[test]
    fn contextual_keyword_contract_is_a_keyword() {
        let src = "fn half(n: i32) -> i32\n    contract n > 0\n{\n    return n;\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "contract"), token_type::KEYWORD);
    }

    /// Class (type + modifiers) of the token whose text is `needle` on `line`.
    fn class_of(tokens: &[SemanticToken], src: &str, line: u32, needle: &str) -> (u32, u32) {
        let text = src.split_inclusive('\n').nth(line as usize).expect("line");
        let col = text.find(needle).expect("needle on line") as u32;
        let token = tokens
            .iter()
            .find(|t| t.line == line && t.start_char == col)
            .unwrap_or_else(|| panic!("no token for {needle:?} at {line}:{col}"));
        (token.token_type, token.modifiers)
    }

    /// `true` / `false` / `null` are `KeywordCategory::Constant`: keyword
    /// tokens the registry says must not be coloured as keywords.
    #[test]
    fn language_constants_are_constants_not_keywords() {
        let src = "fn run() {\n    let a = true;\n    let b = false;\n    let c = null;\n}\n";
        let tokens = compute(src, None);
        assert_eq!(class_of(&tokens, src, 1, "true"), CONSTANT);
        assert_eq!(class_of(&tokens, src, 2, "false"), CONSTANT);
        assert_eq!(class_of(&tokens, src, 3, "null"), CONSTANT);
    }

    /// A template literal is one lexer token, so without expansion everything
    /// inside `${…}` is painted string and the code there goes uncoloured.
    #[test]
    fn template_interpolation_is_classified_as_code() {
        let src = "fn run() {\n    let n = 1;\n    let _ = `v=${n + 2}!`;\n}\n";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        assert_eq!(kind_of(&tokens, src, 2, "n + 2"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 2, "+"), token_type::OPERATOR);
        assert_eq!(kind_of(&tokens, src, 2, "2}"), token_type::NUMBER);
        // The text around the interpolation, `${` included, stays string.
        assert_eq!(kind_of(&tokens, src, 2, "`v=${"), token_type::STRING);
        assert_eq!(kind_of(&tokens, src, 2, "}!`"), token_type::STRING);
    }

    /// The `:spec` tail is metadata, not code: `${x:>8}` must not colour `>`
    /// as an operator, which the expansion would do if it stopped at the `}`.
    #[test]
    fn template_format_specifier_is_muted() {
        let src = "fn run() {\n    let n = 1;\n    let _ = `${n:>8}`;\n}\n";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        assert_eq!(kind_of(&tokens, src, 2, "n:>8"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 2, ":>8"), token_type::COMMENT);
        assert_eq!(kind_of(&tokens, src, 2, "}`"), token_type::STRING);
    }

    /// The lexer keeps comments out of the token stream, so an interpolation's
    /// comment reaches the classifier only through the fragment's `comments`.
    #[test]
    fn template_interpolation_comment_is_a_comment() {
        let src = "fn run() {\n    let n = 1;\n    let _ = `${ /* why */ n }`;\n}\n";
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        assert_eq!(kind_of(&tokens, src, 2, "/* why */"), token_type::COMMENT);
        assert_eq!(kind_of(&tokens, src, 2, "n }`"), token_type::VARIABLE);
    }

    /// `matches` lexes as a keyword but is a binary pattern-test operator.
    #[test]
    fn matches_is_an_operator() {
        let src = "fn run(x: Option<i32>) -> bool {\n    return x matches { Some(_) };\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "matches"), token_type::OPERATOR);
    }

    /// `self` is `KeywordCategory::Constant`, so no occurrence may colour as
    /// the parameter it resolves to — the receiver and every use.
    #[test]
    fn every_self_is_a_constant() {
        let src = concat!(
            "struct S { n: i32 }\n",
            "impl S {\n",
            "    fn get(&self) -> i32 { return self.n + self.n; }\n",
            "}\n",
            "fn run() {}\n",
        );
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        let line = src.split_inclusive('\n').nth(2).expect("line");
        let columns: Vec<u32> = line
            .match_indices("self")
            .map(|(at, _)| at as u32)
            .collect();
        assert_eq!(columns.len(), 3, "receiver and two use sites");
        for col in columns {
            let token = tokens
                .iter()
                .find(|t| t.line == 2 && t.start_char == col)
                .unwrap_or_else(|| panic!("no token at 2:{col}"));
            assert_eq!((token.token_type, token.modifiers), CONSTANT);
        }
    }

    /// `self` and `Self` are names where a member is named, as a field or a method.
    #[test]
    fn self_as_a_member_name_is_a_member() {
        let src = concat!(
            "struct S { self: i32, Self: i32 }\n",
            "impl S {\n",
            "    fn Self(&self) -> i32 { return self.self + self.Self; }\n",
            "}\n",
            "fn run() {}\n",
        );
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        let at = |line: u32, col: usize| {
            tokens
                .iter()
                .find(|t| t.line == line && t.start_char == col as u32)
                .unwrap_or_else(|| panic!("no token at {line}:{col}"))
                .token_type
        };
        let decl = src.lines().next().expect("line");
        assert_eq!(
            at(0, decl.find("self").expect("self")),
            token_type::PROPERTY
        );
        assert_eq!(
            at(0, decl.find("Self").expect("Self")),
            token_type::PROPERTY
        );
        let body = src.lines().nth(2).expect("line");
        assert_eq!(
            at(2, body.find("Self").expect("Self")),
            token_type::FUNCTION
        );
        assert_eq!(
            at(2, body.find(".self").expect(".self") + 1),
            token_type::PROPERTY
        );
        assert_eq!(
            at(2, body.find(".Self").expect(".Self") + 1),
            token_type::PROPERTY
        );
    }

    /// A case or an associated constant named `self` or `Self` colours as the
    /// member it is, where it is declared and where a path names it.
    #[test]
    fn self_as_a_case_or_constant_is_a_member() {
        let src = concat!(
            "enum E { A, self, Self }\n",
            "struct S {}\n",
            "impl S { const B: i32 = 1; const self: i32 = 2; }\n",
            "fn run() { let a = [E::A, E::self, E::Self]; let b = [S::B, S::self]; }\n",
        );
        let sem = sem_of(src);
        let tokens = compute(src, Some(&sem));
        let at = |line: usize, needle: &str, skip: usize| {
            let text = src.lines().nth(line).expect("line");
            let col = text.find(needle).expect("needle") + skip;
            tokens
                .iter()
                .find(|t| t.line == line as u32 && t.start_char == col as u32)
                .unwrap_or_else(|| panic!("no token at {line}:{col}"))
                .token_type
        };
        let case = at(0, "A", 0);
        assert_eq!(at(0, "self", 0), case);
        assert_eq!(at(0, "Self", 0), case);
        assert_eq!(at(3, "E::self", 3), at(3, "E::A", 3));
        assert_eq!(at(3, "E::Self", 3), at(3, "E::A", 3));
        assert_eq!(at(2, "self", 0), at(2, "B", 0));
        assert_eq!(at(3, "S::self", 3), at(3, "S::B", 3));
    }

    /// A `__DATA__` tail is not Wado, and no token carries it. `classify_all`
    /// mutes it; `compute` drops the run because it spans lines, which is what
    /// leaves the editor's embedded-JSON highlighting in place.
    #[test]
    fn data_section_is_muted() {
        let src = "fn run() {}\n__DATA__\n{ \"expect\": 1 }\n";
        let marker = src.find("__DATA__").expect("marker");
        let muted = classify_all(src, None)
            .into_iter()
            .find(|t| t.span.range().start == marker)
            .expect("the data section is classified");
        assert_eq!(muted.token_type, token_type::COMMENT);
        assert_eq!(muted.span.range().end, src.len());
        assert!(
            compute(src, None).iter().all(|t| t.line < 1),
            "a multi-line run cannot go on the LSP wire",
        );
    }

    /// A tag is the function the template calls, so it colours as one. The
    /// backtick must be adjacent: with a gap the name is an ordinary variable
    /// and the template a separate literal, which is what the parser reads too.
    #[test]
    fn template_tag_is_a_function() {
        let tagged = "fn run() {\n    let a = sql`x`;\n}\n";
        assert_eq!(
            kind_of(&compute(tagged, None), tagged, 1, "sql"),
            token_type::FUNCTION,
        );
        let gapped = "fn run() {\n    let a = sql `x`;\n}\n";
        assert_eq!(
            kind_of(&compute(gapped, None), gapped, 1, "sql"),
            token_type::VARIABLE,
        );
    }

    /// `b'0'` lexes as its own token kind, which the literal arm did not
    /// list — so it fell through to punctuation and went uncoloured.
    #[test]
    fn byte_char_literal_is_a_string() {
        let src = "fn is_digit(b: u8) -> bool {\n    return b >= b'0';\n}\n";
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "b'0'"), token_type::STRING);
    }

    /// `task`, `trap`, and `forward` lex as identifiers, so without an AST
    /// span they fall through to the identifier heuristic and colour as
    /// variables.
    #[test]
    fn contextual_keywords_task_trap_and_forward_are_keywords() {
        let src = concat!(
            "effect E {\n",
            "    fn ask() -> i32;\n",
            "}\n",
            "struct H {}\n",
            "impl E for H {\n",
            "    ..trap\n",
            "}\n",
            "struct G {}\n",
            "impl E for G {\n",
            "    ..forward\n",
            "}\n",
            "export async fn run() -> i32 {\n",
            "    task return 1;\n",
            "}\n",
        );
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 5, "trap"), token_type::KEYWORD);
        assert_eq!(kind_of(&tokens, src, 9, "forward"), token_type::KEYWORD);
        assert_eq!(kind_of(&tokens, src, 12, "task"), token_type::KEYWORD);
    }

    #[test]
    fn contextual_keywords_do_and_resume_are_keywords() {
        let src = concat!(
            "effect E {\n",
            "    fn ask() -> i32;\n",
            "}\n",
            "struct H {}\n",
            "impl E for H {\n",
            "    fn ask() -> i32 { resume 1; }\n",
            "}\n",
            "fn run() -> i32 {\n",
            "    let h = H {};\n",
            "    return with E => h do { E::ask() };\n",
            "}\n",
        );
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 5, "resume"), token_type::KEYWORD);
        assert_eq!(kind_of(&tokens, src, 9, "do"), token_type::KEYWORD);
    }

    #[test]
    fn yield_is_a_keyword_as_a_statement_and_a_name_as_a_member() {
        let src = concat!(
            "struct P { yield: i32 }\n",
            "fn first(p: &P) -> &i32 {\n",
            "    yield &p.yield;\n",
            "}\n",
            "fn run(p: &P) -> i32 {\n",
            "    return p.yield;\n",
            "}\n",
        );
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 0, "yield"), token_type::PROPERTY);
        assert_eq!(kind_of(&tokens, src, 2, "yield"), token_type::KEYWORD);
        assert_eq!(kind_of(&tokens, src, 5, "yield"), token_type::PROPERTY);
    }

    /// `type`, `from`, `of` and `flags` lex as *keyword* tokens, and the parse
    /// reads each as a name wherever one is expected. `classify_token` matches
    /// the keyword category first, so only that reading keeps these occurrences
    /// out of the keyword branch.
    #[test]
    fn contextual_keywords_bound_as_names_are_variables() {
        let src = concat!(
            "fn run() -> i32 {\n",
            "    let type = 1;\n",
            "    let mut flags = 2;\n",
            "    let from = 3;\n",
            "    let of = 4;\n",
            "    flags = flags + type;\n",
            "    return flags + from + of;\n",
            "}\n",
        );
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "type"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 2, "flags"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 3, "from"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 4, "of"), token_type::VARIABLE);
        // `mut` is a real keyword: it opens the binding's span but is not the
        // name in it.
        assert_eq!(kind_of(&tokens, src, 2, "mut"), token_type::KEYWORD);
        // A local's use site carries no use→def edge, so the parse's reading
        // classifies it too.
        assert_eq!(kind_of(&tokens, src, 5, "flags"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 5, "type"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 6, "from"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 6, "of"), token_type::VARIABLE);
    }

    /// A member name is a name whichever word it is: the parser accepts every
    /// keyword after a `.`, and reading one as a keyword there coloured
    /// `item.type` differently from `item.count`.
    #[test]
    fn a_keyword_used_as_a_member_name_is_a_property() {
        let src = concat!(
            "struct Item {\n",
            "    type: i32,\n",
            "    match: i32,\n",
            "}\n",
            "fn run(item: Item) -> i32 {\n",
            "    return item.type + item.match;\n",
            "}\n",
        );
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "type"), token_type::PROPERTY);
        assert_eq!(kind_of(&tokens, src, 5, "type"), token_type::PROPERTY);
        assert_eq!(kind_of(&tokens, src, 5, "match"), token_type::PROPERTY);
    }

    /// A label is a name too: any word an expression may start with can carry
    /// a block, and the `break` that leaves it names the same label.
    #[test]
    fn a_keyword_used_as_a_label_is_a_variable() {
        let src = concat!(
            "fn run() {\n",
            "    of: {\n",
            "        break of;\n",
            "    }\n",
            "}\n",
        );
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 1, "of"), token_type::VARIABLE);
        assert_eq!(kind_of(&tokens, src, 2, "of"), token_type::VARIABLE);
    }

    /// The same words in the positions that make them keywords.
    #[test]
    fn contextual_keywords_in_keyword_position_stay_keywords() {
        let src = concat!(
            "use { x } from \"./m.wado\";\n",
            "type Alias = i32;\n",
            "flags F {\n",
            "    A,\n",
            "}\n",
            "fn run(items: List<i32>) {\n",
            "    for let item of items {\n",
            "        let _ = item;\n",
            "    }\n",
            "}\n",
        );
        let tokens = compute(src, None);
        assert_eq!(kind_of(&tokens, src, 0, "from"), token_type::KEYWORD);
        assert_eq!(kind_of(&tokens, src, 1, "type"), token_type::KEYWORD);
        assert_eq!(kind_of(&tokens, src, 2, "flags"), token_type::KEYWORD);
        assert_eq!(kind_of(&tokens, src, 6, "of"), token_type::KEYWORD);
    }

    #[test]
    fn associated_type_qualifier_is_not_a_namespace() {
        // `Self::Item` and `json::Value` parse to the same node, so the AST
        // cannot call the head a namespace — `Self` is a type.
        let src = "trait T {\n    type Item;\n    fn get(&self) -> Self::Item<i32>;\n}\n";
        let tokens = compute(src, None);
        assert_ne!(kind_of(&tokens, src, 2, "Self"), token_type::NAMESPACE);
    }

    #[test]
    fn test_delta_encoding() {
        let tokens = vec![
            SemanticToken {
                line: 0,
                start_char: 0,
                length: 2,
                token_type: token_type::KEYWORD,
                modifiers: 0,
            },
            SemanticToken {
                line: 0,
                start_char: 3,
                length: 3,
                token_type: token_type::FUNCTION,
                modifiers: 0,
            },
            SemanticToken {
                line: 1,
                start_char: 4,
                length: 1,
                token_type: token_type::VARIABLE,
                modifiers: 0,
            },
        ];
        // Test source matching the token columns so re-encoding is a no-op.
        let src = "fn foo()\n    x\n";
        let data = delta_encode(&tokens, src, PositionEncoding::Utf16);
        assert_eq!(
            data,
            vec![
                0,
                0,
                2,
                token_type::KEYWORD,
                0, // first token
                0,
                3,
                3,
                token_type::FUNCTION,
                0, // same line, delta_start=3
                1,
                4,
                1,
                token_type::VARIABLE,
                0, // next line, start_char=4
            ]
        );
    }
}
