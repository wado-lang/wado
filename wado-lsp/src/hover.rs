//! Hover information, powered by `wado_compiler::semantics`.
//!
//! Rendering strategy: `Semantics::cursor_at` places a `Cursor` on the
//! innermost AST node at the request position; `Cursor::def_symbol` chases
//! the use→def edge and returns the binding's `Symbol` (or `None` if the
//! cursor isn't on a recognised name). Locals render as `let` / param
//! signatures from the defining AST node, with the inferred type where the
//! source writes none; items delegate to `wado_compiler::unparse`.

use serde::{Deserialize, Serialize};
use wado_compiler::ast::{self, AstId, AstVisitor, Expr, Item, Stmt};
use wado_compiler::semantics::Semantics;
use wado_compiler::symbol::{Symbol, SymbolKind};
use wado_compiler::unparse;

use crate::ast_search::{self, FirstMatch};
use crate::diagnostics::{Position, Range};
use crate::query::QueryContext;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoverResult {
    pub contents: MarkupContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkupContent {
    pub kind: MarkupKind,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkupKind {
    Plaintext,
    Markdown,
}

/// Position-based hover. `public_only` controls how container types render
/// their members (matching `wado doc` when true; everything when false).
#[must_use]
pub(crate) fn find_hover_opts(
    ctx: &QueryContext,
    position: Position,
    public_only: bool,
) -> Option<HoverResult> {
    let cursor = ctx.cursor_at(position)?;
    let signature = if let Some(symbol) = cursor.def_symbol() {
        if matches!(symbol.kind, SymbolKind::Variable(_)) {
            render_local_binding(ctx.sem, symbol.defined_at, &symbol.name)?
        } else {
            render_item_signature(ctx.sem, symbol, public_only)?
        }
    } else {
        // A method has no item-level symbol: a call names it by its use→def
        // edge, and its declaration is the node under the cursor.
        let id = cursor.def_key().unwrap_or(cursor.key());
        let (f, contracts) = ctx.sem.function_with_contracts_at(id)?;
        function_hover_text(f, contracts)
    };

    let cursor_span = cursor.span()?;
    Some(HoverResult {
        contents: MarkupContent {
            kind: MarkupKind::Markdown,
            value: format!("```wado\n{signature}\n```"),
        },
        range: Some(ctx.range_in_document(&cursor_span)),
    })
}

/// Hover for an item-level [`Symbol`] resolved by name (no cursor). Renders the
/// declaration; for a type, also appends its `impl` blocks (method / associated
/// constant signatures) as Wado, so the result is a usage overview. With
/// `public_only` the rendering matches `wado doc` (private fields elided as
/// `..`, only `pub` inherent members shown); otherwise everything is shown.
/// Locals are not name-resolution targets so they yield `None`. The result
/// carries no `range` — there is no request position to anchor it.
#[must_use]
pub(crate) fn hover_for_item_symbol(
    sem: &Semantics,
    symbol: &Symbol,
    public_only: bool,
) -> Option<HoverResult> {
    if matches!(symbol.kind, SymbolKind::Variable(_)) {
        return None;
    }
    let mut value = render_item_signature(sem, symbol, public_only)?;
    if is_type_symbol(&symbol.kind) {
        append_impl_blocks(sem, symbol, public_only, &mut value);
    }
    Some(fenced_hover(value))
}

/// True for symbol kinds that name a type (and so can carry `impl` blocks).
fn is_type_symbol(kind: &SymbolKind) -> bool {
    kind.declares_type() || matches!(kind, SymbolKind::Trait(_) | SymbolKind::Effect(_))
}

/// Append the module's `impl` blocks targeting `symbol`'s type, each rendered
/// as Wado with member signatures (bodies omitted).
fn append_impl_blocks(sem: &Semantics, symbol: &Symbol, public_only: bool, out: &mut String) {
    let Some(module) = sem.modules.get(symbol.module_source()) else {
        return;
    };
    for item in &module.items {
        let Item::Impl(b) = item else { continue };
        if b.ty.head_base_name() != Some(symbol.name.as_str()) {
            continue;
        }
        if public_only && !sem.implemented(b).is_none_or(Item::is_public) {
            continue;
        }
        let block =
            unparse::unparse_impl_block_signature(b, public_only, |m| sem.method_contracts(m));
        if !block.is_empty() {
            out.push_str("\n\n");
            out.push_str(&block);
        }
    }
}

/// Hover for a method or free function reached by [`AstId`] (e.g. a symbol
/// notation `Type::m`), where there is no item-level [`Symbol`] to render.
#[must_use]
pub(crate) fn hover_for_function(f: &ast::Function, contracts: Vec<String>) -> HoverResult {
    fenced_hover(function_hover_text(f, contracts))
}

/// A function's attributes above its signature and its `contract` clauses
/// below it. The fence carries more than one line, so a reader sees what the
/// declaration states as the declaration writes it — every attribute, with no
/// allowlist, and every clause the caller owes.
fn function_hover_text(f: &ast::Function, contracts: Vec<String>) -> String {
    let mut out = unparse::unparse_attributes(&f.attrs);
    out.push(unparse::unparse_function_signature(f));
    out.extend(contracts.into_iter().map(|clause| format!("    {clause}")));
    out.join("\n")
}

fn fenced_hover(signature: String) -> HoverResult {
    HoverResult {
        contents: MarkupContent {
            kind: MarkupKind::Markdown,
            value: format!("```wado\n{signature}\n```"),
        },
        range: None,
    }
}

/// Render a signature for the given item-level symbol.
///
/// Matching is by [`AstId`], never by name: a module may declare one name
/// twice — a struct field beside a free function, an enum case beside a
/// method — and only `Symbol::defined_at` picks out which one.
fn render_item_signature(sem: &Semantics, symbol: &Symbol, public_only: bool) -> Option<String> {
    let target = symbol.defined_at;
    if let Some((f, contracts)) = sem.function_with_contracts_at(target) {
        return Some(function_hover_text(f, contracts));
    }
    let module = sem.modules.get(symbol.module_source())?;
    module
        .items
        .iter()
        .find_map(|item| item_info(item, target, public_only))
}

/// Render a hover line for a local binding (`let x: T` / `fn f(x: T)`).
fn render_local_binding(sem: &Semantics, def_id: AstId, name: &str) -> Option<String> {
    let module = sem.modules.get(sem.module_of_id(def_id)?)?;
    ast_search::find_in_module(
        module,
        LocalRenderer {
            sem,
            target: def_id,
            name,
            result: None,
        },
    )
}

/// Locates the AST node that binds `target` and renders its declaration.
///
/// Traversal is [`AstVisitor`]'s, so every shape that can hold a binding is
/// reached by construction.
///
/// Only the shapes carrying extra syntax are intercepted: `Stmt::Let` (for
/// `mut` and the type annotation), function and closure parameters. Every
/// other binding site — match arms, `if let` / `while let`, `for … of` —
/// reaches [`Self::visit_pattern`] and renders as `let name: T`.
///
/// A type the source writes for the binding is shown as written; any other
/// is the one the elaborator inferred, as the inlay hint shows it.
struct LocalRenderer<'a> {
    sem: &'a Semantics,
    target: AstId,
    name: &'a str,
    result: Option<String>,
}

impl LocalRenderer<'_> {
    /// `: T` for the binding: `written` when the source states it, else the
    /// inferred type. Nothing when neither is known (the elaborator did not
    /// reach the binding).
    fn push_type(&self, written: Option<&ast::Type>, out: &mut String) {
        if let Some(ty) = written {
            out.push_str(": ");
            unparse::unparse_type_into(ty, out);
        } else if let Some(name) = self.sem.local_type_name(self.target) {
            out.push_str(": ");
            out.push_str(&name);
        }
    }

    /// The declaring param of `params`, rendered as `name: T`.
    fn render_param(&self, params: &[ast::Param]) -> Option<String> {
        let param = params.iter().find(|p| p.id == self.target)?;
        let mut out = String::new();
        unparse::unparse_param_into(param, &mut out);
        Some(out)
    }

    /// `let [mut ]name: T` for a `let` whose pattern is the binding itself.
    /// A destructuring `let` falls through to [`Self::visit_pattern`]: its
    /// annotation describes the whole value, not the leaf under the cursor.
    fn render_let(&self, l: &ast::LetStmt) -> Option<String> {
        if !pattern_binds(&l.pattern, self.target) {
            return None;
        }
        let mut out = String::new();
        out.push_str(if l.is_mut { "let mut " } else { "let " });
        out.push_str(self.name);
        self.push_type(l.ty.as_ref(), &mut out);
        Some(out)
    }

    /// `|name: T|` for the closure parameter declaring `target`.
    fn render_closure_param(&self, params: &[ast::ClosureParam]) -> Option<String> {
        let param = params.iter().find(|p| p.id == self.target)?;
        let mut out = String::from("|");
        out.push_str(&param.name);
        self.push_type(param.ty.as_ref(), &mut out);
        out.push('|');
        Some(out)
    }
}

impl FirstMatch for LocalRenderer<'_> {
    type Output = String;

    fn found(&self) -> bool {
        self.result.is_some()
    }

    fn take(self) -> Option<String> {
        self.result
    }
}

impl AstVisitor<'_> for LocalRenderer<'_> {
    fn visit_function(&mut self, func: &ast::Function) {
        if self.result.is_some() {
            return;
        }
        self.result = self.render_param(&func.params);
        if self.result.is_none() {
            ast::walk_function(self, func);
        }
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        if self.result.is_some() {
            return;
        }
        // `Stmt::Let` is intercepted before `walk_stmt` would hand its
        // pattern to `visit_pattern`, which renders the annotation-less form.
        if let Stmt::Let(l) = stmt
            && let Some(rendered) = self.render_let(l)
        {
            self.result = Some(rendered);
            return;
        }
        ast::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &Expr) {
        if self.result.is_some() {
            return;
        }
        if let Expr::Closure(c) = expr
            && let Some(rendered) = self.render_closure_param(&c.params)
        {
            self.result = Some(rendered);
            return;
        }
        ast::walk_expr(self, expr);
    }

    fn visit_pattern(&mut self, pat: &ast::Pattern) {
        if self.result.is_some() {
            return;
        }
        if pattern_binds(pat, self.target) {
            let mut out = format!("let {}", self.name);
            self.push_type(None, &mut out);
            self.result = Some(out);
            return;
        }
        ast::walk_pattern(self, pat);
    }
}

/// Whether `pattern` itself is the identifier leaf binding `target`.
/// Recursion into sub-patterns is [`ast::walk_pattern`]'s job.
fn pattern_binds(pattern: &ast::Pattern, target: AstId) -> bool {
    match pattern {
        ast::Pattern::Ident { id, .. } | ast::Pattern::MutIdent { id, .. } => *id == target,
        ast::Pattern::Tuple(..)
        | ast::Pattern::Typed { .. }
        | ast::Pattern::Or(_)
        | ast::Pattern::Struct { .. }
        | ast::Pattern::Variant { .. }
        | ast::Pattern::Range { .. }
        | ast::Pattern::Equal { .. }
        | ast::Pattern::Literal { .. }
        | ast::Pattern::Wildcard
        | ast::Pattern::Error(_) => false,
    }
}

/// Render `item` when it — or one of its members — is the declaration
/// identified by `target`. A function is not among them:
/// [`Semantics::function_with_contracts_at`] answers it, with its clauses.
fn item_info(item: &Item, target: AstId, public_only: bool) -> Option<String> {
    match item {
        // Struct fields follow `public_only` (matching `wado doc`'s `..`
        // elision when set); enum cases are always public.
        Item::Struct(s) => {
            if s.id == target {
                return Some(unparse::unparse_struct_signature(s, public_only));
            }
            s.fields
                .iter()
                .find(|f| f.id == target)
                .map(|f| unparse::unparse_struct_field(&s.name, f))
        }
        Item::Enum(e) => {
            if e.id == target {
                return Some(unparse::unparse_enum_signature(e));
            }
            e.cases
                .iter()
                .find(|c| c.id == target)
                .map(|c| unparse::unparse_enum_case(&e.name, c))
        }
        Item::Variant(v) => {
            if v.id == target {
                return Some(unparse::unparse_variant_header(v));
            }
            v.cases
                .iter()
                .find(|c| c.id == target)
                .map(|c| unparse::unparse_variant_case(&v.name, c))
        }
        Item::Trait(t) => (t.id == target).then(|| unparse::unparse_trait_header(t)),
        Item::Flags(fl) => (fl.id == target).then(|| unparse::unparse_flags_header(fl)),
        Item::Newtype(n) => (n.id == target).then(|| unparse::unparse_newtype_signature(n)),
        Item::BuiltinTypeDecl(d) => {
            (d.id == target).then(|| unparse::unparse_builtin_type_decl_signature(d))
        }
        Item::Interface(e) => (e.id == target).then(|| format!("interface {}", e.name)),
        Item::Global(g) => (g.id == target).then(|| unparse::unparse_global_signature(g)),
        Item::Function(_)
        | Item::Impl(_)
        | Item::Use(_)
        | Item::Resource(_)
        | Item::World(_)
        | Item::Test(_)
        | Item::TupleTypeDecl(_)
        | Item::Error(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::test_ctx::with_ctx;
    use crate::text::PositionEncoding;

    async fn hover_at(source: &str, line: u32, character: u32) -> Option<HoverResult> {
        hover_at_with_encoding(source, line, character, PositionEncoding::Utf16).await
    }

    #[test]
    fn local_var_hover() {
        futures::executor::block_on(async {
            let source = "fn f() -> i32 {\n    let x: i32 = 1;\n    return x;\n}\n";
            let result = hover_at(source, 2, 11).await.expect("hover on x");
            assert_eq!(result.contents.value, "```wado\nlet x: i32\n```");
        });
    }

    #[test]
    fn param_hover() {
        futures::executor::block_on(async {
            let source = "fn add(a: i32, b: i32) -> i32 {\n    return a + b;\n}\n";
            let result = hover_at(source, 1, 11).await.expect("hover on a");
            assert_eq!(result.contents.value, "```wado\na: i32\n```");
        });
    }

    #[test]
    fn fn_hover() {
        futures::executor::block_on(async {
            let source = "fn add(a: i32, b: i32) -> i32 {\n    return a + b;\n}\nfn run() -> i32 {\n    return add(1, 2);\n}\n";
            let result = hover_at(source, 4, 12).await.expect("hover on add call");
            assert!(
                result
                    .contents
                    .value
                    .contains("fn add(a: i32, b: i32) -> i32"),
                "got: {}",
                result.contents.value
            );
        });
    }

    #[test]
    fn fn_hover_shows_its_contract() {
        futures::executor::block_on(async {
            let source = "fn half(n: i32) -> i32\n    contract n % 2 == 0, \"n must be even\"\n{\n    return n / 2;\n}\nfn run() -> i32 {\n    return half(4);\n}\n";
            let result = hover_at(source, 6, 12).await.expect("hover on half call");
            assert_eq!(
                result.contents.value,
                "```wado\nfn half(n: i32) -> i32\n    contract n % 2 == 0, \"n must be even\"\n```"
            );
        });
    }

    #[test]
    fn inherent_method_hover_shows_its_contract() {
        futures::executor::block_on(async {
            let source = "struct Deck {}\nimpl Deck {\n    fn at(&self, i: i32) -> i32\n        contract i >= 0\n    {\n        return i;\n    }\n}\nfn run() -> i32 {\n    let d = Deck {};\n    return d.at(1);\n}\n";
            let result = hover_at(source, 10, 14).await.expect("hover on at call");
            assert_eq!(
                result.contents.value,
                "```wado\nfn at(&self, i: i32) -> i32\n    contract i >= 0\n```"
            );
        });
    }

    #[test]
    fn impl_method_hover_shows_its_trait_methods_contract() {
        futures::executor::block_on(async {
            let source = "trait Pick with () {\n    fn pick(&self, i: i32) -> i32\n        contract i >= 0;\n}\nstruct Deck {}\nimpl Pick for Deck {\n    fn pick(&self, i: i32) -> i32 { return i; }\n}\nfn run() -> i32 {\n    let d = Deck {};\n    return d.pick(1);\n}\n";
            let expected = "```wado\nfn pick(&self, i: i32) -> i32\n    contract i >= 0\n```";
            let call = hover_at(source, 10, 14).await.expect("hover on pick call");
            assert_eq!(call.contents.value, expected);
            let decl = hover_at(source, 6, 8).await.expect("hover on pick decl");
            assert_eq!(decl.contents.value, expected);
        });
    }

    #[test]
    fn impl_method_hover_reads_the_trait_contract_under_its_own_names() {
        futures::executor::block_on(async {
            let source = "trait Pick with () {\n    fn pick(&self, i: i32) -> i32\n        contract i >= 0;\n}\nstruct Deck {}\nimpl Pick for Deck {\n    fn pick(&self, j: i32) -> i32 { return j; }\n}\nfn run() -> i32 {\n    let d = Deck {};\n    return d.pick(1);\n}\n";
            let call = hover_at(source, 10, 14).await.expect("hover on pick call");
            assert_eq!(
                call.contents.value,
                "```wado\nfn pick(&self, j: i32) -> i32\n    contract j >= 0\n```"
            );
        });
    }

    #[test]
    fn builtin_type_decl_hover() {
        futures::executor::block_on(async {
            // A named definition-less type (`pub type Buf<T>;`) renders its
            // signature on hover, like a newtype/struct declaration.
            let source = "pub type Buf<T>;\nfn run() {}\n";
            let result = hover_at(source, 0, 9).await.expect("hover on Buf");
            assert!(
                result.contents.value.contains("type Buf<T>"),
                "got: {}",
                result.contents.value
            );
        });
    }

    #[test]
    fn let_mut_hover() {
        futures::executor::block_on(async {
            let source = "fn f() -> i32 {\n    let mut x: i32 = 1;\n    return x;\n}\n";
            let result = hover_at(source, 2, 11).await.expect("hover on x");
            assert_eq!(result.contents.value, "```wado\nlet mut x: i32\n```");
        });
    }

    #[test]
    fn destructured_field_hover() {
        futures::executor::block_on(async {
            let source = concat!(
                "struct Point { x: i32, y: i32 }\n",
                "fn f(p: Point) -> i32 {\n",
                "    let { x, y } = p;\n",
                "    return x;\n",
                "}\n",
            );
            let result = hover_at(source, 3, 11).await.expect("hover on x");
            assert_eq!(result.contents.value, "```wado\nlet x: i32\n```");
        });
    }

    #[test]
    fn unannotated_let_hover_shows_the_inferred_type() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn f() -> String {\n",
                "    let name = \"world\";\n",
                "    return `Hello, ${name}!`;\n",
                "}\n",
            );
            let result = hover_at(source, 2, 21).await.expect("hover on name");
            assert_eq!(result.contents.value, "```wado\nlet name: String\n```");
        });
    }

    #[test]
    fn untyped_closure_param_hover_shows_the_inferred_type() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn f() -> i32 {\n",
                "    let g: fn(i32) -> i32 = |x| x + 1;\n",
                "    return g(1);\n",
                "}\n",
            );
            let result = hover_at(source, 1, 32).await.expect("hover on x");
            assert_eq!(result.contents.value, "```wado\n|x: i32|\n```");
        });
    }

    #[test]
    fn closure_param_hover() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn f() -> i32 {\n",
                "    let g = |x: i32| x + 1;\n",
                "    return g(1);\n",
                "}\n",
            );
            let result = hover_at(source, 1, 21).await.expect("hover on x");
            assert_eq!(result.contents.value, "```wado\n|x: i32|\n```");
        });
    }

    #[test]
    fn if_let_binding_hover() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn f(opt: Option<i32>) -> i32 {\n",
                "    if let Some(v) = opt {\n",
                "        return v;\n",
                "    }\n",
                "    return 0;\n",
                "}\n",
            );
            let result = hover_at(source, 2, 15).await.expect("hover on v");
            assert_eq!(result.contents.value, "```wado\nlet v: i32\n```");
        });
    }

    #[test]
    fn for_of_keyword_no_synthetic_iter_hover() {
        // The cursor on the `for` keyword of `for x of items { ... }` must
        // never surface the elaborator's synthetic `$iter_N` local. A hover
        // here should return None (the cursor lands between recognised
        // names) or, at most, surface the user's loop variable — never
        // a `let $iter_N` line that exposes compiler internals.
        futures::executor::block_on(async {
            let source = concat!(
                "fn f(items: List<i32>) -> i32 {\n",
                "    let mut total = 0;\n",
                "    for let item of items {\n",
                "        total = total + item;\n",
                "    }\n",
                "    return total;\n",
                "}\n",
            );
            let result = hover_at(source, 2, 4).await;
            if let Some(r) = &result {
                assert!(
                    !r.contents.value.contains("$iter"),
                    "hover on `for` exposed synthetic iter local: {}",
                    r.contents.value
                );
                // The cursor isn't on a name the user wrote, so we should
                // also not surface unrelated symbols (e.g. dragging the
                // user into `Iterator::next` in core:prelude/array.wado).
                assert!(
                    !r.contents.value.contains("fn next")
                        && !r.contents.value.contains("fn into_iter"),
                    "hover on `for` jumped into the iterator impl: {}",
                    r.contents.value
                );
            }
        });
    }

    #[test]
    fn match_arm_binding_hover() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn f(opt: Option<i32>) -> i32 {\n",
                "    return match opt {\n",
                "        Some(v) => v,\n",
                "        null => 0,\n",
                "    };\n",
                "}\n",
            );
            let result = hover_at(source, 2, 19).await.expect("hover on v");
            assert_eq!(result.contents.value, "```wado\nlet v: i32\n```");
        });
    }

    async fn hover_at_with_encoding(
        source: &str,
        line: u32,
        character: u32,
        encoding: PositionEncoding,
    ) -> Option<HoverResult> {
        with_ctx(source, encoding, |ctx| {
            find_hover_opts(ctx, Position { line, character }, true)
        })
        .await
    }

    #[test]
    fn hover_after_non_ascii_identifier_under_utf16() {
        // Pre-existing bug: every query took `position.character + 1` as a
        // compiler byte column, which treated UTF-16 code units as UTF-8
        // bytes. Cursor positions past a multi-byte character on the same
        // line drifted by `byte_len - 1` per character — silently breaking
        // hover on every identifier that followed a non-ASCII string,
        // template, or comment.
        //
        // The fixture puts a use of the parameter `x` on the same line as
        // a comment containing a 3-byte UTF-8 character ('あ'). Under
        // UTF-16 the LSP `character` index of `x` differs from its byte
        // column; the conversion in `text::lsp_position_to_line_col` now
        // bridges them.
        futures::executor::block_on(async {
            // Same-line non-ASCII variant: `あ` lives on the cursor line
            // so the bug fires whether the conversion is wrong or right.
            let source = concat!(
                "fn f(x: i32) -> i32 {\n",
                "    let _s: String = \"あ\"; return x;\n",
                "}\n",
            );
            let line1 = "    let _s: String = \"あ\"; return x;";
            let byte_in_line = line1.rfind('x').unwrap();
            let utf16_in_line: u32 = line1[..byte_in_line]
                .chars()
                .map(|c| c.len_utf16() as u32)
                .sum();
            // Sanity: UTF-16 index differs from byte offset because of `あ`.
            assert_ne!(
                utf16_in_line as usize, byte_in_line,
                "fixture must contain a multi-byte char before the cursor",
            );

            let result = hover_at_with_encoding(source, 1, utf16_in_line, PositionEncoding::Utf16)
                .await
                .expect("hover on return-position x under utf-16 encoding");
            assert_eq!(result.contents.value, "```wado\nx: i32\n```");
        });
    }

    #[test]
    fn hover_on_well_formed_part_survives_unrelated_error() {
        // Partial-result behaviour: a type-error elsewhere in the file must
        // not blank out hover on the unrelated, well-formed function. The
        // elaborator bails on the bad body, but the LSP should still surface
        // signatures for whatever was successfully resolved before/around it.
        futures::executor::block_on(async {
            let source = concat!(
                "fn add(a: i32, b: i32) -> i32 {\n",
                "    return a + b;\n",
                "}\n",
                "fn broken() -> i32 {\n",
                "    return \"not an i32\";\n", // type mismatch
                "}\n",
            );
            let result = hover_at(source, 0, 4).await.expect("hover on `add`");
            assert!(
                result
                    .contents
                    .value
                    .contains("fn add(a: i32, b: i32) -> i32"),
                "got: {}",
                result.contents.value,
            );
        });
    }

    #[test]
    fn item_hover_ignores_a_member_sharing_the_name() {
        // A name scan would answer with the struct field, declared first.
        futures::executor::block_on(async {
            let source = concat!(
                "struct Wrap { helper: i32 }\n",
                "fn helper() -> i32 { return 1; }\n",
                "fn run() -> i32 { return helper(); }\n",
            );
            let result = hover_at(source, 2, 26).await.expect("hover on helper()");
            assert_eq!(result.contents.value, "```wado\nfn helper() -> i32\n```");
        });
    }

    #[test]
    fn hover_on_local_inside_a_closure_call_argument() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn apply(f: fn(i32) -> i32) -> i32 { return f(1); }\n",
                "fn run() -> i32 {\n",
                "    return apply(|n: i32| -> i32 { let doubled = n * 2; return doubled; });\n",
                "}\n",
            );
            let line =
                "    return apply(|n: i32| -> i32 { let doubled = n * 2; return doubled; });";
            let col = line.rfind("doubled").unwrap() as u32;
            let result = hover_at(source, 2, col).await.expect("hover on doubled");
            assert_eq!(result.contents.value, "```wado\nlet doubled: i32\n```");
        });
    }

    #[test]
    fn hover_on_local_inside_a_nested_call_argument_block() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn take(v: i32) -> i32 { return v; }\n",
                "fn run() -> i32 {\n",
                "    return take(1 + b: { let inner: i32 = 2; break b: inner; });\n",
                "}\n",
            );
            let line = "    return take(1 + b: { let inner: i32 = 2; break b: inner; });";
            let col = line.rfind("inner").unwrap() as u32;
            let result = hover_at(source, 2, col).await.expect("hover on inner");
            assert_eq!(result.contents.value, "```wado\nlet inner: i32\n```");
        });
    }

    #[test]
    fn hover_on_local_inside_a_test_block_closure() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn apply(f: fn(i32) -> i32) -> i32 { return f(1); }\n",
                "fn run() {}\n",
                "test \"t\" {\n",
                "    let _ = apply(|n: i32| -> i32 { let scaled = n * 3; return scaled; });\n",
                "}\n",
            );
            let line = "    let _ = apply(|n: i32| -> i32 { let scaled = n * 3; return scaled; });";
            let col = line.rfind("scaled").unwrap() as u32;
            let result = hover_at(source, 3, col).await.expect("hover on scaled");
            assert_eq!(result.contents.value, "```wado\nlet scaled: i32\n```");
        });
    }

    #[test]
    fn hover_on_local_in_let_else_block() {
        futures::executor::block_on(async {
            let source = concat!(
                "fn f() -> i32 {\n",
                "    let opt: Option<i32> = Option::Some(1);\n",
                "    let Some(x) = opt else {\n",
                "        let msg: i32 = -1;\n",
                "        return msg;\n",
                "    };\n",
                "    return x;\n",
                "}\n",
            );
            let result = hover_at(source, 4, 16).await.expect("hover on msg");
            assert_eq!(result.contents.value, "```wado\nlet msg: i32\n```");
        });
    }
}
