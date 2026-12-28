//! What a program reaches over the TIR: the roots `monomorphize` walks from,
//! and the prune that drops what no root reaches before `lower` translates it.
//!
//! `WADO_TRACE=prelower_reach` prints what it found. See WEP 2026-05-26.

use std::cell::RefCell;
use std::rc::Rc;

use crate::compiler_item::CompilerItem;
use crate::compiler_trace;
use crate::defs::DefId;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{
    FunctionId, LocalMethodName, Receiver, TypeHead, global_init_function, is_effect_default,
    is_type_bridge, is_variant_tag_helper,
};
use crate::nir_package::NirPackage;
use crate::reflect_marker::{bridge_callee, is_marker_bridge};
use crate::tir::{
    ContextInstall, ResolvedType, TemplateId, TirBlock, TirExpr, TirExprKind, TirFunction, TypeId,
};
use crate::tir_visitor::TirRefVisitor;
use crate::trace;
use crate::type_table::TypeTable;

const TRACE_TARGET: &str = "prelower_reach";

fn enabled() -> bool {
    trace::filter().enabled(TRACE_TARGET)
}

/// The identity `nir::FunctionRef::function_id` keys on. A mangled instance
/// carries its type arguments in `name`, so module and name alone settle it.
pub(crate) fn function_key(func: &TirFunction) -> FunctionId {
    FunctionId::from_module_source(&func.module_source, &func.name)
}

/// The traits `lower` compares with where no node names a callee: a match
/// pattern, a wide-int comparison.
const COMPARISONS: &[CompilerItem] = &[CompilerItem::Eq, CompilerItem::Ord];

/// The types `lower` compares so. A pattern on any other type names its
/// comparison in TIR.
const COMPARED: &[CompilerItem] = &[CompilerItem::String, CompilerItem::I128, CompilerItem::U128];

/// Whether `lower` or `optimize` may write a call of `func` that no TIR body
/// names.
pub(crate) fn minted_callee(func: &TirFunction) -> bool {
    func.compiler_item
        .is_some_and(CompilerItem::minted_after_tir)
        || func
            .optimizer_callee
            .as_ref()
            .is_some_and(|from| !from.is_empty())
}

/// The functions a phase calls with no TIR body naming them.
pub(crate) struct Roots {
    wasm_modules: IndexSet<ModuleSource>,
    /// The operations' dispatchers.
    dispatchers: IndexSet<FunctionId>,
    /// [`COMPARISONS`] as the set an impl's trait is tested against.
    comparisons: IndexSet<DefId>,
    /// [`COMPARED`] as the set an impl's receiver is tested against.
    compared: IndexSet<TypeHead>,
    /// `ReflectVariant`, whose impls read a variant's tag.
    reflect_variant: Option<DefId>,
    /// `Drop`, whose impls the drop glue an instance's elaboration adds calls.
    drop: Option<DefId>,
    /// The entry module's functions a caller roots by name, as `wado lean` does.
    named: IndexSet<FunctionId>,
    /// The modules `LivenessScope::judges_whole` answers for.
    judged_whole: IndexSet<ModuleSource>,
}

impl Roots {
    pub(crate) fn new(
        flat: &FlatPackage,
        named: &[String],
        judged_whole: IndexSet<ModuleSource>,
    ) -> Self {
        let type_table = flat.type_table.borrow();
        let items = type_table.compiler_items();
        Self {
            judged_whole,
            named: named
                .iter()
                .map(|name| FunctionId::from_module_source(&flat.entry_module_source, name))
                .collect(),
            wasm_modules: flat.wasm_module_sources.keys().cloned().collect(),
            dispatchers: flat
                .handler_slots
                .dispatchers()
                .map(|(name, _)| FunctionId::from_module_source(&flat.entry_module_source, name))
                .collect(),
            comparisons: COMPARISONS
                .iter()
                .filter_map(|item| items.trait_def(*item))
                .collect(),
            compared: COMPARED
                .iter()
                .map(|item| type_table.compiler_struct_fq_name(*item).head().clone())
                .collect(),
            reflect_variant: items.trait_def(CompilerItem::ReflectVariant),
            drop: items.trait_def(CompilerItem::Drop),
        }
    }

    fn impl_trait(func: &TirFunction) -> Option<DefId> {
        func.method_info
            .as_ref()
            .and_then(LocalMethodName::trait_decl)
    }

    /// Whether the host or what `lower` mints calls `func`.
    fn entry_point(&self, func: &TirFunction) -> bool {
        func.is_cm_export
            || self.named.contains(&function_key(func))
            || (func.is_export && self.wasm_modules.contains(&func.module_source))
            || minted_callee(func)
    }

    /// How the prune before `lower` reaches `func` when no body it walks names
    /// it: because `lower` or a later phase may call it.
    fn before_lower(&self, func: &TirFunction, type_table: &TypeTable) -> Entry {
        if is_variant_tag_helper(&func.name) {
            return Entry::on_type(bridged_head(func, type_table));
        }
        let trait_ = Self::impl_trait(func);
        let receiver = || receiver_head(func.method_info.as_ref());
        if trait_.is_some() && trait_ == self.reflect_variant {
            return Entry::on_type(receiver());
        }
        let root = self.entry_point(func)
            || self.judged_whole.contains(&func.module_source)
            || (is_type_bridge(&func.name) && !is_marker_bridge(&func.name))
            || (trait_.is_some_and(|def| self.comparisons.contains(&def))
                && receiver().is_some_and(|head| self.compared.contains(&head)));
        if root { Entry::Root } else { Entry::Called }
    }

    /// How `monomorphize` reaches `func` when no body it scans names it.
    ///
    /// Besides what `lower` mints, the phases between monomorphization and
    /// `lower` call some with no body naming them: the CM binding's and effect
    /// dispatch's rewrites spell effect dispatch wrappers, default
    /// implementations, `core:builtin` accessors and compiler items. Drop glue
    /// calls `Drop` impls, and a reflection marker names its bridge by the
    /// erased types, which no instance spells before erasure. A bridge and an
    /// impl belong to one type, so they wait for a scanned body to hold it.
    pub(crate) fn before_monomorphize(&self, func: &TirFunction, type_table: &TypeTable) -> Entry {
        let root = self.entry_point(func)
            || self.judged_whole.contains(&func.module_source)
            || (func.compiler_item.is_some() && func.method_info.is_none())
            || is_effect_default(&func.name)
            || self.dispatchers.contains(&function_key(func))
            || func.module_source.is_core_builtin();
        if root {
            return Entry::Root;
        }
        // A template is reached by a body naming it or by an instance of it,
        // whatever type a value is held at.
        if func.is_template() {
            return Entry::Called;
        }
        if is_type_bridge(&func.name) {
            return Entry::on_type(bridged_head(func, type_table));
        }
        let minted_impl = Self::impl_trait(func).is_some_and(|def| {
            self.comparisons.contains(&def)
                || Some(def) == self.reflect_variant
                || Some(def) == self.drop
        });
        if minted_impl {
            return Entry::on_type(receiver_head(func.method_info.as_ref()));
        }
        Entry::Called
    }
}

/// How a walk reaches a function.
pub(crate) enum Entry {
    /// From the start.
    Root,
    /// Once a scanned body holds a value of the type it belongs to, or, before
    /// `lower`, reads that type's variant tag.
    OnType(TypeHead),
    /// Only through a body naming it.
    Called,
}

impl Entry {
    /// [`Self::OnType`] the head, or [`Self::Root`] where no head says which
    /// type it waits on.
    fn on_type(head: Option<TypeHead>) -> Self {
        head.map_or(Self::Root, Self::OnType)
    }
}

/// The head of a value's type, through references, which an impl header and a
/// receiver share. `None` for a type a caller has yet to settle.
pub(crate) fn type_head(type_table: &TypeTable, id: TypeId) -> Option<TypeHead> {
    let id = type_table.peel_spelled_refs(id);
    match type_table.get(id) {
        ResolvedType::Primitive(_)
        | ResolvedType::Unit
        | ResolvedType::Struct { .. }
        | ResolvedType::Enum { .. }
        | ResolvedType::Variant { .. }
        | ResolvedType::Resource { .. }
        | ResolvedType::Tuple(_)
        | ResolvedType::Newtype { .. }
        | ResolvedType::Flags { .. }
        | ResolvedType::BuiltinArray(_)
        | ResolvedType::Function { .. } => settled(type_table.fq_base_type_name(id).head().clone()),
        _ => None,
    }
}

/// The head of the type a bridge belongs to, which its first parameter holds.
fn bridged_head(func: &TirFunction, type_table: &TypeTable) -> Option<TypeHead> {
    func.params
        .first()
        .and_then(|param| type_head(type_table, param.type_id))
}

/// The head an impl method's receiver writes. `None` for a blanket impl's,
/// which any type may take.
fn receiver_head(method: Option<&LocalMethodName>) -> Option<TypeHead> {
    match &method?.receiver {
        Receiver::Type(fq) | Receiver::RefTo(_, fq) => settled(fq.head().clone()),
        Receiver::Ref(_) => None,
    }
}

fn settled(head: TypeHead) -> Option<TypeHead> {
    match head {
        TypeHead::Binder { .. }
        | TypeHead::Projection(_)
        | TypeHead::Unresolved(_)
        | TypeHead::Infer { .. } => None,
        TypeHead::Declared(_)
        | TypeHead::Shape { .. }
        | TypeHead::Builtin(_)
        | TypeHead::Tuple
        | TypeHead::Function { .. } => Some(head),
    }
}

/// Every type a value in `body` holds.
pub(crate) fn expr_types(body: &TirBlock) -> Vec<TypeId> {
    let mut types = Types(Vec::new());
    types.walk_block(body);
    types.0
}

/// Every type a value in `expr` holds.
pub(crate) fn init_types(expr: &TirExpr) -> Vec<TypeId> {
    let mut types = Types(Vec::new());
    types.visit_expr(expr);
    types.0
}

struct Types(Vec<TypeId>);

impl TirRefVisitor for Types {
    fn visit_expr(&mut self, expr: &TirExpr) {
        self.0.push(expr.type_id);
        self.walk_expr(expr);
    }
}

/// What [`reachable`] found, against the population it walked.
pub(crate) struct Reached {
    /// Every function present at TIR, and how many of them `lower` translates.
    present: IndexSet<FunctionId>,
    bodied: usize,
    reached: IndexSet<FunctionId>,
    /// Every callee any TIR body names, reached or not.
    named: IndexSet<FunctionId>,
}

/// Every function the program reaches from its roots. Walks only the bodies it
/// reaches, which is the work [`prune`] saves. Each function of `judged_whole`
/// is a root.
fn reach(flat: &FlatPackage, judged_whole: IndexSet<ModuleSource>) -> IndexSet<FunctionId> {
    // A function rooted by name is translated before this prune, and nothing
    // after it calls one that only its name rooted.
    let roots = Roots::new(flat, &[], judged_whole);
    let type_table = flat.type_table.borrow();
    let mut bodies: IndexMap<FunctionId, &Rc<RefCell<TirFunction>>> = IndexMap::default();
    let mut work: Vec<FunctionId> = Vec::new();
    let mut tag_readers: IndexMap<TypeHead, Vec<FunctionId>> = IndexMap::default();
    for func_rc in &flat.functions {
        let func = func_rc.borrow();
        let key = function_key(&func);
        match roots.before_lower(&func, &type_table) {
            Entry::Root => work.push(key.clone()),
            Entry::OnType(head) => tag_readers.entry(head).or_default().push(key.clone()),
            Entry::Called => {}
        }
        bodies.insert(key, func_rc);
    }
    let mut reached: IndexSet<FunctionId> = IndexSet::default();
    // An installed handler runs only through an operation that reads its slot,
    // so what it names waits for one.
    let mut installed: IndexMap<u32, Vec<FunctionId>> = IndexMap::default();
    let mut performed: IndexSet<u32> = IndexSet::default();
    while let Some(key) = work.pop() {
        if !reached.insert(key.clone()) {
            continue;
        }
        if key.module_source == flat.entry_module_source
            && let Some(slot) = flat.handler_slots.read_by(&key.name)
            && performed.insert(slot)
        {
            work.extend(installed.swap_remove(&slot).into_iter().flatten());
        }
        let Some(func_rc) = bodies.get(&key) else {
            continue;
        };
        if let Some(body) = &func_rc.borrow().body {
            let mut named = Callees::new(&type_table);
            named.installed = Some(Vec::new());
            named.walk_block(body);
            work.extend(named.callees.into_iter().map(|c| c.key));
            for (slot, callee) in named.installed.into_iter().flatten() {
                if performed.contains(&slot) {
                    work.push(callee.key);
                } else {
                    installed.entry(slot).or_default().push(callee.key);
                }
            }
            for head in named.tags_read {
                work.extend(tag_readers.swap_remove(&head).into_iter().flatten());
            }
        }
    }
    reached
}

/// [`reach`], against the population it walked, for [`audit`] to report.
fn reachable(flat: &FlatPackage) -> Reached {
    let mut present: IndexSet<FunctionId> = IndexSet::default();
    let mut named: IndexSet<FunctionId> = IndexSet::default();
    let mut bodied = 0;
    let type_table = flat.type_table.borrow();
    for func_rc in &flat.functions {
        let func = func_rc.borrow();
        present.insert(function_key(&func));
        if let Some(body) = &func.body {
            bodied += 1;
            named.extend(callees(body, &type_table).into_iter().map(|c| c.key));
        }
    }
    Reached {
        reached: reach(flat, IndexSet::default()),
        present,
        named,
        bodied,
    }
}

/// Report the functions `optimize` kept that [`before_lower`]'s walk never
/// reached — the calls `lower` and `optimize` mint.
pub(crate) fn audit(found: Option<&Reached>, package: &NirPackage) {
    let Some(found) = found else {
        return;
    };
    // `dce` marks rather than removes, so the live set is what it left bodied.
    let live: Vec<FunctionId> = package
        .functions
        .iter()
        .filter_map(|func_rc| {
            let func = func_rc.borrow();
            (!func.is_dead).then(|| FunctionId::from_module_source(&func.module_source, &func.name))
        })
        .collect();
    let mut unreached: Vec<FunctionId> = live
        .iter()
        .filter(|name| found.present.contains(*name) && !found.reached.contains(*name))
        .cloned()
        .collect();
    unreached.sort_by_cached_key(ToString::to_string);
    let (chained, minted): (Vec<&FunctionId>, Vec<&FunctionId>) = unreached
        .iter()
        .partition(|name| found.named.contains(*name));
    compiler_trace!(
        TRACE_TARGET,
        "reached {} of {} names ({} bodied) at TIR; of {} survivors, \
         {} are minted later and {} follow an unreached caller",
        found.reached.len(),
        found.present.len(),
        found.bodied,
        live.len(),
        minted.len(),
        chained.len()
    );
    for name in &minted {
        compiler_trace!(TRACE_TARGET, "  minted  {name}");
    }
    for name in &chained {
        compiler_trace!(TRACE_TARGET, "  chained {name}");
    }
}

/// What every pipeline does with `flat` on its way into `lower`. One entry
/// point, because `compile` and `dump` lower separately.
pub(crate) fn before_lower(flat: &mut FlatPackage) -> Option<Reached> {
    let found = enabled().then(|| reachable(flat));
    prune(flat, IndexSet::default());
    found
}

/// Drop what [`before_lower`] would, but for the functions of `judged_whole`,
/// which `lower::check` judges though nothing reaches them. What that check
/// adds to a body calls only what the body reached already.
pub(crate) fn before_check(flat: &mut FlatPackage, judged_whole: IndexSet<ModuleSource>) {
    prune(flat, judged_whole);
}

/// Drop what no root reaches, and record the drop for the assert in `lower`'s
/// `Interner::resolve`.
fn prune(flat: &mut FlatPackage, judged_whole: IndexSet<ModuleSource>) {
    let reached = reach(flat, judged_whole);
    let before = flat.functions.len();
    let pruned = &mut flat.pruned;
    flat.functions.retain(|func_rc| {
        let key = function_key(&func_rc.borrow());
        let keep = reached.contains(&key);
        if !keep {
            pruned.insert(key);
        }
        keep
    });
    compiler_trace!(
        TRACE_TARGET,
        "pruned {} of {before} functions",
        before - flat.functions.len()
    );
}

/// A function a body names, and the declaration it selected.
pub(crate) struct Callee {
    pub key: FunctionId,
    pub template: Option<TemplateId>,
}

/// The functions `body` names.
pub(crate) fn callees(body: &TirBlock, type_table: &TypeTable) -> Vec<Callee> {
    Callees::collect(type_table, |collector| collector.walk_block(body)).callees
}

/// The functions `expr` names.
pub(crate) fn expr_callees(expr: &TirExpr, type_table: &TypeTable) -> Vec<Callee> {
    Callees::collect(type_table, |collector| collector.visit_expr(expr)).callees
}

struct Callees<'a> {
    type_table: &'a TypeTable,
    callees: Vec<Callee>,
    /// The types a `builtin::variant_tag` marker reads the tag of. `lower`
    /// rewrites one into a call it names only after boxing.
    tags_read: Vec<TypeHead>,
    /// What each handler a `with` installs names, by its slot, where the caller
    /// asks for it apart from `callees`.
    installed: Option<Vec<(u32, Callee)>>,
}

impl<'a> Callees<'a> {
    fn new(type_table: &'a TypeTable) -> Self {
        Self {
            type_table,
            callees: Vec::new(),
            tags_read: Vec::new(),
            installed: None,
        }
    }

    fn collect(type_table: &'a TypeTable, walk: impl FnOnce(&mut Self)) -> Self {
        let mut collector = Self::new(type_table);
        walk(&mut collector);
        collector
    }

    /// What `install` names, apart from what is named around it.
    fn visit_install(&mut self, install: &ContextInstall) {
        let around = std::mem::take(&mut self.callees);
        self.visit_expr(&install.record);
        let named = std::mem::replace(&mut self.callees, around);
        let installed = self
            .installed
            .as_mut()
            .expect("the caller tells them apart");
        installed.extend(named.into_iter().map(|callee| (install.slot, callee)));
    }

    fn push(&mut self, module_source: &ModuleSource, name: &str, template: Option<&TemplateId>) {
        self.callees.push(Callee {
            key: FunctionId::from_module_source(module_source, name),
            template: template.cloned(),
        });
    }
}

impl TirRefVisitor for Callees<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Call {
                func,
                type_args,
                args,
            } => {
                if func.is_builtin_named("variant_tag") {
                    self.tags_read
                        .extend(type_head(self.type_table, args[0].expr.type_id));
                }
                self.push(&func.module_source, &func.name, func.template.as_ref());
                // `lower` rewrites the marker into a call of its bridge.
                if let Some(bridge) = bridge_callee(self.type_table, func, type_args) {
                    self.push(&bridge.module_source, &bridge.name, None);
                }
            }
            // A function used as a value: `IndirectCall` names the value, never
            // the function, so this is the only edge to what it may reach.
            TirExprKind::FuncRef {
                module_source,
                name,
                template,
                ..
            } => self.push(module_source, name, template.as_deref()),
            // `globals::extract` runs a global's initializer before its first
            // use, so a use is the edge to it.
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            }
            | TirExprKind::GlobalVarSet {
                module_source,
                name,
                ..
            } => self.push(module_source, &global_init_function(name), None),
            TirExprKind::WithContext { installs, body } if self.installed.is_some() => {
                for install in installs {
                    self.visit_install(install);
                }
                self.visit_block(body);
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}
