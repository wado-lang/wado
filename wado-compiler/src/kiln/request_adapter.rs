//! The Kiln generator's wire adapter: the export the `core:kiln/generator`
//! world calls, which calls the author's `fn generate(req: Request<T>)`.
use crate::ast::{
    AttrArg, Attribute, Block, CallExpr, EffectHandlerBinding, EffectName, Expr, ExprStmt,
    Function, GenericType, Ident, IdentExpr, Item, LetStmt, Module, NamedType, Param, Pattern,
    ReturnKeyword, ReturnStmt, SelfKind, Stmt, StrLit, StructLiteralExpr, StructLiteralField, Type,
    TypePath, UnaryExpr, UnaryOp, UseDecl, UseItem, Visibility, WithHandlerExpr, bound_name,
};
use crate::attribute::COVERAGE;
use crate::compiler_host::CompilerHost;
use crate::component_model::{CmInterfaceRegistry, SourceInterfaceBatch};
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::name::{
    KILN_ADAPTER_GENERATE, KILN_ADAPTER_NAMESPACE, KILN_GENERATE, kiln_adapter_path,
};
use crate::token::Span;

/// The shared CM interface FQ that carries `InputFile` / `Response` / `Error`.
pub const KILN_TYPES_INTERFACE: &str = "core:kiln/types@0.1.0";

/// Stand a kiln generator's `fn generate(req: Request<T>)` behind the
/// typed-options wire shape: an `export fn generate(primary, inputs, module,
/// options)` builds `let req: Request<T> = Request { primary, … };` and calls
/// the author's function, kept as [`KILN_ADAPTER_GENERATE`], so the wire
/// parameters are never in the author's scope. A `NoOptions` generator omits
/// `options`, an empty record having no CM form. The call runs under
/// `core:kiln`'s `KilnLogSink`, which keeps an event's level as a diagnostic's,
/// where `core:log`'s default sink would write every event to stderr, each line
/// a warning. What the rewrite names of `core:kiln` it reaches through
/// [`KILN_ADAPTER_NAMESPACE`].
pub fn inject_kiln_request_adapter(
    target_world: Option<&str>,
    entry_module: &ModuleSource,
    modules: &mut IndexMap<ModuleSource, Module>,
    source_interfaces: &mut SourceInterfaceBatch,
    host: &impl CompilerHost,
) {
    let (_, worlds) = CmInterfaceRegistry::build_from_stdlib(host);
    if !target_world.is_some_and(|world| worlds.is_generator_world(world)) {
        return;
    }

    let Some(module) = modules.get_mut(entry_module) else {
        return;
    };

    let span = synthesized_span();

    // First pass (read-only): locate the matching `fn generate` and
    // extract the `Request<T>` inner type (or `NoOptions` for the bare
    // `Request` form). Iterates by index so the mutation pass can bypass
    // Rust's borrow checker when it needs to call `module.alloc_ast_id()`.
    let request_names = KilnRequestNames::of(module);
    let mut target: Option<(usize, String, Span, Type, RequestOptions)> = None;
    for (idx, item) in module.items.iter().enumerate() {
        let Item::Function(func) = item else { continue };
        if !func.is_export || func.name != KILN_GENERATE {
            continue;
        }
        let Some(first) = func.params.first() else {
            continue;
        };
        let Some(request_options) = request_names.options_of(&first.ty) else {
            continue;
        };
        target = Some((
            idx,
            first.name.clone(),
            first.span,
            first.ty.clone(),
            request_options,
        ));
        break;
    }

    // A diagnostic about a parameter the rewrite introduces points at the one
    // the author wrote.
    let Some((item_idx, param_name, param_span, request_ty, request_options)) = target else {
        return;
    };

    let has_options = matches!(request_options, RequestOptions::Explicit(_));
    let options_type = match request_options {
        RequestOptions::Explicit(ty) => ty.refreshed(&mut || module.alloc_ast_id()),
        RequestOptions::Default => Type::Named(NamedType::new(
            module.alloc_ast_id(),
            kiln_adapter_path("NoOptions"),
            span,
        )),
    };

    // Without its `core:kiln/types` source, CM resolution takes `InputFile` for a
    // generator-local type and lifts a `List<InputFile>` element as an i32 handle.
    let mut input_file_ty = |module: &mut Module| {
        let named = NamedType::new(module.alloc_ast_id(), kiln_adapter_path("InputFile"), span);
        source_interfaces.insert(named.id, KILN_TYPES_INTERFACE.to_string());
        Type::Named(named)
    };
    let param = |module: &mut Module, name: &str, ty: Type| Param {
        id: module.alloc_ast_id(),
        attrs: Vec::new(),
        name: name.to_string(),
        name_span: param_span,
        ty,
        self_kind: SelfKind::None,
        is_mut: false,
        default: None,
        span: param_span,
    };

    let primary_ty = input_file_ty(module);
    let primary_param = param(module, "primary", primary_ty);
    let inputs_elem = input_file_ty(module);
    let inputs_ty = Type::Generic(GenericType {
        id: module.alloc_ast_id(),
        name: "List".to_string(),
        name_span: span,
        args: vec![inputs_elem],
        span,
    });
    let inputs_param = param(module, "inputs", inputs_ty);
    let module_ty = Type::Named(NamedType::new(
        module.alloc_ast_id(),
        "String".to_string(),
        span,
    ));
    let module_param = param(module, "module", module_ty);
    let options_param = has_options.then(|| param(module, "options", options_type));

    // `let <param_name>: <the author's type> = Request { primary: move primary,
    // inputs: move inputs, … }`, where `options` is the typed `options` argument
    // (or a literal `NoOptions {}` for a no-options generator).
    let ident_field = |module: &mut Module, name: &str| StructLiteralField {
        name: name.to_string(),
        quoted: None,
        name_id: module.alloc_ast_id(),
        name_span: span,
        value: moved(module, name, span),
        is_shorthand: false,
        span,
    };
    let primary_field = ident_field(module, "primary");
    let inputs_field = ident_field(module, "inputs");
    let module_field = ident_field(module, "module");
    let options_field = if has_options {
        ident_field(module, "options")
    } else {
        StructLiteralField {
            name: "options".to_string(),
            quoted: None,
            name_id: module.alloc_ast_id(),
            name_span: span,
            value: empty_struct_literal(module, "NoOptions", span),
            is_shorthand: false,
            span,
        }
    };
    let request_lit = Expr::StructLiteral(Box::new(StructLiteralExpr {
        id: module.alloc_ast_id(),
        path: Some(adapter_type_path(module, "Request", span)),
        type_args: Vec::new(),
        fields: vec![primary_field, inputs_field, module_field, options_field],
        spreads: Vec::new(),
        has_trailing_comma: false,
        span,
    }));
    let let_stmt = Stmt::Let(Box::new(LetStmt {
        id: module.alloc_ast_id(),
        attrs: Vec::new(),
        pattern: Pattern::Ident {
            id: module.alloc_ast_id(),
            name: param_name.clone(),
            span,
        },
        name_span: span,
        is_mut: false,
        ty: Some(request_ty.refreshed(&mut || module.alloc_ast_id())),
        value: Some(request_lit),
        else_block: None,
        span,
    }));

    // `with &mut KilnLogSink {} do { return $kiln_generate(move <param_name>); }`,
    // the call filled in below.
    let sink = Expr::Unary(Box::new(UnaryExpr {
        id: module.alloc_ast_id(),
        op: UnaryOp::MutRef,
        expr: empty_struct_literal(module, "KilnLogSink", span),
        span,
    }));
    let mut with_sink = WithHandlerExpr {
        id: module.alloc_ast_id(),
        handlers: vec![EffectHandlerBinding {
            id: module.alloc_ast_id(),
            effect: None,
            handler: sink,
            span,
        }],
        body: Block {
            id: module.alloc_ast_id(),
            stmts: Vec::new(),
            span,
        },
        do_span: span,
        span,
    };
    let with_stmt_id = module.alloc_ast_id();
    let kiln_use = UseDecl {
        id: module.alloc_ast_id(),
        attrs: Vec::new(),
        visibility: Visibility::Private,
        is_export: false,
        source: StrLit::new("core:kiln"),
        source_span: span,
        source_id: module.alloc_ast_id(),
        items: vec![UseItem::Namespace(Ident {
            id: module.alloc_ast_id(),
            name: KILN_ADAPTER_NAMESPACE.to_string(),
            span,
        })],
        items_span: Some(span),
        attributes: None,
        span,
    };

    let Some(Item::Function(author)) = module.items.get_mut(item_idx) else {
        unreachable!("the first pass found `generate` at this index");
    };
    author.name = KILN_ADAPTER_GENERATE.to_string();
    author.is_export = false;
    author.visibility = Visibility::Private;
    let export_targets = std::mem::take(&mut author.export_targets);
    let return_type = author.return_type.clone();
    let effects = author.effects.clone();
    let effects_source = author.effects_source;
    let (name_span, params_span, fn_span) = (author.name_span, author.params_span, author.span);

    // `return $kiln_generate(move <param_name>);`, the author's body behind its
    // own function's scope.
    let call = Expr::Call(Box::new(CallExpr {
        id: module.alloc_ast_id(),
        callee: ident_expr(module, KILN_ADAPTER_GENERATE, span),
        type_args: Vec::new(),
        args: vec![moved(module, &param_name, span)],
        has_trailing_comma: false,
        span,
    }));
    with_sink.body.stmts = vec![Stmt::Return(ReturnStmt {
        id: module.alloc_ast_id(),
        keyword: ReturnKeyword::Return,
        value: Some(call),
        span,
    })];
    let mut params = vec![primary_param, inputs_param, module_param];
    if let Some(options_param) = options_param {
        params.push(options_param);
    }
    let wire_generate = Function {
        id: module.alloc_ast_id(),
        name: KILN_GENERATE.to_string(),
        name_span,
        visibility: Visibility::Public,
        is_export: true,
        export_targets,
        is_async: false,
        type_params: Vec::new(),
        // No text of the author's lies under it to count.
        attrs: vec![Attribute {
            name: COVERAGE.to_string(),
            args: vec![AttrArg::Ident(Ident {
                id: module.alloc_ast_id(),
                name: "off".to_string(),
                span,
            })],
            cm_boundary: None,
            span,
        }],
        params,
        params_span,
        return_type: return_type.map(|ty| ty.refreshed(&mut || module.alloc_ast_id())),
        effects: effects
            .into_iter()
            .map(|effect| EffectName {
                id: module.alloc_ast_id(),
                ..effect
            })
            .collect(),
        effects_source,
        holds_contracts_of: None,
        body: Some(Block {
            id: module.alloc_ast_id(),
            stmts: vec![
                let_stmt,
                Stmt::Expr(ExprStmt {
                    id: with_stmt_id,
                    expr: Expr::WithHandler(Box::new(with_sink)),
                    span,
                }),
            ],
            span,
        }),
        doc: None,
        span: fn_span,
    };
    module
        .items
        .insert(item_idx + 1, Item::Function(wire_generate));
    module.items.insert(0, Item::Use(kiln_use));
}

fn ident_expr(module: &mut Module, name: &str, span: Span) -> Expr {
    IdentExpr::bare(module.alloc_ast_id(), name, span)
}

/// `move name`.
fn moved(module: &mut Module, name: &str, span: Span) -> Expr {
    Expr::Unary(Box::new(UnaryExpr {
        id: module.alloc_ast_id(),
        op: UnaryOp::Move,
        expr: ident_expr(module, name, span),
        span,
    }))
}

/// `core:kiln`'s type `name`, as a struct literal names it.
fn adapter_type_path(module: &mut Module, name: &str, span: Span) -> TypePath {
    TypePath::new(vec![Ident {
        id: module.alloc_ast_id(),
        name: kiln_adapter_path(name),
        span,
    }])
}

/// `core:kiln`'s `name {}`, for a struct with no fields.
fn empty_struct_literal(module: &mut Module, name: &str, span: Span) -> Expr {
    Expr::StructLiteral(Box::new(StructLiteralExpr {
        id: module.alloc_ast_id(),
        path: Some(adapter_type_path(module, name, span)),
        type_args: Vec::new(),
        fields: Vec::new(),
        spreads: Vec::new(),
        has_trailing_comma: false,
        span,
    }))
}

/// The options binding implied by a `generate` first-parameter type.
enum RequestOptions {
    /// `Request<t>` — bind the explicit options type `t`.
    Explicit(Type),
    /// The bare `Request` — bind the default `NoOptions`.
    Default,
}

/// How a module spells `core:kiln`'s `Request`: the names its `use`s of it
/// bind, and the namespaces it imports `core:kiln` under. Loading precedes
/// resolution, so the imports are what tell `core:kiln`'s apart from a
/// `Request` of the generator's own.
#[derive(Default)]
struct KilnRequestNames<'a> {
    bound: Vec<&'a str>,
    namespaces: Vec<&'a str>,
}

impl<'a> KilnRequestNames<'a> {
    fn of(module: &'a Module) -> Self {
        let mut names = Self::default();
        for decl in module.use_decls() {
            if decl.source != "core:kiln" {
                continue;
            }
            for use_item in &decl.items {
                match use_item {
                    UseItem::Simple { name, alias, .. } if name == "Request" => {
                        names.bound.push(bound_name(name, alias.as_ref()));
                    }
                    UseItem::Namespace(ns) => names.namespaces.push(&ns.name),
                    _ => {}
                }
            }
        }
        names
    }

    /// Classify a `generate` first-parameter type for the adapter rewrite.
    /// `None` for anything but `core:kiln`'s `Request<T>` or bare `Request`,
    /// which the pass leaves untouched.
    fn options_of(&self, ty: &Type) -> Option<RequestOptions> {
        let args = match ty {
            Type::Named(n) if self.bound.contains(&n.name.as_str()) => &[][..],
            Type::Generic(g) if self.bound.contains(&g.name.as_str()) => &g.args[..],
            Type::NamespacedGeneric(g)
                if g.name == "Request" && self.namespaces.contains(&g.namespace.as_str()) =>
            {
                &g.args[..]
            }
            _ => return None,
        };
        match args {
            [] => Some(RequestOptions::Default),
            [options] => Some(RequestOptions::Explicit(options.clone())),
            _ => None,
        }
    }
}

fn synthesized_span() -> Span {
    Span::new(0, 0, 0, 0)
}
