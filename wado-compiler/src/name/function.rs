//! Function and struct names: a function's identity, a method's name and the
//! receiver it mangles.

use super::type_name::{DeclaredHead, FqTraitName, FqTypeName, MangledName};
use super::{
    CLOSURE_CALL_METHOD, CLOSURE_STRUCT_PREFIX, UNCHECKED_TWIN_SUFFIX, before_dae, checked_name,
    mangle_generic_name, unchecked_twin_name,
};
use crate::module_source::ModuleSource;
use crate::tir::ResolvedType;
use crate::{ast, tir};
use std::fmt;

/// A function's identity until `lower` interns it as a `FuncId`: the module that
/// defines it and its mangled name, which spells a method's receiver, its trait
/// and every type argument. Written `{module_source}/{name}`, as in
/// `core:rt/debug_println`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FunctionId {
    pub module_source: ModuleSource,
    pub name: String,
}

impl FunctionId {
    pub fn new(module_source: ModuleSource, name: String) -> Self {
        Self {
            module_source,
            name,
        }
    }

    /// [`Self::new`] over borrowed parts.
    pub fn from_module_source(module_source: &ModuleSource, name: &str) -> Self {
        Self {
            module_source: module_source.clone(),
            name: name.to_string(),
        }
    }
}

impl fmt::Display for FunctionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.module_source, self.name)
    }
}

/// Parsed components of a local method name (without module path).
///
/// This is used to extract struct/trait/method info from names like:
/// - `Point::sum` → `struct_name="Point"`, `trait_name=None`, `method_name="sum"`
/// - `Point^Display::fmt` → `struct_name="Point"`, `trait_name=Some("Display")`, `method_name="fmt"`
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalMethodName {
    /// The receiver's head (`Point`, `S::SeqSerializer`), preserved across
    /// monomorphization. Whether it is a type parameter to substitute is
    /// [`Self::is_type_param_receiver`]'s to say: a projection may be one too.
    ///
    /// With [`Self::struct_type_args`] this is the whole of the receiver's
    /// identity — the mangled `Point<i32>` spelling is [`Self::struct_name`],
    /// derived rather than stored, so the two cannot disagree.
    pub receiver: FqTypeName,
    /// The trait / effect / resource this method implements, named by the
    /// module that declares it — `None` for an inherent method.
    ///
    /// One field, not three. The declaring module, the declaration name and
    /// the instantiated spelling are all rendered from it, so no two of them
    /// can disagree about which trait this is.
    pub trait_name: Option<FqTraitName>,
    /// Concrete `TypeId`s of the trait / resource type arguments at this
    /// impl site (e.g. `[u8]` for `impl Stream<u8> for MockCM`). Empty
    /// for non-generic traits / effects, and for the bare base form
    /// recorded outside of impl-block method context. The dispatch
    /// synthesis consumes this to produce **per-monomorphisation**
    /// dispatch infrastructure: each unique `(base_trait, trait_type_args)`
    /// pair gets its own `$Dispatch_<R>__<args>` struct + global +
    /// per-op wrappers, with the resource's operation types substituted
    /// for that combination.
    pub trait_type_args: Vec<tir::TypeId>,
    /// The receiver's type arguments, structured. Together with `receiver`
    /// they *are* `struct_name`: [`Self::fq_struct_name`] rebuilds the
    /// instantiated receiver from them rather than reading the mangled
    /// `struct_name` back apart.
    pub struct_type_args: Vec<FqTypeName>,
    /// The method name (e.g., "sum" or "fmt")
    pub method_name: String,
    /// Method-level type args (e.g., `[i64]` for `transform<i64>`), structured.
    /// [`Self::full_method_name`] renders them; nothing stores the rendering,
    /// so a call site's spelling and a definition's cannot drift.
    pub method_type_args: Vec<FqTypeName>,
    /// Whether the struct name is a type parameter that should be substituted directly
    /// during monomorphization (e.g., `T^Ord::cmp` where T should become i32).
    pub is_type_param_receiver: bool,
    /// The type a receiver awaiting substitution is: a type parameter, a
    /// projection off one, or a reference to a type holding one. Its spelling
    /// cannot say which: a method's own `T` may shadow its impl's, and a trait
    /// argument holding no parameter (`bool` in `T::X` off `Lift<bool>`) names
    /// no type.
    pub receiver_type: Option<tir::TypeId>,
    /// CM canonical name from `#[cm("...")]` attribute on resource methods.
    /// When set, synthesis generates a CM binding function and rewrites
    /// the call site to use it instead of the original resource method.
    pub cm_name: Option<String>,
}

/// The reference kind of a `&` / `&mut` method receiver.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RefKind {
    ImmutableReference,
    Mut,
}

impl RefKind {
    /// The mangle prefix — the sole spelling of `&` / `&mut` from a `RefKind`.
    #[must_use]
    pub fn prefix(self) -> &'static str {
        match self {
            RefKind::ImmutableReference => "&",
            RefKind::Mut => "&mut",
        }
    }

    /// The ref kind of an AST type, or `None` for a non-reference.
    #[must_use]
    pub fn from_ast(ty: &ast::Type) -> Option<Self> {
        match ty {
            ast::Type::Reference(_) => Some(RefKind::ImmutableReference),
            ast::Type::MutReference(_) => Some(RefKind::Mut),
            _ => None,
        }
    }

    /// The ref kind of a resolved type, or `None` for a non-reference.
    #[must_use]
    pub fn from_resolved(ty: &ResolvedType) -> Option<Self> {
        match ty {
            ResolvedType::Ref(_) => Some(RefKind::ImmutableReference),
            ResolvedType::MutRef(_) => Some(RefKind::Mut),
            _ => None,
        }
    }
}

/// Write a type name's reference prefix. `&` binds directly to the pointee;
/// `&mut` is a word and needs the separator.
pub(super) fn push_ref_prefix(out: &mut String, kind: RefKind) {
    out.push_str(kind.prefix());
    if kind == RefKind::Mut {
        out.push(' ');
    }
}

impl LocalMethodName {
    /// The mangled name of a method that carries no type arguments:
    /// `Struct^Trait::method`, or `Struct::method` for an inherent one.
    pub fn format_local(
        struct_name: &FqTypeName,
        trait_name: Option<&FqTraitName>,
        method_name: &str,
    ) -> String {
        match trait_name {
            Some(trait_name) => format!("{struct_name}^{trait_name}::{method_name}"),
            None => format!("{struct_name}::{method_name}"),
        }
    }

    /// The receiver as a mangled name embeds it: the head with its type
    /// arguments applied (`Point<i32>`).
    ///
    /// Derived from [`Self::receiver`] and [`Self::struct_type_args`] rather
    /// than stored beside them, so it cannot drift from the structure it is a
    /// rendering of.
    #[must_use]
    pub fn struct_name(&self) -> String {
        let rendered: Vec<String> = self
            .struct_type_args
            .iter()
            .map(FqTypeName::to_mangled)
            .collect();
        mangle_generic_name(&self.base_struct_name(), &rendered)
    }

    /// [`Self::struct_name`] in the mangled namespace, so a consumer that keys
    /// on it cannot be handed a declaration name instead.
    #[must_use]
    pub fn mangled_struct_name(&self) -> MangledName {
        MangledName::new(self.struct_name())
    }

    /// The base receiver identity string: `Point`, `S::SeqSerializer`.
    #[must_use]
    pub fn base_struct_name(&self) -> String {
        self.receiver.to_mangled()
    }

    /// [`Self::struct_name`] as the receiver form a mangled name embeds —
    /// rebuilt from the typed receiver and its structured arguments.
    #[must_use]
    pub fn fq_struct_name(&self) -> FqTypeName {
        self.receiver
            .clone()
            .with_args(self.struct_type_args.clone())
    }

    /// Create a new `LocalMethodName` directly from components.
    ///
    /// IMPORTANT: `struct_name` must be the base struct name WITHOUT type parameters.
    /// Use `with_type_args()` or `with_struct_type_args()` to add type parameters.
    ///
    /// `trait_name` names the trait by its declaration, so an alias or a
    /// second module's same-named trait cannot reach the mangle.
    #[must_use]
    pub fn new(
        struct_name: FqTypeName,
        trait_name: Option<FqTraitName>,
        method_name: String,
    ) -> Self {
        Self {
            receiver: struct_name,
            struct_type_args: Vec::new(),
            trait_name,
            trait_type_args: Vec::new(),
            method_name,
            method_type_args: vec![],
            is_type_param_receiver: false,
            receiver_type: None,
            cm_name: None,
        }
    }

    /// Record the trait's arguments, and `awaiting`: the receiver's type where
    /// only substitution says which impl answers.
    pub fn mark_receiver(&mut self, awaiting: Option<tir::TypeId>, trait_args: &[tir::TypeId]) {
        self.is_type_param_receiver = awaiting.is_some();
        self.receiver_type = awaiting;
        self.trait_type_args = trait_args.to_vec();
    }

    /// Whether this names the method's `unchecked` twin, which a call marked
    /// `vouched` reaches. The suffix is the only record: no Wado identifier
    /// can spell its `$`, so a copied [`Self::method_name`] carries it along.
    #[must_use]
    pub fn is_unchecked(&self) -> bool {
        self.method_name.ends_with(UNCHECKED_TWIN_SUFFIX)
    }

    /// Point this name at the method's `unchecked` twin.
    pub fn mark_unchecked(&mut self) {
        assert!(!self.is_unchecked(), "{self:?} already names a twin");
        self.method_name = unchecked_twin_name(&self.method_name);
    }

    /// Point this name at the method a twin is the twin of.
    pub fn mark_checked(&mut self) {
        assert!(self.is_unchecked(), "{self:?} names no twin");
        self.method_name = self.declared_method_name().to_string();
    }

    /// The method as its declaration names it, where this name may name its
    /// `unchecked` twin.
    #[must_use]
    pub fn declared_method_name(&self) -> &str {
        checked_name(&self.method_name)
    }

    /// The trait's declaration name without type args (`"Display"`,
    /// `"Stream"`), which is what the by-name decl indices key on.
    #[must_use]
    pub fn base_trait_name(&self) -> Option<&str> {
        self.trait_name.as_ref().map(FqTraitName::base_name)
    }

    /// The trait this method implements. Two modules can each declare
    /// `interface Logger`; this is what tells their handler impls apart.
    #[must_use]
    pub fn base_trait_head(&self) -> Option<&DeclaredHead> {
        self.trait_name
            .as_ref()
            .and_then(FqTraitName::declared_head)
    }

    /// Create a new `LocalMethodName` with all components including method type args.
    ///
    /// IMPORTANT: `struct_name` must be the base struct name WITHOUT type parameters.
    #[must_use]
    pub fn with_method_type_args(
        struct_name: FqTypeName,
        trait_name: Option<FqTraitName>,
        method_name: String,
        method_type_args: Vec<FqTypeName>,
    ) -> Self {
        debug_assert!(
            struct_name.args().is_empty(),
            "LocalMethodName::with_method_type_args() expects a base receiver without type args, got: {struct_name}"
        );
        Self {
            receiver: struct_name,
            struct_type_args: Vec::new(),
            trait_name,
            trait_type_args: Vec::new(),
            method_name,
            method_type_args,
            is_type_param_receiver: false,
            receiver_type: None,
            cm_name: None,
        }
    }

    /// Create a version of this `LocalMethodName` with type args applied.
    ///
    /// `impl_type_args` are applied to the struct name
    /// (e.g., `"List"` + `["i32"]` → `"List<i32>"`).
    /// `method_type_args` are stored separately (not embedded in `method_name`).
    /// The base struct name and the trait are preserved (not changed by type
    /// args).
    #[must_use]
    pub fn with_type_args(
        &self,
        impl_type_args: &[FqTypeName],
        method_type_args: &[FqTypeName],
    ) -> Self {
        Self {
            struct_type_args: impl_type_args.to_vec(),
            receiver: self.receiver.clone(),
            trait_name: self.trait_name.clone(),
            trait_type_args: self.trait_type_args.clone(),
            method_name: self.method_name.clone(),
            method_type_args: method_type_args.to_vec(),
            is_type_param_receiver: self.is_type_param_receiver,
            receiver_type: self.receiver_type,
            cm_name: self.cm_name.clone(),
        }
    }

    /// Create a version with only struct type args (no method type args).
    /// This is a convenience method for the common case.
    #[must_use]
    pub fn with_struct_type_args(&self, type_args: &[FqTypeName]) -> Self {
        self.with_type_args(type_args, &[])
    }

    /// Create a version with the trait name mangled with type args.
    ///
    /// `trait_type_args` are applied to the trait (e.g. `Stream` + `["u8"]` →
    /// `Stream<u8>`). The trait's declaration and declaring module are
    /// untouched, so decl-index lookups still resolve against the bare
    /// declaration.
    ///
    /// Panics if `self.trait_name` is `None` — type args on an inherent
    /// method don't have a trait to mangle.
    #[must_use]
    pub fn with_trait_type_args(&self, trait_type_args: &[FqTypeName]) -> Self {
        let trait_name = self
            .trait_name
            .as_ref()
            .expect("with_trait_type_args() requires a trait name")
            .head_only()
            .with_args(trait_type_args.to_vec());
        Self {
            trait_name: Some(trait_name),
            ..self.clone()
        }
    }

    /// This method named at the concrete `receiver`: a type parameter's
    /// answer (`T^Ord::cmp` → `i32^Ord::cmp`), or what an `impl` block writes.
    #[must_use]
    pub fn at_owner(&self, receiver: &FqTypeName) -> Self {
        Self {
            receiver: receiver.head_only(),
            struct_type_args: receiver.args().to_vec(),
            is_type_param_receiver: false,
            receiver_type: None,
            ..self.clone()
        }
    }

    /// Get the full method name including type args (e.g., `"transform<i64>"`)
    #[must_use]
    pub fn full_method_name(&self) -> String {
        self.method_with_args(FqTypeName::to_mangled)
    }

    fn method_with_args(&self, spell: fn(&FqTypeName) -> String) -> String {
        let args: Vec<String> = self.method_type_args.iter().map(spell).collect();
        mangle_generic_name(&self.method_name, &args)
    }

    /// Generate the mangled name from the components.
    ///
    /// Produces:
    /// - `StructName::method` for inherent methods
    /// - `StructName^TraitName::method` for trait methods
    /// - `StructName<TypeArgs>::method` for monomorphized methods
    /// - `StructName<TypeArgs>^TraitName::method` for monomorphized trait methods
    #[must_use]
    pub fn to_mangled_name(&self) -> String {
        let method_part = self.full_method_name();
        if let Some(trait_name) = &self.trait_name {
            format!("{}^{}::{}", self.struct_name(), trait_name, method_part)
        } else {
            format!("{}::{}", self.struct_name(), method_part)
        }
    }

    /// [`Self::to_mangled_name`] as source spells it: the receiver, the trait
    /// and the method's type arguments lose their declaring modules.
    ///
    /// The display counterpart of the mangle, derived from the same fields —
    /// so a reader wanting `String::len` out of
    /// `core:prelude/string.wado/String::len` asks the structure rather than
    /// splitting the rendering back apart.
    #[must_use]
    pub fn to_display_name(&self) -> String {
        let receiver = self.fq_struct_name().to_display();
        let method = self.method_with_args(FqTypeName::to_display);
        match &self.trait_name {
            Some(trait_name) => format!("{receiver}^{}::{method}", trait_name.to_display()),
            None => format!("{receiver}::{method}"),
        }
    }

    /// A monomorphization-invariant identity: base struct / trait names and the
    /// bare method name, every type argument dropped, so a generic method and its
    /// instantiations share one key where [`Self::to_mangled_name`] would not.
    ///
    /// For keying a property of the method rather than of the instantiation —
    /// whether it takes `self` by value, say.
    pub fn base_dispatch_key(&self) -> String {
        match &self.trait_name {
            Some(trait_name) => {
                format!(
                    "{}^{}::{}",
                    self.base_struct_name(),
                    trait_name.head_only(),
                    self.method_name
                )
            }
            None => format!("{}::{}", self.base_struct_name(), self.method_name),
        }
    }

    /// True for the synthesized `$call` on a `$Closure_N` functor struct.
    /// Syntactically these are inherent methods, but they dispatch through the
    /// closure's canonical type, whose Wasm signature is fixed — so a caller
    /// that reshapes ABIs must filter them out or the signature will no longer
    /// match the vtable slot they are installed into.
    pub fn is_closure_call(&self) -> bool {
        before_dae(&self.method_name) == CLOSURE_CALL_METHOD && self.is_on_closure()
    }

    /// An inherent method of a `$Closure_N` functor struct: a closure literal's
    /// body. `$call` is the only one a functor is given, so this is it or a
    /// clone `dae` or `param_specialize` made of it, which keeps its receiver
    /// though no vtable slot holds it.
    pub fn is_closure_body(&self) -> bool {
        self.trait_name.is_none() && self.is_on_closure()
    }

    fn is_on_closure(&self) -> bool {
        self.fq_struct_name()
            .decl_name()
            .as_decl_str()
            .starts_with(CLOSURE_STRUCT_PREFIX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module_source::ModuleSourceInterner;

    #[test]
    fn a_function_is_qualified_by_its_module_name() {
        let mut interner = ModuleSourceInterner::new();
        let func = FunctionId::new(interner.core("cli"), "println".to_string());
        assert_eq!(func.to_string(), "core:cli/println");

        let entry =
            FunctionId::from_module_source(&interner.entry_point("/abs/pkg/src/main.wado"), "main");
        assert_eq!(entry.to_string(), "./main.wado/main");
    }
}
