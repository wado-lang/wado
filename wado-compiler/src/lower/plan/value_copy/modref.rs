//! What a call writes through a `&mut` it is handed, by the handle each write
//! is reached through. A callee this analysis cannot read writes everything.

use super::callgraph::CallGraph;
use super::funcset::{FuncKeyMap, FuncKeySet};
use super::place::{Names, Resolver, ReturnPaths, Selector, carries_storage, field_owner};
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::tir::{
    BuiltinDeclarations, FunctionKind, FunctionRef, TirExpr, TirExprKind, TirFunction, TirStmt,
    TypeId,
};
use crate::tir_visitor::TirRefVisitor;
use crate::type_table::TypeTable;

/// Which of a function's incoming handles a write is reached through: a
/// formatter's scratch `Array<u8>` and a parser's input are two origins.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    /// The parameter at this position.
    Param(u32),
    /// A handle this walk could not trace to one parameter, so it may be any
    /// of them.
    Unknown,
}

impl Origin {
    /// Whether a write from here could be one the handle at `position`
    /// carries. Every question about a single handle goes through this.
    #[must_use]
    fn could_be(self, position: u32) -> bool {
        self == Origin::Param(position) || self == Origin::Unknown
    }
}

/// What a caller put in one of a callee's parameter positions.
#[derive(Clone, Copy)]
enum Handed {
    /// Storage this frame's own caller can observe, through that handle.
    Caller(Origin),
    /// Nothing a caller of this frame reaches: storage this frame owns, or a
    /// value carrying no storage for the callee to write through.
    Unobservable,
}

/// The fields one function writes, by the handle each is reached through and
/// the type carrying it.
#[derive(Default, Clone, PartialEq)]
pub struct Writes {
    fields: IndexSet<(Origin, TypeId, u32)>,
    /// Types written past any one field: what a `*p = v` through a reference
    /// parameter replaces.
    whole: IndexSet<(Origin, TypeId)>,
    /// A write this analysis could not name. Everything is written.
    opaque: bool,
    /// A write to storage the call was not handed: through a handle no
    /// parameter accounts for, a function value, a storage-carrying global, or
    /// a call that suspends.
    beyond_handed: bool,
}

impl Writes {
    /// Whether a call may write anything the caller cannot rule out.
    #[must_use]
    pub fn is_opaque(&self) -> bool {
        self.opaque
    }

    /// Whether a call may write storage other than what its arguments reach,
    /// such as what a global reaches.
    #[must_use]
    fn writes_beyond_handed(&self) -> bool {
        self.opaque || self.beyond_handed
    }

    /// Whether the handle at `position` is written through at all. Which of
    /// the types it reaches is not something this vocabulary answers, so any
    /// of them counts.
    #[must_use]
    pub fn writes_through(&self, position: u32) -> bool {
        self.opaque
            || self
                .whole
                .iter()
                .any(|(origin, _)| origin.could_be(position))
            || self
                .fields
                .iter()
                .any(|(origin, _, _)| origin.could_be(position))
    }

    /// Whether every write the handle at `position` carries is a field of
    /// `owner` itself, so a caller holding it can rebuild each as a path.
    #[must_use]
    pub fn re_rootable_at(&self, position: u32, owner: TypeId) -> bool {
        !self
            .whole
            .iter()
            .any(|(origin, _)| origin.could_be(position))
            && self
                .fields
                .iter()
                .all(|(origin, ty, _)| !origin.could_be(position) || *ty == owner)
    }

    /// The fields of `owner` the handle at `position` is written through, for
    /// a caller re-rooting them at what it passed.
    pub fn fields_of(&self, position: u32, owner: TypeId) -> impl Iterator<Item = u32> + '_ {
        self.fields
            .iter()
            .filter(move |(origin, ty, _)| origin.could_be(position) && *ty == owner)
            .map(|(_, _, field)| *field)
    }

    /// Whether field `field` of an `owner` the caller can observe may be
    /// written, through whichever handle.
    #[must_use]
    pub fn may_write_field(&self, owner: TypeId, field: u32) -> bool {
        self.opaque
            || self.whole.iter().any(|(_, ty)| *ty == owner)
            || self
                .fields
                .iter()
                .any(|(_, ty, f)| *ty == owner && *f == field)
    }

    /// Absorb the writes of a call `site`, each re-tagged with the handle this
    /// caller passed in that position. A call that never returns writes
    /// nothing a reader after it sees, so it carries no write beyond what it
    /// was handed.
    fn absorb_through(&mut self, other: &Writes, site: &CallSite) {
        self.opaque |= other.opaque;
        self.beyond_handed |= other.beyond_handed && !site.diverges;
        for (origin, ty, field) in &other.fields {
            if let Some(mapped) = re_tag(*origin, &site.handed) {
                self.insert_field((mapped, *ty, *field), site.diverges);
            }
        }
        for (origin, ty) in &other.whole {
            if let Some(mapped) = re_tag(*origin, &site.handed) {
                self.insert_whole((mapped, *ty), site.diverges);
            }
        }
    }

    /// Note a field write. One through a handle no parameter accounts for
    /// writes beyond what the call was handed, unless the call `diverges`.
    fn insert_field(&mut self, write: (Origin, TypeId, u32), diverges: bool) {
        self.beyond_handed |= write.0 == Origin::Unknown && !diverges;
        self.fields.insert(write);
    }

    /// Note a whole-value write, as [`Self::insert_field`] does a field's.
    fn insert_whole(&mut self, write: (Origin, TypeId), diverges: bool) {
        self.beyond_handed |= write.0 == Origin::Unknown && !diverges;
        self.whole.insert(write);
    }
}

/// Every function's writes, closed over the call graph.
pub struct ModRef {
    per_func: FuncKeyMap<Writes>,
    unknown: Writes,
    /// The body-less functions whose declaration says they write no struct
    /// field (`BuiltinDeclaration::writes_no_field`). Their writes into the
    /// arrays they are handed stay opaque to every other question.
    write_no_field: FuncKeySet,
}

impl ModRef {
    /// Whether calling `func` may write storage other than what its arguments
    /// reach.
    #[must_use]
    pub fn writes_beyond_handed(&self, func: &FunctionRef, builtins: &BuiltinDeclarations) -> bool {
        if builtins.get(func).is_some() {
            return !builtins.stays_within_handed(func);
        }
        self.writes(&func.module_source, &func.name)
            .writes_beyond_handed()
    }

    /// What calling `(module, name)` writes. A callee with no entry writes
    /// anything.
    #[must_use]
    pub fn writes(&self, module: &ModuleSource, name: &str) -> &Writes {
        self.per_func.get(module, name).unwrap_or(&self.unknown)
    }

    /// Whether calling `(module, name)` may write field `field` of an `owner`.
    #[must_use]
    pub fn may_write_field(
        &self,
        module: &ModuleSource,
        name: &str,
        owner: TypeId,
        field: u32,
    ) -> bool {
        !self.write_no_field.contains(module, name)
            && self.writes(module, name).may_write_field(owner, field)
    }
}

/// What a path naming no field of its own writes.
#[derive(Clone, Copy)]
enum WholeOf {
    /// The caller's storage the path's root names.
    CallerStorage,
    /// The type handed over, for a handle this walk cannot follow.
    Handed(TypeId),
}

/// The handle this caller carries a callee's write out through, or `None` for
/// one that reaches no caller of it.
fn re_tag(callee_origin: Origin, handed: &IndexMap<u32, Handed>) -> Option<Origin> {
    let Origin::Param(position) = callee_origin else {
        // The callee could not say which of its handles it wrote, so this
        // caller cannot say either.
        return Some(Origin::Unknown);
    };
    match handed.get(&position) {
        Some(Handed::Caller(origin)) => Some(*origin),
        Some(Handed::Unobservable) => None,
        None => unreachable!("handed_at classifies every argument position"),
    }
}

/// One call this body makes to a callee this scan reads, and what it put in
/// each of the callee's parameter positions.
struct CallSite {
    callee: (ModuleSource, String),
    handed: IndexMap<u32, Handed>,
    /// The call never returns.
    diverges: bool,
}

/// A known callee's own writes are still unsettled while its body is being
/// scanned, so a field this body's argument projects through — `outer.inner`
/// in `callee(&mut outer.inner)` — is added to this function's own `Writes`
/// only once the fixpoint shows `callee` writes through the position it fills.
/// Recording it unconditionally would claim a write neither this function nor
/// its callee makes, and reject a share that is safe.
struct PendingProjection {
    /// The fields the argument's path projects through, added together once
    /// the condition below is met.
    fields: Vec<(Origin, TypeId, u32)>,
    /// A whole-root write to add instead, for a path with no field-typed key
    /// of its own — reached only through an `Index` or `Variant` step.
    whole: Option<(Origin, TypeId)>,
    callee: (ModuleSource, String),
    /// Which of `callee`'s parameters this argument fills.
    position: u32,
}

/// Collect each body's own writes, then close over the call graph: a caller
/// writes what its callees write.
#[must_use]
pub fn compute_mod_ref(
    flat: &FlatPackage,
    call_graph: &CallGraph,
    return_paths: &ReturnPaths,
    returns_owned: &FuncKeySet,
    builtins: &BuiltinDeclarations,
) -> ModRef {
    let type_table = flat.type_table.borrow();
    // A body this scan reads. One without reaches the caller only through what
    // it is handed, which the call site answers for.
    let mut defined = FuncKeySet::default();
    let mut write_no_field = FuncKeySet::default();
    for func_rc in &flat.functions {
        let func = func_rc.borrow();
        if func.body.is_some() {
            defined.insert(func.module_source.clone(), func.name.clone());
        } else if builtins.writes_no_field(&*func) {
            write_no_field.insert(func.module_source.clone(), func.name.clone());
        }
    }

    let mut direct: Vec<(
        ModuleSource,
        String,
        Writes,
        Vec<CallSite>,
        Vec<PendingProjection>,
    )> = Vec::new();
    for func_rc in &flat.functions {
        let func = func_rc.borrow();
        let (mut writes, callees, pending) = scan(
            &func,
            &type_table,
            &defined,
            return_paths,
            returns_owned,
            builtins,
        );
        // WIR build replaces a dispatch stub's body with a call through a
        // closure.
        writes.beyond_handed |= matches!(func.kind, FunctionKind::FnCanonicalDispatch { .. });
        direct.push((
            func.module_source.clone(),
            func.name.clone(),
            writes,
            callees,
            pending,
        ));
    }

    let id = |(module, name): &(ModuleSource, String)| {
        call_graph
            .id(module, name)
            .expect("a callee this scan reads has a body in the package")
    };
    let sites: Vec<(Vec<u32>, Vec<u32>)> = direct
        .iter()
        .map(|(_, _, _, callees, pending)| {
            (
                callees.iter().map(|site| id(&site.callee)).collect(),
                pending.iter().map(|p| id(&p.callee)).collect(),
            )
        })
        .collect();
    let mut writes: Vec<Writes> = direct.iter().map(|(_, _, w, _, _)| w.clone()).collect();
    call_graph.solve(flat, |func| {
        let (_, _, _, callees, pending) = &direct[func as usize];
        let (callee_ids, pending_ids) = &sites[func as usize];
        let mut merged = writes[func as usize].clone();
        for (site, &callee) in callees.iter().zip(callee_ids) {
            merged.absorb_through(&writes[callee as usize], site);
        }
        for (p, &callee) in pending.iter().zip(pending_ids) {
            if writes[callee as usize].writes_through(p.position) {
                for field in &p.fields {
                    merged.insert_field(*field, false);
                }
                if let Some(whole) = p.whole {
                    merged.insert_whole(whole, false);
                }
            }
        }
        let changed = merged != writes[func as usize];
        writes[func as usize] = merged;
        changed
    });
    let mut per_func: FuncKeyMap<Writes> = FuncKeyMap::default();
    for ((module, name, _, _, _), w) in direct.into_iter().zip(writes) {
        per_func.insert(module, name, w);
    }
    ModRef {
        per_func,
        unknown: Writes {
            opaque: true,
            ..Writes::default()
        },
        write_no_field,
    }
}

fn scan(
    func: &TirFunction,
    type_table: &TypeTable,
    defined: &FuncKeySet,
    return_paths: &ReturnPaths,
    returns_owned: &FuncKeySet,
    builtins: &BuiltinDeclarations,
) -> (Writes, Vec<CallSite>, Vec<PendingProjection>) {
    let Some(body) = &func.body else {
        return (
            Writes {
                opaque: true,
                ..Writes::default()
            },
            Vec::new(),
            Vec::new(),
        );
    };
    let resolver = Resolver::new(func, type_table, return_paths, returns_owned, builtins);
    let mut walker = Walker {
        type_table,
        defined,
        builtins,
        resolver: &resolver,
        writes: Writes::default(),
        callees: Vec::new(),
        pending: Vec::new(),
    };
    walker.visit_block(body);
    (walker.writes, walker.callees, walker.pending)
}

struct Walker<'a> {
    type_table: &'a TypeTable,
    defined: &'a FuncKeySet,
    builtins: &'a BuiltinDeclarations,
    resolver: &'a Resolver<'a>,
    writes: Writes,
    callees: Vec<CallSite>,
    pending: Vec<PendingProjection>,
}

impl Walker<'_> {
    /// Which of this body's handles `names` is reached through, or `None` for
    /// storage this frame owns.
    fn origin_of(&self, names: &Names) -> Option<Origin> {
        let Names::Place(place) = names else {
            return None;
        };
        if let Some(position) = self.resolver.caller_position(place.root) {
            return Some(Origin::Param(position));
        }
        place.through_ref.then_some(Origin::Unknown)
    }

    /// What this call puts in one parameter position.
    fn handed_at(&self, arg: &TirExpr) -> Handed {
        // A value carrying no storage hands the callee nothing to write into.
        if !carries_storage(arg.type_id, self.type_table) {
            return Handed::Unobservable;
        }
        match self.resolver.names(arg) {
            names @ Names::Place(_) => match self.origin_of(&names) {
                Some(origin) => Handed::Caller(origin),
                None => Handed::Unobservable,
            },
            // A value names storage of its own, so a write into it reaches no
            // caller of this frame; one that may alias is `Names::Unknown`.
            Names::Value => Handed::Unobservable,
            Names::Unknown => Handed::Caller(Origin::Unknown),
        }
    }

    /// Record a write to what `names` stands for: every field the path names,
    /// and where it names none, `whole`.
    fn record(&mut self, names: &Names, whole: WholeOf) {
        let Names::Place(place) = names else {
            self.writes.opaque |= matches!(names, Names::Unknown);
            return;
        };
        self.writes.beyond_handed |= self.origin_of(names) == Some(Origin::Unknown);
        // `arr[i].v = …` off a caller's `Array<Cell>` root keys only `Cell`'s
        // field, leaving the array itself unmarked, so a path an index or a
        // variant step reaches through falls to the whole-root write below.
        let named_a_field = place.field_addressable()
            && place
                .selectors
                .iter()
                .any(|s| matches!(s, Selector::Field { .. }));
        if named_a_field {
            if let Some(origin) = self.origin_of(names) {
                for selector in &place.selectors {
                    if let Selector::Field { owner, index } = selector {
                        self.writes.insert_field((origin, *owner, *index), false);
                    }
                }
            }
            return;
        }
        // A binding that names its root with no field selector at all — a
        // variant payload, typed like the payload rather than the value it
        // was matched out of — cannot be trusted to carry its own type: the
        // type of the caller's storage the root names is authoritative
        // whenever it names one.
        let whole = self
            .resolver
            .caller_type(place.root)
            .or_else(|| match whole {
                WholeOf::CallerStorage => None,
                WholeOf::Handed(ty) => Some(field_owner(ty, self.type_table)),
            });
        if let Some(whole) = whole
            && let Some(origin) = self.origin_of(names)
        {
            self.writes.insert_whole((origin, whole), false);
        }
    }

    /// Record a writable handle escaping into an aggregate as a write to what
    /// it references: the aggregate carries it past the expression that took it.
    fn record_handle_escape(&mut self, value: &TirExpr) {
        if self.type_table.is_spelled_mut_ref(value.type_id) {
            let names = self.resolver.names(value);
            self.record(&names, WholeOf::Handed(value.type_id));
        }
    }

    /// A known callee's own writes are unsettled during this scan, so record
    /// the shape a hit would add rather than adding it now — as the fields the
    /// argument projects through, or, where those are no key a caller can look
    /// the write up by, as the whole of the caller's storage the root names. A bare argument
    /// needs neither: its type already matches what the call graph absorbs
    /// `callee`'s own writes into — unless it is a variant payload typed like
    /// the payload rather than the value it was matched out of, where trusting
    /// that match would misfile the write.
    fn record_pending(
        &mut self,
        names: &Names,
        handed: TypeId,
        callee: (ModuleSource, String),
        position: u32,
    ) {
        let Names::Place(place) = names else {
            self.writes.opaque |= matches!(names, Names::Unknown);
            return;
        };
        let handed = field_owner(handed, self.type_table);
        let Some(origin) = self.origin_of(names) else {
            return;
        };
        if !place.field_addressable() {
            if let Some(caller_type) = self.resolver.caller_type(place.root)
                && caller_type != handed
            {
                self.pending.push(PendingProjection {
                    fields: Vec::new(),
                    whole: Some((origin, caller_type)),
                    callee,
                    position,
                });
            }
            return;
        }
        let fields: Vec<(Origin, TypeId, u32)> = place
            .selectors
            .iter()
            .filter_map(|s| match s {
                Selector::Field { owner, index } => Some((origin, *owner, *index)),
                Selector::Variant(_) | Selector::Index => None,
            })
            .collect();
        if !fields.is_empty() {
            self.pending.push(PendingProjection {
                fields,
                whole: None,
                callee,
                position,
            });
            return;
        }
        if let Some(caller_type) = self.resolver.caller_type(place.root)
            && caller_type != handed
        {
            self.writes.insert_whole((origin, caller_type), false);
        }
    }
}

impl TirRefVisitor for Walker<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            // Re-seating a reference writes no storage.
            TirExprKind::Assign { target, .. } => {
                let reseats = matches!(target.kind, TirExprKind::Local { .. })
                    && self.type_table.is_spelled_reference(target.type_id);
                if !reseats {
                    let names = self.resolver.names(target);
                    self.record(&names, WholeOf::CallerStorage);
                }
            }
            // A callee this scan reads answers for its own parameter through the
            // call graph; one it does not writes what it was handed, unless it
            // only hands back part of it (`array_get_ref_mut`): the write, if
            // any, is charged at whoever uses that reference.
            TirExprKind::Call { func, args, .. } => {
                let known = self.defined.contains(&func.module_source, &func.name);
                // A call that never returns writes nothing anyone reads after.
                let diverges = self.type_table.is_never(expr.type_id);
                self.writes.beyond_handed |=
                    !known && !diverges && !self.builtins.stays_within_handed(&**func);
                if known {
                    // Every position, not just the writable ones: a callee
                    // writing through a `&T` parameter is one `names_caller_storage`
                    // admits and `is_mut_ref` does not.
                    let handed = args
                        .iter()
                        .enumerate()
                        .map(|(position, a)| (position as u32, self.handed_at(&a.expr)))
                        .collect();
                    self.callees.push(CallSite {
                        callee: (func.module_source.clone(), func.name.clone()),
                        handed,
                        diverges,
                    });
                }
                if !self.builtins.only_aliases(&**func) {
                    for (position, arg) in args
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| self.type_table.is_spelled_mut_ref(a.expr.type_id))
                    {
                        let names = self.resolver.names(&arg.expr);
                        if known {
                            let callee = (func.module_source.clone(), func.name.clone());
                            self.record_pending(&names, arg.expr.type_id, callee, position as u32);
                        } else {
                            self.record(&names, WholeOf::Handed(arg.expr.type_id));
                        }
                    }
                }
            }
            // A closure reaches a frame only through its captures, which the
            // frame that builds one accounts for. One this frame was handed
            // writes through that handle: a callee specialized on a closure
            // takes it as a `&mut` of the struct its captures fill.
            TirExprKind::IndirectCall { callee, args } => {
                self.writes.beyond_handed = true;
                let names = self.resolver.names(callee);
                self.record(&names, WholeOf::Handed(callee.type_id));
                for arg in args
                    .iter()
                    .filter(|a| self.type_table.is_spelled_mut_ref(a.type_id))
                {
                    let names = self.resolver.names(arg);
                    self.record(&names, WholeOf::Handed(arg.type_id));
                }
            }
            TirExprKind::CmRawCall { .. } => self.writes.beyond_handed = true,
            TirExprKind::GlobalVarSet { value, .. } => {
                self.writes.beyond_handed |= carries_storage(value.type_id, self.type_table);
            }
            TirExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    self.record_handle_escape(&field.value);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    self.record_handle_escape(element);
                }
            }
            TirExprKind::VariantConstruct {
                payload: Some(payload),
                ..
            } => self.record_handle_escape(payload),
            _ => {}
        }
        self.walk_expr(expr);
    }
}
