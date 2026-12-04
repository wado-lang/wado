// Lexer for Wado
// This module must be synchronized with syntax.rs (canonical syntax definition).
//
// The lexer is *resilient*: malformed input never aborts tokenisation. Every
// byte of the source is accounted for as a token, comment, whitespace,
// shebang, or data-section content, and lex errors are surfaced alongside a
// best-effort token stream via [`LexResult`]. The entry points are the free
// functions [`lex`] and [`lex_in`].

use std::borrow::Cow;
use std::sync::Arc;

use crate::ast::AstIdSpace;
use crate::comment::{Comment, CommentKind};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::elaborator::float_literal::FloatFormat;
use crate::escape;
use crate::primitive::PrimitiveType;
use crate::token;
use crate::token::{
    Delimiter, MAX_SOURCE_LEN, Position, Quote, Span, TemplateTokenPart, Token, TokenKind,
};

/// Whether `c` may open an identifier: `[a-zA-Z_]`.
pub fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// Whether `c` may follow the first character of an identifier: `[a-zA-Z0-9_]`.
pub fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether `s` is a Wado identifier: `[a-zA-Z_][a-zA-Z0-9_]*`, except `_`
/// alone, which is the wildcard.
pub fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    s != WILDCARD && chars.next().is_some_and(is_ident_start) && chars.all(is_ident_continue)
}

/// Whether `s` can name a variable: an identifier that lexes as one, or as a
/// keyword only some positions reserve.
pub fn is_binding_name(s: &str) -> bool {
    is_valid_ident(s) && TokenKind::from_keyword(s).is_none_or(|kw| kw.as_ident_name().is_some())
}

/// How deep an expression, a type or a pattern may nest. Source nobody writes
/// by hand is refused here rather than overflowing the stack of every
/// recursive pass after the parser.
pub const MAX_NESTING: u32 = 256;

/// The wildcard's spelling.
pub const WILDCARD: &str = "_";

/// `text` with every CRLF read as the LF it stands for, as Rust reads source.
pub(crate) fn normalize_line_breaks(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

/// Tokenise `source` as its own parse. See module docs for the recovery
/// contract.
pub fn lex(source: &str) -> LexResult {
    lex_in(source, AstIdSpace::next())
}

/// The kinds of `source`'s tokens, lexed only as far as the caller reads, for a
/// reader of a file's head that must not pay for the whole file.
pub fn token_kinds(source: &str) -> impl Iterator<Item = TokenKind> + '_ {
    let mut lexer = Lexer::new(source);
    lexer.skip_shebang();
    std::iter::from_fn(move || Some(lexer.next_token().kind).filter(|kind| *kind != TokenKind::Eof))
}

/// [`lex`] into an existing parse, for text that belongs to one already: a
/// template interpolation is part of the file its template sits in.
pub fn lex_in(source: &str, space: AstIdSpace) -> LexResult {
    Lexer::new(source).run().in_space(space)
}

/// Lex an interpolation's expression source, positioned on the file it came
/// from.
///
/// A `${…}` interior is scanned as a fragment, so every span it produces
/// starts at zero. `origin` is where the fragment's first byte sits in the
/// file; this shifts every span in the result back onto it — including the
/// origins a nested template recorded, which were relative to the fragment
/// too. `shebang` and `data_section` are text, not positions, and pass
/// through as the fragment lexer produced them.
///
/// The parser uses this to build the AST, and the highlighter to reach the
/// tokens inside an interpolation, which the outer template hides behind a
/// single [`TokenKind::TemplateStringLit`].
#[must_use]
pub fn lex_interpolation(source: &str, origin: Position, space: AstIdSpace) -> LexResult {
    let mut result = lex_in(source, space);
    for token in &mut result.tokens {
        token.span = rebase_span(token.span, origin);
        if let TokenKind::TemplateStringLit { parts, .. } = &mut token.kind {
            for part in parts {
                if let TemplateTokenPart::Interpolation { origin: nested, .. } = part {
                    *nested = rebase_position(*nested, origin);
                }
            }
        }
    }
    for error in result.errors.iter_mut().chain(&mut result.invalid_literals) {
        error.span = rebase_span(error.span, origin);
    }
    for comment in &mut result.comments {
        comment.span = rebase_span(comment.span, origin);
    }
    if let Some(span) = &mut result.data_section_span {
        *span = rebase_span(*span, origin);
    }
    result
}

/// Every comment in `source`, the ones inside template interpolations
/// included. [`lex`] hides those behind the template's single token, so a
/// caller comparing what a rewrite kept — the formatter's drop check — cannot
/// see them without descending.
#[must_use]
pub fn comments_deep(source: &str) -> Vec<Comment> {
    fn descend(tokens: &[Token], out: &mut Vec<Comment>) {
        for token in tokens {
            let TokenKind::TemplateStringLit { parts, .. } = &token.kind else {
                continue;
            };
            for part in parts {
                let TemplateTokenPart::Interpolation { expr, origin, .. } = part else {
                    continue;
                };
                let nested = lex_interpolation(expr, *origin, token.span.space);
                descend(&nested.tokens, out);
                out.extend(nested.comments);
            }
        }
    }
    let result = lex(source);
    let mut comments = result.comments;
    descend(&result.tokens, &mut comments);
    comments.sort_by_key(|c| c.span.start);
    comments
}

/// Move a fragment-relative position onto the file `origin` sits in. Only the
/// fragment's first line shares a line with `origin`, so only it shifts by the
/// origin's column.
#[must_use]
pub fn rebase_position(position: Position, origin: Position) -> Position {
    Position {
        offset: origin.offset + position.offset,
        line: origin.line + position.line - 1,
        column: if position.line == 1 {
            origin.column + position.column - 1
        } else {
            position.column
        },
    }
}

/// Rebase a span the same way [`rebase_position`] rebases a point.
#[must_use]
pub fn rebase_span(span: Span, origin: Position) -> Span {
    let (start, end) = span.bounds();
    rebase_position(start, origin)
        .span_to(rebase_position(end, origin))
        .in_space(span.space)
}

/// Bundle of tokens + recovered diagnostics + trivia returned by [`lex`].
#[derive(Debug)]
pub struct LexResult {
    /// The text lexed, which every span's byte offsets index unless
    /// [`lex_interpolation`] rebased them onto the enclosing file.
    pub source: Arc<str>,
    pub tokens: Vec<Token>,
    /// The errors that leave the token stream other than what the source means.
    pub errors: Vec<LexError>,
    /// The literals whose text denotes no value (a bad escape), each still one
    /// sound token, so a compile parses on past them and reports what follows.
    /// Those inside a template's holes are here too, where the outer lex saw them.
    pub invalid_literals: Vec<LexError>,
    pub comments: Vec<Comment>,
    pub shebang: Option<String>,
    pub data_section: Option<String>,
    /// The `__DATA__` marker through end of file, when there is one. The
    /// content is not Wado, so nothing downstream of the lexer carries a span
    /// for it; the highlighter needs one to say so.
    pub data_section_span: Option<Span>,
    /// The parse every span in here belongs to. [`crate::parser::Parser`] adopts
    /// it rather than drawing its own, so a module's `AstId`s and its spans name
    /// the same parse.
    pub space: AstIdSpace,
}

impl LexResult {
    /// Stamp `space` onto every span this run produced. One choke point covers
    /// the lot: nothing else here carries a position.
    fn in_space(mut self, space: AstIdSpace) -> Self {
        for token in &mut self.tokens {
            token.span = token.span.in_space(space);
        }
        for error in self.errors.iter_mut().chain(&mut self.invalid_literals) {
            error.span = error.span.in_space(space);
        }
        for comment in &mut self.comments {
            comment.span = comment.span.in_space(space);
        }
        if let Some(span) = &mut self.data_section_span {
            *span = span.in_space(space);
        }
        self.space = space;
        self
    }
}

/// What [`Lexer::collect_interpolation_source`] is currently inside of. Only
/// [`Scan::Code`] has structural characters; in a comment a `}` or a `:` is
/// just text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Scan {
    Code,
    LineComment,
    BlockComment,
}

pub(crate) struct Lexer<'a> {
    input: &'a str,
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
    pos: usize,
    line: usize,
    column: usize,
    /// Content of the __DATA__ section, if present
    data_section: Option<String>,
    /// The `__DATA__` marker through end of file, if present.
    data_section_span: Option<Span>,
    /// Collected comments (not discarded, for formatter use)
    comments: Vec<Comment>,
    /// Shebang line, if present (e.g., "#!/usr/bin/env wado")
    shebang: Option<String>,
    /// Recovered errors, in source order. Drained into [`LexResult::errors`].
    errors: Vec<LexError>,
    /// Drained into [`LexResult::invalid_literals`].
    invalid_literals: Vec<LexError>,
    /// How many templates enclose the hole being scanned.
    template_depth: u32,
}

/// Structured lexer error. Pair with [`LexError::span`] for source location.
#[derive(Debug, Clone)]
pub struct LexError {
    pub kind: LexErrorKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LexErrorKind {
    /// A character that does not begin any valid token. Paired with a
    /// [`TokenKind::Error`] in the token stream.
    UnexpectedChar(char),
    /// String literal lacking a closing `"`. Paired with a `StringLit`
    /// holding everything from the opening `"` to EOF.
    UnterminatedString,
    /// Template string (`` `...` ``) lacking its closing backtick.
    UnterminatedTemplateString,
    /// Character literal lacking its closing `'`.
    UnterminatedChar,
    /// Empty character literal (`''`).
    EmptyCharLiteral,
    /// Block comment (`/* ... */`) lacking its closing `*/`.
    UnterminatedBlockComment,
    /// `0x` with no following hex digit.
    MissingHexDigits,
    /// `0b` with no following binary digit.
    MissingBinaryDigits,
    /// `0o` with no following octal digit.
    MissingOctalDigits,
    /// Floating-point exponent (`e` / `E`) with no following digit.
    MissingExponentDigits,
    /// A numeric type's name written directly after a numeric literal (`255u8`,
    /// `255_u8`), with the literal and the name, where `literal as name` is
    /// what was meant. A literal takes no suffix.
    NumericSuffix { digits: String, name: String },
    /// Any other letters written directly after a numeric literal (`255_u9`,
    /// `1.5_i32`), with the literal and the letters.
    InvalidSuffix { digits: String, name: String },
    /// An `_` in a numeric literal that does not stand between two digits
    /// (`1_`, `1__0`, `0x_FF`, `1_.5`), holding the literal.
    MisplacedSeparator(String),
    /// A decimal digit the literal's radix lacks (`0b102`), with the kind of
    /// literal it sits in.
    InvalidRadixDigit { digit: char, literal: &'static str },
    /// A CR inside a literal that no LF follows.
    BareCarriageReturn,
    /// A well-delimited literal whose text denotes no value (a bad escape, a
    /// char literal of two characters), with why. The token stays sound.
    InvalidLiteral(String),
    /// A source past [`MAX_SOURCE_LEN`] bytes, which is lexed as empty.
    SourceTooLarge,
}

impl std::fmt::Display for LexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            LexErrorKind::UnexpectedChar(ch) => write!(f, "unexpected character: '{ch}'"),
            LexErrorKind::UnterminatedString => write!(f, "unterminated string literal"),
            LexErrorKind::UnterminatedTemplateString => write!(f, "unterminated template string"),
            LexErrorKind::UnterminatedChar => write!(f, "unterminated character literal"),
            LexErrorKind::EmptyCharLiteral => write!(f, "empty character literal"),
            LexErrorKind::UnterminatedBlockComment => write!(f, "unterminated block comment"),
            LexErrorKind::MissingHexDigits => write!(f, "expected hex digit after 0x"),
            LexErrorKind::MissingBinaryDigits => write!(f, "expected binary digit after 0b"),
            LexErrorKind::MissingOctalDigits => write!(f, "expected octal digit after 0o"),
            LexErrorKind::MissingExponentDigits => write!(f, "expected digit after exponent"),
            LexErrorKind::NumericSuffix { digits, name } => {
                write!(
                    f,
                    "a numeric literal takes no suffix: write `{digits} as {name}`"
                )
            }
            LexErrorKind::InvalidSuffix { digits, name } => {
                write!(
                    f,
                    "invalid suffix `{name}` on the numeric literal `{digits}`"
                )
            }
            LexErrorKind::MisplacedSeparator(text) => {
                write!(
                    f,
                    "an `_` in a numeric literal stands between two digits: `{text}`"
                )
            }
            LexErrorKind::InvalidRadixDigit { digit, literal } => {
                write!(f, "invalid digit `{digit}` in {literal}")
            }
            LexErrorKind::BareCarriageReturn => {
                write!(f, "a bare CR in a literal is not a line break; write `\\r`")
            }
            LexErrorKind::InvalidLiteral(why) => f.write_str(why),
            LexErrorKind::SourceTooLarge => {
                write!(f, "a source file holds at most {MAX_SOURCE_LEN} bytes")
            }
        }
    }
}

/// Whether a literal token's text denotes a value, and why not. A template's
/// holes are lexed again where they are parsed, so only its segments are here.
fn literal_value_check(kind: &TokenKind) -> Result<(), String> {
    match kind {
        TokenKind::StringLit { raw, quote } => escape::string_value(raw, *quote).map(drop),
        TokenKind::ByteStringLit { raw, quote } => escape::bytes_value(raw, *quote).map(drop),
        TokenKind::CharLit(raw) => escape::unescape_char(raw).map(drop),
        TokenKind::ByteCharLit(raw) => escape::unescape_byte(raw).map(drop),
        TokenKind::TemplateStringLit { parts, quote } => {
            parts.iter().try_for_each(|part| match part {
                TemplateTokenPart::Literal(text) => {
                    escape::template_segment_value(text, *quote).map(drop)
                }
                TemplateTokenPart::Interpolation { .. } => Ok(()),
            })
        }
        _ => Ok(()),
    }
}

/// Whether `digits as name`, written in `radix`, is the cast a suffix `name`
/// on `digits` meant: a valid literal cast to a numeric type it can become.
fn suffix_means_cast(digits: &str, name: &str, radix: Option<Radix>) -> bool {
    names_numeric_type(name)
        && separators_stand_between_digits(digits, radix)
        && !(has_decimal_point(digits) && names_integer_type(name))
}

/// Whether `name` spells a numeric type, which `as` gives a literal.
fn names_numeric_type(name: &str) -> bool {
    names_integer_type(name) || names_float_type(name)
}

/// Whether `name` spells a float type.
pub(crate) fn names_float_type(name: &str) -> bool {
    PrimitiveType::from_name(name).is_some_and(|p| FloatFormat::of(p).is_some())
}

/// Whether `name` spells an integer type, which a literal with a decimal point
/// never becomes.
fn names_integer_type(name: &str) -> bool {
    matches!(name, "i128" | "u128")
        || PrimitiveType::from_name(name).is_some_and(|p| p.int_range().is_some())
}

/// Whether every `_` in the numeric literal `text`, written in `radix`
/// (`None` for decimal), stands between two of its digits.
fn separators_stand_between_digits(text: &str, radix: Option<Radix>) -> bool {
    let is_digit = |ch: u8| {
        let ch = char::from(ch);
        radix.map_or(ch.is_ascii_digit(), |radix| radix.is_digit(ch))
    };
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(i, &ch)| {
        ch != b'_'
            || (i > 0
                && is_digit(bytes[i - 1])
                && bytes.get(i + 1).is_some_and(|&next| is_digit(next)))
    })
}

/// Whether a number literal is an `f64` where nothing expects a type: it has a
/// decimal point or an exponent, as in Rust.
pub(crate) fn defaults_to_float(repr: &str) -> bool {
    has_decimal_point(repr) || has_exponent(repr)
}

/// Whether a number literal has a decimal point, which keeps it from ever being
/// an integer.
pub(crate) fn has_decimal_point(repr: &str) -> bool {
    repr.contains('.')
}

/// Whether a number literal is a plain decimal integer, digits and `_` alone:
/// the half a decimal point would join.
pub(crate) fn is_decimal_integer(repr: &str) -> bool {
    repr.starts_with(|c: char| c.is_ascii_digit())
        && repr.chars().all(|c| c.is_ascii_digit() || c == '_')
}

/// Whether a number literal has an exponent. A hex literal has none: its `e`
/// is a digit.
fn has_exponent(repr: &str) -> bool {
    !is_hex_literal(repr) && repr.contains(['e', 'E'])
}

/// Whether a number literal, negated or not, is written in hex.
pub(crate) fn is_hex_literal(repr: &str) -> bool {
    let unsigned = repr.trim_prefix('-');
    unsigned.starts_with("0x") || unsigned.starts_with("0X")
}

/// The base a prefixed integer literal is written in.
#[derive(Clone, Copy)]
enum Radix {
    Hex,
    Binary,
    Octal,
}

impl Radix {
    fn is_digit(self, ch: char) -> bool {
        match self {
            Self::Hex => ch.is_ascii_hexdigit(),
            Self::Binary => matches!(ch, '0' | '1'),
            Self::Octal => ('0'..='7').contains(&ch),
        }
    }

    fn missing_digits(self) -> LexErrorKind {
        match self {
            Self::Hex => LexErrorKind::MissingHexDigits,
            Self::Binary => LexErrorKind::MissingBinaryDigits,
            Self::Octal => LexErrorKind::MissingOctalDigits,
        }
    }

    fn literal(self) -> &'static str {
        match self {
            Self::Hex => "a hex literal",
            Self::Binary => "a binary literal",
            Self::Octal => "an octal literal",
        }
    }
}

impl LexError {
    /// The diagnostic for this error, attributed to `file` when the caller
    /// knows one.
    pub fn diagnostic(&self, file: Option<&str>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            code: Code::InvalidSyntax,
            message: format!("lexer error: {self}"),
            span: Some(DiagnosticSpan::from_span(&self.span, file)),
        }
    }
}

impl From<LexError> for Diagnostic {
    fn from(e: LexError) -> Self {
        e.diagnostic(None)
    }
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        let mut errors = Vec::new();
        let input = if input.len() > MAX_SOURCE_LEN {
            errors.push(LexError {
                kind: LexErrorKind::SourceTooLarge,
                span: Span::default(),
            });
            ""
        } else {
            input
        };
        Self {
            input,
            chars: input.char_indices().peekable(),
            pos: 0,
            line: 1,
            column: 1,
            data_section: None,
            data_section_span: None,
            comments: Vec::new(),
            shebang: None,
            errors,
            invalid_literals: Vec::new(),
            template_depth: 0,
        }
    }

    /// Record `kind`'s text as an invalid literal at `span`, unless an error
    /// was recovered since `errors` counted them: a literal already in error
    /// reports that one, not what its text lacks.
    fn check_literal(&mut self, errors: usize, kind: &TokenKind, span: Span) {
        if self.errors.len() == errors
            && let Err(why) = literal_value_check(kind)
        {
            self.invalid_literals.push(LexError {
                kind: LexErrorKind::InvalidLiteral(why),
                span,
            });
        }
    }

    /// Drive the lexer to completion and return the bundled [`LexResult`].
    fn run(mut self) -> LexResult {
        self.skip_shebang();

        let mut tokens = Vec::new();
        loop {
            let errors = self.errors.len();
            let token = self.next_token();
            self.check_literal(errors, &token.kind, token.span);
            let is_eof = token.kind == TokenKind::Eof;
            tokens.push(token);
            if is_eof {
                break;
            }
        }

        LexResult {
            source: Arc::from(self.input),
            tokens,
            errors: self.errors,
            invalid_literals: self.invalid_literals,
            comments: self.comments,
            shebang: self.shebang,
            data_section: self.data_section,
            data_section_span: self.data_section_span,
            space: AstIdSpace::FRESH,
        }
    }

    /// The cursor as a [`Position`], for scans that must anchor their spans
    /// before the dispatch consumed a prefix.
    fn position(&self) -> Position {
        Position {
            offset: self.pos,
            line: self.line,
            column: self.column,
        }
    }

    /// Build a span from a saved start position to the current cursor.
    /// Captures `(start, self.pos, start_line, start_column, self.line,
    /// self.column)` — the recurring pattern at every error site and every
    /// closing-token site.
    fn span_from(&self, start: usize, start_line: usize, start_column: usize) -> Span {
        Span::with_end(
            start,
            self.pos,
            start_line,
            start_column,
            self.line,
            self.column,
        )
    }

    fn next_token(&mut self) -> Token {
        self.skip_whitespace_and_comments();

        let start = self.pos;
        let start_line = self.line;
        let start_column = self.column;

        let Some((_, ch)) = self.peek() else {
            return Token::new(
                TokenKind::Eof,
                Span::new(start, start, start_line, start_column),
            );
        };

        if let Some(kind) = self.lex_literal(|lexer, quote| Some(lexer.lex_template_string(quote)))
        {
            return Token::new(kind, self.span_from(start, start_line, start_column));
        }
        let kind = match ch {
            // Identifiers and keywords
            c if is_ident_start(c) => self.lex_ident_or_keyword(),

            // Numbers
            '0'..='9' => self.lex_number(),

            // Punctuation and operators
            '(' => {
                self.advance();
                TokenKind::LParen
            }
            ')' => {
                self.advance();
                TokenKind::RParen
            }
            '{' => {
                self.advance();
                TokenKind::LBrace
            }
            '}' => {
                self.advance();
                TokenKind::RBrace
            }
            '[' => {
                self.advance();
                TokenKind::LBracket
            }
            ']' => {
                self.advance();
                TokenKind::RBracket
            }
            ',' => {
                self.advance();
                TokenKind::Comma
            }
            ';' => {
                self.advance();
                TokenKind::Semicolon
            }
            '.' => {
                self.advance();
                if self.peek_char() == Some('.') {
                    self.advance();
                    match self.peek_char() {
                        Some('.') => {
                            self.advance();
                            TokenKind::DotDotDot
                        }
                        Some('<') => {
                            self.advance();
                            TokenKind::DotDotLt
                        }
                        Some('=') => {
                            self.advance();
                            TokenKind::DotDotEq
                        }
                        _ => TokenKind::DotDot,
                    }
                } else {
                    TokenKind::Dot
                }
            }
            '?' => {
                self.advance();
                TokenKind::Question
            }
            ':' => {
                self.advance();
                if self.peek_char() == Some(':') {
                    self.advance();
                    TokenKind::ColonColon
                } else {
                    TokenKind::Colon
                }
            }
            '-' => {
                self.advance();
                match self.peek_char() {
                    Some('>') => {
                        self.advance();
                        TokenKind::Arrow
                    }
                    Some('=') => {
                        self.advance();
                        TokenKind::MinusEq
                    }
                    _ => TokenKind::Minus,
                }
            }
            '=' => {
                self.advance();
                match self.peek_char() {
                    Some('=') => {
                        self.advance();
                        TokenKind::EqEq
                    }
                    Some('>') => {
                        self.advance();
                        TokenKind::FatArrow
                    }
                    _ => TokenKind::Eq,
                }
            }
            '!' => {
                self.advance();
                if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::NotEq
                } else {
                    TokenKind::Not
                }
            }
            '<' => {
                self.advance();
                match self.peek_char() {
                    Some('=') => {
                        self.advance();
                        TokenKind::LtEq
                    }
                    Some('<') => {
                        self.advance();
                        if self.peek_char() == Some('=') {
                            self.advance();
                            TokenKind::ShlEq
                        } else {
                            TokenKind::LtLt
                        }
                    }
                    _ => TokenKind::Lt,
                }
            }
            '>' => {
                self.advance();
                match self.peek_char() {
                    Some('=') => {
                        self.advance();
                        TokenKind::GtEq
                    }
                    Some('>') => {
                        self.advance();
                        if self.peek_char() == Some('=') {
                            self.advance();
                            TokenKind::ShrEq
                        } else {
                            TokenKind::GtGt
                        }
                    }
                    _ => TokenKind::Gt,
                }
            }
            '^' => {
                self.advance();
                if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::CaretEq
                } else {
                    TokenKind::Caret
                }
            }
            '~' => {
                self.advance();
                TokenKind::Tilde
            }
            '+' => {
                self.advance();
                if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::PlusEq
                } else {
                    TokenKind::Plus
                }
            }
            '*' => {
                self.advance();
                if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::StarEq
                } else {
                    TokenKind::Star
                }
            }
            '/' => {
                self.advance();
                if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::SlashEq
                } else {
                    TokenKind::Slash
                }
            }
            '%' => {
                self.advance();
                if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::PercentEq
                } else {
                    TokenKind::Percent
                }
            }
            '|' => {
                self.advance();
                match self.peek_char() {
                    Some('|') => {
                        self.advance();
                        TokenKind::Or
                    }
                    Some('=') => {
                        self.advance();
                        TokenKind::PipeEq
                    }
                    _ => TokenKind::Pipe,
                }
            }
            '&' => {
                self.advance();
                match self.peek_char() {
                    Some('&') => {
                        self.advance();
                        TokenKind::And
                    }
                    Some('=') => {
                        self.advance();
                        TokenKind::AmpEq
                    }
                    _ => TokenKind::Ampersand,
                }
            }
            '#' => {
                self.advance();
                TokenKind::Hash
            }

            _ => {
                // Unrecognised character: consume it, record an error, and
                // emit a `TokenKind::Error` so the source text is preserved
                // for span lookup and LSP semantic-token rendering.
                self.advance();
                let span = self.span_from(start, start_line, start_column);
                self.errors.push(LexError {
                    kind: LexErrorKind::UnexpectedChar(ch),
                    span,
                });
                TokenKind::Error(self.input[start..self.pos].to_string())
            }
        };

        Token::new(kind, self.span_from(start, start_line, start_column))
    }

    fn peek(&mut self) -> Option<(usize, char)> {
        self.chars.peek().copied()
    }

    fn peek_char(&mut self) -> Option<char> {
        self.chars.peek().map(|(_, c)| *c)
    }

    fn advance(&mut self) -> Option<char> {
        if let Some((pos, ch)) = self.chars.next() {
            self.pos = pos + ch.len_utf8();
            if ch == '\n' {
                self.line += 1;
                self.column = 1;
            } else {
                self.column += 1;
            }
            Some(ch)
        } else {
            None
        }
    }

    /// Advance over the characters `accept` holds for, stopping before the
    /// first it does not.
    fn advance_while(&mut self, accept: impl Fn(char) -> bool) {
        while let Some((_, ch)) = self.peek() {
            if !accept(ch) {
                break;
            }
            self.advance();
        }
    }

    /// Skip shebang line if present at the very beginning of the file.
    /// Shebang is only valid at position 0 and starts with `#!`.
    /// Note: `#![` is an inner attribute, not a shebang.
    fn skip_shebang(&mut self) {
        // Shebang is only valid at the very beginning of the file
        if self.pos != 0 {
            return;
        }

        // Check for #! but not #![ (inner attribute)
        let remaining = &self.input[self.pos..];
        if !remaining.starts_with("#!") || remaining.starts_with("#![") {
            return;
        }

        // Find the end of the shebang line
        let start = self.pos;
        self.advance_while(|ch| ch != '\n');

        // Store the shebang line (without trailing newline)
        self.shebang = Some(self.input[start..self.pos].to_string());

        // Skip the newline
        if let Some((_, '\n')) = self.peek() {
            self.advance();
        }
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            self.advance_while(|ch| ch.is_ascii_whitespace());

            // Check for __DATA__ at the start of a line
            if self.column == 1 && self.check_data_section() {
                return;
            }

            // Check for comments
            if let Some((_, '/')) = self.peek() {
                let mut chars = self.chars.clone();
                chars.next();
                match chars.peek() {
                    Some((_, '/')) => {
                        // Line comment - collect instead of discard
                        let comment = self.lex_line_comment();
                        self.comments.push(comment);
                        continue;
                    }
                    Some((_, '*')) => {
                        // Block comment — always returns a comment, even if
                        // unterminated. The error (if any) was already pushed
                        // into `self.errors` by `lex_block_comment`.
                        let comment = self.lex_block_comment();
                        self.comments.push(comment);
                        continue;
                    }
                    _ => {}
                }
            }

            break;
        }
    }

    fn lex_line_comment(&mut self) -> Comment {
        let start = self.pos;
        let start_line = self.line;
        let start_column = self.column;

        self.advance(); // first /
        self.advance(); // second /

        // Detect doc comment kinds: `///` or `//!`
        let kind = match self.peek_char() {
            // `///` but not `////` (which is a regular comment)
            Some('/') if self.input.get(self.pos + 1..self.pos + 2) != Some("/") => {
                self.advance(); // skip the third `/`
                CommentKind::DocLine
            }
            Some('!') => {
                self.advance(); // skip the `!`
                CommentKind::ModuleDoc
            }
            _ => CommentKind::Line,
        };

        let text_start = self.pos;
        self.advance_while(|ch| ch != '\n');

        let line = &self.input[text_start..self.pos];
        // Only the CR of a CRLF ends the line; a bare one is the comment's text.
        let text = match self.peek_char() {
            Some('\n') => line.trim_suffix('\r'),
            _ => line,
        }
        .to_string();

        Comment {
            text,
            kind,
            span: self.span_from(start, start_line, start_column),
        }
    }

    /// Lex a block comment. Always returns the comment (possibly unterminated
    /// to EOF) and records a [`LexErrorKind::UnterminatedBlockComment`] error
    /// when no closing `*/` was found.
    fn lex_block_comment(&mut self) -> Comment {
        let start = self.pos;
        let start_line = self.line;
        let start_column = self.column;

        self.advance(); // /
        self.advance(); // *

        let text_start = self.pos;
        loop {
            match self.peek() {
                None => {
                    let span = self.span_from(start, start_line, start_column);
                    self.errors.push(LexError {
                        kind: LexErrorKind::UnterminatedBlockComment,
                        span,
                    });
                    let text =
                        normalize_line_breaks(&self.input[text_start..self.pos]).into_owned();
                    return Comment {
                        text,
                        kind: CommentKind::Block,
                        span,
                    };
                }
                Some((_, '*')) => {
                    self.advance();
                    if self.peek_char() == Some('/') {
                        let text_end = self.pos - 1; // before the *
                        self.advance(); // consume /
                        let text =
                            normalize_line_breaks(&self.input[text_start..text_end]).into_owned();
                        return Comment {
                            text,
                            kind: CommentKind::Block,
                            span: self.span_from(start, start_line, start_column),
                        };
                    }
                }
                Some(_) => {
                    self.advance();
                }
            }
        }
    }

    /// Check if we're at __DATA__ marker and capture the data section if so.
    /// __DATA__ must be on its own line (^__DATA__$), followed by newline or EOF.
    /// Returns true if __DATA__ was found and processed.
    fn check_data_section(&mut self) -> bool {
        const DATA_MARKER: &str = "__DATA__";

        // Check if we have enough characters and they match __DATA__
        let remaining = &self.input[self.pos..];
        if !remaining.starts_with(DATA_MARKER) {
            return false;
        }

        let after_marker = &remaining[DATA_MARKER.len()..];
        // A bare CR is no line break, so it does not end the marker's line.
        if !(after_marker.is_empty()
            || after_marker.starts_with('\n')
            || after_marker.starts_with("\r\n"))
        {
            return false;
        }

        // Found __DATA__ marker - consume it
        let marker_start = self.pos;
        let marker_line = self.line;
        let marker_column = self.column;
        for _ in 0..DATA_MARKER.len() {
            self.advance();
        }

        // Skip to the end of the __DATA__ line (consume the newline)
        while let Some((_, ch)) = self.peek() {
            self.advance();
            if ch == '\n' {
                break;
            }
        }

        self.data_section = Some(normalize_line_breaks(&self.input[self.pos..]).into_owned());

        // Move position to end of input
        while self.advance().is_some() {}

        self.data_section_span = Some(self.span_from(marker_start, marker_line, marker_column));
        true
    }

    fn lex_ident_or_keyword(&mut self) -> TokenKind {
        let start = self.pos;

        self.advance_while(is_ident_continue);

        let text = &self.input[start..self.pos];

        if text == WILDCARD {
            return TokenKind::Underscore;
        }
        // The keyword set is generated from `crate::syntax::KEYWORDS`.
        // Contextual keywords ("test", "do", "resume") are intentionally absent
        // — the parser recognises them positionally, so they lex as identifiers.
        TokenKind::from_keyword(text).unwrap_or_else(|| TokenKind::Ident(text.to_string()))
    }

    fn lex_number(&mut self) -> TokenKind {
        let start = self.pos;
        let start_line = self.line;
        let start_column = self.column;

        // Check for hex, binary, or octal prefix
        if self.peek_char() == Some('0') {
            self.advance();
            match self.peek_char() {
                Some('x' | 'X') => {
                    self.advance();
                    return self.lex_radix_number(start, start_line, start_column, Radix::Hex);
                }
                Some('b' | 'B') => {
                    self.advance();
                    return self.lex_radix_number(start, start_line, start_column, Radix::Binary);
                }
                Some('o' | 'O') => {
                    self.advance();
                    return self.lex_radix_number(start, start_line, start_column, Radix::Octal);
                }
                _ => {
                    // Continue with decimal (could be 0, 0.5, etc.)
                }
            }
        }

        // Consume decimal digits and underscores
        self.advance_while(|ch| ch.is_ascii_digit() || ch == '_');

        // A decimal point continues the literal only before a digit, as in
        // Rust: `t.0._1` is a field `_1` of `t.0`.
        if self.peek_char() == Some('.') {
            let mut chars = self.chars.clone();
            chars.next();
            if chars.next().is_some_and(|(_, ch)| ch.is_ascii_digit()) {
                self.advance(); // consume '.'
                self.advance_while(|ch| ch.is_ascii_digit() || ch == '_');
            }
        }

        // An exponent with no digit is an error. The partial `NumberLit` (`1e`)
        // is still emitted, so the parse recovers.
        let mut error = None;
        if let Some('e' | 'E') = self.peek_char() {
            self.advance();
            if let Some('+' | '-') = self.peek_char() {
                self.advance();
            }
            let exponent_start = self.pos;
            self.advance_while(|ch| ch.is_ascii_digit() || ch == '_');
            if !self.input[exponent_start..self.pos].contains(|ch: char| ch.is_ascii_digit()) {
                error = Some(LexErrorKind::MissingExponentDigits);
            }
        }

        self.finish_number(start, start_line, start_column, None, error)
    }

    /// Return the token of the numeric literal lexed from `start`, written in
    /// `radix` (`None` for decimal), and report its first error: `error`, which
    /// the caller found, or else a suffix or a misplaced `_`. Letters written
    /// directly after it are an error whatever they spell, so `255_u9` is
    /// reported rather than read as a number followed by a name, and they are
    /// left out of the token.
    fn finish_number(
        &mut self,
        start: usize,
        start_line: usize,
        start_column: usize,
        radix: Option<Radix>,
        error: Option<LexErrorKind>,
    ) -> TokenKind {
        let digits_end = self.pos;
        self.advance_while(is_ident_continue);
        let text = &self.input[start..digits_end];
        let name = &self.input[digits_end..self.pos];
        // `255_u8` spells the `_` as part of its suffix.
        let digits = if name.is_empty() {
            text
        } else {
            text.trim_end_matches('_')
        };
        let error = error.or_else(|| {
            if !name.is_empty() {
                let [digits, name] = [digits, name].map(str::to_string);
                Some(if suffix_means_cast(&digits, &name, radix) {
                    LexErrorKind::NumericSuffix { digits, name }
                } else {
                    LexErrorKind::InvalidSuffix { digits, name }
                })
            } else if !separators_stand_between_digits(text, radix) {
                Some(LexErrorKind::MisplacedSeparator(text.to_string()))
            } else {
                None
            }
        });
        if let Some(kind) = error {
            self.errors.push(LexError {
                kind,
                span: self.span_from(start, start_line, start_column),
            });
        }
        TokenKind::NumberLit(digits.to_string())
    }

    /// Lex the digits of a hex, binary or octal literal after its prefix. With
    /// no digit there is no literal to suffix, so what follows lexes on its own.
    /// A decimal digit the radix lacks is reported as one, not read as the
    /// start of a suffix.
    fn lex_radix_number(
        &mut self,
        start: usize,
        start_line: usize,
        start_column: usize,
        radix: Radix,
    ) -> TokenKind {
        let digit_start = self.pos;

        self.advance_while(|ch| radix.is_digit(ch) || ch == '_');

        if self.pos == digit_start {
            self.errors.push(LexError {
                kind: radix.missing_digits(),
                span: self.span_from(start, start_line, start_column),
            });
            return TokenKind::NumberLit(self.input[start..self.pos].to_string());
        }

        let error = self.peek_char().filter(char::is_ascii_digit).map(|digit| {
            self.advance_while(|ch| ch.is_ascii_digit() || ch == '_');
            LexErrorKind::InvalidRadixDigit {
                digit,
                literal: radix.literal(),
            }
        });

        self.finish_number(start, start_line, start_column, Some(radix), error)
    }

    fn lex_string(&mut self, quote: Quote) -> TokenKind {
        let raw = self.scan_string_body(quote);
        TokenKind::StringLit { raw, quote }
    }

    /// Lex a byte-string literal `b"..."`. The leading `b` is still pending
    /// (dispatched here because a quote or a raw opener follows, so it cannot
    /// be an identifier). Same scan as a string; lowers to `List<u8>`.
    fn lex_byte_string(&mut self, quote: Quote) -> TokenKind {
        let raw = self.scan_string_body(quote);
        TokenKind::ByteStringLit { raw, quote }
    }

    /// The text of a `"`-delimited literal from its first character, prefix
    /// included, through its closer.
    fn scan_string_body(&mut self, quote: Quote) -> String {
        let start = self.pos;
        let start_line = self.line;
        let start_column = self.column;
        let prefix = usize::from(self.peek_char() == Some('b'));
        self.advance_n(prefix + quote.hash_count() + 1); // through the opening quote
        match quote {
            Quote::Cooked => self.scan_quoted_raw(start, start_line, start_column),
            Quote::Raw { hashes } => self.scan_raw_quoted(hashes, start, start_line, start_column),
        }
    }

    /// The text of a raw string as written, its closer consumed.
    fn scan_raw_quoted(
        &mut self,
        hashes: usize,
        start: usize,
        start_line: usize,
        start_column: usize,
    ) -> String {
        let mut text = String::new();
        loop {
            match self.peek() {
                None => {
                    self.errors.push(LexError {
                        kind: LexErrorKind::UnterminatedString,
                        span: self.span_from(start, start_line, start_column),
                    });
                    return text;
                }
                Some(_) => {
                    if self.scan_text_char(Delimiter::Quote, hashes, &mut text) {
                        return text;
                    }
                }
            }
        }
    }

    /// Consume the character at the cursor, a literal's text or its closer
    /// (`delimiter` and `hashes` `#`s), appending text as written but for its
    /// line breaks. A cooked literal's escapes are scanned before this.
    /// Returns whether it closed.
    fn scan_text_char(&mut self, delimiter: Delimiter, hashes: usize, text: &mut String) -> bool {
        match self.peek() {
            Some((_, ch)) if ch == delimiter.char() => {
                self.advance();
                if self.at_hashes(hashes) {
                    self.advance_n(hashes);
                    return true;
                }
                text.push(ch);
            }
            Some((_, '\r')) => {
                if self.advance_literal_cr() {
                    text.push('\n');
                }
            }
            Some((_, ch)) => {
                self.advance();
                text.push(ch);
            }
            None => unreachable!("the caller handles the end of input"),
        }
        false
    }

    /// Scan the raw content of a `"`-quoted literal up to and including the
    /// closing quote, with the opening quote already consumed. Escape sequences
    /// are skipped (not interpreted); the returned text is the source between
    /// the quotes. `start*` locate the opening quote for the unterminated-error
    /// span. Multi-line literals are legal, so EOF is the only recovery.
    fn scan_quoted_raw(&mut self, start: usize, start_line: usize, start_column: usize) -> String {
        let content_start = self.pos;
        loop {
            match self.peek() {
                None => {
                    self.errors.push(LexError {
                        kind: LexErrorKind::UnterminatedString,
                        span: self.span_from(start, start_line, start_column),
                    });
                    return normalize_line_breaks(&self.input[content_start..self.pos])
                        .into_owned();
                }
                Some((_, '"')) => {
                    let content_end = self.pos;
                    self.advance();
                    return normalize_line_breaks(&self.input[content_start..content_end])
                        .into_owned();
                }
                Some((_, '\\')) => {
                    self.advance();
                    self.skip_escape();
                }
                Some((_, '\r')) => {
                    self.advance_literal_cr();
                }
                Some(_) => {
                    self.advance();
                }
            }
        }
    }

    /// Advance past a CR inside a literal and the LF after it, answering
    /// whether there was one. A CR reads as the line break of a CRLF and is an
    /// error anywhere else, as in Rust.
    fn advance_literal_cr(&mut self) -> bool {
        let Position {
            offset,
            line,
            column,
        } = self.position();
        self.advance();
        if self.peek_char() == Some('\n') {
            self.advance();
            return true;
        }
        self.errors.push(LexError {
            kind: LexErrorKind::BareCarriageReturn,
            span: self.span_from(offset, line, column),
        });
        false
    }

    /// Peek the character after the current one without consuming.
    fn peek_second(&self) -> Option<char> {
        let mut it = self.chars.clone();
        it.next();
        it.peek().map(|&(_, c)| c)
    }

    /// Advance past one escape sequence (after the leading `\` has been
    /// consumed), shared by string, char and template literals. Scanning only:
    /// a malformed escape stops at the first character that cannot belong to
    /// it, so the closing delimiter is never swallowed and the unescaper is
    /// left to report the real error.
    fn skip_escape(&mut self) {
        match self.peek_char() {
            Some('x') => {
                self.advance();
                self.skip_hex_digits(2);
            }
            Some('u') => {
                self.advance();
                if self.peek_char() == Some('{') {
                    self.advance();
                    self.skip_hex_digits(usize::MAX);
                    if self.peek_char() == Some('}') {
                        self.advance();
                    }
                } else {
                    self.skip_hex_digits(4);
                }
            }
            // A CRLF is one line break, which the unescaper reports.
            Some('\r') => {
                self.advance_literal_cr();
            }
            Some(_) => {
                self.advance();
            }
            None => {}
        }
    }

    fn skip_hex_digits(&mut self, max: usize) {
        for _ in 0..max {
            match self.peek_char() {
                Some(c) if c.is_ascii_hexdigit() => {
                    self.advance();
                }
                _ => break,
            }
        }
    }

    /// The run of `#`s `skip` bytes past the cursor, with the raw literal's
    /// delimiter that follows it. `None` where no delimiter follows.
    fn hash_run_then_delimiter(&self, skip: usize) -> Option<(usize, Delimiter)> {
        let rest = &self.input.as_bytes()[self.pos + skip..];
        let hashes = rest.iter().take_while(|&&b| b == b'#').count();
        match rest.get(hashes) {
            Some(b'`') => Some((hashes, Delimiter::Backtick)),
            Some(b'"') => Some((hashes, Delimiter::Quote)),
            _ => None,
        }
    }

    /// Whether the `hashes` characters after the cursor are all `#`.
    fn at_hashes(&self, hashes: usize) -> bool {
        self.input.as_bytes()[self.pos..]
            .get(..hashes)
            .is_some_and(|run| run.iter().all(|&b| b == b'#'))
    }

    fn advance_n(&mut self, n: usize) {
        for _ in 0..n {
            self.advance();
        }
    }

    fn lex_template_string(&mut self, quote: Quote) -> TokenKind {
        let start = self.pos;
        let start_line = self.line;
        let start_column = self.column;

        let hashes = quote.hash_count();
        self.advance_n(hashes + 1); // the opening `#`s and backtick

        let mut parts = Vec::new();
        let mut current_literal = String::new();

        loop {
            match self.peek() {
                None => {
                    self.errors.push(LexError {
                        kind: LexErrorKind::UnterminatedTemplateString,
                        span: self.span_from(start, start_line, start_column),
                    });
                    if !current_literal.is_empty() {
                        parts.push(TemplateTokenPart::Literal(current_literal));
                    }
                    return TokenKind::TemplateStringLit { parts, quote };
                }
                Some((_, '\\')) if quote == Quote::Cooked => {
                    // Scanned by the shared rules, copied verbatim: the
                    // segment stays raw for the elaborator's unescaper.
                    let escape_start = self.pos;
                    self.advance();
                    self.skip_escape();
                    current_literal
                        .push_str(&normalize_line_breaks(&self.input[escape_start..self.pos]));
                }
                Some((_, '$')) => {
                    self.advance(); // consume `$`
                    if self.peek_char() != Some('{') {
                        // A lone `$` is a literal; only `${` opens an interpolation.
                        current_literal.push('$');
                        continue;
                    }
                    self.advance(); // consume `{`
                    if !current_literal.is_empty() {
                        parts.push(TemplateTokenPart::Literal(std::mem::take(
                            &mut current_literal,
                        )));
                    }
                    // Taken before the scan: the cursor sits on the first byte
                    // of the expression, which is where the parser's re-lex of
                    // it has to be anchored.
                    let origin = token::Position {
                        offset: self.pos,
                        line: self.line,
                        column: self.column,
                    };
                    let (interp_expr, interp_format, hit_eof) =
                        self.collect_interpolation_source(start, start_line, start_column);
                    parts.push(TemplateTokenPart::Interpolation {
                        expr: interp_expr,
                        format: interp_format,
                        origin,
                    });
                    if hit_eof {
                        // Outer template terminated mid-interpolation. The
                        // error was already recorded; surface whatever parts
                        // we have so the parser still sees a TemplateString.
                        return TokenKind::TemplateStringLit { parts, quote };
                    }
                }
                Some(_) => {
                    if self.scan_text_char(Delimiter::Backtick, hashes, &mut current_literal) {
                        break;
                    }
                }
            }
        }

        if !current_literal.is_empty() {
            parts.push(TemplateTokenPart::Literal(current_literal));
        }

        TokenKind::TemplateStringLit { parts, quote }
    }

    /// Collect an interpolation, split into expression source and optional format
    /// specifier — the text after the first top-level `:`. Called after the
    /// opening `{` and consuming through the closing `}`. A true `hit_eof` in
    /// the result means the template was truncated and an error recorded.
    ///
    /// A brace matcher, not a second lexer: it finds where the interpolation
    /// ends and where its specifier starts, and hands the text between verbatim
    /// to [`Parser::parse_interpolation_expr`], which lexes it properly. What it
    /// must get right is which characters are *structural* — a `}` inside a
    /// literal or a comment is not the closing one. A literal is skipped by
    /// the scanner that lexes it, so a nested template's holes nest too.
    fn collect_interpolation_source(
        &mut self,
        start: usize,
        start_line: usize,
        start_column: usize,
    ) -> (String, Option<String>, bool) {
        // Append to the format buffer once the specifier `:` is seen, else to
        // the expression buffer.
        fn push(expr: &mut String, format: &mut Option<String>, ch: char) {
            match format {
                Some(f) => f.push(ch),
                None => expr.push(ch),
            }
        }

        /// Undo a [`push`] of a character that turned out to be a delimiter.
        fn pop(expr: &mut String, format: &mut Option<String>) {
            match format {
                Some(f) => f.pop(),
                None => expr.pop(),
            };
        }

        let mut expr = String::new();
        let mut format: Option<String> = None;
        let mut brace_depth = 1u32;
        let mut paren_depth = 0u32;
        let mut bracket_depth = 0u32;
        let mut scan = Scan::Code;

        loop {
            if self.peek().is_none() {
                // EOF anywhere in here — a line comment's own end included —
                // means the interpolation, and so the template, never closed.
                self.errors.push(LexError {
                    kind: LexErrorKind::UnterminatedTemplateString,
                    span: self.span_from(start, start_line, start_column),
                });
                return (expr, format, true);
            }
            if scan == Scan::Code
                && let Some(literal) = self.skip_nested_literal()
            {
                for ch in literal.chars() {
                    push(&mut expr, &mut format, ch);
                }
                continue;
            }
            // A word is read whole, so a `b` inside it opens no byte literal.
            if scan == Scan::Code && self.peek_char().is_some_and(is_ident_continue) {
                let word_start = self.pos;
                self.advance_while(is_ident_continue);
                for ch in self.input[word_start..self.pos].chars() {
                    push(&mut expr, &mut format, ch);
                }
                continue;
            }
            let ch = self.advance().expect("the cursor is on a character");
            push(&mut expr, &mut format, ch);

            match scan {
                Scan::LineComment => {
                    if ch == '\n' {
                        scan = Scan::Code;
                    }
                    continue;
                }
                Scan::BlockComment => {
                    if ch == '*' && self.peek_char() == Some('/') {
                        self.advance();
                        push(&mut expr, &mut format, '/');
                        scan = Scan::Code;
                    }
                    continue;
                }
                Scan::Code => {}
            }

            match ch {
                '/' => match self.peek_char() {
                    Some('/') => {
                        self.advance();
                        push(&mut expr, &mut format, '/');
                        scan = Scan::LineComment;
                    }
                    Some('*') => {
                        self.advance();
                        push(&mut expr, &mut format, '*');
                        scan = Scan::BlockComment;
                    }
                    _ => {}
                },
                '{' => brace_depth += 1,
                '}' => {
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        // The `}` is the delimiter, not content.
                        pop(&mut expr, &mut format);
                        return (expr, format, false);
                    }
                }
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                '[' => bracket_depth += 1,
                ']' => bracket_depth = bracket_depth.saturating_sub(1),
                ':' if format.is_none()
                    && brace_depth == 1
                    && paren_depth == 0
                    && bracket_depth == 0 =>
                {
                    if self.peek_char() == Some(':') {
                        // `::` scope resolution, not a specifier separator.
                        self.advance();
                        expr.push(':');
                    } else {
                        // Everything after this top-level `:` is the specifier.
                        expr.pop();
                        format = Some(String::new());
                    }
                }
                _ => {}
            }
        }
    }

    /// Consume the literal starting at the cursor, if one does, returning its
    /// source. Wado has no lifetimes, so `'` always opens a char literal.
    fn skip_nested_literal(&mut self) -> Option<&'a str> {
        let open = self.position();
        let before = self.pos;
        let errors = self.errors.len();
        let template = |lexer: &mut Self, quote| {
            // Past the bound the rest is scanned as code and the hole may close
            // early; the parser refuses that depth before it reads the hole.
            if lexer.template_depth == MAX_NESTING {
                return None;
            }
            lexer.template_depth += 1;
            let kind = lexer.lex_template_string(quote);
            lexer.template_depth -= 1;
            Some(kind)
        };
        let kind = self.lex_literal(template)?;
        let span = self.span_from(open.offset, open.line, open.column);
        self.check_literal(errors, &kind, span);
        // The parser lexes the hole's source again, and reports its errors
        // then. An invalid literal stays, since that lex does not report it.
        self.errors.truncate(errors);
        Some(&self.input[before..self.pos])
    }

    /// Lex the literal starting at the cursor, if one does. `template` lexes a
    /// template string, or declines to, leaving the cursor where it was.
    fn lex_literal(
        &mut self,
        template: impl FnOnce(&mut Self, Quote) -> Option<TokenKind>,
    ) -> Option<TokenKind> {
        match self.peek_char()? {
            // Before any identifier rule, so the `b` is no identifier.
            'b' if self.peek_second() == Some('"') => Some(self.lex_byte_string(Quote::Cooked)),
            'b' if let Some((hashes, Delimiter::Quote)) = self.hash_run_then_delimiter(1) => {
                Some(self.lex_byte_string(Quote::Raw { hashes }))
            }
            'b' if self.peek_second() == Some('\'') => Some(self.lex_byte_char()),
            '"' => Some(self.lex_string(Quote::Cooked)),
            '\'' => Some(self.lex_char()),
            '`' => template(self, Quote::Cooked),
            '#' => match self.hash_run_then_delimiter(0)? {
                (hashes, Delimiter::Backtick) => template(self, Quote::Raw { hashes }),
                (hashes, Delimiter::Quote) => Some(self.lex_string(Quote::Raw { hashes })),
            },
            _ => None,
        }
    }

    fn lex_char(&mut self) -> TokenKind {
        let start = self.position();
        TokenKind::CharLit(self.scan_char_raw(start))
    }

    /// Lex a byte literal `b'x'`; lowers to a `u8` integer literal.
    fn lex_byte_char(&mut self) -> TokenKind {
        let start = self.position();
        self.advance(); // consume `b`
        TokenKind::ByteCharLit(self.scan_char_raw(start))
    }

    /// Scan a single-quoted literal (opening `'` current), returning the raw
    /// text between the quotes. Shared by char `'x'` and byte `b'x'` literals.
    /// How many characters the text denotes is the unescaper's to say, since
    /// an escape may denote one character in several. `open` is where the
    /// literal opens — the `b` of a byte literal, the quote otherwise — and
    /// anchors every error span this recovers with.
    fn scan_char_raw(&mut self, open: Position) -> String {
        let Position {
            offset: start,
            line: start_line,
            column: start_column,
        } = open;

        self.advance(); // consume opening '
        let inner_start = self.pos;

        if self.peek_char() == Some('\'') {
            // `''` — empty char. Consume the closing quote so the lexer can
            // continue past it cleanly.
            self.advance();
            self.errors.push(LexError {
                kind: LexErrorKind::EmptyCharLiteral,
                span: self.span_from(start, start_line, start_column),
            });
            return String::new();
        }

        // Up to the closing `'`. A line break ends an unterminated literal
        // unless it is the literal's one character.
        loop {
            match self.peek() {
                Some((_, '\'')) => {
                    let raw =
                        normalize_line_breaks(&self.input[inner_start..self.pos]).into_owned();
                    self.advance(); // consume closing '
                    return raw;
                }
                Some((_, '\n' | '\r')) if self.pos > inner_start => break,
                Some((_, '\\')) => {
                    self.advance();
                    self.skip_escape();
                }
                Some((_, '\r')) => {
                    self.advance_literal_cr();
                }
                Some(_) => {
                    self.advance();
                }
                None => break,
            }
        }
        self.errors.push(LexError {
            kind: LexErrorKind::UnterminatedChar,
            span: self.span_from(start, start_line, start_column),
        });
        normalize_line_breaks(&self.input[inner_start..self.pos]).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::widen;
    use std::assert_matches;

    /// Lex a clean (no recovered errors) source and return the token stream.
    /// Asserts that no lex errors were recorded, since these tests cover the
    /// happy paths; recovery behaviour is covered by `tests/lexer_recovery.rs`.
    fn tokens(source: &str) -> Vec<Token> {
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        r.tokens
    }

    #[test]
    fn test_is_valid_ident() {
        // Valid identifiers
        assert!(is_valid_ident("foo"));
        assert!(is_valid_ident("_foo"));
        assert!(is_valid_ident("foo_bar"));
        assert!(is_valid_ident("foo123"));
        assert!(is_valid_ident("_123"));

        // Invalid identifiers
        assert!(!is_valid_ident("")); // empty
        assert!(!is_valid_ident("_")); // the wildcard
        assert!(!is_valid_ident("123foo")); // starts with digit
        assert!(!is_valid_ident("foo::bar")); // contains ::
        assert!(!is_valid_ident("Foo^Bar::baz")); // contains ^ and ::
        assert!(!is_valid_ident("Box<i32>")); // contains < and >
        assert!(!is_valid_ident("foo-bar")); // contains -
        assert!(!is_valid_ident("foo bar")); // contains space
    }

    #[test]
    fn test_simple_tokens() {
        let tokens = tokens("fn main() { }");

        assert_matches!(tokens[0].kind, TokenKind::Fn);
        assert_matches!(&tokens[1].kind, TokenKind::Ident(s) if s == "main");
        assert_matches!(tokens[2].kind, TokenKind::LParen);
        assert_matches!(tokens[3].kind, TokenKind::RParen);
        assert_matches!(tokens[4].kind, TokenKind::LBrace);
        assert_matches!(tokens[5].kind, TokenKind::RBrace);
        assert_matches!(tokens[6].kind, TokenKind::Eof);
    }

    #[test]
    fn test_use_statement() {
        // Test the new ESM-like import syntax
        let tokens = tokens(r#"use {println} from "core:cli";"#);

        assert_matches!(tokens[0].kind, TokenKind::Use);
        assert_matches!(tokens[1].kind, TokenKind::LBrace);
        assert_matches!(&tokens[2].kind, TokenKind::Ident(s) if s == "println");
        assert_matches!(tokens[3].kind, TokenKind::RBrace);
        assert_matches!(tokens[4].kind, TokenKind::From);
        assert_matches!(&tokens[5].kind, TokenKind::StringLit { raw, .. } if raw == "core:cli");
        assert_matches!(tokens[6].kind, TokenKind::Semicolon);
    }

    #[test]
    fn test_string_literal() {
        let tokens = tokens(r#""Hello, world!""#);

        assert_matches!(&tokens[0].kind, TokenKind::StringLit { raw, quote: Quote::Cooked } if raw == "Hello, world!");
    }

    /// A raw string's text reaches the parser as written, and closes only at a
    /// quote followed by as many `#`s as opened it.
    #[test]
    fn test_raw_string_kept_as_written() {
        let t = tokens(r###"##"a\d"#b"## + 1"###);
        assert_matches!(
            &t[0].kind,
            TokenKind::StringLit { raw, quote: Quote::Raw { hashes: 2 } } if raw == r##"a\d"#b"##
        );
        assert_matches!(t[1].kind, TokenKind::Plus);

        let b = tokens(r##"b#"\x00"#"##);
        assert_matches!(
            &b[0].kind,
            TokenKind::ByteStringLit { raw, quote: Quote::Raw { hashes: 1 } } if raw == r"\x00"
        );
    }

    #[test]
    fn test_byte_string_literal() {
        // `b"..."` is a byte string; raw content is kept (escapes uninterpreted).
        let bs = tokens(r#"b"a\x00b""#);
        assert_matches!(&bs[0].kind, TokenKind::ByteStringLit { raw, .. } if raw == r"a\x00b");

        // A bare `b` not followed by `"` is still an identifier.
        let ident = tokens("b + 1");
        assert_matches!(&ident[0].kind, TokenKind::Ident(s) if s == "b");

        // An identifier ending in `b` is not mistaken for a byte string.
        let suffixed = tokens(r#"ab"x""#);
        assert_matches!(&suffixed[0].kind, TokenKind::Ident(s) if s == "ab");
        assert_matches!(&suffixed[1].kind, TokenKind::StringLit { raw, .. } if raw == "x");
    }

    #[test]
    fn test_byte_literal() {
        let a = tokens("b'A'");
        assert_matches!(&a[0].kind, TokenKind::ByteCharLit(raw) if raw == "A");

        let esc = tokens(r"b'\xff'");
        assert_matches!(&esc[0].kind, TokenKind::ByteCharLit(raw) if raw == r"\xff");

        let suffixed = tokens("crab'A'");
        assert_matches!(&suffixed[0].kind, TokenKind::Ident(s) if s == "crab");
        assert_matches!(&suffixed[1].kind, TokenKind::CharLit(raw) if raw == "A");

        let spaced = tokens("foo b'A'");
        assert_matches!(&spaced[0].kind, TokenKind::Ident(s) if s == "foo");
        assert_matches!(&spaced[1].kind, TokenKind::ByteCharLit(raw) if raw == "A");
    }

    #[test]
    fn test_comments() {
        let r = lex("// comment\nfn");
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        let tokens = &r.tokens;

        assert_matches!(tokens[0].kind, TokenKind::Fn);

        // Comments should be collected, not discarded
        let comments = &r.comments;
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, " comment");
        assert_eq!(comments[0].kind, CommentKind::Line);
    }

    #[test]
    fn test_block_comments() {
        let r = lex("/* block comment */fn");
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        let tokens = &r.tokens;

        assert_matches!(tokens[0].kind, TokenKind::Fn);

        let comments = &r.comments;
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, " block comment ");
        assert_eq!(comments[0].kind, CommentKind::Block);
    }

    #[test]
    fn test_multiline_block_comment() {
        let r = lex("/*\n * multi-line\n * comment\n */\nfn");
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        let tokens = &r.tokens;

        assert_matches!(tokens[0].kind, TokenKind::Fn);

        let comments = &r.comments;
        assert_eq!(comments.len(), 1);
        assert!(comments[0].text.contains("multi-line"));
        assert!(comments[0].text.contains("comment"));
        assert_eq!(comments[0].kind, CommentKind::Block);
    }

    #[test]
    fn comment_text_reads_crlf_as_lf() {
        let r = lex("/// doc\r\n/* a\r\nb */\r\nfn");
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        assert_eq!(r.comments[0].text, " doc");
        assert_eq!(r.comments[1].text, " a\nb ");
    }

    #[test]
    fn char_literal_reads_crlf_as_lf() {
        let tokens = tokens("'\r\n'");
        assert_matches!(&tokens[0].kind, TokenKind::CharLit(raw) if raw == "\n");
    }

    #[test]
    fn bare_cr_after_a_backslash_is_a_bare_cr() {
        for source in ["\"a\\\rb\"", "`a\\\rb`", "b\"a\\\rb\""] {
            let r = lex(source);
            assert_matches!(
                r.errors.as_slice(),
                [LexError {
                    kind: LexErrorKind::BareCarriageReturn,
                    ..
                }],
                "{source:?}"
            );
        }
    }

    #[test]
    fn test_multiple_comments() {
        let r = lex("// first\n/* second */\n// third\nfn");
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        let tokens = &r.tokens;

        assert_matches!(tokens[0].kind, TokenKind::Fn);

        let comments = &r.comments;
        assert_eq!(comments.len(), 3);
        assert_eq!(comments[0].text, " first");
        assert_eq!(comments[0].kind, CommentKind::Line);
        assert_eq!(comments[1].text, " second ");
        assert_eq!(comments[1].kind, CommentKind::Block);
        assert_eq!(comments[2].text, " third");
        assert_eq!(comments[2].kind, CommentKind::Line);
    }

    #[test]
    fn test_trailing_comment() {
        let r = lex("fn main() { } // trailing comment");
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        // Find the function tokens
        assert_matches!(r.tokens[0].kind, TokenKind::Fn);

        let comments = &r.comments;
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, " trailing comment");
        // The comment should be on the same line as the code
        assert_eq!(comments[0].span.line, 1);
    }

    #[test]
    fn test_data_section_basic() {
        let source = r"fn main() { }
__DATA__
hello world";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        let tokens = &r.tokens;

        // Should have parsed the function tokens and EOF
        assert_matches!(tokens[0].kind, TokenKind::Fn);
        assert_matches!(tokens.last().unwrap().kind, TokenKind::Eof);

        // Should have captured the data section
        assert_eq!(r.data_section.as_deref(), Some("hello world"));
    }

    #[test]
    fn test_data_section_multiline() {
        let source = r"fn main() { }
__DATA__
line 1
line 2
line 3";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        assert_eq!(r.data_section.as_deref(), Some("line 1\nline 2\nline 3"));
    }

    #[test]
    fn test_data_section_json() {
        let source = r#"fn main() { }
__DATA__
{
  "exit": 0,
  "stdout": "Hello\n"
}"#;
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        let data = r.data_section.as_deref().unwrap();
        assert!(data.contains("\"exit\": 0"));
        assert!(data.contains("\"stdout\": \"Hello\\n\""));
    }

    #[test]
    fn test_data_section_empty() {
        let source = "fn main() { }\n__DATA__\n";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        // Empty data section should be Some("")
        assert_eq!(r.data_section.as_deref(), Some(""));
    }

    #[test]
    fn test_no_data_section() {
        let source = "fn main() { }";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        assert_eq!(r.data_section.as_deref(), None);
    }

    #[test]
    fn test_data_section_not_at_start_of_line() {
        // __DATA__ in the middle of a line should not be recognized
        let source = "let x = __DATA__;";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        // Should parse __DATA__ as an identifier
        assert!(
            r.tokens
                .iter()
                .any(|t| matches!(&t.kind, TokenKind::Ident(s) if s == "__DATA__"))
        );
        assert_eq!(r.data_section.as_deref(), None);
    }

    #[test]
    fn test_data_section_with_trailing_content() {
        // __DATA__ with content on the same line should not be recognized
        let source = "fn main() { }\n__DATA__ some content";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        let tokens = &r.tokens;

        // Should parse __DATA__ as an identifier since it's not on its own line
        assert!(
            tokens
                .iter()
                .any(|t| matches!(&t.kind, TokenKind::Ident(s) if s == "__DATA__"))
        );
        assert_eq!(r.data_section.as_deref(), None);
    }

    #[test]
    fn test_data_section_after_bare_cr_is_not_a_marker() {
        let r = lex("fn main() { }\n__DATA__\rjunk\n{}");
        assert_eq!(r.data_section.as_deref(), None);
    }

    #[test]
    fn test_data_section_after_crlf() {
        let r = lex("fn main() { }\r\n__DATA__\r\na\r\nb");
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);
        assert_eq!(r.data_section.as_deref(), Some("a\nb"));
    }

    #[test]
    fn test_line_comment_keeps_a_bare_cr() {
        let r = lex("// a\r\n// b\r");
        assert_eq!(r.comments[0].text, " a");
        assert_eq!(r.comments[1].text, " b\r");
    }

    #[test]
    fn test_data_section_after_comment() {
        let source = r"// some comment
fn main() { }
__DATA__
test data";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        assert_eq!(r.data_section.as_deref(), Some("test data"));
    }

    #[test]
    fn test_into_data_section() {
        let source = "fn main() { }\n__DATA__\nowned data";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        let data = r.data_section;
        assert_eq!(data, Some("owned data".to_string()));
    }

    #[test]
    fn test_shebang_basic() {
        let source = "#!/usr/bin/env wado\nfn main() { }";
        let tokens = tokens(source);

        // Shebang should be completely skipped
        assert_matches!(tokens[0].kind, TokenKind::Fn);
        assert_matches!(&tokens[1].kind, TokenKind::Ident(s) if s == "main");
    }

    #[test]
    fn test_shebang_with_args() {
        let source = "#!/usr/bin/wado --some-flag\nfn test() { }";
        let tokens = tokens(source);

        assert_matches!(tokens[0].kind, TokenKind::Fn);
    }

    #[test]
    fn test_no_shebang() {
        // Regular code without shebang
        let source = "fn main() { }";
        let tokens = tokens(source);

        assert_matches!(tokens[0].kind, TokenKind::Fn);
    }

    #[test]
    fn test_hash_not_shebang() {
        // Hash on first line but not shebang (no !)
        let source = "#[attr]\nfn main() { }";
        let tokens = tokens(source);

        // Should parse # as Hash token, not skip as shebang
        assert_matches!(tokens[0].kind, TokenKind::Hash);
    }

    /// The tokens of `source`, whose one error is a literal's text, at `column`.
    fn tokens_past_invalid_literal(source: &str, column: usize) -> Vec<Token> {
        let r = lex(source);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_matches!(
            r.invalid_literals.as_slice(),
            [e] if widen(e.span.column) == column,
            "{:?}",
            r.invalid_literals
        );
        r.tokens
    }

    /// A malformed escape must not consume the delimiter that follows it: the
    /// literal still terminates, and the bad escape is reported on its own
    /// literal, not as "unterminated".
    #[test]
    fn test_template_malformed_unicode_escape_keeps_delimiter() {
        let short = tokens_past_invalid_literal(r"`\u12`", 1);
        assert_matches!(
            &short[0].kind,
            TokenKind::TemplateStringLit { parts, .. }
                if parts.as_slice() == [TemplateTokenPart::Literal(r"\u12".to_string())]
        );

        // `\u{…}` scans hex digits only, so an unclosed brace stops at the
        // backtick instead of running to EOF.
        let unclosed = tokens_past_invalid_literal(r"`\u{12` + 1", 1);
        assert_matches!(
            &unclosed[0].kind,
            TokenKind::TemplateStringLit { parts, .. }
                if parts.as_slice() == [TemplateTokenPart::Literal(r"\u{12".to_string())]
        );
        assert_matches!(unclosed[1].kind, TokenKind::Plus);

        // A plain string behaves the same way.
        let plain = tokens_past_invalid_literal(r#""\u{12" + 1"#, 1);
        assert_matches!(&plain[0].kind, TokenKind::StringLit { raw, .. } if raw == r"\u{12");
        assert_matches!(plain[1].kind, TokenKind::Plus);
    }

    /// Each literal whose text denotes no value is reported where it opens, one
    /// in a template's hole included, and a literal already in error reports
    /// only that.
    #[test]
    fn test_invalid_literal_text_is_reported_per_literal() {
        let r = lex(r#"'ab' b'\u{41}' "ok" b"é" `\q${x}` "\u{110000}" `${"\q"}`"#);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let columns: Vec<u32> = r.invalid_literals.iter().map(|e| e.span.column).collect();
        assert_eq!(columns, [1, 6, 21, 26, 35, 51], "{:?}", r.invalid_literals);

        let hole = lex(r##"`${b"é" + b'\u{41}' + ab"ok" + b#"é"#}`"##);
        assert!(hole.errors.is_empty(), "{:?}", hole.errors);
        let columns: Vec<u32> = hole
            .invalid_literals
            .iter()
            .map(|e| e.span.column)
            .collect();
        assert_eq!(columns, [4, 11, 32], "{:?}", hole.invalid_literals);

        let unterminated = lex(r#""\q"#);
        assert!(unterminated.invalid_literals.is_empty());
        assert_matches!(
            unterminated.errors.as_slice(),
            [LexError {
                kind: LexErrorKind::UnterminatedString,
                ..
            }]
        );
    }

    /// The expression source and format specifier the interpolation scanner
    /// splits out, for a template holding exactly one `${…}`.
    fn interpolation(source: &str) -> (String, Option<String>) {
        let t = tokens(source);
        let TokenKind::TemplateStringLit { parts, .. } = &t[0].kind else {
            panic!("expected a template, got {:?}", t[0].kind)
        };
        parts
            .iter()
            .find_map(|p| match p {
                TemplateTokenPart::Interpolation { expr, format, .. } => {
                    Some((expr.clone(), format.clone()))
                }
                TemplateTokenPart::Literal(_) => None,
            })
            .expect("an interpolation")
    }

    /// A `}` or a specifier `:` inside a comment, a literal, or a nested
    /// bracket is not the one that ends the interpolation.
    #[test]
    fn test_interpolation_scan_ignores_non_structural_delimiters() {
        assert_eq!(interpolation("`${ a }`"), (" a ".to_string(), None));
        assert_eq!(
            interpolation("`${ f(a, b) }`"),
            (" f(a, b) ".to_string(), None)
        );
        assert_eq!(
            interpolation("`${ m[\"}\"] }`"),
            (" m[\"}\"] ".to_string(), None)
        );
        assert_eq!(interpolation("`${ '}' }`"), (" '}' ".to_string(), None));
        assert_eq!(
            interpolation("`${ P { x: 1 } }`"),
            (" P { x: 1 } ".to_string(), None)
        );
        assert_eq!(
            interpolation("`${ M::f() }`"),
            (" M::f() ".to_string(), None)
        );
        // A nested template, and one carrying its own specifier.
        assert_eq!(
            interpolation("`${ `a${b}` }`"),
            (" `a${b}` ".to_string(), None)
        );
        assert_eq!(
            interpolation("`${ `${x:>3}` }`"),
            (" `${x:>3}` ".to_string(), None)
        );
    }

    /// A comment inside `${…}` is source, not structure: the `}` and `:` it
    /// contains belong to the comment.
    #[test]
    fn test_interpolation_scan_skips_comments() {
        assert_eq!(
            interpolation("`${ a /* } : */ + b }`"),
            (" a /* } : */ + b ".to_string(), None)
        );
        assert_eq!(
            interpolation("`${ a // } :\n + b }`"),
            (" a // } :\n + b ".to_string(), None)
        );
        // A comment running to EOF still leaves the template unterminated.
        let truncated = lex("`${ a // no newline");
        assert!(
            truncated
                .errors
                .iter()
                .any(|e| e.kind == LexErrorKind::UnterminatedTemplateString),
            "got {:?}",
            truncated.errors
        );
        // The specifier still splits when the `:` is real.
        assert_eq!(
            interpolation("`${ a /* : */ :>5}`"),
            (" a /* : */ ".to_string(), Some(">5".to_string()))
        );
    }

    #[test]
    fn test_interpolation_scan_splits_the_specifier() {
        assert_eq!(
            interpolation("`${x:?}`"),
            ("x".to_string(), Some("?".to_string()))
        );
        assert_eq!(
            interpolation("`${f(a, b):>10}`"),
            ("f(a, b)".to_string(), Some(">10".to_string()))
        );
        // A `:` inside parens or brackets belongs to the expression.
        assert_eq!(
            interpolation("`${f(|x: i32| x)}`"),
            ("f(|x: i32| x)".to_string(), None)
        );
    }

    /// Template escapes are preserved verbatim, including the template-only
    /// `\{` / `\}` / `\$` / `` \` `` forms and well-formed unicode escapes.
    #[test]
    fn test_template_escapes_preserved_raw() {
        let t = tokens(r"`a\`b\{c\$d\u{1F600}eAf`");
        assert_matches!(
            &t[0].kind,
            TokenKind::TemplateStringLit { parts, quote: Quote::Cooked }
                if parts.as_slice() == [TemplateTokenPart::Literal( r"a\`b\{c\$d\u{1F600}eAf".to_string() )]
        );
    }

    /// A raw template's text reaches the parser as written, backslashes and
    /// inner backticks included.
    #[test]
    fn test_raw_template_kept_as_written() {
        let t = tokens(r"##`a\d`#b`## + 1");
        assert_matches!(
            &t[0].kind,
            TokenKind::TemplateStringLit { parts, quote: Quote::Raw { hashes: 2 } }
                if parts.as_slice() == [TemplateTokenPart::Literal(r"a\d`#b".to_string())]
        );
        assert_matches!(t[1].kind, TokenKind::Plus);
    }

    /// A raw template nested in a hole closes at its own closer, so a backslash
    /// before its backtick does not hide the end.
    #[test]
    fn test_interpolation_skips_raw_template() {
        assert_eq!(
            interpolation(r"`${f(#`\`#)}`"),
            (r"f(#`\`#)".to_string(), None)
        );
    }

    #[test]
    fn test_inner_attribute_not_shebang() {
        // #![ is an inner attribute, not a shebang
        let source = "#![no_prelude]\nfn main() { }";
        let tokens = tokens(source);

        // Should parse #, !, [ as tokens, not skip as shebang
        assert_matches!(tokens[0].kind, TokenKind::Hash);
        assert_matches!(tokens[1].kind, TokenKind::Not);
        assert_matches!(tokens[2].kind, TokenKind::LBracket);
    }

    #[test]
    fn test_shebang_not_on_first_line() {
        // #! on second line should be parsed as Hash + Not, not skipped as shebang
        let source = "fn main() { }\n#!/usr/bin/wado";
        let tokens = tokens(source);

        // Should find Hash and Not tokens after the function
        let has_hash = tokens.iter().any(|t| matches!(t.kind, TokenKind::Hash));
        let has_not = tokens.iter().any(|t| matches!(t.kind, TokenKind::Not));
        assert!(has_hash);
        assert!(has_not);
    }

    #[test]
    fn test_shebang_with_data_section() {
        let source = "#!/usr/bin/env wado\nfn main() { }\n__DATA__\ntest data";
        let r = lex(source);
        assert!(r.errors.is_empty(), "unexpected lex errors: {:?}", r.errors);

        assert_eq!(r.data_section.as_deref(), Some("test data"));
    }

    #[test]
    fn test_dot_dot_token() {
        let tokens = tokens("..x");
        assert_matches!(tokens[0].kind, TokenKind::DotDot);
        assert_matches!(&tokens[1].kind, TokenKind::Ident(s) if s == "x");
    }

    #[test]
    fn test_dot_dot_dot_token() {
        let tokens = tokens("...x");
        assert_matches!(tokens[0].kind, TokenKind::DotDotDot);
        assert_matches!(&tokens[1].kind, TokenKind::Ident(s) if s == "x");
    }

    #[test]
    fn test_dot_dot_lt_token() {
        let tokens = tokens("0..<10");
        assert_matches!(&tokens[0].kind, TokenKind::NumberLit(s) if s == "0");
        assert_matches!(tokens[1].kind, TokenKind::DotDotLt);
        assert_matches!(&tokens[2].kind, TokenKind::NumberLit(s) if s == "10");
    }

    #[test]
    fn test_dot_dot_eq_token() {
        let tokens = tokens("1..=10");
        assert_matches!(&tokens[0].kind, TokenKind::NumberLit(s) if s == "1");
        assert_matches!(tokens[1].kind, TokenKind::DotDotEq);
        assert_matches!(&tokens[2].kind, TokenKind::NumberLit(s) if s == "10");
    }

    #[test]
    fn test_dot_dot_lt_with_chars() {
        let tokens = tokens("'a'..='z'");
        assert_matches!(&tokens[0].kind, TokenKind::CharLit(s) if s == "a");
        assert_matches!(tokens[1].kind, TokenKind::DotDotEq);
        assert_matches!(&tokens[2].kind, TokenKind::CharLit(s) if s == "z");
    }

    #[test]
    fn test_single_dot_followed_by_ident() {
        let tokens = tokens("a.b");
        assert_matches!(&tokens[0].kind, TokenKind::Ident(s) if s == "a");
        assert_matches!(tokens[1].kind, TokenKind::Dot);
        assert_matches!(&tokens[2].kind, TokenKind::Ident(s) if s == "b");
    }
}
