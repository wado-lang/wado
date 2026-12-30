//! Declaration identity: every declaration gets a [`DefId`], the identity the
//! compiler compares. [`DefTable::declare`] is its only constructor, and names
//! travel the other way through [`DefTable::name`].
//!
//! See `docs/wep-2026-08-12-declaration-identity.md`.

use crate::ast;
use crate::ast::{
    AstId, AstVisitor, Function, ImplBlock, Item, Module, Stmt, UseItem, Visibility, bound_name,
    walk_item,
};
use crate::component_model::cm_definition;
use crate::hashmap::{IndexMap, IndexSet};
use std::sync::Arc;

use crate::layered::{LayeredMap, LayeredTable};
use crate::module_source::{CmNamespace, ModuleSource};
use crate::name::TUPLE_TYPE_NAME;
use crate::primitive::PrimitiveType;
use crate::reach::{Reach, Reaches};
use crate::stdlib_snapshot::judged_modules;
use crate::symbol::{SymbolKind, SymbolTable};
use crate::token::Span;

/// One member of a declaration, as [`DefTable::declare_members`] collects it.
struct Member {
    ast_id: AstId,
    name: String,
    kind: DefKind,
    /// The member's own visibility where it declares one — a struct field does,
    /// a case does not and takes its type's.
    visibility: Option<Visibility>,
    span: Span,
}

/// Collect one item's members, so each arm of [`DefTable::declare_members`]
/// states only what differs.
fn members<'a>(
    kind: DefKind,
    items: impl Iterator<Item = (AstId, &'a String, Option<Visibility>, Span)>,
) -> Vec<Member> {
    items
        .map(|(ast_id, name, visibility, span)| Member {
            ast_id,
            name: name.clone(),
            kind,
            visibility,
            span,
        })
        .collect()
}

/// The methods among an item's members. `own_visibility` says whether each
/// writes one, or takes its owner's.
fn methods(declared: &[Function], own_visibility: bool) -> Vec<Member> {
    declared
        .iter()
        .map(|m| Member {
            ast_id: m.id,
            name: m.name.clone(),
            kind: if m.unavailable_attr().is_some() {
                DefKind::ReservedMethod
            } else {
                DefKind::Method
            },
            visibility: own_visibility.then_some(m.visibility),
            span: m.span,
        })
        .collect()
}

/// Identity of a declaration: a dense index minted only by [`DefTable::declare`],
/// so equality is declaration identity and no id exists for a declaration that
/// does not.
///
/// Not [`crate::ast::AstId`]: that is every node's id type and `fresh` is public,
/// so a use-site id would type-check here; it is also sparse.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DefId(u32);

impl std::fmt::Debug for DefId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Def({})", self.0)
    }
}

#[cfg(test)]
impl DefId {
    /// A distinct identity for a unit test that needs one without a [`Defs`].
    pub(crate) fn for_test(raw: u32) -> Self {
        Self(raw)
    }
}

/// What a declaration declares.
///
/// The question "is this name a trait / an effect / a resource" is asked of the
/// declaration, not scanned for by bare name across the per-kind indexes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DefKind {
    Function,
    Effect,
    Struct,
    Enum,
    Flags,
    Variant,
    Trait,
    Newtype,
    /// A named, definition-less builtin type (`pub type Array<T>;`).
    BuiltinType,
    Resource,
    World,
    Global,
    /// A local binding. Declared by the elaborator for navigation, not by the
    /// collect pass over module items.
    Variable,
    /// A struct field.
    Field,
    /// An `enum` case.
    EnumCase,
    /// A `variant` case.
    VariantCase,
    /// A `flags` member.
    FlagsMember,
    /// An `impl` block. It writes no name, so nothing can import it and no
    /// scope answers for it; its identity exists so the methods it declares
    /// have an owner and its own facts have a key.
    Impl,
    /// A method declared by a trait, a resource, an effect interface, or an
    /// `impl` block.
    Method,
    /// A method name `#[unavailable]` reserves. It takes part in name
    /// resolution and is no method.
    ReservedMethod,
    /// An `impl` block's associated constant.
    Constant,
}

impl DefKind {
    fn of(kind: &SymbolKind) -> Self {
        match kind {
            SymbolKind::Function(_) => Self::Function,
            SymbolKind::Effect(_) => Self::Effect,
            SymbolKind::Struct(_) => Self::Struct,
            SymbolKind::Enum(_) => Self::Enum,
            SymbolKind::Flags(_) => Self::Flags,
            SymbolKind::Variant(_) => Self::Variant,
            SymbolKind::Trait(_) => Self::Trait,
            SymbolKind::Newtype(_) => Self::Newtype,
            SymbolKind::BuiltinType => Self::BuiltinType,
            SymbolKind::Variable(_) => Self::Variable,
            SymbolKind::Resource(_) => Self::Resource,
            SymbolKind::World(_) => Self::World,
            SymbolKind::Global(_) => Self::Global,
        }
    }

    /// What to call a declaration of this kind in a diagnostic.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Effect => "effect",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Flags => "flags",
            Self::Variant => "variant",
            Self::Trait => "trait",
            Self::Newtype => "type",
            Self::BuiltinType => "builtin type",
            Self::Resource => "resource",
            Self::World => "world",
            Self::Global => "global",
            Self::Variable => "binding",
            Self::Method | Self::ReservedMethod => "method",
            Self::Constant => "constant",
            Self::Field => "field",
            Self::EnumCase | Self::VariantCase => "case",
            Self::FlagsMember => "flags member",
            Self::Impl => "impl",
        }
    }

    /// Whether a declaration of this kind names a type.
    #[must_use]
    pub fn is_type(self) -> bool {
        matches!(
            self,
            Self::Struct
                | Self::Enum
                | Self::Flags
                | Self::Variant
                | Self::Newtype
                | Self::BuiltinType
                | Self::Resource
        )
    }

    /// What a declaration of this kind is, where it shares the type namespace
    /// without being a type: `an interface` or `a trait`.
    #[must_use]
    pub fn non_type_wording(self) -> Option<&'static str> {
        match self {
            Self::Effect => Some("an interface"),
            Self::Trait => Some("a trait"),
            _ => None,
        }
    }

    /// Whether a declaration of this kind can stand in a `with` clause: an
    /// `interface` or a resource.
    #[must_use]
    pub fn is_effect(self) -> bool {
        matches!(self, Self::Effect | Self::Resource)
    }

    /// Whether a bound or an `impl` header can name a declaration of this kind:
    /// a trait, an `interface` or a resource.
    #[must_use]
    pub fn is_trait_like(self) -> bool {
        self == Self::Trait || self.is_effect()
    }

    /// Whether a declaration of this kind is a case of a sum or bitmask type.
    ///
    /// A case is reachable unqualified wherever its type is in scope, and a
    /// type of the same name always shadows it.
    #[must_use]
    pub fn is_case(self) -> bool {
        matches!(self, Self::EnumCase | Self::VariantCase | Self::FlagsMember)
    }
}

/// The facts every declaration carries, whatever it declares.
#[derive(Debug, Clone)]
struct Def {
    ast_id: AstId,
    module: ModuleSource,
    name: String,
    kind: DefKind,
    visibility: Visibility,
    span: Option<Span>,
    /// The declaration this one is a member of — the struct a field belongs to,
    /// the variant a case belongs to, the trait a method belongs to. `None` for
    /// a module-level declaration.
    parent: Option<DefId>,
    /// Members declared inside this one, in source order.
    members: Vec<DefId>,
    /// Whether a `#[cm(…)]` binds this type to an interface of its own.
    cm_bound: bool,
    /// Declared inside a function body rather than at module level. Two sibling
    /// functions may each declare a `struct Point`, and the mangled namespaces
    /// downstream are name-keyed, so a renderer applies
    /// [`crate::name::mangle_local_item_name`] to keep the two spellings apart.
    /// This tells it to. Nothing reads that spelling back.
    function_local: bool,
}

/// The Component Model coordinate a module's declaration is addressed by: its
/// name, the module's namespace, which a `core:` module has none of, and the
/// module's name in it.
type CmCoordinate = (String, Option<CmNamespace>, String);

/// [`CmCoordinate`] of `name` in `module`; `None` where `module` declares
/// nothing at that boundary.
fn cm_coordinate(name: &str, module: &ModuleSource) -> Option<CmCoordinate> {
    match module {
        ModuleSource::Binding {
            namespace,
            interface,
        } => Some((
            name.to_string(),
            Some(*namespace),
            interface.as_str().to_string(),
        )),
        ModuleSource::Core { name: cm_name } => {
            Some((name.to_string(), None, cm_name.as_str().to_string()))
        }
        _ => None,
    }
}

/// Every declaration in the program, by [`DefId`]. Hands back what a declaration
/// *is*; what a *name* means needs a module scope, which only
/// [`crate::resolve`] runs.
#[derive(Debug, Default)]
pub struct DefTable {
    defs: LayeredTable<Def>,
    by_ast_id: LayeredMap<AstId, DefId>,
    /// Each type declaration by its name and module. A function-local one
    /// yields to the module's own of that name.
    types_by_name: LayeredMap<(String, ModuleSource), DefId>,
    /// The same by the module's Component Model coordinate.
    types_by_cm_name: LayeredMap<CmCoordinate, DefId>,
    /// Each type a package's Component Model interface publishes, with the
    /// modules publishing it and the name each publishes it under: its own
    /// where it is declared `export`, and each one whose `export use` adopts it.
    publishers: LayeredMap<DefId, Vec<(ModuleSource, String)>>,
    /// What every visibility reaches, as the symbol table resolved it.
    reaches: Arc<Reaches>,
}

impl DefTable {
    /// Identify every declaration in the program: the module-level ones the
    /// symbol table collected, then the members each of them declares.
    #[must_use]
    pub fn build(modules: &IndexMap<ModuleSource, Module>, symbols: &SymbolTable) -> Self {
        Self::build_seeded(None, &IndexSet::default(), modules, symbols)
    }

    /// [`Self::build`], over the table of the snapshot serving `served`: each
    /// declaration of theirs keeps its [`DefId`], and only the rest are
    /// identified here, by the ids that follow. `symbols` is layered alike.
    #[must_use]
    pub fn build_seeded(
        seed: Option<&Self>,
        served: &IndexSet<ModuleSource>,
        modules: &IndexMap<ModuleSource, Module>,
        symbols: &SymbolTable,
    ) -> Self {
        let mut table = seed.map_or_else(Self::default, |beneath| Self {
            defs: LayeredTable::over(&beneath.defs),
            by_ast_id: LayeredMap::over(&beneath.by_ast_id),
            types_by_name: LayeredMap::over(&beneath.types_by_name),
            types_by_cm_name: LayeredMap::over(&beneath.types_by_cm_name),
            publishers: LayeredMap::over(&beneath.publishers),
            reaches: Arc::default(),
        });
        table.reaches = Arc::clone(symbols.reaches());
        for (ast_id, symbol) in symbols.iter_own() {
            table.declare(Def {
                ast_id: *ast_id,
                module: symbol.module_source().clone(),
                name: symbol.name.clone(),
                kind: DefKind::of(&symbol.kind),
                visibility: symbol.visibility,
                span: symbol.span,
                parent: None,
                function_local: false,
                members: Vec::new(),
                cm_bound: false,
            });
        }
        for (module, ast) in judged_modules(modules, served) {
            // The tuple family declares a type the symbol table skips — it has
            // no written name, only the `[]` every mangler spells it with — so
            // it would otherwise be the one type in the language with no
            // declaration to name it.
            for item in &ast.items {
                match item {
                    Item::TupleTypeDecl(decl) => {
                        table.declare(Def {
                            ast_id: decl.id,
                            module: module.clone(),
                            name: TUPLE_TYPE_NAME.to_string(),
                            kind: DefKind::BuiltinType,
                            visibility: decl.visibility,
                            span: Some(decl.span),
                            parent: None,
                            function_local: false,
                            members: Vec::new(),
                            cm_bound: false,
                        });
                    }
                    Item::Impl(block) => table.declare_impl_block(module, block, false),
                    _ => {}
                }
                table.note_publication(module, item, symbols);
            }
            table.declare_members(module, ast);
            let mut locals = LocalItems {
                table: &mut table,
                module,
            };
            for item in &ast.items {
                walk_item(&mut locals, item);
            }
        }
        table
    }

    /// Mint an identity. Private on purpose: it is the only constructor of a
    /// [`DefId`], and [`Self::build`] is its only caller, so no pass downstream
    /// can invent a declaration.
    fn declare(&mut self, def: Def) -> DefId {
        let id = DefId(u32::try_from(self.defs.len()).expect("DefId space exhausted"));
        self.by_ast_id.insert(def.ast_id, id);
        if def.kind.is_type() {
            if let Some(key) = cm_coordinate(&def.name, &def.module)
                && !self.types_by_cm_name.contains_key(&key)
            {
                self.types_by_cm_name.insert(key, id);
            }
            let key = (def.name.clone(), def.module.clone());
            if !self.types_by_name.contains_key(&key) {
                self.types_by_name.insert(key, id);
            }
        }
        self.defs.push(def);
        id
    }

    /// Identify each member a module's items declare, under its owner. One the
    /// symbol table collected as `Owner::op` keeps that identity, renamed `op`.
    fn declare_members(&mut self, module: &ModuleSource, ast: &Module) {
        for item in &ast.items {
            self.declare_item_members(module, item);
        }
    }

    /// Identify an `impl` block, which no symbol table row names. Its name is
    /// empty because it writes none, and no spelling reaches what has none.
    fn declare_impl_block(
        &mut self,
        module: &ModuleSource,
        block: &ImplBlock,
        function_local: bool,
    ) {
        if self.by_ast_id.contains_key(&block.id) {
            return;
        }
        self.declare(Def {
            ast_id: block.id,
            module: module.clone(),
            name: String::new(),
            kind: DefKind::Impl,
            visibility: Visibility::Private,
            span: Some(block.span),
            parent: None,
            function_local,
            members: Vec::new(),
            cm_bound: false,
        });
    }

    /// Record what `item` says about the Component Model interfaces that publish
    /// a type: an `export` type is published by its own module, an `export use`
    /// has the adopting module publish each type it names, and a `#[cm(…)]`
    /// type belongs to the interface it binds.
    #[expect(
        clippy::disallowed_methods,
        reason = "an `export use` names its member in the module it adopts from, before any walk"
    )]
    fn note_publication(&mut self, module: &ModuleSource, item: &Item, symbols: &SymbolTable) {
        if let Item::Use(decl) = item
            && decl.is_export
        {
            for use_item in &decl.items {
                if let UseItem::Simple { name, alias, .. } = use_item {
                    let published = bound_name(name, alias.as_ref());
                    if let Some(symbol) = symbols.lookup_in_module(module, published)
                        && let Some(def) = self.of_ast_id(symbol.defined_at)
                    {
                        self.publish(def, module, published);
                    }
                }
            }
            return;
        }
        if item.type_decl().is_some_and(|decl| decl.is_export) {
            let def = self.def_at(item.id());
            let name = self.name(def).to_owned();
            self.publish(def, module, &name);
        }
        if cm_definition(item).is_some()
            && let Some(def) = self.of_ast_id(item.id())
            && self.kind(def).is_type()
        {
            self.own_mut(def).cm_bound = true;
        }
    }

    fn publish(&mut self, def: DefId, module: &ModuleSource, name: &str) {
        let declared_in = self.module(def).clone();
        let earlier = (self.publishers.gathered(&def)).find(|(m, _)| m.same_package(module));
        let Some((_, earlier)) = earlier else {
            self.publishers
                .gather(def, (module.clone(), name.to_string()));
            return;
        };
        assert_eq!(
            earlier, name,
            "analyze rejects an `export use` publishing a type under a second name"
        );
        if *module == declared_in {
            let (publisher, _) = (self.publishers.entry(def).or_default().iter_mut())
                .find(|(m, _)| m.same_package(module))
                .expect("a type is published after it is declared");
            *publisher = declared_in;
        }
    }

    /// The types `module`'s package publishes by `export use`, each with the
    /// name it publishes it under, by that name. A type its own declaration
    /// publishes by `export` is not among them, even where an `export use` names
    /// it too.
    #[must_use]
    pub fn adopted_by(&self, module: &ModuleSource) -> Vec<(DefId, &str)> {
        let mut adopted: Vec<(DefId, &str)> = (self.publishers.iter())
            .filter_map(|(def, publishers)| {
                let (publisher, name) = publishers.iter().find(|(p, _)| p.same_package(module))?;
                (publisher != self.module(*def)).then_some((*def, name.as_str()))
            })
            .collect();
        adopted.sort_by_key(|&(_, name)| name);
        adopted
    }

    /// The type `module` declares under `name`.
    #[must_use]
    pub fn type_named(&self, name: &str, module: &ModuleSource) -> Option<DefId> {
        self.types_by_name
            .get(&(name.to_string(), module.clone()))
            .copied()
    }

    /// [`Self::type_named`], for the module `module_name` in `namespace`; a
    /// `core:` module has none.
    #[must_use]
    pub fn type_at_cm_name(
        &self,
        name: &str,
        namespace: Option<CmNamespace>,
        module_name: &str,
    ) -> Option<DefId> {
        self.types_by_cm_name
            .get(&(name.to_string(), namespace, module_name.to_string()))
            .copied()
    }

    /// Whether an `export fn` in `module` may name `def` in its signature:
    /// `module`'s package publishes it, or a `#[cm(…)]` binds it to an
    /// interface of its own. A stdlib newtype needs neither: a library
    /// publishes the one it reaches as the alias it is (`ByteList` crosses as
    /// `type byte-list = list<u8>`).
    #[must_use]
    pub fn crosses_cm_boundary_from(&self, def: DefId, module: &ModuleSource) -> bool {
        self.get(def).cm_bound
            || (self.kind(def) == DefKind::Newtype && self.module(def).is_core())
            || self
                .publishers
                .gathered(&def)
                .any(|(p, _)| p.same_package(module))
    }

    /// Identify a function-local item (`Stmt::Item`) and its members.
    ///
    /// A local `struct` is a declaration like any other — two functions writing
    /// the same spelling declare two of them — so it gets an identity rather
    /// than a mangled storage name standing in for one.
    fn declare_local_item(&mut self, module: &ModuleSource, item: &Item) {
        if let Item::Impl(block) = item {
            self.declare_impl_block(module, block, true);
            self.declare_item_members(module, item);
            return;
        }
        let (kind, name) = match item {
            Item::Struct(d) => (DefKind::Struct, &d.name),
            Item::Enum(d) => (DefKind::Enum, &d.name),
            Item::Variant(d) => (DefKind::Variant, &d.name),
            Item::Flags(d) => (DefKind::Flags, &d.name),
            Item::Newtype(d) => (DefKind::Newtype, &d.name),
            Item::Trait(d) => (DefKind::Trait, &d.name),
            _ => return,
        };
        if self.by_ast_id.contains_key(&item.id()) {
            return;
        }
        self.declare(Def {
            ast_id: item.id(),
            module: module.clone(),
            name: name.clone(),
            kind,
            visibility: item.visibility().unwrap_or(Visibility::Private),
            span: Some(item.span()),
            parent: None,
            function_local: true,
            members: Vec::new(),
            cm_bound: false,
        });
        self.declare_item_members(module, item);
    }

    fn declare_item_members(&mut self, module: &ModuleSource, item: &Item) {
        let (owner, members) = match item {
            Item::Struct(s) => (
                s.id,
                members(
                    DefKind::Field,
                    s.fields
                        .iter()
                        .map(|f| (f.id, &f.name, Some(f.visibility), f.span)),
                ),
            ),
            Item::Enum(e) => (
                e.id,
                members(
                    DefKind::EnumCase,
                    e.cases.iter().map(|c| (c.id, &c.name, None, c.span)),
                ),
            ),
            Item::Variant(v) => (
                v.id,
                members(
                    DefKind::VariantCase,
                    v.cases.iter().map(|c| (c.id, &c.name, None, c.span)),
                ),
            ),
            Item::Flags(f) => (
                f.id,
                members(
                    DefKind::FlagsMember,
                    f.flags.iter().map(|m| (m.id, &m.name, None, m.span)),
                ),
            ),
            Item::Trait(t) => (t.id, methods(&t.methods, true)),
            Item::Resource(r) => (r.id, methods(&r.methods, false)),
            Item::Interface(i) => (i.id, methods(&i.methods, false)),
            Item::Impl(b) => {
                let mut all = methods(&b.methods, true);
                all.extend(members(
                    DefKind::Constant,
                    b.constants
                        .iter()
                        .map(|c| (c.id, &c.name, Some(c.visibility), c.span)),
                ));
                (b.id, all)
            }
            _ => return,
        };
        let Some(owner) = self.of_ast_id(owner) else {
            return;
        };
        let owner_visibility = self.visibility(owner);
        for member in members {
            let id = match self.of_ast_id(member.ast_id) {
                // A seed already linked it; linking again lists it twice.
                Some(id) if self.get(id).parent == Some(owner) => continue,
                Some(id) => {
                    let def = self.own_mut(id);
                    def.parent = Some(owner);
                    def.kind = member.kind;
                    def.name = member.name;
                    id
                }
                None => self.declare(Def {
                    ast_id: member.ast_id,
                    module: module.clone(),
                    name: member.name,
                    kind: member.kind,
                    visibility: member.visibility.unwrap_or(owner_visibility),
                    span: Some(member.span),
                    parent: Some(owner),
                    function_local: false,
                    members: Vec::new(),
                    cm_bound: false,
                }),
            };
            self.own_mut(owner).members.push(id);
        }
    }

    fn get(&self, def: DefId) -> &Def {
        self.defs.get(def.0 as usize)
    }

    fn own_mut(&mut self, def: DefId) -> &mut Def {
        self.defs.own_mut(def.0 as usize)
    }

    /// The module that declares `def`.
    #[must_use]
    pub fn module(&self, def: DefId) -> &ModuleSource {
        &self.get(def).module
    }

    /// The name `def`'s declaration writes — a rendering for diagnostics and for
    /// mangling, never a key.
    #[must_use]
    pub fn name(&self, def: DefId) -> &str {
        &self.get(def).name
    }

    /// Whether `def` was declared inside a function body.
    ///
    /// A renderer needs this: two sibling functions' `struct Point` are two
    /// declarations with one name, and a name-keyed registry downstream cannot
    /// tell them apart unless the rendering does.
    #[must_use]
    pub fn is_function_local(&self, def: DefId) -> bool {
        self.get(def).function_local
    }

    /// The node that declares `def`.
    #[must_use]
    pub fn ast_id(&self, def: DefId) -> AstId {
        self.get(def).ast_id
    }

    #[must_use]
    pub fn kind(&self, def: DefId) -> DefKind {
        self.get(def).kind
    }

    /// The primitive `def` declares, if it declares one.
    #[must_use]
    pub fn primitive(&self, def: DefId) -> Option<PrimitiveType> {
        if self.kind(def) != DefKind::BuiltinType {
            return None;
        }
        PrimitiveType::from_name(self.name(def))
    }

    #[must_use]
    pub fn visibility(&self, def: DefId) -> Visibility {
        self.get(def).visibility
    }

    /// Whether code in `module` may name `def`, as its visibility allows.
    #[must_use]
    pub fn nameable_from(&self, def: DefId, module: &ModuleSource) -> bool {
        self.reaches.admits(&self.reach(def), module)
    }

    /// How far `def` reaches from its own declaration.
    #[must_use]
    pub fn reach(&self, def: DefId) -> Reach {
        self.reaches.reach(self.visibility(def), self.module(def))
    }

    pub fn reaches(&self) -> &Reaches {
        &self.reaches
    }

    #[must_use]
    pub fn span(&self, def: DefId) -> Option<Span> {
        self.get(def).span
    }

    /// The declaration `def` is a member of, or `None` for a module-level one.
    #[must_use]
    pub fn parent(&self, def: DefId) -> Option<DefId> {
        self.get(def).parent
    }

    /// The members `def` declares, in source order.
    #[must_use]
    pub fn members(&self, def: DefId) -> &[DefId] {
        &self.get(def).members
    }

    /// Whether `def` reserves a method name rather than declaring a method.
    #[must_use]
    pub fn is_reserved(&self, def: DefId) -> bool {
        self.kind(def) == DefKind::ReservedMethod
    }

    /// The method `name` that `owner`, an `impl` block or a trait-like
    /// declaration, declares. A constant, an associated type and a reserved
    /// name are no methods.
    #[must_use]
    pub fn declared_method(&self, owner: DefId, name: &str) -> Option<DefId> {
        self.member_of_kind(owner, DefKind::Method, name)
    }

    /// The declaration of `owner` a call naming `name` reaches: its method, or
    /// the reservation where it declares none.
    #[must_use]
    pub fn answering_method(&self, owner: DefId, name: &str) -> Option<DefId> {
        self.declared_method(owner, name)
            .or_else(|| self.member_of_kind(owner, DefKind::ReservedMethod, name))
    }

    /// Those of `methods`, the ones `owner` writes, that
    /// [`Self::answering_method`] finds: neither a repeated method nor a name
    /// reserved beside the method, which no lookup reaches.
    #[must_use]
    pub fn answering_methods<'m>(
        &self,
        owner: DefId,
        methods: &'m [Function],
    ) -> Vec<&'m Function> {
        methods
            .iter()
            .filter(|m| self.answering_method(owner, &m.name) == Some(self.def_at(m.id)))
            .collect()
    }

    /// The method of `trait_` that `method`, written or reserved in an impl of
    /// it, answers for; a trait's own method answers for itself. `None` for a
    /// helper the impl declares beside its trait's methods.
    #[must_use]
    pub fn answered_method(&self, trait_: DefId, method: DefId) -> Option<DefId> {
        self.declared_method(trait_, self.name(method))
    }

    fn member_of_kind(&self, owner: DefId, kind: DefKind, name: &str) -> Option<DefId> {
        self.members(owner)
            .iter()
            .copied()
            .find(|&member| self.kind(member) == kind && self.name(member) == name)
    }

    /// The declaration the declaring node `id` declares. Panics on a node
    /// declaring nothing: the collect pass identified every one.
    #[must_use]
    pub fn def_at(&self, id: AstId) -> DefId {
        self.of_ast_id(id)
            .unwrap_or_else(|| panic!("{id:?} declares nothing"))
    }

    #[must_use]
    pub fn of_ast_id(&self, id: AstId) -> Option<DefId> {
        self.by_ast_id.get(&id).copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.defs.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every declaration, in collect order.
    pub fn iter(&self) -> impl Iterator<Item = DefId> + '_ {
        (0..self.defs.len()).map(|i| DefId(i as u32))
    }

    /// Every declaration of the top layer, in collect order.
    pub fn own(&self) -> impl Iterator<Item = DefId> + '_ {
        (self.defs.first_own()..self.defs.len()).map(|i| DefId(i as u32))
    }
}

/// Reaches the items declared inside function bodies, which the symbol table —
/// which collects module-level declarations only — never saw.
struct LocalItems<'a> {
    table: &'a mut DefTable,
    module: &'a ModuleSource,
}

impl AstVisitor<'_> for LocalItems<'_> {
    fn visit_stmt(&mut self, stmt: &Stmt) {
        if let Stmt::Item(item) = stmt {
            self.table.declare_local_item(self.module, item);
        }
        ast::walk_stmt(self, stmt);
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "a test names its fixture's declarations"
)]
mod tests {
    use super::*;
    use crate::compiler_host::{InMemoryCompilerHost, LogLevel};
    use crate::lexer::lex;
    use crate::logger::Logger;
    use crate::module_source::ModuleSourceInterner;
    use crate::symbol::{StructSymbol, TraitSymbol};
    use crate::{analyze, ast, hashmap, parser};

    fn table() -> (DefTable, SymbolTable, ModuleSource, ModuleSource) {
        let mut symbols = SymbolTable::new();
        let mut interner = ModuleSourceInterner::new();
        let a = interner.local("./a.wado");
        let b = interner.local("./b.wado");
        symbols.define(
            &a,
            AstId::fresh(),
            "Widget",
            SymbolKind::Struct(StructSymbol { fields: vec![] }),
            Visibility::Public,
            None,
        );
        symbols.define(
            &b,
            AstId::fresh(),
            "Widget",
            SymbolKind::Struct(StructSymbol { fields: vec![] }),
            Visibility::Public,
            None,
        );
        symbols.define(
            &a,
            AstId::fresh(),
            "Greet",
            SymbolKind::Trait(TraitSymbol {
                methods: vec![],
                type_params: vec![],
            }),
            Visibility::Public,
            None,
        );
        let defs = DefTable::build(&IndexMap::default(), &symbols);
        (defs, symbols, a, b)
    }

    #[test]
    fn two_modules_same_name_are_two_identities() {
        let (defs, symbols, a, b) = table();
        let widget_a = defs
            .of_ast_id(symbols.lookup_in_module(&a, "Widget").unwrap().defined_at)
            .unwrap();
        let widget_b = defs
            .of_ast_id(symbols.lookup_in_module(&b, "Widget").unwrap().defined_at)
            .unwrap();
        assert_ne!(widget_a, widget_b);
        assert_eq!(defs.name(widget_a), defs.name(widget_b));
        assert_eq!(defs.module(widget_a), &a);
        assert_eq!(defs.module(widget_b), &b);
    }

    #[test]
    fn kind_answers_what_a_declaration_declares() {
        let (defs, symbols, a, _) = table();
        let greet = defs
            .of_ast_id(symbols.lookup_in_module(&a, "Greet").unwrap().defined_at)
            .unwrap();
        let widget = defs
            .of_ast_id(symbols.lookup_in_module(&a, "Widget").unwrap().defined_at)
            .unwrap();
        assert_eq!(defs.kind(greet), DefKind::Trait);
        assert!(!defs.kind(greet).is_type());
        assert!(defs.kind(widget).is_type());
    }

    #[test]
    fn a_node_that_declares_nothing_has_no_identity() {
        let (defs, _, _, _) = table();
        assert!(defs.of_ast_id(AstId::fresh()).is_none());
        assert_eq!(defs.len(), 3);
    }

    /// A member is a declaration too, so a case and a field get identities of
    /// their own rather than being reached by name off their owner.
    #[test]
    fn members_are_declarations_under_their_owner() {
        let source = r#"
            pub struct Point { x: i32, y: i32 }
            pub variant Shape { Circle(i32), Square(i32) }
            pub trait Greet { fn hello(&self) -> i32; }
        "#;
        let (defs, module) = build_from_source(source);
        let owner = |name: &str| {
            defs.iter()
                .find(|d| defs.name(*d) == name && defs.parent(*d).is_none())
                .unwrap()
        };
        let member_names =
            |d: DefId| -> Vec<&str> { defs.members(d).iter().map(|m| defs.name(*m)).collect() };

        let point = owner("Point");
        assert_eq!(member_names(point), ["x", "y"]);
        assert_eq!(defs.kind(defs.members(point)[0]), DefKind::Field);

        let shape = owner("Shape");
        assert_eq!(member_names(shape), ["Circle", "Square"]);
        assert!(defs.kind(defs.members(shape)[0]).is_case());
        assert_eq!(defs.parent(defs.members(shape)[0]), Some(shape));

        let greet = owner("Greet");
        assert_eq!(member_names(greet), ["hello"]);
        assert_eq!(defs.kind(defs.members(greet)[0]), DefKind::Method);
        assert_eq!(defs.module(defs.members(greet)[0]), &module);
    }

    /// A method the symbol table already collected (as `Owner::method`, so it
    /// can be imported) keeps that one identity, named as its owner's member.
    #[test]
    fn a_member_the_symbol_table_collected_gets_no_second_identity() {
        let source = r#"
            pub interface Logger { fn log(msg: String); }
        "#;
        let (defs, _) = build_from_source(source);
        let logger = defs
            .iter()
            .find(|d| defs.kind(*d) == DefKind::Effect)
            .unwrap();
        assert_eq!(defs.members(logger).len(), 1);
        let method = defs.members(logger)[0];
        assert_eq!(defs.name(method), "log");
        assert_eq!(
            defs.iter()
                .filter(|d| defs.ast_id(*d) == defs.ast_id(method))
                .count(),
            1
        );
    }

    /// A `struct` written inside a function body is a declaration, so two
    /// functions writing the same spelling declare two of them.
    #[test]
    fn a_function_local_item_is_a_declaration_of_its_own() {
        let source = r#"
            pub fn here() -> i32 {
                struct Widget { a: i32 }
                return 1;
            }
            pub fn there() -> i32 {
                struct Widget { b: i32 }
                return 2;
            }
        "#;
        let (defs, _) = build_from_source(source);
        let widgets: Vec<DefId> = defs.iter().filter(|d| defs.name(*d) == "Widget").collect();
        assert_eq!(widgets.len(), 2);
        assert_ne!(widgets[0], widgets[1]);
        assert_eq!(defs.kind(widgets[0]), DefKind::Struct);
        let field_names =
            |d: DefId| -> Vec<&str> { defs.members(d).iter().map(|m| defs.name(*m)).collect() };
        assert_eq!(field_names(widgets[0]), ["a"]);
        assert_eq!(field_names(widgets[1]), ["b"]);
    }

    /// An `impl` block is a declaration: two blocks writing the same method
    /// name declare two methods, and each block owns its own.
    #[test]
    fn an_impl_block_and_its_methods_are_declarations() {
        let source = r#"
            pub struct Point { x: i32 }
            pub struct Line { a: i32 }
            impl Point { pub fn len(&self) -> i32 { return self.x; } }
            impl Line { pub fn len(&self) -> i32 { return self.a; } }
        "#;
        let (defs, module) = build_from_source(source);
        let blocks: Vec<DefId> = defs
            .iter()
            .filter(|d| defs.kind(*d) == DefKind::Impl)
            .collect();
        assert_eq!(blocks.len(), 2);
        assert_ne!(blocks[0], blocks[1]);
        // No spelling reaches an `impl` block, so it renders none.
        assert_eq!(defs.name(blocks[0]), "");
        assert_eq!(defs.module(blocks[0]), &module);

        for block in &blocks {
            assert_eq!(defs.members(*block).len(), 1);
            let method = defs.members(*block)[0];
            assert_eq!(defs.name(method), "len");
            assert_eq!(defs.kind(method), DefKind::Method);
            assert_eq!(defs.parent(method), Some(*block));
        }
        assert_ne!(defs.members(blocks[0])[0], defs.members(blocks[1])[0]);
    }

    /// A local `impl` block is declared by the function that writes it, so its
    /// methods are identified like any other block's.
    ///
    /// Identity only: `TraitEnv::build` walks a module's own items, so nothing
    /// a local block declares is dispatchable yet. Giving it one is what that
    /// walk needs to reach `Stmt::Item`, not something this table withholds.
    #[test]
    fn a_function_local_impl_block_is_a_declaration_of_its_own() {
        let source = r#"
            pub fn run() -> i32 {
                struct Widget { a: i32 }
                impl Widget { fn get(&self) -> i32 { return self.a; } }
                let w = Widget { a: 1 };
                return w.get();
            }
        "#;
        let (defs, _) = build_from_source(source);
        let block = defs
            .iter()
            .find(|d| defs.kind(*d) == DefKind::Impl)
            .expect("the local impl block is a declaration");
        assert!(defs.is_function_local(block));
        assert_eq!(
            defs.members(block)
                .iter()
                .map(|m| defs.name(*m))
                .collect::<Vec<_>>(),
            ["get"]
        );
    }

    /// A cached declaration fact carries a [`DefId`], so a later compile that
    /// re-identifies the same declarations must hand back the same ones — the
    /// stdlib snapshot reads its `ImplSig`s back this way.
    #[test]
    fn seeding_keeps_a_seen_declaration_at_its_identity() {
        let source = r#"
            pub struct Point { x: i32, y: i32 }
            pub trait Greet { fn hello(&self) -> i32; }
            impl Point { pub fn len(&self) -> i32 { return self.x; } }
        "#;
        let (seed, modules, symbols, _) = analyze_source(source);
        let served = modules.keys().cloned().collect();
        let again =
            DefTable::build_seeded(Some(&seed), &served, &modules, &SymbolTable::over(&symbols));

        assert_eq!(again.len(), seed.len());
        for def in seed.iter() {
            assert_eq!(again.of_ast_id(seed.ast_id(def)), Some(def));
            assert_eq!(again.name(def), seed.name(def));
            assert_eq!(again.members(def), seed.members(def));
        }
    }

    fn build_from_source(source: &str) -> (DefTable, ModuleSource) {
        let (defs, _, _, module) = analyze_source(source);
        (defs, module)
    }

    fn analyze_source(
        source: &str,
    ) -> (
        DefTable,
        IndexMap<ModuleSource, ast::Module>,
        SymbolTable,
        ModuleSource,
    ) {
        let lexed = lex(source);
        assert!(lexed.errors.is_empty(), "lex error: {:?}", lexed.errors);
        let ast = parser::Parser::new(lexed.tokens)
            .parse_strict()
            .expect("parse error");
        let mut interner = ModuleSourceInterner::new();
        let module = interner.local("./main.wado");
        let mut modules: IndexMap<ModuleSource, ast::Module> = IndexMap::default();
        modules.insert(module.clone(), ast);

        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);
        let mut analyzer = analyze::Analyzer::new(&logger);
        let _ = analyzer.analyze_loaded_modules(&modules, &module, hashmap::IndexSet::default());
        let symbols = analyzer.into_symbols();
        let defs = DefTable::build(&modules, &symbols);
        (defs, modules, symbols, module)
    }
}
