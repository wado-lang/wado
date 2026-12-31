//! Canonical syntax definition for the Wado language
//!
//! This module is the **single source of truth** for which words are
//! keywords, which symbols are operators, and how each is categorized. The
//! lexer (`TokenKind::from_keyword`), the token→text mapping
//! (`TokenKind::as_keyword_str` / `operator_str`), the LSP highlighter
//! (`TokenKind::operator_category`), and the editor-grammar generator
//! (`SyntaxDefinition::wado`, consumed by wado-cli) all derive from the
//! [`KEYWORDS`] / [`OPERATORS`] tables below, so they cannot drift apart.

use crate::primitive::PrimitiveType;
use crate::token::TokenKind;

/// Editorial role of a keyword, chosen so the `TextMate` generator can map
/// each onto a widely-themed scope. See [`KeywordCategories`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeywordCategory {
    Control,
    StorageType,
    StorageModifier,
    Other,
    /// `true` / `false` / `null` / `self` — rendered as constants, not keywords.
    Constant,
    /// Keyword-shaped binary operator (`matches`): lexes as a keyword token
    /// but highlights as an operator.
    Operator,
}

/// Category of an operator/punctuation token. See [`OperatorCategories`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorCategory {
    Comparison,
    Logical,
    Arithmetic,
    Bitwise,
    Assignment,
    Other,
}

/// Generate the keyword registry and the `TokenKind` ↔ text mappings from one
/// table, so the lexer, the reverse mapping, and the grammar stay in sync.
macro_rules! keyword_registry {
    ( $( $text:literal => $variant:ident : $cat:ident ),+ $(,)? ) => {
        /// Every real keyword token paired with its editorial category. The
        /// authoritative list — adding a keyword here wires the lexer, the
        /// reverse text mapping, and the grammar in one edit.
        pub const KEYWORDS: &[(&str, KeywordCategory)] = &[
            $( ($text, KeywordCategory::$cat) ),+
        ];

        impl TokenKind {
            /// Map source text to its keyword token, if it is one. Used by the
            /// lexer's identifier/keyword disambiguation.
            #[must_use]
            pub(crate) fn from_keyword(text: &str) -> Option<TokenKind> {
                match text {
                    $( $text => Some(TokenKind::$variant), )+
                    _ => None,
                }
            }

            /// The keyword's source spelling, if this token is a keyword
            /// (including `true` / `false` / `null` and the `matches` operator
            /// keyword). Used to allow keywords as field names and to highlight.
            #[must_use]
            pub fn as_keyword_str(&self) -> Option<&'static str> {
                match self {
                    $( TokenKind::$variant => Some($text), )+
                    _ => None,
                }
            }

            /// The keyword's editorial category, if this token is a keyword.
            /// `Constant` (`true` / `false` / `null`) and `Operator`
            /// (`matches`) are keyword *tokens* that must not be coloured as
            /// keywords, so the highlighter reads this rather than
            /// `as_keyword_str`.
            #[must_use]
            pub fn keyword_category(&self) -> Option<KeywordCategory> {
                match self {
                    $( TokenKind::$variant => Some(KeywordCategory::$cat), )+
                    _ => None,
                }
            }
        }
    };
}

/// Generate the operator registry and the `TokenKind` → text/category
/// mappings from one table.
///
/// The trailing `: bool` flag records whether the operator should render as an
/// `operator` semantic token in the LSP. It is `false` for tokens that double
/// as punctuation (`&` / `|` for references and unions/closures; `::` / `?` /
/// `..` / `...` for paths, try, and ranges), which look wrong tinted as
/// operators. Keeping the flag in the registry means it cannot drift from the
/// category list.
macro_rules! operator_registry {
    ( $( $text:literal => $variant:ident : $cat:ident : $highlight:literal ),+ $(,)? ) => {
        /// Every operator/punctuation token paired with its category. The
        /// lexer's maximal-munch scanner produces these tokens; a test pins
        /// that each spelling lexes back to the listed variant.
        pub const OPERATORS: &[(&str, OperatorCategory)] = &[
            $( ($text, OperatorCategory::$cat) ),+
        ];

        impl TokenKind {
            /// The operator's source spelling, if this token is an operator.
            #[must_use]
            pub fn operator_str(&self) -> Option<&'static str> {
                match self {
                    $( TokenKind::$variant => Some($text), )+
                    _ => None,
                }
            }

            /// The operator's category, if this token is an operator.
            #[must_use]
            pub fn operator_category(&self) -> Option<OperatorCategory> {
                match self {
                    $( TokenKind::$variant => Some(OperatorCategory::$cat), )+
                    _ => None,
                }
            }

            /// Whether this token should be highlighted as an `operator`
            /// semantic token. See the macro docs for why this is narrower
            /// than "has an operator category".
            #[must_use]
            pub fn is_highlight_operator(&self) -> bool {
                match self {
                    $( TokenKind::$variant => $highlight, )+
                    _ => false,
                }
            }
        }
    };
}

keyword_registry! {
    "if" => If : Control,
    "else" => Else : Control,
    "while" => While : Control,
    "for" => For : Control,
    "loop" => Loop : Control,
    "break" => Break : Control,
    "continue" => Continue : Control,
    "return" => Return : Control,
    "match" => Match : Control,
    "fn" => Fn : StorageType,
    "let" => Let : StorageType,
    "global" => Global : StorageType,
    "const" => Const : StorageType,
    "struct" => Struct : StorageType,
    "enum" => Enum : StorageType,
    "variant" => Variant : StorageType,
    "flags" => Flags : StorageType,
    "impl" => Impl : StorageType,
    "trait" => Trait : StorageType,
    "type" => Type : StorageType,
    "resource" => Resource : StorageType,
    "extends" => Extends : StorageModifier,
    "world" => World : StorageType,
    "effect" => Effect : StorageType,
    "interface" => Interface : StorageType,
    "pub" => Pub : StorageModifier,
    "internal" => Internal : StorageModifier,
    "export" => Export : StorageModifier,
    "mut" => Mut : StorageModifier,
    "async" => Async : StorageModifier,
    "affine" => Affine : StorageModifier,
    "use" => Use : Other,
    "from" => From : Other,
    "import" => Import : Other,
    "as" => As : Other,
    "with" => With : Other,
    "in" => In : Other,
    "of" => Of : Other,
    "assert" => Assert : Other,
    "true" => True : Constant,
    "false" => False : Constant,
    "null" => Null : Constant,
    "matches" => Matches : Operator,
    "unchecked" => Unchecked : Operator,
    "vouched" => Vouched : Operator,
    "move" => Move : Operator,
}

operator_registry! {
    "==" => EqEq : Comparison : true,
    "!=" => NotEq : Comparison : true,
    "<=" => LtEq : Comparison : true,
    ">=" => GtEq : Comparison : true,
    "<" => Lt : Comparison : true,
    ">" => Gt : Comparison : true,
    "&&" => And : Logical : true,
    "||" => Or : Logical : true,
    "!" => Not : Logical : true,
    "+" => Plus : Arithmetic : true,
    "-" => Minus : Arithmetic : true,
    "*" => Star : Arithmetic : true,
    "/" => Slash : Arithmetic : true,
    "%" => Percent : Arithmetic : true,
    // `&` and `|` double as reference and union/closure punctuation,
    // so they are not highlighted as operators.
    "&" => Ampersand : Bitwise : false,
    "|" => Pipe : Bitwise : false,
    "^" => Caret : Bitwise : true,
    "~" => Tilde : Bitwise : true,
    "<<" => LtLt : Bitwise : true,
    ">>" => GtGt : Bitwise : true,
    "+=" => PlusEq : Assignment : true,
    "-=" => MinusEq : Assignment : true,
    "*=" => StarEq : Assignment : true,
    "/=" => SlashEq : Assignment : true,
    "%=" => PercentEq : Assignment : true,
    "&=" => AmpEq : Assignment : true,
    "|=" => PipeEq : Assignment : true,
    "^=" => CaretEq : Assignment : true,
    "<<=" => ShlEq : Assignment : true,
    ">>=" => ShrEq : Assignment : true,
    "=" => Eq : Assignment : true,
    // Arrows and bounded ranges highlight; paths/try/unbounded ranges
    // (`::`, `?`, `..`, `...`) are punctuation and do not.
    "->" => Arrow : Other : true,
    "=>" => FatArrow : Other : true,
    "::" => ColonColon : Other : false,
    "?" => Question : Other : false,
    "..<" => DotDotLt : Other : true,
    "..=" => DotDotEq : Other : true,
    ".." => DotDot : Other : false,
    "..." => DotDotDot : Other : false,
}

/// Contextual keywords: lexed as identifiers (the parser recognises them in
/// position) but highlighted by their category, like a real keyword. They have
/// no `TokenKind`, so they live outside [`KEYWORDS`] and feed the editor
/// grammars rather than the lexer.
pub const CONTEXTUAL_KEYWORDS: &[(&str, KeywordCategory)] = &[
    ("task", KeywordCategory::Control),
    ("do", KeywordCategory::Control),
    ("resume", KeywordCategory::Control),
    ("yield", KeywordCategory::Control),
    ("trap", KeywordCategory::Control),
    ("forward", KeywordCategory::Control),
    ("test", KeywordCategory::Other),
    ("contract", KeywordCategory::Other),
    ("each", KeywordCategory::Other),
    ("self", KeywordCategory::Constant),
    ("Self", KeywordCategory::StorageType),
];

/// Contextual keywords that begin a statement and are an error where an
/// expression goes, so a name spelled like one could be declared but never
/// read. Only a member may take one.
pub const STATEMENT_KEYWORDS: &[&str] = &["resume", "yield"];

/// Whether `name` is one of the [`STATEMENT_KEYWORDS`].
#[must_use]
pub fn is_statement_keyword(name: &str) -> bool {
    STATEMENT_KEYWORDS.contains(&name)
}

/// What a declaration naming a [`STATEMENT_KEYWORDS`] entry reports, in
/// whichever phase declares it.
#[must_use]
pub fn statement_keyword_name_message(name: &str) -> String {
    format!("`{name}` cannot be a name: it is the keyword that begins `{name} value;`")
}

/// The prefix that reaches `core:builtin` from every module, with no `use`.
pub const BUILTIN_NAMESPACE: &str = "builtin";

/// Why a module can neither declare nor import `name`, where it cannot.
#[must_use]
pub fn undeclarable_name_message(name: &str) -> Option<String> {
    if is_statement_keyword(name) {
        Some(statement_keyword_name_message(name))
    } else if name == BUILTIN_NAMESPACE {
        Some(format!(
            "`{name}` cannot be declared or imported: `{name}::` reaches the compiler's intrinsics"
        ))
    } else {
        None
    }
}

/// Keywords the parser also accepts as a name (`let type = 1`), which
/// [`crate::token::TokenKind::as_ident_name`] decides and
/// `contextual_name_keywords_match_the_registry` holds to this list.
pub const NAME_KEYWORDS: &[&str] = &["flags", "type", "of", "from", "extends"];

/// Spellings of every keyword (real + contextual) in the given category.
fn keywords_in(category: KeywordCategory) -> Vec<&'static str> {
    KEYWORDS
        .iter()
        .chain(CONTEXTUAL_KEYWORDS.iter())
        .filter(|(_, c)| *c == category)
        .map(|(text, _)| *text)
        .collect()
}

/// Spellings of every operator in the given category.
fn operators_in(category: OperatorCategory) -> Vec<&'static str> {
    OPERATORS
        .iter()
        .filter(|(_, c)| *c == category)
        .map(|(text, _)| *text)
        .collect()
}

/// Complete syntax definition for the Wado language
#[derive(Debug)]
pub struct SyntaxDefinition {
    pub name: &'static str,
    pub scope_name: &'static str,
    pub file_extensions: Vec<&'static str>,
    pub keywords: KeywordCategories,
    pub operators: OperatorCategories,
    /// Every primitive spelling, `i128` / `u128` included.
    pub primitive_types: Vec<&'static str>,
    /// The prelude types and traits a highlighter colours as builtins.
    pub builtin_types: Vec<&'static str>,
    pub constants: Vec<&'static str>,
    /// Compile-time literals introduced with `#`, e.g. `#file`, `#line`, `#include_str`.
    pub compile_time_literals: Vec<&'static str>,
    pub comments: CommentStyles,
}

/// Keywords categorized by their semantic role.
///
/// Categories are chosen so that the `TextMate` generator can map each directly
/// onto a widely-themed scope (`keyword.control`, `storage.type`, `storage.modifier`,
/// `keyword.other`). Themes that do not ship specific rules for obscure scopes
/// like `keyword.declaration` still color these correctly.
#[derive(Debug)]
pub struct KeywordCategories {
    /// Control flow keywords: if, else, while, for, loop, break, continue, return, match
    pub control: Vec<&'static str>,
    // Note: `matches` is exposed via `OperatorCategories::other` since it is a
    // binary pattern-test operator, not a control-flow construct.
    /// Storage-type keywords: items and bindings — fn, let, global, const, struct,
    /// enum, variant, flags, impl, trait, type.
    pub storage_type: Vec<&'static str>,
    /// Storage-modifier keywords: visibility and qualifiers on declarations —
    /// pub, internal, export, mut, async, extends.
    pub storage_modifier: Vec<&'static str>,
    /// Other keywords: everything else that lexes as a keyword but isn't a
    /// control-flow, storage-type, or storage-modifier keyword.
    pub other: Vec<&'static str>,
}

/// Operators categorized by type
#[derive(Debug)]
pub struct OperatorCategories {
    pub comparison: Vec<&'static str>,
    pub logical: Vec<&'static str>,
    pub arithmetic: Vec<&'static str>,
    pub bitwise: Vec<&'static str>,
    pub assignment: Vec<&'static str>,
    pub other: Vec<&'static str>,
}

/// Comment style definitions
#[derive(Debug)]
pub struct CommentStyles {
    pub line: &'static str,
    pub block_start: &'static str,
    pub block_end: &'static str,
    /// Shebang prefix (only valid at start of file, e.g., "#!/usr/bin/env wado")
    /// Note: `#![` is an inner attribute, not a shebang
    pub shebang: &'static str,
}

impl SyntaxDefinition {
    /// Create the canonical Wado syntax definition
    pub fn wado() -> Self {
        Self {
            name: "Wado",
            scope_name: "source.wado",
            file_extensions: vec![".wado"],
            keywords: KeywordCategories {
                control: keywords_in(KeywordCategory::Control),
                storage_type: keywords_in(KeywordCategory::StorageType),
                storage_modifier: keywords_in(KeywordCategory::StorageModifier),
                other: keywords_in(KeywordCategory::Other),
            },
            operators: OperatorCategories {
                comparison: operators_in(OperatorCategory::Comparison),
                logical: operators_in(OperatorCategory::Logical),
                arithmetic: operators_in(OperatorCategory::Arithmetic),
                bitwise: operators_in(OperatorCategory::Bitwise),
                assignment: operators_in(OperatorCategory::Assignment),
                // `matches` is a keyword token but highlights as an operator.
                other: {
                    let mut ops = operators_in(OperatorCategory::Other);
                    ops.extend(keywords_in(KeywordCategory::Operator));
                    ops
                },
            },
            primitive_types: {
                let mut names = PrimitiveType::all_primitive_names();
                names.extend(["i128", "u128"]);
                names
            },
            builtin_types: vec![
                "String",
                "List",
                "Dict",
                "Fn",
                "Option",
                "Result",
                "Eq",
                "Ord",
                "Ordering",
                "Default",
                "Display",
                "Inspect",
                "Iterator",
                "IntoIterator",
                "Index",
                "IndexMut",
                "IndexAssign",
            ],
            constants: keywords_in(KeywordCategory::Constant),
            compile_time_literals: vec![
                "file",
                "line",
                "function",
                "data",
                "include_str",
                "include_bytes",
            ],
            comments: CommentStyles {
                line: "//",
                block_start: "/*",
                block_end: "*/",
                shebang: "#!",
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;
    use crate::token::TokenKind;
    use std::assert_matches;

    #[test]
    fn test_syntax_definition() {
        let def = SyntaxDefinition::wado();
        assert_eq!(def.name, "Wado");
        assert_eq!(def.scope_name, "source.wado");
        assert!(def.keywords.control.contains(&"if"));
        assert!(def.keywords.storage_type.contains(&"fn"));
        assert!(def.keywords.storage_modifier.contains(&"pub"));
    }

    /// Every real keyword round-trips text → token → text and lexes as a
    /// keyword token (not an identifier). Pins the generated `from_keyword` /
    /// `as_keyword_str` against the actual lexer.
    #[test]
    fn keywords_round_trip_through_lexer() {
        for (text, _cat) in KEYWORDS {
            let token = TokenKind::from_keyword(text)
                .unwrap_or_else(|| panic!("'{text}' is missing from from_keyword"));
            assert_eq!(
                token.as_keyword_str(),
                Some(*text),
                "'{text}' does not round-trip through as_keyword_str"
            );
            let r = lex(text);
            assert!(
                r.errors.is_empty(),
                "lexer error on '{text}': {:?}",
                r.errors
            );
            assert!(
                !matches!(r.tokens[0].kind, TokenKind::Ident(_)),
                "'{text}' should lex as a keyword token, not an identifier"
            );
        }
    }

    /// Contextual keywords are deliberately not lexer keywords: they lex as
    /// identifiers and the parser recognises them positionally.
    #[test]
    fn contextual_keywords_lex_as_identifiers() {
        for (text, _cat) in CONTEXTUAL_KEYWORDS {
            assert!(
                TokenKind::from_keyword(text).is_none(),
                "contextual keyword '{text}' must not be a lexer keyword"
            );
            let r = lex(text);
            assert_matches!(
                r.tokens[0].kind,
                TokenKind::Ident(_),
                "contextual keyword '{text}' should lex as an identifier"
            );
        }
    }

    /// [`NAME_KEYWORDS`] is the registry's copy of what
    /// [`TokenKind::as_ident_name`] accepts. The parser matches on token
    /// variants, so the two are written apart and held together here.
    #[test]
    fn contextual_name_keywords_match_the_registry() {
        for (text, _cat) in KEYWORDS {
            let accepted = TokenKind::from_keyword(text)
                .expect("a registry keyword is a lexer keyword")
                .as_ident_name()
                .is_some();
            assert_eq!(
                accepted,
                NAME_KEYWORDS.contains(text),
                "'{text}': as_ident_name and NAME_KEYWORDS disagree",
            );
        }
    }

    /// Every operator round-trips: the lexer emits a token whose
    /// `operator_str` / `operator_category` agree with the registry.
    #[test]
    fn operators_round_trip_through_lexer() {
        for (text, cat) in OPERATORS {
            let r = lex(text);
            let kind = &r.tokens[0].kind;
            assert_eq!(
                kind.operator_str(),
                Some(*text),
                "'{text}' does not round-trip through operator_str"
            );
            assert_eq!(
                kind.operator_category(),
                Some(*cat),
                "'{text}' operator_category mismatch"
            );
        }
    }

    /// Pin the exact set of operators that highlight as `operator` semantic
    /// tokens. Punctuation-like tokens (`&` / `|` references & unions; `::` /
    /// `?` / `..` / `...` paths/try/ranges) must stay excluded.
    #[test]
    fn highlight_operator_set_is_pinned() {
        let highlighted: Vec<&str> = OPERATORS
            .iter()
            .filter(|(text, _)| lex(text).tokens[0].kind.is_highlight_operator())
            .map(|(text, _)| *text)
            .collect();
        let mut expected = vec![
            "==", "!=", "<=", ">=", "<", ">", // comparison
            "&&", "||", "!", // logical
            "+", "-", "*", "/", "%", // arithmetic
            "^", "~", "<<", ">>", // bitwise (excludes `&` and `|`)
            "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>=", "=", // assignment
            "->", "=>", "..<", "..=", // other (excludes `::`, `?`, `..`, `...`)
        ];
        let mut got = highlighted.clone();
        got.sort_unstable();
        expected.sort_unstable();
        assert_eq!(got, expected, "highlight operator set drifted");
        for excluded in ["&", "|", "::", "?", "..", "..."] {
            assert!(
                !highlighted.contains(&excluded),
                "'{excluded}' must not be a highlight operator"
            );
        }
    }

    /// Verify compile-time literals in `SyntaxDefinition` match the names parsed by `parser.rs`.
    #[test]
    fn test_syntax_compile_time_literals_match_parser() {
        let def = SyntaxDefinition::wado();

        // Authoritative list from parser.rs `parse_expr` hash-literal branch.
        let parser_literals = [
            "file",
            "line",
            "function",
            "data",
            "include_str",
            "include_bytes",
        ];

        for lit in parser_literals {
            assert!(
                def.compile_time_literals.contains(&lit),
                "parser compile-time literal '#{lit}' is missing from SyntaxDefinition.compile_time_literals"
            );
        }

        for lit in &def.compile_time_literals {
            assert!(
                parser_literals.contains(lit),
                "SyntaxDefinition compile-time literal '#{lit}' is not in parser_literals"
            );
        }
    }
}
