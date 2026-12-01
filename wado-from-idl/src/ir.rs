//! Intermediate representation for Wado code generation

use wado_compiler::WadoHost;
use wado_compiler::ast::HandleClasses;
use wado_compiler::name::CALLBACK_HANDLE_WORD;

/// A cross-interface type import
#[derive(Debug, Clone)]
pub struct WadoImport {
    /// Type names to import (e.g., `["Instant"]`)
    pub type_names: Vec<String>,
    /// Source path (e.g., "wasi:clocks/system-clock")
    pub from_path: String,
}

/// A complete Wado module to be generated
#[derive(Debug, Clone)]
pub struct WadoModule {
    pub package_name: String,
    pub package_version: String,
    pub source_files: Vec<String>,
    /// Optional `#![stdlib("...")]` identity attribute. Set by the
    /// directory-mode driver for bundled stdlib files (the loader reads it
    /// to pin the entry's `ModuleSource` when an editor opens a stdlib
    /// file directly). `None` means the attribute is not emitted.
    pub stdlib_identity: Option<String>,
    /// The `#![wado_host_bound(…)]` host: only a `wado` host links the package.
    pub wado_host_bound: Option<WadoHost>,
    /// Cross-interface `use` imports (e.g., `use { Instant } from "wasi:clocks/system-clock"`)
    pub imports: Vec<WadoImport>,
    pub types: Vec<WadoTypeDef>,
    pub resources: Vec<WadoResource>,
    pub interfaces: Vec<WadoInterface>,
    pub standalone_functions: Vec<WadoFunction>,
    pub worlds: Vec<WadoWorld>,
}

impl WadoModule {
    #[must_use]
    pub fn new(package_name: String, package_version: String) -> Self {
        Self {
            package_name,
            package_version,
            source_files: Vec::new(),
            stdlib_identity: None,
            wado_host_bound: None,
            imports: Vec::new(),
            types: Vec::new(),
            resources: Vec::new(),
            interfaces: Vec::new(),
            standalone_functions: Vec::new(),
            worlds: Vec::new(),
        }
    }

    /// Collect all public names exported by this module (types, resources, effects).
    ///
    /// Skips self-referential newtypes (e.g., `type Instant = Instant`) which arise
    /// from WIT's cross-interface `use` statements and are not defined in this interface.
    #[must_use]
    pub fn public_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for ty in &self.types {
            match ty {
                // Skip self-referential newtypes: they're cross-interface aliases, not definitions
                WadoTypeDef::Newtype(n) => {
                    if let WadoType::Named(target) = &n.target
                        && target == &n.name
                    {
                        continue;
                    }
                    names.push(n.name.clone());
                }
                WadoTypeDef::Enum(e) => names.push(e.name.clone()),
                WadoTypeDef::Flags(f) => names.push(f.name.clone()),
                WadoTypeDef::Struct(s) => names.push(s.name.clone()),
                WadoTypeDef::Variant(v) => names.push(v.name.clone()),
            }
        }
        for r in &self.resources {
            names.push(r.name.clone());
        }
        for e in &self.interfaces {
            names.push(e.name.clone());
        }
        names
    }
}

/// Type definition in Wado
#[derive(Debug, Clone)]
pub enum WadoTypeDef {
    Enum(WadoEnum),
    Flags(WadoFlags),
    Struct(WadoStruct),
    Variant(WadoVariant),
    Newtype(WadoNewtype),
}

#[derive(Debug, Clone)]
pub struct WadoEnum {
    pub name: String,
    pub doc_comment: Option<String>,
    pub cm_attr: Option<String>,
    pub variants: Vec<WadoEnumVariant>,
}

#[derive(Debug, Clone)]
pub struct WadoEnumVariant {
    pub name: String,
    pub doc_comment: Option<String>,
    /// Original WIT kebab-case name for the `#[cm("...")]` attribute
    pub cm_attr: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WadoFlags {
    pub name: String,
    pub doc_comment: Option<String>,
    pub cm_attr: Option<String>,
    pub flags: Vec<WadoFlagMember>,
}

#[derive(Debug, Clone)]
pub struct WadoFlagMember {
    pub name: String,
    pub doc_comment: Option<String>,
    /// Original WIT kebab-case name for the `#[cm("...")]` attribute
    pub cm_attr: String,
}

#[derive(Debug, Clone)]
pub struct WadoStruct {
    pub name: String,
    pub doc_comment: Option<String>,
    pub cm_attr: Option<String>,
    /// Declared `affine`: it holds an `own` handle, a stream or a future.
    pub is_affine: bool,
    pub fields: Vec<WadoField>,
}

#[derive(Debug, Clone)]
pub struct WadoField {
    pub name: String,
    pub ty: WadoType,
    pub doc_comment: Option<String>,
    /// Original WIT kebab-case name for the `#[cm("...")]` attribute
    pub cm_attr: String,
    /// What the field is when a literal leaves it out, as written in Wado.
    pub default: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WadoVariant {
    pub name: String,
    pub doc_comment: Option<String>,
    pub cm_attr: Option<String>,
    /// Declared `affine`: it holds an `own` handle, a stream or a future.
    pub is_affine: bool,
    pub cases: Vec<WadoVariantCase>,
}

#[derive(Debug, Clone)]
pub struct WadoVariantCase {
    pub name: String,
    pub payload: Option<WadoType>,
    pub doc_comment: Option<String>,
    /// Original WIT kebab-case name for the `#[cm("...")]` attribute
    pub cm_attr: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WadoNewtype {
    pub name: String,
    pub cm_attr: Option<String>,
    pub target: WadoType,
    /// The constants of the `impl` block following the newtype.
    pub constants: Vec<WadoConstant>,
}

#[derive(Debug, Clone)]
pub struct WadoResource {
    pub name: String,
    pub doc_comment: Option<String>,
    pub cm_attr: String,
    /// `linearity = "unrestricted"`: a copyable handle that owns nothing,
    /// rather than an affine CM handle. Required on both sides of `extends`.
    pub unrestricted: bool,
    /// `classes = "lo..=hi"`: the class numbers an unrestricted resource's
    /// handles carry, its own `lo` and its descendants' the rest.
    pub classes: Option<HandleClasses>,
    /// The parent resource of a `resource X extends Y`.
    pub extends: Option<String>,
    pub methods: Vec<WadoFunction>,
    /// The names this resource declares absent: inherited instance methods a
    /// handle of it must not reach, and the bare name of an overloaded member.
    pub unavailable: Vec<WadoUnavailable>,
    /// The constants of the `impl` block following the resource.
    pub constants: Vec<WadoConstant>,
}

/// A name declared absent, with the reason its `#[unavailable]` gives.
#[derive(Debug, Clone)]
pub struct WadoUnavailable {
    pub name: String,
    /// An instance method's name, reserved with `self`, rather than a static's.
    pub instance: bool,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct WadoConstant {
    pub name: String,
    pub ty: WadoType,
    /// The value, as Wado source.
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct WadoInterface {
    pub name: String,
    pub doc_comment: Option<String>,
    pub cm_interface: String,
    pub functions: Vec<WadoFunction>,
}

#[derive(Debug, Clone)]
pub struct WadoFunction {
    pub name: String,
    pub doc_comment: Option<String>,
    pub cm_attr: String,
    pub params: Vec<WadoParam>,
    pub return_type: Option<WadoType>,
    pub is_async: bool,
    pub never_returns: bool,
}

#[derive(Debug, Clone)]
pub struct WadoParam {
    pub name: String,
    pub ty: WadoType,
    /// Original WIT kebab-case name for the `#[cm_params]` attribute
    pub wit_name: String,
    /// The default argument, as Wado source
    pub default: Option<String>,
    /// Whether a `list<T>` it is typed takes a `&ListView<T>`, as
    /// `wit_consume::lent_list_elem` decides.
    pub lends_view: bool,
}

#[derive(Debug, Clone)]
pub struct WadoWorld {
    pub name: String,
    /// The canonical WIT world name (e.g., "wasi:http/proxy@0.3.0")
    pub canonical_name: String,
    pub doc_comment: Option<String>,
    pub imports: Vec<WadoWorldImport>,
    pub exports: Vec<WadoWorldExport>,
}

/// World import: bare interface reference (`import Foo;`).
///
/// WIT-faithful: matches WIT's `import wasi:foo/bar;` form. Resolution to the
/// CM FQ name happens via the referenced `pub interface Foo` declaration's
/// `#[cm(...)]` attribute on the consumer side.
#[derive(Debug, Clone)]
pub struct WadoWorldImport {
    pub interface_name: String,
}

#[derive(Debug, Clone)]
pub enum WadoWorldExport {
    /// `export Foo;` — interface export. Functions/resources are sourced from
    /// the referenced interface declaration.
    Interface(WadoWorldExportInterface),
    /// `export [async] fn name(...) -> ret;` — direct function export. Used by
    /// synthetic / user-authored worlds that don't go through `wado-from-idl`.
    Function(WadoWorldExportFn),
}

#[derive(Debug, Clone)]
pub struct WadoWorldExportInterface {
    pub interface_name: String,
}

#[derive(Debug, Clone)]
pub struct WadoWorldExportFn {
    pub name: String,
    pub is_async: bool,
    pub params: Vec<WadoParam>,
    pub return_type: Option<WadoType>,
}

/// Wado type representation
#[derive(Debug, Clone, PartialEq)]
pub enum WadoType {
    // Primitives
    Bool,
    Char,
    I8,
    I16,
    I32,
    I64,
    I128,
    U8,
    U16,
    U32,
    U64,
    U128,
    F32,
    F64,
    String,

    // Compound types
    Option(Box<WadoType>),
    Result {
        ok: Option<Box<WadoType>>,
        err: Option<Box<WadoType>>,
    },
    List(Box<WadoType>),
    /// 🗺️ `map<K, V>`, whose Wado spelling is `HashMap<K, V>`.
    HashMap(Box<WadoType>, Box<WadoType>),
    Tuple(Vec<WadoType>),
    Stream(Box<WadoType>),
    Future(Box<WadoType>),

    // Named types
    Named(String),
    /// A `WebIDL` enum by its Wado name: a string to the host, and its case's
    /// index across the boundary.
    StringEnum(String),
    /// A `WebIDL` dictionary: an object to the host, and a record across the
    /// boundary.
    Dictionary(WadoDictionary),
    /// A `WebIDL` union the guest supplies: any one of its cases to the host,
    /// and a variant across the boundary.
    Union(WadoUnion),

    // References
    Borrow(Box<WadoType>),

    /// `fn mut(params) -> result with effect`, which the host calls back.
    Callback {
        /// The newtype naming the function type, where one does.
        name: Option<String>,
        params: Vec<WadoType>,
        result: Option<Box<WadoType>>,
        effect: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct WadoDictionary {
    /// Its Wado name.
    pub name: String,
    pub fields: Vec<DictionaryField>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DictionaryField {
    /// The member's name on the host's object.
    pub host_name: String,
    pub ty: WadoType,
    /// Whether the host refuses an object without it.
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WadoUnion {
    /// Its Wado name.
    pub name: String,
    pub cases: Vec<UnionCase>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnionCase {
    pub name: String,
    pub ty: WadoType,
}

impl WadoType {
    /// Visits this type and each type it is made of, itself first.
    pub fn walk<'a>(&'a self, visit: &mut impl FnMut(&'a WadoType)) {
        visit(self);
        match self {
            Self::Option(inner)
            | Self::List(inner)
            | Self::Stream(inner)
            | Self::Future(inner)
            | Self::Borrow(inner) => inner.walk(visit),
            Self::HashMap(key, value) => {
                key.walk(visit);
                value.walk(visit);
            }
            Self::Result { ok, err } => {
                for side in [ok, err].into_iter().flatten() {
                    side.walk(visit);
                }
            }
            Self::Tuple(types) => {
                for ty in types {
                    ty.walk(visit);
                }
            }
            Self::Callback { params, result, .. } => {
                for ty in params.iter().chain(result.as_deref()) {
                    ty.walk(visit);
                }
            }
            Self::Dictionary(dictionary) => {
                for field in &dictionary.fields {
                    field.ty.walk(visit);
                }
            }
            Self::Union(union) => {
                for case in &union.cases {
                    case.ty.walk(visit);
                }
            }
            Self::StringEnum(_)
            | Self::Bool
            | Self::Char
            | Self::I8
            | Self::I16
            | Self::I32
            | Self::I64
            | Self::I128
            | Self::U8
            | Self::U16
            | Self::U32
            | Self::U64
            | Self::U128
            | Self::F32
            | Self::F64
            | Self::String
            | Self::Named(_) => {}
        }
    }

    /// What a callback export's name calls an argument or a result of this
    /// type; `None` where neither crosses as one core value.
    pub fn callback_value_word(&self) -> Option<&'static str> {
        match self {
            Self::Named(_) => Some(CALLBACK_HANDLE_WORD),
            _ => self.primitive_name(),
        }
    }

    /// The Wado spelling of a primitive; `None` for any other type.
    pub fn primitive_name(&self) -> Option<&'static str> {
        Some(match self {
            Self::Bool => "bool",
            Self::Char => "char",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::I128 => "i128",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::U128 => "u128",
            Self::F32 => "f32",
            Self::F64 => "f64",
            _ => return None,
        })
    }
}
