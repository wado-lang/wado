//! Which locals hold one heap object between them, and which writes reach it.
//!
//! A binding or a store copies only where a `$value_copy` call says so: after
//! `let mut l = List { repr: xs, .. }`, `l.repr` and `xs` hold one array, and a
//! write through `&mut l` changes what `xs` reads.

use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::NirUnaryOp;
use crate::nir_arena::{Body, ExprKind, LocalSet, NodeRef, Operand, StmtId, StmtKind};
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

use super::place::{place_of, places_overlap};

/// A local and the fields leading into it. A path the walk cannot spell, one
/// through an element or a payload, stops at the last field it can: the place
/// then stands for all it encloses.
#[derive(Clone, PartialEq, Eq, Hash)]
struct HeldAt {
    root: u32,
    path: Vec<u32>,
}

impl HeldAt {
    fn of(body: &Body, op: Operand) -> Option<Self> {
        if let Some((root, path)) = place_of(body, op) {
            return Some(Self { root, path });
        }
        match &body.exprs[op.as_expr()?].kind {
            ExprKind::Cast { expr, .. }
            | ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
                expr,
            }
            | ExprKind::FieldAccess { expr, .. }
            | ExprKind::Index { expr, .. }
            | ExprKind::VariantPayload { expr, .. } => Self::of(body, *expr),
            _ => None,
        }
    }

    fn whole(root: u32) -> Self {
        Self {
            root,
            path: Vec::new(),
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        places_overlap((self.root, &self.path), (other.root, &other.path))
    }
}

/// The writes a body makes, as [`ObjectSharers::written_through`] asks.
#[derive(Default)]
pub(super) struct ObjectWrites(Vec<ObjectWrite>);

enum ObjectWrite {
    /// The value at the place is replaced, which writes what encloses it.
    Replaced(HeldAt),
    /// The object at the place is handed to a writer, with all it encloses.
    Reached(HeldAt),
    /// The same, where the writer is a call: it writes what it writes and no
    /// more.
    Lent(HeldAt),
}

impl ObjectWrite {
    fn at(&self) -> &HeldAt {
        let (Self::Replaced(at) | Self::Reached(at) | Self::Lent(at)) = self;
        at
    }

    /// Whether this writes the object `place` holds, `lent` saying whether a
    /// call may.
    fn writes(&self, place: &HeldAt, lent: impl FnOnce() -> bool) -> bool {
        self.at().overlaps(place)
            && match self {
                Self::Replaced(at) => at.path.len() > place.path.len(),
                Self::Reached(_) => true,
                Self::Lent(_) => lent(),
            }
    }
}

impl ObjectWrites {
    pub(super) fn replace(&mut self, body: &Body, target: Operand) {
        // A target no path spells may be anywhere in the place it stops at.
        self.0.extend(match place_of(body, target) {
            Some((root, path)) => Some(ObjectWrite::Replaced(HeldAt { root, path })),
            None => HeldAt::of(body, target).map(ObjectWrite::Reached),
        });
    }

    pub(super) fn reach(&mut self, body: &Body, place: Operand) {
        self.0
            .extend(HeldAt::of(body, place).map(ObjectWrite::Reached));
    }

    pub(super) fn lend(&mut self, body: &Body, place: Operand) {
        self.0
            .extend(HeldAt::of(body, place).map(ObjectWrite::Lent));
    }
}

/// One store that leaves two places holding one object.
struct Sharing {
    /// The `let` or the assignment storing it.
    store: NodeRef,
    /// The object's type.
    object: TypeId,
    from: HeldAt,
    /// `None` where no local holds the object afterwards, so what writes it is
    /// out of sight.
    to: Option<HeldAt>,
}

impl Sharing {
    fn places(&self) -> impl Iterator<Item = &HeldAt> {
        std::iter::once(&self.from).chain(&self.to)
    }
}

/// The stores of a body that leave two places holding one object.
pub(crate) struct ObjectSharers {
    objects: Objects,
    sharings: Vec<Sharing>,
    /// The [`locals_read_once`]: storing the object of one leaves its new holder
    /// the only one, so nothing of it can go stale.
    read_once: LocalSet,
}

/// The locals one `let` binds and one expression mentions, once for each time
/// the `let` runs: no loop holds the mention and not the `let`.
fn locals_read_once(body: &Body) -> LocalSet {
    /// The innermost loop around a node, `None` outside every one.
    type Loop = Option<StmtId>;

    #[derive(Default)]
    struct Seen {
        lets: Vec<Loop>,
        mentions: Vec<Loop>,
    }

    fn walk(body: &Body, node: NodeRef, inside: Loop, seen: &mut IndexMap<u32, Seen>) {
        let mut within = inside;
        match node {
            NodeRef::Stmt(s) => match &body.stmts[s].kind {
                StmtKind::Let { local_index, .. } => {
                    seen.entry(*local_index).or_default().lets.push(inside);
                }
                StmtKind::Loop { .. } => within = Some(s),
                _ => {}
            },
            NodeRef::Expr(e) => {
                if let ExprKind::Local { index, .. } = &body.exprs[e].kind {
                    seen.entry(*index).or_default().mentions.push(inside);
                }
            }
            NodeRef::Block(_) | NodeRef::Pat(_) => {}
        }
        body.for_each_child(node, |child| walk(body, child, within, seen));
    }

    let mut seen = IndexMap::default();
    walk(body, NodeRef::Block(body.root()), None, &mut seen);
    let mut promoted = IndexSet::default();
    body.promoted_local_reads(&mut promoted);
    let mut once = LocalSet::default();
    for (local, seen) in seen {
        if let ([bound], [read]) = (seen.lets.as_slice(), seen.mentions.as_slice())
            && bound == read
            && !promoted.contains(&local)
        {
            once.insert(local);
        }
    }
    once
}

/// The objects a caller holds facts about.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Objects {
    /// Every one, an array's elements among what is known of it.
    All,
    /// The ones with fields. A write to an array's elements changes none.
    WithFields,
}

impl Objects {
    /// Whether a value of `ty` is one of these objects. Nothing writes a variant
    /// in place, so one stands for the objects its payloads are. `walked` holds
    /// the variants the walk is inside.
    fn held_by(self, ty: TypeId, type_table: &TypeTable, walked: &mut Vec<TypeId>) -> bool {
        if type_table.is_spelled_reference(ty) {
            return false;
        }
        let Some(object) = type_table.heap_object_key(ty) else {
            return false;
        };
        match type_table.get(object) {
            ResolvedType::BuiltinArray(_) => self == Self::All,
            ResolvedType::Variant { def, type_args } => {
                if walked.contains(&object) {
                    return false;
                }
                walked.push(object);
                type_table
                    .variant_instance_payloads(*def, type_args)
                    .is_none_or(|payloads| {
                        payloads
                            .into_iter()
                            .any(|payload| self.held_by(payload, type_table, walked))
                    })
            }
            _ => true,
        }
    }
}

/// The locals whose object something writes under another holder's name.
#[derive(Default)]
pub(crate) struct SharedWrites {
    pub(crate) locals: LocalSet,
    /// The ones each store involves.
    pub(super) by_store: IndexMap<NodeRef, Vec<u32>>,
}

impl ObjectSharers {
    pub(crate) fn of(body: &Body, objects: Objects, type_table: &TypeTable) -> Self {
        let mut sharers = Self {
            objects,
            sharings: Vec::new(),
            read_once: LocalSet::default(),
        };
        body.for_each_reachable_node(|node| match node {
            NodeRef::Stmt(s) => {
                if let StmtKind::Let {
                    local_index,
                    value: Some(value),
                    ..
                } = &body.stmts[s].kind
                {
                    let to = Some(HeldAt::whole(*local_index));
                    sharers.store(body, node, *value, to, type_table);
                }
            }
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::Assign { target, value } => {
                    let to = HeldAt::of(body, (*target).into());
                    sharers.store(body, node, *value, to, type_table);
                }
                ExprKind::GlobalVarSet { value, .. } => {
                    sharers.store(body, node, *value, None, type_table);
                }
                _ => {}
            },
            NodeRef::Block(_) | NodeRef::Pat(_) => {}
        });
        if !sharers.sharings.is_empty() {
            sharers.read_once = locals_read_once(body);
        }
        sharers
    }

    /// Record each object `value` hands to `to` uncopied: `value` itself, or a
    /// part of the literal it spells, at any depth. A reference is no such
    /// object, its own type saying that it shares.
    fn store(
        &mut self,
        body: &Body,
        store: NodeRef,
        value: Operand,
        to: Option<HeldAt>,
        type_table: &TypeTable,
    ) {
        let Some(e) = value.as_expr() else {
            return;
        };
        let field = |index: u32| {
            to.clone().map(|mut to| {
                to.path.push(index);
                to
            })
        };
        match &body.exprs[e].kind {
            ExprKind::StructLiteral { fields, .. } => {
                for f in fields {
                    self.store(body, store, f.value, field(f.field_index), type_table);
                }
            }
            ExprKind::TupleLiteral { elements } => {
                for (index, element) in (0..).zip(elements) {
                    self.store(body, store, *element, field(index), type_table);
                }
            }
            ExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    self.store(body, store, *element, to.clone(), type_table);
                }
            }
            ExprKind::VariantConstruct { payload, .. } => {
                self.store(body, store, *payload, to, type_table);
            }
            ExprKind::Cast { expr, .. } => self.store(body, store, *expr, to, type_table),
            _ => {
                let object = body.exprs[e].type_id;
                if self.objects.held_by(object, type_table, &mut Vec::new())
                    && let Some(from) = HeldAt::of(body, value)
                {
                    self.sharings.push(Sharing {
                        store,
                        object,
                        from,
                        to,
                    });
                }
            }
        }
    }

    /// What `writes` changes under another holder's name, through any chain of
    /// stores. `calls_write` says whether a call may write an object that a
    /// value of a type reaches.
    pub(super) fn written_through(
        &self,
        writes: &ObjectWrites,
        calls_write: &dyn Fn(TypeId) -> bool,
    ) -> SharedWrites {
        // Places overlap only under one root, so each is matched there alone.
        let mut writes_at: IndexMap<u32, Vec<&ObjectWrite>> = IndexMap::default();
        for write in &writes.0 {
            writes_at.entry(write.at().root).or_default().push(write);
        }
        let mut sharings_at: IndexMap<u32, Vec<&Sharing>> = IndexMap::default();
        let mut reached: IndexSet<HeldAt> = IndexSet::default();
        for sharing in &self.sharings {
            for place in sharing.places() {
                sharings_at.entry(place.root).or_default().push(sharing);
                let mut writes = writes_at.get(&place.root).into_iter().flatten();
                if sharing.to.is_none()
                    || writes.any(|write| write.writes(place, || calls_write(sharing.object)))
                {
                    reached.insert(place.clone());
                }
            }
        }
        let mut next = 0;
        while let Some(at) = reached.get_index(next).cloned() {
            next += 1;
            for sharing in sharings_at.get(&at.root).into_iter().flatten() {
                if sharing.places().any(|place| place.overlaps(&at)) {
                    reached.extend(sharing.places().cloned());
                }
            }
        }
        let mut found = SharedWrites::default();
        for sharing in &self.sharings {
            if !reached.contains(&sharing.from) {
                continue;
            }
            let involved = found.by_store.entry(sharing.store).or_default();
            for place in sharing.places() {
                if !self.read_once.contains(place.root) {
                    found.locals.insert(place.root);
                    involved.push(place.root);
                }
            }
        }
        found
    }

    /// [`Self::written_through`], where a writer is handed each of `locals`
    /// whole.
    pub(crate) fn sharing_with(&self, locals: impl Iterator<Item = u32>) -> LocalSet {
        let handed = locals.map(HeldAt::whole).map(ObjectWrite::Reached);
        self.written_through(&ObjectWrites(handed.collect()), &|_| true)
            .locals
    }
}
