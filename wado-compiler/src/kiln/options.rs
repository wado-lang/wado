//! Typed extraction of a Kiln generator's `Options` struct. The driver calls
//! [`extract_options_descriptor`] once per generator component, once its package
//! is type-resolved; the result drives both options validation and the cache-key
//! byte layout. Deliberately strict — only shapes that round-trip through the
//! Component-Model canonical encoder. See WEP 2026-04-12.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::name::to_cm_name;
use crate::primitive::PrimitiveType;
use crate::reach::Reach;
use crate::semantics::Semantics;
use crate::symbol::SymbolKind;
use crate::tir::{
    ResolvedType, StructDef, TemplateId, TirExpr, TirExprKind, TirField, TirFunction, TirModule,
    TirStmtKind, TypeId,
};
use crate::token::Span;
use crate::type_table::TypeTable;

/// Structural description of a generator's `export struct Options`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OptionsDescriptor {
    pub fields: Vec<OptionsField>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionsField {
    pub name: String,
    pub ty: OptionsType,
    /// The literal default the generator's `Options` declares for this field.
    /// Without one, a field is required unless it is an `Option`, `List` or map.
    pub default: Option<CanonicalValue>,
    /// Source position in the generator source. Not persisted across the
    /// descriptor-cache boundary — diagnostics emitted against a cached
    /// descriptor degrade to a zero span, which is acceptable because the
    /// cache is keyed by source hash and the user still sees the field
    /// name.
    #[serde(skip, default)]
    pub span: Span,
}

/// The set of shapes supported inside a generator's `Options` struct.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OptionsType {
    Bool,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    String,
    /// `Option<T>` — missing-and-`null` both resolve to `None`.
    Option(Box<OptionsType>),
    /// `List<T>` — a homogeneous array; a missing field resolves to the empty
    /// list, so a `List` option is optional without an explicit default.
    List(Box<OptionsType>),
    /// `HashMap<String, V>` — an object whose keys are the author's own; a
    /// missing field resolves to the empty map, as a `List` does.
    Map(Box<OptionsType>),
    /// Enum with all-no-payload variants, each by its Component Model name:
    /// the spelling a WIT-described generator gives it, so a generator takes
    /// the same values whether it is named by its source or its component.
    Enum {
        name: String,
        variants: Vec<String>,
    },
    /// Nested struct, recursively described.
    Struct {
        name: String,
        descriptor: OptionsDescriptor,
    },
}

impl OptionsType {
    pub fn describe(&self) -> String {
        match self {
            OptionsType::Bool => "bool".to_string(),
            OptionsType::I8 => "i8".to_string(),
            OptionsType::I16 => "i16".to_string(),
            OptionsType::I32 => "i32".to_string(),
            OptionsType::I64 => "i64".to_string(),
            OptionsType::U8 => "u8".to_string(),
            OptionsType::U16 => "u16".to_string(),
            OptionsType::U32 => "u32".to_string(),
            OptionsType::U64 => "u64".to_string(),
            OptionsType::F32 => "f32".to_string(),
            OptionsType::F64 => "f64".to_string(),
            OptionsType::String => "String".to_string(),
            OptionsType::Option(inner) => format!("Option<{}>", inner.describe()),
            OptionsType::List(inner) => format!("List<{}>", inner.describe()),
            OptionsType::Map(inner) => format!("HashMap<String, {}>", inner.describe()),
            OptionsType::Enum { name, .. } => name.clone(),
            OptionsType::Struct { name, .. } => name.clone(),
        }
    }
}

/// The compiler-side representation of a fully-validated options value.
///
/// Shape mirrors [`OptionsType`] so [`crate::kiln::cache::encode_options_canonical`]
/// can walk the two in lock-step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CanonicalValue {
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    String(String),
    /// `None` when the user wrote `null` or omitted the field on an
    /// `Option<T>` with no struct-level default.
    None,
    Some(Box<CanonicalValue>),
    Enum(String),
    Struct(Vec<(String, CanonicalValue)>),
    /// An array value; empty when a `List` field was omitted.
    List(Vec<CanonicalValue>),
    /// A map value, sorted by key: the order it was written in is not part of
    /// the value, so the generator and the cache key both see one order.
    Map(Vec<(String, CanonicalValue)>),
}

/// The function the generator's entry module declares as `name`, one the Kiln
/// protocol names.
#[expect(
    clippy::disallowed_methods,
    reason = "the Kiln protocol names its functions in the generator's entry module"
)]
pub(super) fn entry_function<'s>(
    sem: &'s Semantics,
    module: &ModuleSource,
    name: &str,
) -> Option<&'s Rc<RefCell<TirFunction>>> {
    let symbol = sem.symbols.lookup_in_module(module, name)?;
    let def = sem.types.defs().of_ast_id(symbol.defined_at)?;
    sem.tir_modules
        .get(module)?
        .function_of(&TemplateId::Declared { def, block: None })
}

/// Locate the `export struct Options` the generator's entry module names, declared
/// there or re-exported, and describe it as an [`OptionsDescriptor`]. `Options`
/// is optional — a generator with no configuration gets an empty descriptor —
/// while `generate` is required.
///
/// # Errors
/// When the module has no TIR or does not export `generate`. A shape failure
/// inside `Options` comes back batched, so one bad field hides no others.
#[expect(
    clippy::disallowed_methods,
    reason = "the Kiln protocol names `Options` in the generator's entry module"
)]
pub fn extract_options_descriptor(
    sem: &Semantics,
    module: &ModuleSource,
) -> Result<OptionsDescriptor, Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();

    if !sem.tir_modules.contains_key(module) {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: Code::GeneratorOptionsUnsupported,
            message: format!(
                "kiln: generator module {:?} has no TIR available",
                module.source_path()
            ),
            span: None,
        });
        return Err(diagnostics);
    }

    if entry_function(sem, module, "generate").is_none() {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: Code::GeneratorOptionsUnsupported,
            message: format!(
                "kiln: generator {:?} does not declare `generate` function",
                module.source_path()
            ),
            span: None,
        });
        return Err(diagnostics);
    }

    // The entry module names `Options`, by declaring it or by re-exporting the
    // declaration, which the generator's other entry points then share.
    let Some(symbol) = sem
        .symbols
        .lookup_in_module(module, "Options")
        .filter(|symbol| matches!(symbol.kind, SymbolKind::Struct(_)))
    else {
        return Ok(OptionsDescriptor { fields: vec![] });
    };
    let declaring = symbol.module_source();
    let options_def = sem.types.defs().def_at(symbol.defined_at);
    let Some(options_struct) = sem.declared_struct(StructDef::Decl(options_def)) else {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: Code::GeneratorOptionsUnsupported,
            message: format!(
                "kiln: `Options` names `{}` in {:?}, which declares no Wado struct of that name",
                symbol.name,
                declaring.source_path()
            ),
            span: None,
        });
        return Err(diagnostics);
    };

    if !sem
        .symbols
        .effective_reach_in_module(module, "Options")
        .is_some_and(|reach| matches!(reach, Reach::Everywhere))
    {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: Code::GeneratorOptionsUnsupported,
            message: "kiln: `Options` must be `pub`, and so must a `use` re-exporting it"
                .to_string(),
            span: Some(span_of(&options_struct.span, declaring)),
        });
    }

    let mut visiting: IndexSet<StructDef> = IndexSet::default();
    visiting.insert(options_struct.def);
    let mut descriptor_fields = Vec::with_capacity(options_struct.fields.len());
    for field in &options_struct.fields {
        // Diagnostic already pushed by lower_field on `None`; continue so
        // every bad field surfaces in one pass.
        if let Some(desc_field) =
            lower_field(field, sem, declaring, &mut visiting, &mut diagnostics)
        {
            descriptor_fields.push(desc_field);
        }
    }

    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(diagnostics);
    }

    Ok(OptionsDescriptor {
        fields: descriptor_fields,
    })
}

fn lower_field(
    field: &TirField,
    sem: &Semantics,
    module: &ModuleSource,
    visiting: &mut IndexSet<StructDef>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<OptionsField> {
    let ty = lower_type(
        field.type_id,
        sem,
        module,
        &field.name,
        visiting,
        diagnostics,
    )?;
    let default = field
        .default_expr
        .as_deref()
        .and_then(|e| evaluate_literal(e, &ty, sem, module, &field.name, diagnostics));
    Some(OptionsField {
        name: field.name.clone(),
        ty,
        default,
        span: field.span,
    })
}

fn lower_type(
    type_id: TypeId,
    sem: &Semantics,
    module: &ModuleSource,
    field_name: &str,
    visiting: &mut IndexSet<StructDef>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<OptionsType> {
    let types = &sem.types;
    if let Some(inner_id) = types.as_option(type_id) {
        let inner = lower_type(inner_id, sem, module, field_name, visiting, diagnostics)?;
        return Some(OptionsType::Option(Box::new(inner)));
    }

    if let Some(elem_id) = types.as_list(type_id) {
        let inner = lower_type(elem_id, sem, module, field_name, visiting, diagnostics)?;
        return Some(OptionsType::List(Box::new(inner)));
    }

    if let Some((key_id, value_id)) = types.as_hash_map(type_id) {
        if !types.is_string(key_id) {
            push_unsupported(
                diagnostics,
                module,
                field_name,
                &format!(
                    "map key type `{}` is not supported in generator options; a map option is keyed by `String`",
                    types.name(key_id)
                ),
            );
            return None;
        }
        let inner = lower_type(value_id, sem, module, field_name, visiting, diagnostics)?;
        return Some(OptionsType::Map(Box::new(inner)));
    }

    match types.get(type_id) {
        ResolvedType::Primitive(p) => match p {
            PrimitiveType::Bool => Some(OptionsType::Bool),
            PrimitiveType::I8 => Some(OptionsType::I8),
            PrimitiveType::I16 => Some(OptionsType::I16),
            PrimitiveType::I32 => Some(OptionsType::I32),
            PrimitiveType::I64 => Some(OptionsType::I64),
            PrimitiveType::U8 => Some(OptionsType::U8),
            PrimitiveType::U16 => Some(OptionsType::U16),
            PrimitiveType::U32 => Some(OptionsType::U32),
            PrimitiveType::U64 => Some(OptionsType::U64),
            PrimitiveType::F32 => Some(OptionsType::F32),
            PrimitiveType::F64 => Some(OptionsType::F64),
            other => {
                push_unsupported(
                    diagnostics,
                    module,
                    field_name,
                    &format!(
                        "primitive type `{}` is not supported in generator options",
                        other.as_str()
                    ),
                );
                None
            }
        },
        ResolvedType::Struct { .. } if types.is_string(type_id) => Some(OptionsType::String),
        ResolvedType::Struct { def, .. } => {
            let nested =
                nested_struct_descriptor(*def, sem, module, field_name, visiting, diagnostics)?;
            Some(OptionsType::Struct {
                name: types.struct_head_mangled_name(*def),
                descriptor: nested,
            })
        }
        ResolvedType::Enum { def } => Some(OptionsType::Enum {
            name: types.decl_name(*def).to_string(),
            variants: enum_variants(*def, sem, module, field_name, diagnostics)?,
        }),
        _ => {
            push_unsupported(
                diagnostics,
                module,
                field_name,
                &format!(
                    "type `{}` is not supported in generator options",
                    types.name(type_id)
                ),
            );
            None
        }
    }
}

fn nested_struct_descriptor(
    def: StructDef,
    sem: &Semantics,
    module: &ModuleSource,
    field_name: &str,
    visiting: &mut IndexSet<StructDef>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<OptionsDescriptor> {
    let struct_name = sem.types.struct_head_mangled_name(def);
    if visiting.contains(&def) {
        push_unsupported(
            diagnostics,
            module,
            field_name,
            &format!("recursive struct `{struct_name}` is not supported in generator options"),
        );
        return None;
    }

    let struct_module = sem.types.struct_head_module(def);
    let Some(nested_struct) = sem.declared_struct(def) else {
        push_unsupported(
            diagnostics,
            module,
            field_name,
            &format!(
                "nested struct `{struct_name}` has no Wado declaration in {:?}",
                struct_module.source_path()
            ),
        );
        return None;
    };

    visiting.insert(def);
    let mut nested_fields = Vec::with_capacity(nested_struct.fields.len());
    let mut any_failed = false;
    for field in &nested_struct.fields {
        match lower_field(field, sem, struct_module, visiting, diagnostics) {
            Some(f) => nested_fields.push(f),
            None => any_failed = true,
        }
    }
    visiting.shift_remove(&def);

    if any_failed {
        return None;
    }

    Some(OptionsDescriptor {
        fields: nested_fields,
    })
}

fn enum_variants(
    def: DefId,
    sem: &Semantics,
    module: &ModuleSource,
    field_name: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Vec<String>> {
    let enum_module = sem.types.def_module(def);
    let declared = (sem.tir_modules.get(enum_module)).and_then(|home| home.enum_of(def));
    let Some(enum_decl) = declared else {
        push_unsupported(
            diagnostics,
            module,
            field_name,
            &format!(
                "enum `{}` has no Wado declaration in {:?}",
                sem.types.decl_name(def),
                enum_module.source_path()
            ),
        );
        return None;
    };

    Some(
        enum_decl
            .cases
            .iter()
            .map(|c| to_cm_name(&c.name))
            .collect(),
    )
}

fn evaluate_literal(
    expr: &TirExpr,
    ty: &OptionsType,
    sem: &Semantics,
    module: &ModuleSource,
    field_name: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<CanonicalValue> {
    if let Some(held) = held_default(expr, sem) {
        return evaluate_literal(&held, ty, sem, module, field_name, diagnostics);
    }
    match (&expr.kind, ty) {
        (TirExprKind::BoolLiteral(b), OptionsType::Bool) => Some(CanonicalValue::Bool(*b)),
        (
            TirExprKind::IntLiteral { value, .. },
            OptionsType::I8 | OptionsType::I16 | OptionsType::I32 | OptionsType::I64,
        ) => Some(CanonicalValue::I64(*value as i64)),
        (
            TirExprKind::IntLiteral { value, .. },
            OptionsType::U8 | OptionsType::U16 | OptionsType::U32 | OptionsType::U64,
        ) => Some(CanonicalValue::U64(*value)),
        (TirExprKind::FloatLiteral { value, .. }, OptionsType::F32 | OptionsType::F64) => {
            if !value.is_finite() {
                push_unsupported(
                    diagnostics,
                    module,
                    field_name,
                    &format!("default float value must be finite, got {value}"),
                );
                return None;
            }
            Some(CanonicalValue::F64(*value))
        }
        (TirExprKind::StringLiteral(s), OptionsType::String) => {
            Some(CanonicalValue::String(s.clone()))
        }
        (TirExprKind::Null, OptionsType::Option(_)) => Some(CanonicalValue::None),
        (TirExprKind::EnumConstruct { case_name, .. }, OptionsType::Enum { variants, .. }) => {
            let case = to_cm_name(case_name);
            if variants.contains(&case) {
                Some(CanonicalValue::Enum(case))
            } else {
                push_unsupported(
                    diagnostics,
                    module,
                    field_name,
                    &format!("default enum case `{case_name}` not in declared variants"),
                );
                None
            }
        }
        (TirExprKind::StructLiteral { fields, .. }, OptionsType::Struct { descriptor, .. }) => {
            let mut out = Vec::with_capacity(descriptor.fields.len());
            for desc_field in &descriptor.fields {
                let matching_field = fields.iter().find(|f| f.name == desc_field.name);
                let value = match matching_field {
                    Some(f) => evaluate_literal(
                        &f.value,
                        &desc_field.ty,
                        sem,
                        module,
                        &desc_field.name,
                        diagnostics,
                    )?,
                    None => {
                        if let Some(v) = &desc_field.default {
                            v.clone()
                        } else {
                            push_unsupported(
                                diagnostics,
                                module,
                                field_name,
                                &format!(
                                    "nested default omits `{}` which has no field-level default",
                                    desc_field.name
                                ),
                            );
                            return None;
                        }
                    }
                };
                out.push((desc_field.name.clone(), value));
            }
            Some(CanonicalValue::Struct(out))
        }
        (_, OptionsType::Option(inner)) => {
            evaluate_literal(expr, inner, sem, module, field_name, diagnostics)
                .map(|v| CanonicalValue::Some(Box::new(v)))
        }
        (_, OptionsType::List(inner)) if let Some(elements) = coerced_array(expr, &sem.types) => {
            elements
                .iter()
                .map(|e| evaluate_literal(e, inner, sem, module, field_name, diagnostics))
                .collect::<Option<Vec<_>>>()
                .map(CanonicalValue::List)
        }
        (_, OptionsType::Map(inner))
            if let Some(pairs) = coerced_array(expr, &sem.types)
                && let Some(pairs) = pairs.iter().map(literal_pair).collect::<Option<Vec<_>>>() =>
        {
            // A repeated key, which only a spelled `HashMap::from` call
            // carries, keeps its last value as that call does.
            let mut entries = BTreeMap::new();
            for (key, value) in pairs {
                let value = evaluate_literal(value, inner, sem, module, field_name, diagnostics)?;
                entries.insert(key.to_string(), value);
            }
            Some(CanonicalValue::Map(entries.into_iter().collect()))
        }
        _ => {
            push_unsupported(
                diagnostics,
                module,
                field_name,
                "default value must be a literal matching the declared type",
            );
            None
        }
    }
}

/// What the holder `expr` calls returns, where `expr` calls a default's
/// holder: a field's default, or one a nested struct literal omits.
fn held_default(expr: &TirExpr, sem: &Semantics) -> Option<TirExpr> {
    let TirExprKind::Call { func, .. } = &expr.kind else {
        return None;
    };
    let Some(template @ TemplateId::Default { .. }) = &func.template else {
        return None;
    };
    let holder = (sem.tir_modules.get(&func.module_source))
        .and_then(|home| home.function_of(template))
        .expect("a struct's module keeps its defaults' holders");
    let holder = holder.borrow();
    let body = holder.body.as_ref().expect("a holder has a body");
    let [stmt] = body.stmts.as_slice() else {
        unreachable!("a holder's body is the one return of its default");
    };
    let TirStmtKind::Return { value: Some(value) } = &stmt.kind else {
        unreachable!("a holder's body is the one return of its default");
    };
    Some(value.clone())
}

/// The elements of a `[…]` or `{ k: v, … }` literal, which literal coercion
/// hands to the target's `From<Array<…>>` (WEP 2026-08-24). Any other call
/// computes its value, so its argument is not the default.
fn coerced_array<'e>(expr: &'e TirExpr, types: &TypeTable) -> Option<&'e [TirExpr]> {
    let TirExprKind::Call { func, args, .. } = &expr.kind else {
        return None;
    };
    let trait_ = func.method_info.as_ref()?.trait_decl()?;
    if !types.is_compiler_item(trait_, CompilerItem::From) {
        return None;
    }
    match args.split() {
        (None, [arg]) => match &arg.expr.kind {
            TirExprKind::ArrayLiteral { elements } => Some(elements),
            _ => None,
        },
        _ => None,
    }
}

/// The key and value of one `k: v` member of a key-value literal.
fn literal_pair(pair: &TirExpr) -> Option<(&str, &TirExpr)> {
    let TirExprKind::TupleLiteral { elements } = &pair.kind else {
        return None;
    };
    let [key, value] = elements.as_slice() else {
        return None;
    };
    let TirExprKind::StringLiteral(key) = &key.kind else {
        return None;
    };
    Some((key, value))
}

fn span_of(span: &Span, module: &ModuleSource) -> DiagnosticSpan {
    DiagnosticSpan::from_span(span, Some(&module.source_path()))
}

fn push_unsupported(
    diagnostics: &mut Vec<Diagnostic>,
    module: &ModuleSource,
    field_name: &str,
    msg: &str,
) {
    diagnostics.push(Diagnostic {
        severity: Severity::Error,
        code: Code::GeneratorOptionsUnsupported,
        message: format!(
            "kiln: Options.{field_name} in {:?}: {msg}",
            module.source_path()
        ),
        span: None,
    });
}

/// Access the TIR module that declared an Options struct. Exposed for the
/// options-validation layer and the CLI provider.
#[must_use]
pub fn tir_module<'a>(sem: &'a Semantics, module: &ModuleSource) -> Option<&'a TirModule> {
    sem.tir_modules.get(module)
}
