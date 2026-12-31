//! The attribute schema: every `#[…]` and `#![…]` the compiler recognizes,
//! where it may be written, and what arguments it takes.

use crate::ast::{
    AstVisitor, AttrArg, Attribute, Expr, Function, GenericParam, InnerAttribute, Item, Module,
    NamePolicy, Stmt, WorldExport, walk_expr, walk_function, walk_generic_params, walk_item,
    walk_stmt,
};
use crate::elaborator::util::parse_u128_literal;
use crate::token::Span;

pub const ALLOC: &str = "allocator";
pub const ALLOW: &str = "allow";
pub const AMBIENT: &str = "ambient";
pub const CANONICAL: &str = "canonical";
pub const CM: &str = "cm";
pub const CM_DEMANDED_IMPORTS: &str = "cm_demanded_imports";
pub const CM_EXPORT: &str = "cm_export";
pub const CM_HOST_IMPORTS: &str = "cm_host_imports";
pub const CM_PARAMS: &str = "cm_params";
pub const COMPILER_ITEM: &str = "compiler_item";
pub const COVERAGE: &str = "coverage";
pub const EXPECT_TRAP: &str = "expect_trap";
pub const EXPORT_NAME: &str = "export_name";
pub const GENERATED: &str = "generated";
pub const IMMEDIATE: &str = "immediate";
pub const INLINE: &str = "inline";
pub const INTERNAL: &str = "internal";
/// See [WEP: `#[must_use]` Types](../../docs/wep-2026-12-26-must-use-types.md).
pub const MUST_USE: &str = "must_use";
pub const NO_PRELUDE: &str = "no_prelude";
pub const OPTIMIZER_CALLEE: &str = "optimizer_callee";
pub const PARAM: &str = "param";
pub const SECRET: &str = "secret";
pub const SHARED_STORAGE: &str = "shared_storage";
/// See [WEP: Builtin Storage and Side-Effect Attributes](../../docs/wep-2026-10-04-builtin-storage-side-effect.md).
pub const SIDE_EFFECT: &str = "side_effect";
pub const STDLIB: &str = "stdlib";
/// See [WEP: Builtin Storage and Side-Effect Attributes](../../docs/wep-2026-10-04-builtin-storage-side-effect.md).
pub const STORAGE: &str = "storage";
pub const SYNOPSIS: &str = "synopsis";
pub const TIMEOUT: &str = "timeout";
pub const TODO: &str = "TODO";
/// See [WEP: Declared Absence](../../docs/wep-2026-09-13-declared-absence.md).
pub const UNAVAILABLE: &str = "unavailable";
pub const WADO_HOST_BOUND: &str = "wado_host_bound";
pub const WASM_MODULE: &str = "wasm_module";
pub const WIRE: &str = "wire";
pub const WORKLOAD: &str = "workload";

/// A place an attribute may be written. `Module` is the inner-attribute
/// position (`#![…]`); every other target takes an outer `#[…]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrTarget {
    Module,
    Function,
    Param,
    GenericParam,
    Global,
    Let,
    Test,
    Struct,
    StructField,
    Enum,
    EnumCase,
    Variant,
    VariantCase,
    Flags,
    FlagsVariant,
    Newtype,
    TupleType,
    BuiltinType,
    Trait,
    Interface,
    Resource,
    World,
    Impl,
    AssociatedConst,
    AssociatedType,
    Use,
}

impl AttrTarget {
    /// How a diagnostic names this place, article and all.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Module => "a module",
            Self::Function => "a function",
            Self::Param => "a parameter",
            Self::GenericParam => "a type parameter",
            Self::Global => "a global",
            Self::Let => "a let statement",
            Self::Test => "a test block",
            Self::Struct => "a struct",
            Self::StructField => "a struct field",
            Self::Enum => "an enum",
            Self::EnumCase => "an enum case",
            Self::Variant => "a variant",
            Self::VariantCase => "a variant case",
            Self::Flags => "a flags declaration",
            Self::FlagsVariant => "a flags member",
            Self::Newtype => "a newtype",
            Self::TupleType => "a tuple type declaration",
            Self::BuiltinType => "a builtin type declaration",
            Self::Trait => "a trait",
            Self::Interface => "an interface",
            Self::Resource => "a resource",
            Self::World => "a world",
            Self::Impl => "an impl block",
            Self::AssociatedConst => "an associated const",
            Self::AssociatedType => "an associated type",
            Self::Use => "a use declaration",
        }
    }

    /// Whether this target takes `#![…]` rather than `#[…]`.
    #[must_use]
    pub fn is_inner(self) -> bool {
        matches!(self, Self::Module)
    }
}

/// The arguments an attribute takes. [`AttrArgs::Read`] is the shape no central
/// rule captures, checked where the attribute is read — for `#[cm]` and
/// `#[canonical]` that reader is the parser, which turns them into a
/// `CmBoundary` on the attribute itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrArgs {
    /// Nothing, as `#[expect_trap]`.
    None,
    /// One string literal, as `#[export_name("run")]`.
    OneString,
    /// One or more string literals, as `#[canonical("wasi", "stream-new")]`.
    Strings,
    /// String literals, or nothing at all: `#[cm_params()]` is what a
    /// zero-parameter CM function names.
    OptionalStrings,
    /// One or more bare identifiers, as `#[allow(dead_code)]` and
    /// `#[ambient(Stdout)]`.
    Idents,
    /// Words, quoted or bare, or nothing at all, as `#[inline]` /
    /// `#[inline("never")]`.
    OptionalWords,
    /// A shape of its own, described here and checked where it is read.
    Read(&'static str),
}

impl AttrArgs {
    /// How a diagnostic spells what this attribute takes.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::None => "no arguments",
            Self::OneString => "one string",
            Self::Strings => "one or more strings",
            Self::OptionalStrings => "strings, or nothing",
            Self::Idents => "one or more bare names",
            Self::OptionalWords => "names, quoted or bare, or nothing",
            Self::Read(shape) => shape,
        }
    }

    /// Whether `args` is what this shape takes. A [`Self::Read`] shape admits
    /// every argument list here, and is checked where it is read.
    fn admits(self, args: &[AttrArg]) -> bool {
        match self {
            Self::Read(_) => true,
            Self::None => args.is_empty(),
            Self::OneString => matches!(args, [AttrArg::Str(_)]),
            Self::Strings => {
                !args.is_empty() && args.iter().all(|arg| matches!(arg, AttrArg::Str(_)))
            }
            Self::OptionalStrings => args.iter().all(|arg| matches!(arg, AttrArg::Str(_))),
            Self::Idents => {
                !args.is_empty() && args.iter().all(|arg| matches!(arg, AttrArg::Ident(_)))
            }
            Self::OptionalWords => args
                .iter()
                .all(|arg| matches!(arg, AttrArg::Ident(_) | AttrArg::Str(_))),
        }
    }
}

/// One attribute's schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttributeSchema {
    pub name: &'static str,
    /// Where the attribute may be written, or [`EVERY_TARGET`] for anywhere.
    pub targets: &'static [AttrTarget],
    pub args: AttrArgs,
    /// What the attribute declares, as a diagnostic spells it.
    pub summary: &'static str,
    /// Set for an attribute that wires the standard library to Wasm and the
    /// Component Model, which a program has no business writing.
    pub stdlib_only: bool,
    /// Set for an attribute that describes a declaration with no body.
    pub bodyless: Option<Bodyless>,
}

/// Why a bodyless attribute is refused where it is written: on a function
/// with a body, and on a `trait` or `interface` method requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bodyless {
    pub on_body: &'static str,
    pub on_requirement: &'static str,
}

/// Every place an attribute can be written, which `#[allow(…)]` reaches. The
/// list is empty so a new [`AttrTarget`] belongs to it without being added.
const EVERY_TARGET: &[AttrTarget] = &[];

/// Every declaration that crosses the Component Model boundary, which is what
/// `#[cm(…)]` names on the CM side.
const CM_TARGET: &[AttrTarget] = &[
    AttrTarget::Function,
    AttrTarget::Struct,
    AttrTarget::StructField,
    AttrTarget::Enum,
    AttrTarget::EnumCase,
    AttrTarget::Variant,
    AttrTarget::VariantCase,
    AttrTarget::Flags,
    AttrTarget::FlagsVariant,
    AttrTarget::Newtype,
    AttrTarget::Interface,
    AttrTarget::Resource,
    AttrTarget::World,
];

/// Every declaration a `#[compiler_item("…")]` can bind. The registry checks
/// each item against the kind it expects; this is the outer bound.
const COMPILER_ITEM_TARGET: &[AttrTarget] = &[
    AttrTarget::Function,
    AttrTarget::Struct,
    AttrTarget::StructField,
    AttrTarget::Enum,
    AttrTarget::EnumCase,
    AttrTarget::Variant,
    AttrTarget::VariantCase,
    AttrTarget::Newtype,
    AttrTarget::TupleType,
    AttrTarget::BuiltinType,
    AttrTarget::Trait,
    AttrTarget::Interface,
    AttrTarget::Resource,
];

/// Every declaration whose serialized form `#[wire(…)]` customizes.
const WIRE_TARGET: &[AttrTarget] = &[
    AttrTarget::Struct,
    AttrTarget::StructField,
    AttrTarget::Enum,
    AttrTarget::EnumCase,
    AttrTarget::Variant,
    AttrTarget::VariantCase,
    AttrTarget::Flags,
];

/// The `#[wire(…)]` keys a declaration reads.
fn wire_keys(target: AttrTarget) -> &'static [&'static str] {
    match target {
        AttrTarget::StructField => &["name", "positional", "default"],
        AttrTarget::EnumCase | AttrTarget::VariantCase => &["name"],
        AttrTarget::Variant => &["name_policy", "tag"],
        AttrTarget::Struct | AttrTarget::Enum | AttrTarget::Flags => &["name_policy"],
        AttrTarget::Module
        | AttrTarget::Newtype
        | AttrTarget::Function
        | AttrTarget::Param
        | AttrTarget::GenericParam
        | AttrTarget::Global
        | AttrTarget::Let
        | AttrTarget::Test
        | AttrTarget::FlagsVariant
        | AttrTarget::TupleType
        | AttrTarget::BuiltinType
        | AttrTarget::Trait
        | AttrTarget::Interface
        | AttrTarget::Resource
        | AttrTarget::World
        | AttrTarget::Impl
        | AttrTarget::AssociatedConst
        | AttrTarget::AssociatedType
        | AttrTarget::Use => unreachable!("`wire` on {} is misplaced", target.describe()),
    }
}

/// Whether a `#[wire(…)]` argument is written in the form its key takes.
fn wire_form_fits(arg: &AttrArg) -> bool {
    match arg.name() {
        "positional" | "default" => matches!(arg, AttrArg::Ident(_)),
        _ => matches!(arg, AttrArg::KeyValue(..)),
    }
}

const FUNCTION_TARGET: &[AttrTarget] = &[AttrTarget::Function];
const TEST_TARGET: &[AttrTarget] = &[AttrTarget::Test];
const MODULE_TARGET: &[AttrTarget] = &[AttrTarget::Module];

/// The valid attributes, in the order a reference lists them. The single source
/// of truth: a name absent here is rejected where it is written.
pub const ATTRIBUTES: &[AttributeSchema] = &[
    AttributeSchema {
        name: ALLOC,
        targets: FUNCTION_TARGET,
        args: AttrArgs::OneString,
        summary: "the allocator this entry point installs",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: ALLOW,
        targets: EVERY_TARGET,
        args: AttrArgs::Idents,
        summary: "waive a lint here",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: AMBIENT,
        targets: &[AttrTarget::Function, AttrTarget::Global],
        args: AttrArgs::Idents,
        summary: "effects a caller need not declare onward",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: CANONICAL,
        targets: FUNCTION_TARGET,
        args: AttrArgs::Read("a namespace and a name, as two strings"),
        summary: "the Component Model canonical built-in this lowers to",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: CM,
        targets: CM_TARGET,
        args: AttrArgs::Read("the CM-side identifier, with an optional `linearity = \"…\"`"),
        summary: "this declaration's identity at the Component Model boundary",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: CM_DEMANDED_IMPORTS,
        targets: MODULE_TARGET,
        args: AttrArgs::OptionalStrings,
        summary: "the host imports an imported component records its exports demand",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: CM_EXPORT,
        targets: &[AttrTarget::Interface],
        args: AttrArgs::OneString,
        summary: "the name a `use` spells an imported component's interface by",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: CM_HOST_IMPORTS,
        targets: MODULE_TARGET,
        args: AttrArgs::Strings,
        summary: "the host capabilities an imported component itself imports",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: CM_PARAMS,
        targets: FUNCTION_TARGET,
        args: AttrArgs::OptionalStrings,
        summary: "the CM-side parameter names",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: COMPILER_ITEM,
        targets: COMPILER_ITEM_TARGET,
        args: AttrArgs::OneString,
        summary: "bind this stdlib declaration to the compiler item of that name",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: COVERAGE,
        targets: &[AttrTarget::Module, AttrTarget::Function, AttrTarget::Impl],
        args: AttrArgs::Read("`off`"),
        summary: "`wado test --coverage` and `--pgo` leave this code unmeasured",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: EXPECT_TRAP,
        targets: TEST_TARGET,
        args: AttrArgs::None,
        summary: "the test passes when its body traps",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: EXPORT_NAME,
        targets: FUNCTION_TARGET,
        args: AttrArgs::OneString,
        summary: "the name this function is exported under",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: GENERATED,
        targets: MODULE_TARGET,
        args: AttrArgs::Read("`by = \"…\"` and `sources = [\"…\"]` metadata"),
        summary: "the file is machine-generated",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: IMMEDIATE,
        targets: FUNCTION_TARGET,
        args: AttrArgs::Read("one parameter name, unquoted"),
        summary: "the parameter lowers to a Wasm immediate",
        stdlib_only: true,
        bodyless: Some(Bodyless {
            on_body: "it describes how codegen lowers the call, and a body is called \
                      rather than lowered",
            on_requirement: "it says how codegen lowers one call, and a requirement is \
                             dispatched to an impl that is called rather than lowered",
        }),
    },
    AttributeSchema {
        name: INLINE,
        targets: FUNCTION_TARGET,
        args: AttrArgs::OptionalWords,
        summary: "how the inliner should treat this function",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: INTERNAL,
        targets: MODULE_TARGET,
        args: AttrArgs::Strings,
        summary: "the modules every item of the file may reach, by path",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: MUST_USE,
        targets: &[
            AttrTarget::Struct,
            AttrTarget::Enum,
            AttrTarget::Variant,
            AttrTarget::Flags,
            AttrTarget::Newtype,
        ],
        args: AttrArgs::None,
        summary: "a statement that discards a value of this type warns",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: NO_PRELUDE,
        targets: MODULE_TARGET,
        args: AttrArgs::None,
        summary: "the file imports no prelude",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: OPTIMIZER_CALLEE,
        targets: FUNCTION_TARGET,
        args: AttrArgs::Read(
            "nothing, or `from = [\"…\"]`, the compiler items whose calls a rewrite turns into \
             calls of this one",
        ),
        summary: "the optimizer may add calls to this function",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: PARAM,
        targets: &[AttrTarget::Global],
        args: AttrArgs::Read("`name = \"…\"` and `from_env = \"…\"`"),
        summary: "the global is a build input",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: SECRET,
        targets: &[AttrTarget::StructField],
        args: AttrArgs::None,
        summary: "the field's value stays out of debug output",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: SHARED_STORAGE,
        targets: &[AttrTarget::StructField],
        args: AttrArgs::None,
        summary: "the field, written `&Array<T>`, shares the storage of the sequence it views",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: SIDE_EFFECT,
        targets: FUNCTION_TARGET,
        args: AttrArgs::Read(
            "`none`, `opaque`, `black_box`, or any of `trap`, `read`, `write` and `hint`, \
             with trap conditions `outside = [a, …]`, `at = [p, …]`, `count = p`, `unset = a` \
             and `negative = p`",
        ),
        summary: "what a call to this declaration does beyond what its signature states",
        stdlib_only: true,
        bodyless: Some(Bodyless {
            on_body: "a body states what it does",
            on_requirement: "the impl it dispatches to has the body that says what it does, \
                             so stating it here binds every call site to a promise no \
                             implementation makes",
        }),
    },
    AttributeSchema {
        name: STDLIB,
        targets: MODULE_TARGET,
        args: AttrArgs::OneString,
        summary: "the bundled stdlib path this file is",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: STORAGE,
        targets: FUNCTION_TARGET,
        args: AttrArgs::Read(
            "one of `none`, `fresh`, `part_of_args`, `holds_args`, `copies_args`, `stores_args` \
             and `opaque`, \
             with an optional `len = p`",
        ),
        summary: "what a call's result shares with its arguments, and what the call keeps",
        stdlib_only: true,
        bodyless: Some(Bodyless {
            on_body: "a body states what it shares and keeps",
            on_requirement: "the impl it dispatches to has the body that says what it shares \
                             and keeps, so stating it here binds every call site to a promise \
                             no implementation makes",
        }),
    },
    AttributeSchema {
        name: SYNOPSIS,
        targets: TEST_TARGET,
        args: AttrArgs::None,
        summary: "`wado doc` renders this test as the module's synopsis",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: TIMEOUT,
        targets: TEST_TARGET,
        args: AttrArgs::Read("`seconds = N`, a whole number of seconds from 1 to 86400"),
        summary: "how long the test may run",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: TODO,
        targets: &[AttrTarget::Module, AttrTarget::Test],
        args: AttrArgs::None,
        summary: "the tests are expected to fail until the work lands",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: UNAVAILABLE,
        targets: FUNCTION_TARGET,
        args: AttrArgs::OneString,
        summary: "the name is reserved, and why a call cannot have it",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: WADO_HOST_BOUND,
        targets: MODULE_TARGET,
        args: AttrArgs::Read("`runtime` or `toolchain`"),
        summary: "the `wado` host a program importing this module runs on",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: WASM_MODULE,
        targets: MODULE_TARGET,
        args: AttrArgs::OneString,
        summary: "the core wasm module name this file imports memory from",
        stdlib_only: true,
        bodyless: None,
    },
    AttributeSchema {
        name: WIRE,
        targets: WIRE_TARGET,
        args: AttrArgs::Read(
            "`name = \"…\"`, `name_policy = \"…\"`, `tag = \"…\"`, `positional`, or `default`",
        ),
        summary: "how serialization spells this declaration",
        stdlib_only: false,
        bodyless: None,
    },
    AttributeSchema {
        name: WORKLOAD,
        targets: TEST_TARGET,
        args: AttrArgs::None,
        summary: "the test states the package's real workload, which `wado test --pgo` records",
        stdlib_only: false,
        bodyless: None,
    },
];

/// The schema for `name`, or `None` where no attribute is written that way.
#[must_use]
pub fn lookup(name: &str) -> Option<&'static AttributeSchema> {
    ATTRIBUTES.iter().find(|schema| schema.name == name)
}

/// The attributes among `attrs` that describe a declaration with no body.
pub fn bodyless(attrs: &[Attribute]) -> impl Iterator<Item = (&Attribute, &'static str, Bodyless)> {
    attrs.iter().filter_map(|attr| {
        let schema = lookup(&attr.name)?;
        Some((attr, schema.name, schema.bodyless?))
    })
}

/// Why an attribute as written is not the one the schema describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttributeFault {
    /// No attribute is written that way.
    Unknown,
    /// Written somewhere the attribute does not belong.
    Misplaced {
        target: AttrTarget,
        schema: &'static AttributeSchema,
    },
    /// Written with `#[…]` where it takes `#![…]`, or the other way round.
    Position {
        target: AttrTarget,
        schema: &'static AttributeSchema,
    },
    /// The wrong number of arguments, or the wrong kind.
    Arguments { schema: &'static AttributeSchema },
    /// A key this declaration does not read.
    Key { key: String, target: AttrTarget },
    /// A key one declaration's attributes already set.
    Repeated { key: String },
    /// A module attribute a second copy of which would change what the first
    /// says.
    RepeatedInModule,
    /// A `name_policy` naming no policy.
    NamePolicy { value: String },
    /// A standard library attribute written in a program.
    StdlibOnly,
    /// `#[workload]` on a test that `other` marks as trapping by design.
    TrapsByDesign { other: &'static str },
    /// `#[workload]` on a test in a `#![TODO]` module.
    WorkloadInTodoModule,
}

impl AttributeFault {
    /// The sentence this fault reports.
    #[must_use]
    pub fn message(&self, name: &str) -> String {
        match self {
            Self::Unknown => format!("unknown attribute: `{name}`"),
            Self::Misplaced { target, schema } => format!(
                "`{name}` does not belong on {}; it belongs on {}",
                target.describe(),
                list_targets(schema.targets)
            ),
            Self::Position { target, schema } => {
                if target.is_inner() {
                    format!(
                        "`#![{name}]` does not belong to the module; write `#[{name}]` on {}",
                        list_targets(schema.targets)
                    )
                } else {
                    format!(
                        "`#[{name}]` belongs to the module — {}; write `#![{name}]` at the top of the file",
                        schema.summary
                    )
                }
            }
            Self::Arguments { schema } => {
                format!("`{name}` takes {}", schema.args.describe())
            }
            Self::Key { key, target } => format!(
                "`{name}` takes no `{key}` on {}; there it takes `{}`",
                target.describe(),
                wire_keys(*target).join("`, `")
            ),
            Self::Repeated { key } => {
                format!("`{name}({key})` is written twice on one declaration")
            }
            Self::RepeatedInModule => format!("`#![{name}]` is written twice in one module"),
            Self::NamePolicy { value } => {
                let known: Vec<&str> = NamePolicy::WRITTEN.iter().map(|(n, _)| *n).collect();
                format!(
                    "`{name}(name_policy = \"{value}\")` names no policy; one is `{}`",
                    known.join("`, `")
                )
            }
            Self::StdlibOnly => format!("`{name}` is valid only in the standard library"),
            Self::TrapsByDesign { other } => format!(
                "`{WORKLOAD}` cannot mark a test that `{other}` marks: a workload must return, \
                 and such a test traps by design"
            ),
            Self::WorkloadInTodoModule => format!(
                "`{WORKLOAD}` cannot mark a test in a module that `#![{TODO}]` marks: a workload \
                 must return, and every test there traps by design"
            ),
        }
    }
}

/// The targets a diagnostic lists, as prose.
fn list_targets(targets: &[AttrTarget]) -> String {
    if targets.is_empty() {
        return "any declaration".to_string();
    }
    let mut out = String::new();
    for (index, target) in targets.iter().enumerate() {
        if index > 0 {
            out.push_str(if index + 1 == targets.len() {
                " or "
            } else {
                ", "
            });
        }
        out.push_str(target.describe());
    }
    out
}

/// What is wrong with an attribute as written, where a central rule decides.
/// `None` means the schema admits it. `in_program` says the attribute sits in
/// a program rather than the standard library or a Wasm asset's bindings.
#[must_use]
pub fn check(written: &WrittenAttribute<'_>, in_program: bool) -> Option<AttributeFault> {
    let WrittenAttribute {
        name, args, target, ..
    } = *written;
    let Some(schema) = lookup(name) else {
        return Some(AttributeFault::Unknown);
    };
    if schema.stdlib_only && in_program {
        return Some(AttributeFault::StdlibOnly);
    }
    if !schema.targets.is_empty() && !schema.targets.contains(&target) {
        // An attribute that belongs only in the other position is written in
        // the wrong one, which says what to write instead of where.
        let wrong_position = schema
            .targets
            .iter()
            .all(|admitted| admitted.is_inner() != target.is_inner());
        let fault = if wrong_position {
            AttributeFault::Position { target, schema }
        } else {
            AttributeFault::Misplaced { target, schema }
        };
        return Some(fault);
    }
    if !schema.args.admits(args) {
        return Some(AttributeFault::Arguments { schema });
    }
    if name == WIRE {
        return wire_fault(written, schema);
    }
    if name == INTERNAL
        && written
            .earlier_in_module
            .iter()
            .any(|attr| attr.name == INTERNAL)
    {
        return Some(AttributeFault::RepeatedInModule);
    }
    if name == COVERAGE && !matches!(args, [AttrArg::Ident(word)] if word.name == "off") {
        return Some(AttributeFault::Arguments { schema });
    }
    if name == WADO_HOST_BOUND && WadoHost::from_args(args).is_none() {
        return Some(AttributeFault::Arguments { schema });
    }
    if name == TIMEOUT {
        if written.earlier.iter().any(|attr| attr.name == TIMEOUT) {
            return Some(AttributeFault::Repeated {
                key: "seconds".to_string(),
            });
        }
        if written_timeout_seconds(args).is_none() {
            return Some(AttributeFault::Arguments { schema });
        }
    }
    if name == WORKLOAD && written.in_todo_module {
        return Some(AttributeFault::WorkloadInTodoModule);
    }
    traps_by_design_beside_workload(name, written.earlier)
        .map(|other| AttributeFault::TrapsByDesign { other })
}

/// The test attributes that say a test traps by design, which a workload must
/// not: recording one stops at the trap.
const TRAPS_BY_DESIGN: &[&str] = &[EXPECT_TRAP, TODO];

/// The attribute marking a test as trapping by design that meets `#[workload]`
/// when `name` is written after `earlier`, so the later of the two reports.
fn traps_by_design_beside_workload(name: &str, earlier: &[Attribute]) -> Option<&'static str> {
    let trapping = |name: &str| TRAPS_BY_DESIGN.iter().copied().find(|t| *t == name);
    if name == WORKLOAD {
        return earlier.iter().find_map(|attr| trapping(&attr.name));
    }
    let other = trapping(name)?;
    earlier
        .iter()
        .any(|attr| attr.name == WORKLOAD)
        .then_some(other)
}

/// A `wado` host, which links more than a component's standard imports. Each
/// links what the one before it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WadoHost {
    /// `wado-runtime`, which `wado exe` links: `core:process` among
    /// its imports.
    Runtime,
    /// The `wado` command running a component itself (`run`, `test`,
    /// `serve`), which adds what needs the compiler: `core:eval`.
    Toolchain,
}

impl WadoHost {
    /// The host `#![wado_host_bound(…)]` names, which [`check`] admits in no
    /// other form.
    #[must_use]
    pub fn from_args(args: &[AttrArg]) -> Option<Self> {
        match args {
            [AttrArg::Ident(word)] => Self::from_word(&word.name),
            _ => None,
        }
    }

    /// The host named by the word the attribute takes.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "runtime" => Some(Self::Runtime),
            "toolchain" => Some(Self::Toolchain),
            _ => None,
        }
    }

    /// The word the attribute takes for this host.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Toolchain => "toolchain",
        }
    }
}

/// Whether `attrs` holds `#[coverage(off)]`, which [`check`] admits in no other
/// form.
#[must_use]
pub fn coverage_off(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| attr.name == COVERAGE)
}

/// A day: the longest a test may be given. Refusing more where it is written
/// keeps every reader of the seconds clear of an overflow.
const MAX_TIMEOUT_SECONDS: u64 = 86_400;

/// The seconds `#[timeout(seconds = N)]` grants, which [`check`] admits in no
/// other form. Seconds alone, since the runner's clock ticks once a second.
fn written_timeout_seconds(args: &[AttrArg]) -> Option<u64> {
    let [AttrArg::KeyNumber(key, number)] = args else {
        return None;
    };
    if key != "seconds" {
        return None;
    }
    let seconds = u64::try_from(parse_u128_literal(number).ok()?).ok()?;
    (1..=MAX_TIMEOUT_SECONDS)
        .contains(&seconds)
        .then_some(seconds)
}

/// The seconds a `#[timeout(seconds = N)]` among `attrs` grants.
#[must_use]
pub fn timeout_seconds(attrs: &[Attribute]) -> Option<u64> {
    attrs
        .iter()
        .filter(|attr| attr.name == TIMEOUT)
        .find_map(|attr| written_timeout_seconds(&attr.args))
}

/// The string a `#[wire(key = "...")]` on the declaration writes.
#[must_use]
pub fn wire_value(attrs: &[Attribute], key: &str) -> Option<String> {
    attrs
        .iter()
        .filter(|attr| attr.name == WIRE)
        .find_map(|attr| attr.kv_value(key).map(str::to_string))
}

/// `#[wire(name = "...")]` on a struct field, enum case, or variant case.
#[must_use]
pub fn wire_name_override(attrs: &[Attribute]) -> Option<String> {
    wire_value(attrs, "name")
}

/// `#[wire(name_policy = "...")]` on a declaration. [`check`] refuses a policy
/// `NamePolicy` does not name.
#[must_use]
pub fn wire_name_policy(attrs: &[Attribute]) -> Option<NamePolicy> {
    NamePolicy::parse(&wire_value(attrs, "name_policy")?)
}

fn wire_fault(
    written: &WrittenAttribute<'_>,
    schema: &'static AttributeSchema,
) -> Option<AttributeFault> {
    let admitted = wire_keys(written.target);
    for (index, arg) in written.args.iter().enumerate() {
        let key = arg.name();
        if !admitted.contains(&key) {
            return Some(AttributeFault::Key {
                key: key.to_string(),
                target: written.target,
            });
        }
        if !wire_form_fits(arg) {
            return Some(AttributeFault::Arguments { schema });
        }
        if let AttrArg::KeyValue(_, value) = arg
            && key == "name_policy"
            && NamePolicy::parse(value).is_none()
        {
            return Some(AttributeFault::NamePolicy {
                value: value.value.clone(),
            });
        }
        let mut before = written
            .earlier
            .iter()
            .filter(|attr| attr.name == WIRE)
            .flat_map(|attr| &attr.args)
            .chain(&written.args[..index]);
        if before.any(|seen| seen.name() == key) {
            return Some(AttributeFault::Repeated {
                key: key.to_string(),
            });
        }
    }
    None
}

/// One attribute as written, whatever position it sits in.
#[derive(Debug, Clone, Copy)]
pub struct WrittenAttribute<'a> {
    pub name: &'a str,
    pub args: &'a [AttrArg],
    pub target: AttrTarget,
    pub span: Span,
    /// The attributes written before this one on the same declaration.
    pub earlier: &'a [Attribute],
    /// For a module attribute, the module attributes written before it.
    pub earlier_in_module: &'a [InnerAttribute],
    /// The module is marked `#![TODO]`, so each of its tests traps by design.
    pub in_todo_module: bool,
}

impl<'a> WrittenAttribute<'a> {
    fn outer(
        attrs: &'a [Attribute],
        index: usize,
        target: AttrTarget,
        in_todo_module: bool,
    ) -> Self {
        let attr = &attrs[index];
        Self {
            name: &attr.name,
            args: &attr.args,
            target,
            span: attr.span,
            earlier: &attrs[..index],
            earlier_in_module: &[],
            in_todo_module,
        }
    }

    fn inner(attrs: &'a [InnerAttribute], index: usize) -> Self {
        let attr = &attrs[index];
        Self {
            name: &attr.name,
            args: &attr.args,
            target: AttrTarget::Module,
            span: attr.span,
            earlier: &[],
            earlier_in_module: &attrs[..index],
            in_todo_module: false,
        }
    }
}

/// Call `f` for every attribute written in `module`, with the place it sits.
pub fn for_each_attribute(module: &Module, mut f: impl FnMut(WrittenAttribute<'_>)) {
    let inner = module.inner_attributes();
    for index in 0..inner.len() {
        f(WrittenAttribute::inner(inner, index));
    }
    let mut walk = AttributeWalk {
        report: &mut f,
        in_todo_module: module.has_todo(),
    };
    for item in &module.items {
        walk.visit_item(item);
    }
}

struct AttributeWalk<'a, F: FnMut(WrittenAttribute<'_>)> {
    report: &'a mut F,
    in_todo_module: bool,
}

impl<F: FnMut(WrittenAttribute<'_>)> AttributeWalk<'_, F> {
    fn report(&mut self, attrs: &[Attribute], target: AttrTarget) {
        for index in 0..attrs.len() {
            (self.report)(WrittenAttribute::outer(
                attrs,
                index,
                target,
                self.in_todo_module,
            ));
        }
    }
}

impl<F: FnMut(WrittenAttribute<'_>)> AstVisitor<'_> for AttributeWalk<'_, F> {
    fn visit_item(&mut self, item: &Item) {
        match item {
            Item::Struct(decl) => {
                self.report(&decl.attrs, AttrTarget::Struct);
                for field in &decl.fields {
                    self.report(&field.attrs, AttrTarget::StructField);
                }
            }
            Item::Enum(decl) => {
                self.report(&decl.attrs, AttrTarget::Enum);
                for case in &decl.cases {
                    self.report(&case.attrs, AttrTarget::EnumCase);
                }
            }
            Item::Variant(decl) => {
                self.report(&decl.attrs, AttrTarget::Variant);
                for case in &decl.cases {
                    self.report(&case.attrs, AttrTarget::VariantCase);
                }
            }
            Item::Flags(decl) => {
                if let Some(attrs) = &decl.attributes {
                    self.report(attrs, AttrTarget::Flags);
                }
                for member in &decl.flags {
                    self.report(&member.attrs, AttrTarget::FlagsVariant);
                }
            }
            Item::Newtype(decl) => self.report(&decl.attrs, AttrTarget::Newtype),
            Item::TupleTypeDecl(decl) => self.report(&decl.attrs, AttrTarget::TupleType),
            Item::BuiltinTypeDecl(decl) => self.report(&decl.attrs, AttrTarget::BuiltinType),
            Item::Trait(decl) => {
                self.report(&decl.attrs, AttrTarget::Trait);
                for assoc in &decl.associated_types {
                    self.report(&assoc.attrs, AttrTarget::AssociatedType);
                }
            }
            Item::Interface(decl) => self.report(&decl.attrs, AttrTarget::Interface),
            Item::Resource(decl) => self.report(&decl.attrs, AttrTarget::Resource),
            Item::World(decl) => {
                self.report(&decl.attrs, AttrTarget::World);
                for export in &decl.exports {
                    if let WorldExport::Function(func) = export {
                        for param in &func.params {
                            self.report(&param.attrs, AttrTarget::Param);
                        }
                    }
                }
            }
            Item::Test(decl) => self.report(&decl.attributes, AttrTarget::Test),
            Item::Global(decl) => self.report(&decl.attributes, AttrTarget::Global),
            Item::Impl(decl) => {
                self.report(&decl.attrs, AttrTarget::Impl);
                for binding in &decl.associated_types {
                    self.report(&binding.attrs, AttrTarget::AssociatedType);
                }
                for constant in &decl.constants {
                    self.report(&constant.attrs, AttrTarget::AssociatedConst);
                }
            }
            Item::Use(decl) => self.report(&decl.attrs, AttrTarget::Use),
            Item::Function(_) | Item::Error(_) => {}
        }
        walk_item(self, item);
    }

    fn visit_function(&mut self, func: &Function) {
        self.report(&func.attrs, AttrTarget::Function);
        for param in &func.params {
            self.report(&param.attrs, AttrTarget::Param);
        }
        walk_function(self, func);
    }

    fn visit_generic_params(&mut self, params: &[GenericParam]) {
        for param in params {
            self.report(&param.attrs, AttrTarget::GenericParam);
        }
        walk_generic_params(self, params);
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        if let Stmt::Let(let_stmt) = stmt {
            self.report(&let_stmt.attrs, AttrTarget::Let);
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &Expr) {
        if let Expr::Closure(closure) = expr {
            for param in &closure.params {
                self.report(&param.attrs, AttrTarget::Param);
            }
        }
        walk_expr(self, expr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::StrLit;

    fn check_args(name: &str, args: &[AttrArg], target: AttrTarget) -> Option<AttributeFault> {
        check(
            &WrittenAttribute {
                name,
                args,
                target,
                span: Span::default(),
                earlier: &[],
                earlier_in_module: &[],
                in_todo_module: false,
            },
            false,
        )
    }

    #[test]
    fn a_stdlib_attribute_is_refused_in_a_program_alone() {
        let args = [AttrArg::Str(StrLit::new("mem"))];
        let written = WrittenAttribute {
            name: WASM_MODULE,
            args: &args,
            target: AttrTarget::Module,
            span: Span::default(),
            earlier: &[],
            earlier_in_module: &[],
            in_todo_module: false,
        };
        assert_eq!(check(&written, true), Some(AttributeFault::StdlibOnly));
        assert_eq!(check(&written, false), None);
    }

    #[test]
    fn a_timeout_reads_an_integer_literal_within_a_day() {
        let seconds = |number: &str| {
            written_timeout_seconds(&[AttrArg::KeyNumber(
                "seconds".to_string(),
                number.to_string(),
            )])
        };
        assert_eq!(seconds("30"), Some(30));
        assert_eq!(seconds("1_800"), Some(1800));
        assert_eq!(seconds("0x1E"), Some(30));
        assert_eq!(seconds("1e1"), Some(10));
        assert_eq!(seconds("86400"), Some(MAX_TIMEOUT_SECONDS));
        let shape = lookup(TIMEOUT).unwrap().args.describe();
        assert!(shape.contains(&MAX_TIMEOUT_SECONDS.to_string()), "{shape}");
        for refused in [
            "0",
            "86401",
            "-5",
            "1.5",
            "340282366920938463463374607431768211455",
        ] {
            assert_eq!(seconds(refused), None, "{refused}");
        }
    }

    #[test]
    fn every_wire_target_reads_keys() {
        for &target in WIRE_TARGET {
            assert!(!wire_keys(target).is_empty(), "{}", target.describe());
        }
    }

    #[test]
    fn names_are_unique_and_sorted_case_insensitively() {
        let names: Vec<String> = ATTRIBUTES
            .iter()
            .map(|schema| schema.name.to_lowercase())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(names, sorted, "ATTRIBUTES must be unique and sorted");
    }

    /// An empty target list is [`EVERY_TARGET`], not "nowhere", so only
    /// `#[allow]` may carry one.
    #[test]
    fn only_allow_reaches_every_target() {
        for schema in ATTRIBUTES {
            assert_eq!(
                schema.targets.is_empty(),
                schema.name == ALLOW,
                "`{}` names the wrong target list",
                schema.name
            );
        }
        for target in [AttrTarget::Impl, AttrTarget::Use, AttrTarget::Module] {
            assert!(check_args(ALLOW, &[AttrArg::word("dead_code")], target).is_none());
        }
    }

    /// Only a function can have a body, or be a requirement.
    #[test]
    fn only_function_attributes_are_bodyless() {
        for schema in ATTRIBUTES {
            if schema.bodyless.is_some() {
                assert_eq!(schema.targets, FUNCTION_TARGET, "`{}`", schema.name);
            }
        }
    }

    /// What a fixture cannot state: the `Read` shapes reach their reader
    /// unjudged, however they are written. The faults themselves are stated by
    /// the `attr_*.wado` fixtures, in the source they reject.
    #[test]
    fn a_read_shape_is_left_to_its_reader() {
        assert!(check_args(PARAM, &[], AttrTarget::Global).is_none());
        assert!(
            check_args(
                PARAM,
                &[AttrArg::KeyValue(
                    "from_env".to_string(),
                    StrLit::new("PORT")
                )],
                AttrTarget::Global
            )
            .is_none()
        );
    }
}
