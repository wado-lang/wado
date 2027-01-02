//! Compiler-recognized stdlib items — Wado's analogue of rustc's lang items.
//! Each names a stdlib symbol the Rust side references directly, bound by a
//! `#[compiler_item("…")]` attribute on the Wado declaration and looked up
//! through the [`CompilerItems`] registry, so a stdlib rename is invisible here.
//! The attribute is meaningful only inside `core::*`.

use std::fmt;

use crate::ast::{AstId, Attribute, Item, Module, NamedDecl};
use crate::attribute::COMPILER_ITEM;
use crate::defs::DefId;
use crate::hashmap;
use crate::module_source::ModuleSource;
use crate::name::{FqTraitName, FqTypeName, LocalMethodName};
use crate::primitive::PrimitiveType;
use crate::tir::TemplateId;

/// The two fields of the `List` / `String` sequence containers, which share a
/// `{ repr: array<T>, used: i32 }` layout: an owned backing array plus the
/// count of valid elements (`used`, the value `len()` returns).
///
/// A field is identified by [`SeqField::index`], which [`CompilerItem::layout`]
/// ties to the marked declaration.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SeqField {
    /// `repr` — the owned backing `array<T>`. Field index 0.
    Backing,
    /// `used` — the count of valid elements (the current length). Field index 1.
    Len,
}

impl SeqField {
    /// The field's positional index within the container struct.
    #[must_use]
    pub const fn index(self) -> u32 {
        match self {
            Self::Backing => 0,
            Self::Len => 1,
        }
    }
}

/// The fields of `core:prelude/format::Formatter`, in declaration order.
///
/// Template expansion builds a `Formatter` literal of every one of them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FormatterField {
    Fill,
    Align,
    SignPlus,
    Alternate,
    ZeroPad,
    /// [`Self::NO_WIDTH`] when the spec sets none.
    Width,
    /// [`Self::PRECISION_DEFAULT`] when the spec sets none.
    Precision,
    Indent,
    Buf,
}

impl FormatterField {
    /// Declaration order, which is also the struct's field indexing.
    pub const ALL: [Self; 9] = [
        Self::Fill,
        Self::Align,
        Self::SignPlus,
        Self::Alternate,
        Self::ZeroPad,
        Self::Width,
        Self::Precision,
        Self::Indent,
        Self::Buf,
    ];

    /// What an unset field carries. These repeat `impl Formatter`'s Wado-side
    /// constants of the same name, because template expansion writes the struct
    /// literal itself instead of calling `Formatter::new`; the e2e fixture
    /// `template_format_spec.wado` fails if the copies drift.
    ///
    /// `NO_WIDTH` is `Formatter::NO_WIDTH`: no minimum width, so every padding
    /// path is a no-op.
    pub const NO_WIDTH: i32 = -1;
    /// `Formatter::PRECISION_DEFAULT`: no precision in the spec, so sequence
    /// `Inspect` applies its own cap.
    pub const PRECISION_DEFAULT: i32 = -2;

    /// The field's positional index within the struct.
    #[must_use]
    pub const fn index(self) -> u32 {
        self as u32
    }
}

/// The fields of `core:linear::ListView` an import adapter reads, each at its
/// declaration index.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ListViewField {
    Ptr = 0,
    Len = 1,
}

impl ListViewField {
    /// The field's positional index within the struct.
    #[must_use]
    pub const fn index(self) -> u32 {
        self as u32
    }
}

/// Every compiler-recognized stdlib item. Each variant's canonical
/// [`CompilerItem::attr_name`] must match the `#[compiler_item("…")]` argument
/// on the Wado declaration. Names are flat `snake_case`: `<type>_<method>` for a
/// method, the lowercase name for a type or trait, `<variant>_<case>` for a
/// case.
#[derive(Copy, Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum CompilerItem {
    // ── Types (structs / generic structs) ────────────────────────────
    /// `List<T>` — the heap-backed sequence struct. Recognised by
    /// the CM lift, value-copy synthesis, and serde codegen so the
    /// compiler always points at the right concrete `List` struct.
    List,
    /// `HashMap<K, V>` — the insertion-ordered hashed map struct, and the Wado
    /// spelling of the Component Model `map<K, V>`.
    HashMap,
    /// `MapEntriesRefIter<K, V>` — what `HashMap::entries` returns, and
    /// what the `map<K, V>` lower walks.
    MapEntriesIter,
    /// `i128` — the signed 128-bit wide-int struct.
    I128,
    /// `u128` — the unsigned 128-bit wide-int struct.
    U128,
    /// `RangeExclusive<T>` — `a..b` literals.
    RangeExclusive,
    /// `RangeInclusive<T>` — `a..=b` literals.
    RangeInclusive,
    /// `Request<T>` — the Kiln CM adapter wraps decoded options in
    /// this struct.
    KilnRequest,
    /// `NoOptions` — `Request`'s default options. The adapter drops it, so it
    /// never crosses the component boundary.
    KilnNoOptions,
    /// `InputFile` — the type of the adapter's `primary` and `inputs`.
    KilnInputFile,
    /// `KilnLogSink` — the `core:log` handler the adapter runs a generator
    /// under.
    KilnLogSink,
    /// `String` — the GC-backed UTF-8 string struct. Synthesised
    /// codegen (CM binding, serde, format) refers to it through this
    /// item so the Rust side never hard-codes the struct name.
    String,
    /// `NumberLiteral` — what a numeric literal is before it converts.
    NumberLiteral,
    /// `StrSlice` — the view a synthesized `ReflectTemplate::tail` answers.
    StrSlice,
    /// `Case<T, P>` — the per-case member struct minted by
    /// `ReflectVariant::members()` (WEP 2026-06-13 §3e).
    ReflectVariantCase,
    /// `StructField<T, F>` — the per-field member struct minted by
    /// `ReflectStruct::members()` (WEP 2026-06-13).
    ReflectStructField,
    /// `EnumCase<T>` — the per-case member struct minted by
    /// `ReflectEnum::members()` (WEP 2026-06-13 §3b).
    ReflectEnumCase,
    /// `FlagsBit<T>` — the per-bit member struct minted by
    /// `ReflectFlags::members()` (WEP 2026-06-13 §3c).
    ReflectFlagsBit,
    /// `TemplateHole<T, V>` — the per-hole member struct minted by
    /// `ReflectTemplate::members()` (WEP 2026-01-10).
    ReflectTemplateHole,
    /// `Slice<T>` — the array reference view the byte-slice methods and
    /// the synthesised `FieldSchema::lookup` signature are written against.
    Slice,
    /// `AsyncCall<T>` — the subtask handle a `task`-returning call yields.
    AsyncCall,
    /// `ResultBuffer` — the linear memory an `AsyncCall` lifts its result from.
    ResultBuffer,
    /// `ArgBuffer` — the linear memory an `AsyncCall`'s arguments were lowered
    /// into, released once its subtask resolves.
    ArgBuffer,
    /// `CopyBuffer` — the linear memory a started stream copy moves through,
    /// with the copy it belongs to.
    CopyBuffer,
    /// `ReadInto` — where a `Stream::begin_read` copy lands, the last
    /// parameter of every read binding.
    ReadInto,
    /// `core:linear::ListArg<T>` — what converts to a `&ListView<T>` argument,
    /// through its `lowered`.
    ListArg,
    /// `core:linear::ListView<T>` — what a sync import's `list<T>` parameter
    /// of numbers takes.
    ListView,
    /// `core:linear::LinearArray<T>`.
    LinearArray,
    /// `LinearArray`'s `len`, which the optimizer reads as a length: only
    /// `core:linear` writes it, and never a negative one.
    LinearArrayLen,

    // ── Struct fields the compiler reads by index, listed by
    // [`CompilerItem::layout`] ────────────────────────────────────────
    ListRepr,
    ListUsed,
    StringRepr,
    StringUsed,
    FormatterFill,
    FormatterAlign,
    FormatterSignPlus,
    FormatterAlternate,
    FormatterZeroPad,
    FormatterWidth,
    FormatterPrecision,
    FormatterIndent,
    FormatterBuf,
    ListViewPtr,
    ListViewLen,

    // ── Resources ─────────────────────────────────────────────────────
    /// `Future<T>` — the CM future handle a `future` type lowers to.
    Future,
    /// `FutureWritable<T>` — the write end of a CM future.
    FutureWritable,
    /// `Subtask` — the subtask an async import call runs as.
    Subtask,
    /// `WaitableSet` — the host's waitable set, which a call or copy in
    /// flight waits through.
    WaitableSet,
    /// `ExternObject` — any extern handle, whatever resource declares it: what
    /// a closure crosses to a web import as.
    ExternObject,
    /// `Stream<T>` — the CM stream handle a `stream` type lowers to.
    Stream,
    /// `StreamWritable<T>` — the write end of a CM stream.
    StreamWritable,

    // ── Newtypes (`type X = Y;`) ──────────────────────────────────────
    /// `ByteList` — `type ByteList = List<u8>`, the owned byte buffer the CM
    /// binding and the digest / encoding modules pass around.
    ByteList,
    /// `ByteSlice` — `type ByteSlice = Slice<u8>`, the byte reference view
    /// `FieldSchema::lookup` takes.
    ByteSlice,

    // ── Variants (sum types) ──────────────────────────────────────────
    /// `Option<T>` — `Some(_)` / `None`.
    Option,
    /// `Result<T, E>` — `Ok(_)` / `Err(_)`.
    Result,

    // ── Enums (sum types without payload) ─────────────────────────────
    /// `Ordering` — return type of `Ord::cmp`. Recognised by operator
    /// dispatch and by the trait-synthesis pass that emits
    /// `T^Ord::cmp` bodies.
    Ordering,
    /// `CaseStyle` — the `#[wire(name_policy)]` policy returned by
    /// `ReflectStruct::wire_name_policy()` (WEP 2026-06-13). Casing is resolved
    /// library-side by `core:serde::wire_name`.
    CaseStyle,

    // ── Traits ────────────────────────────────────────────────────────
    /// `Default` — `Default::default()` synthesis anchor.
    Default,
    /// `Drop` — what a drop of an affine value runs (WEP: Affine Types).
    Drop,
    /// `FromLeBytes` — whose prelude impls a folded `List::from_le_bytes` reads.
    FromLeBytes,
    /// `Reflect` — the identity root every reflected kind sits under, carrying
    /// `decl_name` for all of them (WEP 2026-06-13).
    Reflect,
    /// `ReflectStruct` — compile-time struct-introspection anchor; the
    /// per-struct `impl ReflectStruct for S` synthesis points at it.
    ReflectStruct,
    /// `ReflectVariant` — compile-time variant-introspection anchor; the
    /// per-variant `impl ReflectVariant for V` synthesis points at it.
    ReflectVariant,
    /// `ReflectEnum` — compile-time enum-introspection anchor; the
    /// per-enum `impl ReflectEnum for E` synthesis points at it.
    ReflectEnum,
    /// `ReflectFlags` — compile-time flags-introspection anchor; the
    /// per-flags `impl ReflectFlags for F` synthesis points at it.
    ReflectFlags,
    /// `ReflectNewtype` — compile-time newtype-introspection anchor; the
    /// per-newtype `impl ReflectNewtype for N` synthesis points at it. The one
    /// kind with no members: it carries a base (WEP 2026-06-13).
    ReflectNewtype,
    /// `ReflectTemplate` — compile-time introspection of a tagged template
    /// literal's shape; the per-shape `impl ReflectTemplate` synthesis points
    /// at it (WEP 2026-01-10).
    ReflectTemplate,
    /// `Member` — the sealed attr-reading face implemented by every
    /// `StructField<T, F>` member (WEP 2026-06-13).
    Member,
    /// `Resource` — sealed marker every resource holds, affine or an extern
    /// handle.
    Resource,
    /// `AffineResource` — sealed marker every affine resource holds, so
    /// `ResourceId::of` takes one and nothing else.
    AffineResource,
    /// `ExternHandle` — sealed marker every extern handle holds (WEP: Extern
    /// Handles).
    ExternHandle,
    /// `AnyBits` — sealed marker of a type every bit pattern of its width is a
    /// value of, so `builtin::load` may read one from any bytes.
    AnyBits,
    /// `Waitable` — what a `Selector` holds, sealed: the standard library
    /// implements it, and a variant derives it from its cases.
    Waitable,
    /// `WaitOn` — what [`Self::Waitable`]'s method answers.
    WaitOn,
    /// `Copyable` — sealed marker of a type no value of which is affine: what
    /// an impl's parameter not declared `affine` admits (WEP: Affine Types).
    Copyable,
    /// The indexing and literal-builder traits `a[i]`, `a[i] = v`, `&mut a[i]`
    /// and a literal dispatch to.
    Index,
    IndexMut,
    IndexAssign,
    /// What `[c[i], c[j]] = [c[j], c[i]]` dispatches to.
    IndexSwap,
    /// What `for let v of &xs` and `of &mut xs` walk by index, its `len`
    /// bounding the walk.
    Indexed,
    /// The traits an operator dispatches to. The compiler picks each by
    /// construction, so they are items and not spellings a user trait of
    /// the same name could answer for.
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Neg,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Shl,
    Shr,
    /// `Eq` — anchor for synthesised `==` / `!=` lowering and the
    /// auto-derive checks that decide whether a compound type
    /// (struct, variant, generic instance) implements `Eq`.
    Eq,
    /// `Ord` — anchor for synthesised `<` / `>` / `<=` / `>=`
    /// lowering and for auto-derived `T^Ord::cmp` bodies.
    Ord,
    /// `Hash` — derived on demand where `Eq` is, its body from the prelude's
    /// `Reflect*` blankets.
    Hash,
    /// `From<T>` — what `?` converts an error through, and what the solver
    /// states for the conversions no impl writes.
    From,
    /// `core:serde::Serialize` — anchor for `Serialize` impl synthesis.
    Serialize,
    /// `core:serde::Deserialize` — anchor for `Deserialize` impl
    /// synthesis and for the Kiln CM adapter's options decoding.
    Deserialize,
    /// `core:serde::Serializer` — supertrait bound on synthesised
    /// `serialize<S: Serializer>` methods.
    Serializer,
    /// `core:serde::Deserializer` — supertrait bound on synthesised
    /// `deserialize<D: Deserializer>` methods.
    Deserializer,
    /// `core:serde::SerializeStruct` — associated-type bound used when
    /// the synthesised struct serializer projects `S::StructSerializer`.
    SerializeStruct,
    /// `core:serde::SerializeSeq` — associated-type bound used when the
    /// synthesised array / tuple serializer projects `S::SeqSerializer`.
    SerializeSeq,
    /// `core:serde::SerializeVariant` — associated-type bound used when
    /// the synthesised variant serializer projects `S::VariantSerializer`.
    SerializeVariant,
    /// `core:serde::DeserializeStruct` — associated-type bound used when
    /// the synthesised struct deserializer projects `D::StructAccess`.
    DeserializeStruct,
    /// `core:serde::DeserializeSeq` — associated-type bound used when
    /// the synthesised array / tuple deserializer projects `D::SeqAccess`.
    DeserializeSeq,
    /// `core:serde::DeserializeVariant` — associated-type bound used when
    /// the synthesised variant deserializer projects `D::VariantAccess`.
    DeserializeVariant,
    /// `core:serde::FieldSchema` — bound on `DeserializeStruct::next_field`'s
    /// type parameter. The struct-deserialize synthesiser implements it for
    /// each deserializable struct, providing the static, allocation-free
    /// field-name → index `lookup` that self-describing formats invoke.
    FieldSchema,
    /// `core:prelude/iter::Iterator` — the trait a `for-of` loop's iterator
    /// must implement.
    Iterator,
    /// `core:prelude/iter::IntoIterator` — the trait a `for-of` loop's
    /// subject must implement.
    IntoIterator,
    /// `core:prelude/iter::ForOf` — what a `for-of` loop over a value
    /// passes it to.
    ForOf,
    /// `core:prelude/traits::LiteralSpread` — what `..base` inside a literal
    /// merges through.
    LiteralSpread,
    /// `core:prelude/traits::Display` — anchor for `${x}` template-string
    /// dispatch and the auto-derive Display→Inspect fallback.
    Display,
    /// `core:prelude/traits::Inspect` — `${x:?}` dispatch.
    Inspect,
    /// `core:prelude/traits::Binary` — `${x:b}` dispatch.
    Binary,
    /// `core:prelude/traits::Octal` — `${x:o}` dispatch.
    Octal,
    /// `core:prelude/traits::LowerHex` — `${x:x}` dispatch.
    LowerHex,
    /// `core:prelude/traits::UpperHex` — `${x:X}` dispatch.
    UpperHex,
    /// `core:prelude/traits::LowerExp` — `${x:e}` dispatch.
    LowerExp,
    /// `core:prelude/traits::UpperExp` — `${x:E}` dispatch.
    UpperExp,

    // ── Format types (structs / enums) ─────────────────────────────────
    /// `core:prelude/format::Formatter` — the format target struct.
    Formatter,
    /// `core:prelude/format::Alignment` — alignment enum used by the
    /// formatter's pad path.
    Alignment,
    /// `core:serde::SerializeError` — error struct returned from every
    /// synthesised `Serializer` method.
    SerializeError,
    /// `core:serde::SerializeErrorKind` — error kind enum used by the
    /// synthesised error-literal helpers.
    SerializeErrorKind,
    /// `core:serde::DeserializeError` — error struct returned from every
    /// synthesised `Deserializer` method.
    DeserializeError,
    /// `core:serde::DeserializeErrorKind` — error kind enum used by the
    /// synthesised error-literal helpers.
    DeserializeErrorKind,

    // ── Variant cases ─────────────────────────────────────────────────
    /// `Option::Some` — anchors the case-name / case-index pair used by
    /// every site that constructs or matches `Some(_)`.
    OptionSome,
    /// `Option::None` — anchors the case-name / case-index pair used by
    /// every site that constructs or matches `None`.
    OptionNone,
    /// `Result::Ok` — anchors the case-name / case-index pair used by
    /// every site that constructs or matches `Ok(_)`.
    ResultOk,
    /// `Result::Err` — anchors the case-name / case-index pair used by
    /// every site that constructs or matches `Err(_)`.
    ResultErr,
    /// `Ordering::Less` — anchors the case-name / case-index pair used
    /// by operator dispatch lowering for `<` / `<=`.
    OrderingLess,
    /// `Ordering::Equal` — anchors the case-name / case-index pair used
    /// by operator dispatch lowering for `==` / `!=`.
    OrderingEqual,
    /// `Ordering::Greater` — anchors the case-name / case-index pair
    /// used by operator dispatch lowering for `>` / `>=`.
    OrderingGreater,
    /// `SerializeErrorKind::Custom` — anchors the case-name / case-index
    /// pair used by `serialize_error_literal`.
    SerializeErrorKindCustom,
    /// `DeserializeErrorKind::MissingField` — anchors the case-name /
    /// case-index pair used by `deserialize_error_literal`.
    DeserializeErrorKindMissingField,
    /// `DeserializeErrorKind::UnknownVariant` — anchors the case-name /
    /// case-index pair used by `deserialize_error_literal`.
    DeserializeErrorKindUnknownVariant,
    /// `DeserializeErrorKind::InvalidValue` — anchors the case-name /
    /// case-index pair used by `deserialize_error_literal`.
    DeserializeErrorKindInvalidValue,
    /// `Alignment::Left` — anchors the case-name / case-index pair used
    /// by template-string padding lowering.
    AlignmentLeft,
    /// `Alignment::Center` — anchors the case-name / case-index pair
    /// used by template-string padding lowering.
    AlignmentCenter,
    /// `Alignment::Right` — anchors the case-name / case-index pair used
    /// by template-string padding lowering.
    AlignmentRight,
    /// `CaseStyle::Identity` — anchors the case a `#[wire(name_policy)]` names.
    CaseStyleIdentity,
    /// `CaseStyle::Camel` — anchors the case a `#[wire(name_policy)]` names.
    CaseStyleCamel,
    /// `CaseStyle::Snake` — anchors the case a `#[wire(name_policy)]` names.
    CaseStyleSnake,
    /// `CaseStyle::ScreamingSnake` — anchors the case a `#[wire(name_policy)]` names.
    CaseStyleScreamingSnake,
    /// `CaseStyle::Pascal` — anchors the case a `#[wire(name_policy)]` names.
    CaseStylePascal,
    /// `CaseStyle::Kebab` — anchors the case a `#[wire(name_policy)]` names.
    CaseStyleKebab,
    /// `CaseStyle::ScreamingKebab` — anchors the case a `#[wire(name_policy)]` names.
    CaseStyleScreamingKebab,

    // ── Methods (impl-block functions) ────────────────────────────────
    /// `List<T>::push` — recognised by the WIR optimiser to collapse
    /// `List::new` + a sequence of `.push(...)` calls into
    /// `array.new_fixed`.
    ListPush,
    /// `List<T>::split_off` — what a stream write did not deliver, moved out.
    ListSplitOff,
    /// `List<T>::with_capacity` — the buffer a `list<T>` lift fills.
    ListWithCapacity,
    /// `List<T>::len` — the element count a `list<T>` lower sizes its buffer by.
    ListLen,
    /// `List<T>::capacity` — the one read that tells a copy of a list from a
    /// share of it.
    ListCapacity,
    /// `List`'s `Index<i32>::index` — the element read a `list<T>`
    /// lower walks.
    ListIndex,
    /// `List`'s `IndexAssign<i32>::index_assign` — `xs[i] = v`, whose drop of
    /// the element it replaces takes a handler context.
    ListIndexAssign,
    /// `List::from_le_bytes` — a call on a byte literal folds to a constant.
    ListFromLeBytes,
    /// `List<T>::internal_loaded` — a lifted `list<T>` of numbers, copied out of
    /// linear memory in one call.
    ListLoaded,
    /// `Reflect::decl_name` — the declaration's name, for every kind.
    ReflectDeclName,
    /// `Reflect::wire_name_policy` — the declaration's `#[wire(name_policy)]`.
    /// Every kind carries the attribute and it says the same thing on each, so
    /// the root states it once.
    ReflectWireNamePolicy,
    /// `Reflect::doc` — the declaration's `///` comment.
    ReflectDoc,
    /// `HashMap`'s `IndexAssign::index_assign` — the last-wins, order-preserving
    /// insert behind `map[k] = v`, which the `map<K, V>` lift builds pairs with.
    HashMapIndexAssign,
    /// `MapEntriesRefIter`'s `Iterator::next`. `Iterator` carries an
    /// associated type, so the trait item records no method name to reach for.
    MapEntriesIterNext,
    /// `HashMap::len` — the live pair count, sizing the `map<K, V>` buffer.
    HashMapLen,
    /// `HashMap::entries` — the pair traversal the `map<K, V>` lower walks.
    HashMapEntries,
    /// `HashMap::new` — the empty map a `map<K, V>` lift fills.
    HashMapNew,
    /// `Iterator::next` — the call each turn of a for-of makes.
    IteratorNext,
    /// `Indexed::len` — what a for-of over a borrowed sequence counts to.
    IndexedLen,
    /// `ReflectStruct::members` — the per-field member tuple.
    ReflectStructMembers,
    /// `ReflectStruct::from_fields` — assemble a struct from its field-value tuple.
    ReflectStructFromFields,
    /// `ReflectStruct::default_slot` — one field's declared default, in `[..Option<F>]`.
    ReflectStructDefaultSlot,
    /// `ReflectStruct::empty_slots` — `[..Option<F>]` with every slot empty.
    ReflectStructEmptySlots,
    /// `ReflectTemplate::members` — the per-hole member tuple.
    ReflectTemplateMembers,
    /// `ReflectTemplate::tail` — the literal text after the last hole.
    ReflectTemplateTail,
    /// `ReflectTemplate::raw_tail` — `tail` with escapes preserved.
    ReflectTemplateRawTail,
    /// `ReflectTemplate::hashes` — how many `#`s delimit the template.
    ReflectTemplateHashes,
    /// `ReflectVariant::discriminant` — the live case's tag as `i32`.
    ReflectVariantDiscriminant,
    /// `ReflectVariant::members` — the per-case member tuple.
    ReflectVariantMembers,
    /// `ReflectVariant::wire_tag` — the variant's `#[wire(tag)]` key.
    ReflectVariantWireTag,
    /// `ReflectEnum::discriminant` — the value's tag as `i32`.
    ReflectEnumDiscriminant,
    /// `ReflectEnum::from_discriminant` — the reverse bridge; unknown
    /// tags return `None`.
    ReflectEnumFromDiscriminant,
    /// `ReflectEnum::members` — the per-case member list.
    ReflectEnumMembers,
    /// `ReflectFlags::bits` — the value's bits, u64-normalized.
    ReflectFlagsBits,
    /// `ReflectFlags::from_bits` — the reverse bridge; unknown bits
    /// return `None`.
    ReflectFlagsFromBits,
    /// `ReflectFlags::members` — the per-bit member list.
    ReflectFlagsMembers,
    /// `String::format` — the tag an untagged template is reified as.
    StringFormat,
    /// `String::push_str` — recognised by the WIR optimiser for
    /// string-building inlining.
    StringPushStr,
    /// `String::push_char` — recognised by the WIR optimiser for
    /// string-building inlining.
    StringPushChar,
    /// `String::push_ascii_byte` — the single-byte append the NIR
    /// `const_ascii_push` rewrite retargets constant-ASCII `push` calls to,
    /// skipping `encode_char`'s width dispatch.
    StringPushAscii,
    /// `String::len` — the byte length the NIR `append_fuse` rewrite reads
    /// before a fused reservation advances it.
    StringLen,
    /// `String::capacity` — as [`Self::ListCapacity`] is a list's.
    StringCapacity,
    /// `String::internal_view` — the view of a template segment a synthesized
    /// `ReflectTemplate::tail` answers.
    StringView,
    /// `String::internal_reserve_uninit` — the single capacity check the NIR
    /// `append_fuse` rewrite emits for a whole run of appends.
    StringReserveUninit,
    /// `String::internal_set_byte_unchecked` — the raw byte write `append_fuse` emits
    /// into space `internal_reserve_uninit` already claimed.
    StringSetByteUnchecked,
    /// `String::internal_write_str_at` — the raw string write `append_fuse`
    /// emits into space `internal_reserve_uninit` already claimed.
    StringWriteStrAt,
    /// `Slice<u8>`'s `Index<i32>::index` — the byte read
    /// synthesised deserializers (`serde_synth`) make, through its `unchecked`
    /// twin, when comparing a wire key against a struct's `FieldSchema`.
    /// Routed through this item so renames in the stdlib do not silently break
    /// code generation. See issue #1077.
    ByteSliceIndex,
    /// `ByteSlice::len` (`Slice<u8>`) — the byte-length accessor the
    /// synthesised `FieldSchema::lookup` uses to size the wire key. Routed
    /// through a compiler item for the same rename-safety reason as
    /// [`Self::ByteSliceIndex`].
    ByteSliceLen,
    /// `i128::from_i64` — sign-extending constructor used by the
    /// wide-int literal lowering pass.
    I128FromI64,
    /// `i128::from_u64` — zero-extending constructor; lowers an unsigned
    /// `x as i128`.
    I128FromU64,
    /// `i128::from_f64` — saturating constructor; lowers a float `x as i128`.
    I128FromF64,
    /// `i128::from_pair` — low/high pair constructor used by the
    /// wide-int literal lowering pass.
    I128FromPair,
    /// `u128::from_u64` — zero-extending constructor used by the
    /// wide-int literal lowering pass.
    U128FromU64,
    /// `u128::from_i64` — sign-extending constructor; lowers a signed
    /// `x as u128`.
    U128FromI64,
    /// `u128::from_f64` — saturating constructor; lowers a float `x as u128`.
    U128FromF64,
    /// `u128::from_pair` — low/high pair constructor used by the
    /// wide-int literal lowering pass.
    U128FromPair,
    /// `i128::from_u128` — bit-reinterpreting constructor; lowers
    /// `u128 as i128` casts.
    I128FromU128,
    /// `u128::from_i128` — bit-reinterpreting constructor; lowers
    /// `i128 as u128` casts.
    U128FromI128,
    /// `i128::low` — low 64 bits accessor; lowers truncating
    /// `i128 as <int>` casts.
    I128Low,
    /// `u128::low` — low 64 bits accessor; lowers truncating
    /// `u128 as <int>` casts.
    U128Low,
    /// `i128::as_f64` — correctly rounded conversion; lowers
    /// `i128 as f64` casts.
    I128AsF64,
    /// `i128::as_f32` — correctly rounded conversion; lowers
    /// `i128 as f32` casts.
    I128AsF32,
    /// `u128::as_f64` — correctly rounded conversion; lowers
    /// `u128 as f64` casts.
    U128AsF64,
    /// `u128::as_f32` — correctly rounded conversion; lowers
    /// `u128 as f32` casts.
    U128AsF32,

    // ── Serde protocol methods ────────────────────────────────────────
    // Methods on the `core:serde` (de)serializer traits that `serde_synth`
    // emits calls to. Registered per `(trait, method)` so a stdlib rename of
    // any one method flows through the synthesiser without a hardcoded literal.
    /// `Serializer::begin_seq`.
    SerializerBeginSeq,
    /// `Serializer::begin_struct`.
    SerializerBeginStruct,
    /// `Serializer::serialize_unit_variant`.
    SerializerSerializeUnitVariant,
    /// `Serializer::begin_variant`.
    SerializerBeginVariant,
    /// `SerializeSeq::element`.
    SerializeSeqElement,
    /// `SerializeSeq::end`.
    SerializeSeqEnd,
    /// `SerializeStruct::field`.
    SerializeStructField,
    /// `SerializeStruct::end`.
    SerializeStructEnd,
    /// `SerializeVariant::payload`.
    SerializeVariantPayload,
    /// `SerializeVariant::end`.
    SerializeVariantEnd,
    /// `Deserializer::begin_seq`.
    DeserializerBeginSeq,
    /// `Deserializer::begin_struct`.
    DeserializerBeginStruct,
    /// `Deserializer::begin_variant`.
    DeserializerBeginVariant,
    /// `DeserializeSeq::next_element`.
    DeserializeSeqNextElement,
    /// `DeserializeSeq::end`.
    DeserializeSeqEnd,
    /// `DeserializeStruct::next_field`.
    DeserializeStructNextField,
    /// `DeserializeStruct::value`.
    DeserializeStructValue,
    /// `DeserializeStruct::skip`.
    DeserializeStructSkip,
    /// `DeserializeStruct::end`.
    DeserializeStructEnd,
    /// `DeserializeVariant::variant_name`.
    DeserializeVariantVariantName,
    /// `DeserializeVariant::disc`.
    DeserializeVariantDisc,
    /// `DeserializeVariant::payload`.
    DeserializeVariantPayload,
    /// `DeserializeVariant::end`.
    DeserializeVariantEnd,

    // ── Named by synthesis ───────────────────────────────────────────
    // Reached by a call the compiler mints, which no source-level
    // analysis can see, so each is a root of the liveness graph.
    /// `Formatter::internal_write_literal` — the text an `Inspect` body minted
    /// after monomorphization writes.
    FormatterWriteLiteral,
    /// `Formatter::write_str` — the text a derived `Inspect` body writes.
    FormatterWriteStr,
    /// `Inspect::inspect_as_operand` — what a derived `Inspect` answers beside
    /// the method its trait requires.
    InspectAsOperand,
    /// `core:rt::panic`.
    Panic,
    /// `core:rt::unreachable`.
    Unreachable,
    /// `core:rt::assert_failed`.
    AssertFailed,
    /// `core:rt::assert_slot`.
    AssertSlot,
    /// `core:rt::inspect_slot`.
    InspectSlot,
    /// `core:rt::inspect_slot_value`.
    InspectSlotValue,
    /// `core:rt::debug_println`.
    DebugPrintln,
    /// `core:rt::debug_eprintln`.
    DebugEprintln,
    /// `core:worker::entry_index`, whose body `synthesis::worker_entries`
    /// writes.
    WorkerEntryIndex,
    /// `core:worker::respond`, whose body `synthesis::worker_entries` writes.
    WorkerRespond,
    /// `core:message::respond_typed`, which the written `respond` calls.
    MessageRespondTyped,
    /// `core:rt::i64_add128_soft`.
    I64Add128Soft,
    /// `core:rt::i64_sub128_soft`.
    I64Sub128Soft,
    /// `core:rt::i64_mul_wide_u_soft`.
    I64MulWideUSoft,
    /// `core:rt::i64_mul_wide_s_soft`.
    I64MulWideSSoft,
    /// `core:rt::coverage_probe`.
    CoverageProbe,
    /// `core:rt::coverage_report`.
    CoverageReport,
    /// `core:rt::handle_class`.
    HandleClass,
    /// `core:rt::handle_eq`.
    HandleEq,
    /// `core:rt::handle_identical`.
    HandleIdentical,
    /// `core:rt::extern_slot_put`.
    ExternSlotPut,
    /// `core:rt::extern_slot_get`.
    ExternSlotGet,
    /// `core:rt::extern_slot_take`.
    ExternSlotTake,
    /// `core:rt::extern_slot_free`.
    ExternSlotFree,
    /// `core:rt::inspect_handle`.
    InspectHandle,
    /// `core:rt::memory_to_gc_string`.
    MemoryToGcString,
    /// `core:rt::memory_to_byte_list`.
    MemoryToByteList,
    /// `core:rt::cm_lower_string`.
    CmLowerString,
    /// `core:rt::cm_lower_array_u8`.
    CmLowerArrayU8,
    /// `core:rt::cm_await_blocked`.
    CmAwaitBlocked,
    /// `core:prelude/async::CopyResult`, how a CM copy ended.
    CopyResult,
    /// `core:prelude/async::FutureWriteResult`, how a future write ended.
    FutureWriteResult,
    /// `core:prelude/async::FutureWrite`, what one `FutureWritable::write` did
    /// not deliver.
    FutureWrite,
    /// `core:prelude/async::StartedRead`, a `stream.read` not yet settled.
    StartedRead,
    /// `core:prelude/async::StartedWrite`, a `stream.write` not yet settled.
    StartedWrite,
    /// `core:rt::cm_future_write_result`.
    CmFutureWriteResult,
    /// `core:rt::cm_copy_count`.
    CmCopyCount,
    /// `core:rt::cm_buffer_bytes`.
    CmBufferBytes,
    /// `core:rt::cm_stream_read_u8`.
    CmStreamReadU8,
    /// `core:rt::cm_stream_lift_u8`.
    CmStreamLiftU8,
    /// `core:rt::cm_stream_write_u8`.
    CmStreamWriteU8,
    /// `core:rt::cm_stream_write_raw_all_u8`.
    CmStreamWriteRawAllU8,
    /// `core:rt::cm_error_context_new`.
    CmErrorContextNew,
    /// `core:rt::cm_error_context_debug_message`.
    CmErrorContextDebugMessage,
    /// `core:rt::cm_waitable_set_wait`.
    CmWaitableSetWait,
    /// `core:rt::cm_waitable_set_poll`.
    CmWaitableSetPoll,
    /// `core:rt::cm_waitable_join`.
    CmWaitableJoin,
    /// `core:rt::cm_waitable_leave`.
    CmWaitableLeave,
    /// `core:rt::cm_copy_buffer` — a copy's buffer, with the set it waits
    /// through where it blocked.
    CmCopyBuffer,
    /// `core:rt::cm_call_set` — the set a call in flight waits through.
    CmCallSet,
    /// `core:rt::f16_widen` — the exact `f32`; lowers `f16 as T`.
    F16Widen,
    /// `core:rt::bf16_widen` — the exact `f32`; lowers `bf16 as T`.
    Bf16Widen,
    /// `core:rt::f16_from_f64` — rounds once; lowers `as f16` from every
    /// other number.
    F16FromF64,
    /// `core:rt::bf16_from_f64` — rounds once; lowers `as bf16` from a float
    /// and from an integer `f64` holds exactly.
    Bf16FromF64,
    /// `core:rt::bf16_from_i64` — rounds once; lowers `i64 as bf16`.
    Bf16FromI64,
    /// `core:rt::bf16_from_u64` — rounds once; lowers `u64 as bf16`.
    Bf16FromU64,
    /// `core:rt::bf16_from_i128` — rounds once; lowers `i128 as bf16`.
    Bf16FromI128,
    /// `core:rt::bf16_from_u128` — rounds once; lowers `u128 as bf16`.
    Bf16FromU128,

    // ── Type families ─────────────────────────────────────────────────
    /// The tuple type family (`pub type [..T];`). The owning module is
    /// recorded so the compiler can synthesise tuple types under the
    /// correct module path.
    Tuple,
    /// `Array<T>` — the raw GC array, declared definition-less
    /// (`pub type Array<T>;`). The owning module and the user-facing
    /// name are recorded so the type resolver can bind the name to the
    /// `ResolvedType::BuiltinArray` builtin.
    Array,
    /// `Shared<T>` — the struct a copy of which is the same object.
    Shared,
    /// `Borrow<R>` — what a WIT `borrow<R>` is inside a record, an option or a
    /// list.
    Borrow,
}

impl CompilerItem {
    /// Every variant, in declaration order. Used by validation passes
    /// that need to check the full registry.
    pub const ALL: &'static [CompilerItem] = &[
        Self::List,
        Self::HashMap,
        Self::MapEntriesIter,
        Self::I128,
        Self::U128,
        Self::RangeExclusive,
        Self::RangeInclusive,
        Self::KilnRequest,
        Self::KilnNoOptions,
        Self::KilnInputFile,
        Self::KilnLogSink,
        Self::String,
        Self::NumberLiteral,
        Self::StrSlice,
        Self::Option,
        Self::WaitOn,
        Self::Result,
        Self::Ordering,
        Self::CopyResult,
        Self::FutureWriteResult,
        Self::FutureWrite,
        Self::StartedRead,
        Self::StartedWrite,
        Self::CaseStyle,
        Self::Default,
        Self::Drop,
        Self::FromLeBytes,
        Self::Reflect,
        Self::ReflectStruct,
        Self::ReflectVariant,
        Self::ReflectVariantCase,
        Self::ReflectStructField,
        Self::ReflectEnumCase,
        Self::ReflectFlagsBit,
        Self::ReflectTemplateHole,
        Self::Slice,
        Self::AsyncCall,
        Self::ResultBuffer,
        Self::ArgBuffer,
        Self::CopyBuffer,
        Self::ReadInto,
        Self::ListArg,
        Self::ListView,
        Self::LinearArray,
        Self::LinearArrayLen,
        Self::ListRepr,
        Self::ListUsed,
        Self::StringRepr,
        Self::StringUsed,
        Self::FormatterFill,
        Self::FormatterAlign,
        Self::FormatterSignPlus,
        Self::FormatterAlternate,
        Self::FormatterZeroPad,
        Self::FormatterWidth,
        Self::FormatterPrecision,
        Self::FormatterIndent,
        Self::FormatterBuf,
        Self::ListViewPtr,
        Self::ListViewLen,
        Self::Future,
        Self::FutureWritable,
        Self::Subtask,
        Self::WaitableSet,
        Self::ExternObject,
        Self::Stream,
        Self::StreamWritable,
        Self::ByteList,
        Self::ByteSlice,
        Self::ReflectEnum,
        Self::ReflectFlags,
        Self::ReflectNewtype,
        Self::ReflectTemplate,
        Self::Member,
        Self::Resource,
        Self::AffineResource,
        Self::ExternHandle,
        Self::AnyBits,
        Self::Waitable,
        Self::Copyable,
        Self::Index,
        Self::IndexMut,
        Self::IndexAssign,
        Self::IndexSwap,
        Self::Indexed,
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::Div,
        Self::Rem,
        Self::Neg,
        Self::BitAnd,
        Self::BitOr,
        Self::BitXor,
        Self::BitNot,
        Self::Shl,
        Self::Shr,
        Self::Eq,
        Self::Ord,
        Self::Hash,
        Self::From,
        Self::Serialize,
        Self::Deserialize,
        Self::Serializer,
        Self::Deserializer,
        Self::SerializeStruct,
        Self::SerializeSeq,
        Self::SerializeVariant,
        Self::DeserializeStruct,
        Self::DeserializeSeq,
        Self::DeserializeVariant,
        Self::FieldSchema,
        Self::Iterator,
        Self::IntoIterator,
        Self::ForOf,
        Self::LiteralSpread,
        Self::Display,
        Self::Inspect,
        Self::Binary,
        Self::Octal,
        Self::LowerHex,
        Self::UpperHex,
        Self::LowerExp,
        Self::UpperExp,
        Self::Formatter,
        Self::Alignment,
        Self::SerializeError,
        Self::SerializeErrorKind,
        Self::DeserializeError,
        Self::DeserializeErrorKind,
        Self::OptionSome,
        Self::OptionNone,
        Self::ResultOk,
        Self::ResultErr,
        Self::OrderingLess,
        Self::OrderingEqual,
        Self::OrderingGreater,
        Self::SerializeErrorKindCustom,
        Self::DeserializeErrorKindMissingField,
        Self::DeserializeErrorKindUnknownVariant,
        Self::DeserializeErrorKindInvalidValue,
        Self::AlignmentLeft,
        Self::AlignmentCenter,
        Self::AlignmentRight,
        Self::CaseStyleIdentity,
        Self::CaseStyleCamel,
        Self::CaseStyleSnake,
        Self::CaseStyleScreamingSnake,
        Self::CaseStylePascal,
        Self::CaseStyleKebab,
        Self::CaseStyleScreamingKebab,
        Self::ListPush,
        Self::ListSplitOff,
        Self::ListWithCapacity,
        Self::ListLen,
        Self::ListCapacity,
        Self::ListIndex,
        Self::ListIndexAssign,
        Self::ListFromLeBytes,
        Self::ListLoaded,
        Self::ReflectDeclName,
        Self::ReflectWireNamePolicy,
        Self::ReflectDoc,
        Self::HashMapIndexAssign,
        Self::MapEntriesIterNext,
        Self::HashMapLen,
        Self::HashMapEntries,
        Self::HashMapNew,
        Self::IteratorNext,
        Self::IndexedLen,
        Self::ReflectStructMembers,
        Self::ReflectStructFromFields,
        Self::ReflectStructDefaultSlot,
        Self::ReflectStructEmptySlots,
        Self::ReflectTemplateMembers,
        Self::ReflectTemplateTail,
        Self::ReflectTemplateRawTail,
        Self::ReflectTemplateHashes,
        Self::ReflectVariantDiscriminant,
        Self::ReflectVariantMembers,
        Self::ReflectVariantWireTag,
        Self::ReflectEnumDiscriminant,
        Self::ReflectEnumFromDiscriminant,
        Self::ReflectEnumMembers,
        Self::ReflectFlagsBits,
        Self::ReflectFlagsFromBits,
        Self::ReflectFlagsMembers,
        Self::StringFormat,
        Self::StringPushStr,
        Self::StringPushChar,
        Self::StringPushAscii,
        Self::StringLen,
        Self::StringCapacity,
        Self::StringView,
        Self::StringReserveUninit,
        Self::StringSetByteUnchecked,
        Self::StringWriteStrAt,
        Self::ByteSliceIndex,
        Self::ByteSliceLen,
        Self::I128FromI64,
        Self::I128FromU64,
        Self::I128FromF64,
        Self::I128FromPair,
        Self::U128FromU64,
        Self::U128FromI64,
        Self::U128FromF64,
        Self::U128FromPair,
        Self::I128FromU128,
        Self::U128FromI128,
        Self::I128Low,
        Self::U128Low,
        Self::I128AsF64,
        Self::I128AsF32,
        Self::U128AsF64,
        Self::U128AsF32,
        Self::SerializerBeginSeq,
        Self::SerializerBeginStruct,
        Self::SerializerSerializeUnitVariant,
        Self::SerializerBeginVariant,
        Self::SerializeSeqElement,
        Self::SerializeSeqEnd,
        Self::SerializeStructField,
        Self::SerializeStructEnd,
        Self::SerializeVariantPayload,
        Self::SerializeVariantEnd,
        Self::DeserializerBeginSeq,
        Self::DeserializerBeginStruct,
        Self::DeserializerBeginVariant,
        Self::DeserializeSeqNextElement,
        Self::DeserializeSeqEnd,
        Self::DeserializeStructNextField,
        Self::DeserializeStructValue,
        Self::DeserializeStructSkip,
        Self::DeserializeStructEnd,
        Self::DeserializeVariantVariantName,
        Self::DeserializeVariantDisc,
        Self::DeserializeVariantPayload,
        Self::DeserializeVariantEnd,
        Self::FormatterWriteLiteral,
        Self::FormatterWriteStr,
        Self::InspectAsOperand,
        Self::Panic,
        Self::Unreachable,
        Self::AssertFailed,
        Self::AssertSlot,
        Self::InspectSlot,
        Self::InspectSlotValue,
        Self::DebugPrintln,
        Self::DebugEprintln,
        Self::WorkerEntryIndex,
        Self::WorkerRespond,
        Self::MessageRespondTyped,
        Self::I64Add128Soft,
        Self::I64Sub128Soft,
        Self::I64MulWideUSoft,
        Self::I64MulWideSSoft,
        Self::CoverageProbe,
        Self::CoverageReport,
        Self::HandleClass,
        Self::HandleEq,
        Self::HandleIdentical,
        Self::ExternSlotPut,
        Self::ExternSlotGet,
        Self::ExternSlotTake,
        Self::ExternSlotFree,
        Self::InspectHandle,
        Self::MemoryToGcString,
        Self::MemoryToByteList,
        Self::CmLowerString,
        Self::CmLowerArrayU8,
        Self::CmAwaitBlocked,
        Self::CmFutureWriteResult,
        Self::CmCopyCount,
        Self::CmBufferBytes,
        Self::CmStreamReadU8,
        Self::CmStreamLiftU8,
        Self::CmStreamWriteU8,
        Self::CmStreamWriteRawAllU8,
        Self::CmErrorContextNew,
        Self::CmErrorContextDebugMessage,
        Self::CmWaitableSetWait,
        Self::CmWaitableSetPoll,
        Self::CmWaitableJoin,
        Self::CmWaitableLeave,
        Self::CmCopyBuffer,
        Self::CmCallSet,
        Self::F16Widen,
        Self::Bf16Widen,
        Self::F16FromF64,
        Self::Bf16FromF64,
        Self::Bf16FromI64,
        Self::Bf16FromU64,
        Self::Bf16FromI128,
        Self::Bf16FromU128,
        Self::Tuple,
        Self::Array,
        Self::Shared,
        Self::Borrow,
    ];

    /// Total number of variants. `ALL.len()` at compile time.
    pub const COUNT: usize = Self::ALL.len();

    /// The arithmetic, bitwise and shift operator traits, unary ones included:
    /// every operator but a comparison.
    pub const OPERATORS: [Self; 12] = [
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::Div,
        Self::Rem,
        Self::Neg,
        Self::BitAnd,
        Self::BitOr,
        Self::BitXor,
        Self::BitNot,
        Self::Shl,
        Self::Shr,
    ];

    /// The reflection traits: the root, which holds of every kind ungated by
    /// field visibility, and one per reflected kind. A blanket bounded on one
    /// of them derives over reflection rather than covering every type
    /// (WEP 2026-06-13).
    pub const REFLECT_KINDS: [Self; 7] = [
        Self::Reflect,
        Self::ReflectStruct,
        Self::ReflectVariant,
        Self::ReflectEnum,
        Self::ReflectFlags,
        Self::ReflectNewtype,
        Self::ReflectTemplate,
    ];

    /// Whether `wir_build` reads or builds this struct by its layout, past the
    /// NIR that names its fields: a `List` through its [`SeqField`]s, and a
    /// wide integer's constant halves for `builtin::v128_const`.
    #[must_use]
    pub const fn has_backend_layout(self) -> bool {
        matches!(self, Self::List | Self::I128 | Self::U128)
    }

    /// Snake-case name used as the argument of
    /// `#[compiler_item("...")]`.
    ///
    /// This is the canonical wire form; renaming this string is a
    /// breaking change because stdlib annotations and Rust-side
    /// references must agree.
    pub fn attr_name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::HashMap => "hash_map",
            Self::MapEntriesIter => "map_entries_iter",
            Self::I128 => "i128",
            Self::U128 => "u128",
            Self::RangeExclusive => "range_exclusive",
            Self::RangeInclusive => "range_inclusive",
            Self::KilnRequest => "kiln_request",
            Self::KilnNoOptions => "kiln_no_options",
            Self::KilnInputFile => "kiln_input_file",
            Self::KilnLogSink => "kiln_log_sink",
            Self::String => "string",
            Self::NumberLiteral => "number_literal",
            Self::StrSlice => "str_slice",
            Self::Option => "option",
            Self::WaitOn => "wait_on",
            Self::Result => "result",
            Self::Ordering => "ordering",
            Self::CopyResult => "copy_result",
            Self::FutureWriteResult => "future_write_result",
            Self::FutureWrite => "future_write",
            Self::StartedRead => "started_read",
            Self::StartedWrite => "started_write",
            Self::CaseStyle => "case_style",
            Self::Default => "default",
            Self::Drop => "drop",
            Self::FromLeBytes => "from_le_bytes",
            Self::Reflect => "reflect",
            Self::ReflectStruct => "reflect_struct",
            Self::ReflectVariant => "reflect_variant",
            Self::ReflectVariantCase => "variant_case",
            Self::ReflectStructField => "struct_field",
            Self::ReflectEnumCase => "enum_case",
            Self::ReflectFlagsBit => "flags_bit",
            Self::ReflectTemplateHole => "template_hole",
            Self::Slice => "slice",
            Self::AsyncCall => "async_call",
            Self::ResultBuffer => "result_buffer",
            Self::ArgBuffer => "arg_buffer",
            Self::CopyBuffer => "copy_buffer",
            Self::ReadInto => "read_into",
            Self::ListArg => "list_arg",
            Self::ListView => "list_view",
            Self::LinearArray => "linear_array",
            Self::LinearArrayLen => "linear_array_len",
            Self::ListRepr => "list_repr",
            Self::ListUsed => "list_used",
            Self::StringRepr => "string_repr",
            Self::StringUsed => "string_used",
            Self::FormatterFill => "formatter_fill",
            Self::FormatterAlign => "formatter_align",
            Self::FormatterSignPlus => "formatter_sign_plus",
            Self::FormatterAlternate => "formatter_alternate",
            Self::FormatterZeroPad => "formatter_zero_pad",
            Self::FormatterWidth => "formatter_width",
            Self::FormatterPrecision => "formatter_precision",
            Self::FormatterIndent => "formatter_indent",
            Self::FormatterBuf => "formatter_buf",
            Self::ListViewPtr => "list_view_ptr",
            Self::ListViewLen => "list_view_len",
            Self::Future => "future",
            Self::FutureWritable => "future_writable",
            Self::Subtask => "subtask",
            Self::WaitableSet => "waitable_set",
            Self::ExternObject => "extern_object",
            Self::Stream => "stream",
            Self::StreamWritable => "stream_writable",
            Self::ByteList => "byte_list",
            Self::ByteSlice => "byte_slice",
            Self::ReflectEnum => "reflect_enum",
            Self::ReflectFlags => "reflect_flags",
            Self::ReflectNewtype => "reflect_newtype",
            Self::ReflectTemplate => "reflect_template",
            Self::Member => "member",
            Self::Resource => "resource",
            Self::AffineResource => "affine_resource",
            Self::ExternHandle => "extern_handle",
            Self::AnyBits => "any_bits",
            Self::Waitable => "waitable",
            Self::Copyable => "copyable",
            Self::Index => "index",
            Self::IndexMut => "index_mut",
            Self::IndexAssign => "index_assign",
            Self::IndexSwap => "index_swap",
            Self::Indexed => "indexed",
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
            Self::Div => "div",
            Self::Rem => "rem",
            Self::Neg => "neg",
            Self::BitAnd => "bit_and",
            Self::BitOr => "bit_or",
            Self::BitXor => "bit_xor",
            Self::BitNot => "bit_not",
            Self::Shl => "shl",
            Self::Shr => "shr",
            Self::Eq => "eq",
            Self::Ord => "ord",
            Self::Hash => "hash",
            Self::From => "from",
            Self::Serialize => "serialize",
            Self::Deserialize => "deserialize",
            Self::Serializer => "serializer",
            Self::Deserializer => "deserializer",
            Self::SerializeStruct => "serialize_struct",
            Self::SerializeSeq => "serialize_seq",
            Self::SerializeVariant => "serialize_variant",
            Self::DeserializeStruct => "deserialize_struct",
            Self::DeserializeSeq => "deserialize_seq",
            Self::DeserializeVariant => "deserialize_variant",
            Self::FieldSchema => "field_schema",
            Self::Iterator => "iterator",
            Self::IntoIterator => "into_iterator",
            Self::ForOf => "for_of",
            Self::LiteralSpread => "literal_spread",
            Self::Display => "display",
            Self::Inspect => "inspect",
            Self::Binary => "binary",
            Self::Octal => "octal",
            Self::LowerHex => "lower_hex",
            Self::UpperHex => "upper_hex",
            Self::LowerExp => "lower_exp",
            Self::UpperExp => "upper_exp",
            Self::Formatter => "formatter",
            Self::Alignment => "alignment",
            Self::SerializeError => "serialize_error",
            Self::SerializeErrorKind => "serialize_error_kind",
            Self::DeserializeError => "deserialize_error",
            Self::DeserializeErrorKind => "deserialize_error_kind",
            Self::OptionSome => "option_some",
            Self::OptionNone => "option_none",
            Self::ResultOk => "result_ok",
            Self::ResultErr => "result_err",
            Self::OrderingLess => "ordering_less",
            Self::OrderingEqual => "ordering_equal",
            Self::OrderingGreater => "ordering_greater",
            Self::SerializeErrorKindCustom => "serialize_error_kind_custom",
            Self::DeserializeErrorKindMissingField => "deserialize_error_kind_missing_field",
            Self::DeserializeErrorKindUnknownVariant => "deserialize_error_kind_unknown_variant",
            Self::DeserializeErrorKindInvalidValue => "deserialize_error_kind_invalid_value",
            Self::AlignmentLeft => "alignment_left",
            Self::AlignmentCenter => "alignment_center",
            Self::AlignmentRight => "alignment_right",
            Self::CaseStyleIdentity => "case_style_identity",
            Self::CaseStyleCamel => "case_style_camel",
            Self::CaseStyleSnake => "case_style_snake",
            Self::CaseStyleScreamingSnake => "case_style_screaming_snake",
            Self::CaseStylePascal => "case_style_pascal",
            Self::CaseStyleKebab => "case_style_kebab",
            Self::CaseStyleScreamingKebab => "case_style_screaming_kebab",
            Self::ListPush => "list_push",
            Self::ListSplitOff => "list_split_off",
            Self::ListWithCapacity => "list_with_capacity",
            Self::ListLen => "list_len",
            Self::ListCapacity => "list_capacity",
            Self::ListIndex => "list_index",
            Self::ListIndexAssign => "list_index_assign",
            Self::ListFromLeBytes => "list_from_le_bytes",
            Self::ListLoaded => "list_loaded",
            Self::ReflectDeclName => "reflect_decl_name",
            Self::ReflectWireNamePolicy => "reflect_wire_name_policy",
            Self::ReflectDoc => "reflect_doc",
            Self::HashMapIndexAssign => "hash_map_index_assign",
            Self::MapEntriesIterNext => "map_entries_iter_next",
            Self::HashMapLen => "hash_map_len",
            Self::HashMapEntries => "hash_map_entries",
            Self::HashMapNew => "hash_map_new",
            Self::IteratorNext => "iterator_next",
            Self::IndexedLen => "indexed_len",
            Self::ReflectStructMembers => "reflect_struct_members",
            Self::ReflectStructFromFields => "reflect_struct_from_fields",
            Self::ReflectStructDefaultSlot => "reflect_struct_default_slot",
            Self::ReflectStructEmptySlots => "reflect_struct_empty_slots",
            Self::ReflectTemplateMembers => "reflect_template_members",
            Self::ReflectTemplateTail => "reflect_template_tail",
            Self::ReflectTemplateRawTail => "reflect_template_raw_tail",
            Self::ReflectTemplateHashes => "reflect_template_hashes",
            Self::FormatterWriteLiteral => "formatter_write_literal",
            Self::FormatterWriteStr => "formatter_write_str",
            Self::InspectAsOperand => "inspect_as_operand",
            Self::Panic => "panic",
            Self::Unreachable => "unreachable",
            Self::AssertFailed => "assert_failed",
            Self::AssertSlot => "assert_slot",
            Self::InspectSlot => "inspect_slot",
            Self::InspectSlotValue => "inspect_slot_value",
            Self::DebugPrintln => "debug_println",
            Self::DebugEprintln => "debug_eprintln",
            Self::WorkerEntryIndex => "worker_entry_index",
            Self::WorkerRespond => "worker_respond",
            Self::MessageRespondTyped => "message_respond_typed",
            Self::I64Add128Soft => "i64_add128_soft",
            Self::I64Sub128Soft => "i64_sub128_soft",
            Self::I64MulWideUSoft => "i64_mul_wide_u_soft",
            Self::I64MulWideSSoft => "i64_mul_wide_s_soft",
            Self::CoverageProbe => "coverage_probe",
            Self::CoverageReport => "coverage_report",
            Self::HandleClass => "handle_class",
            Self::HandleEq => "handle_eq",
            Self::HandleIdentical => "handle_identical",
            Self::ExternSlotPut => "extern_slot_put",
            Self::ExternSlotGet => "extern_slot_get",
            Self::ExternSlotTake => "extern_slot_take",
            Self::ExternSlotFree => "extern_slot_free",
            Self::InspectHandle => "inspect_handle",
            Self::MemoryToGcString => "memory_to_gc_string",
            Self::MemoryToByteList => "memory_to_byte_list",
            Self::CmLowerString => "cm_lower_string",
            Self::CmLowerArrayU8 => "cm_lower_array_u8",
            Self::CmAwaitBlocked => "cm_await_blocked",
            Self::CmFutureWriteResult => "cm_future_write_result",
            Self::CmCopyCount => "cm_copy_count",
            Self::CmBufferBytes => "cm_buffer_bytes",
            Self::CmStreamReadU8 => "cm_stream_read_u8",
            Self::CmStreamLiftU8 => "cm_stream_lift_u8",
            Self::CmStreamWriteU8 => "cm_stream_write_u8",
            Self::CmStreamWriteRawAllU8 => "cm_stream_write_raw_all_u8",
            Self::CmErrorContextNew => "cm_error_context_new",
            Self::CmErrorContextDebugMessage => "cm_error_context_debug_message",
            Self::CmWaitableSetWait => "cm_waitable_set_wait",
            Self::CmWaitableSetPoll => "cm_waitable_set_poll",
            Self::CmWaitableJoin => "cm_waitable_join",
            Self::CmWaitableLeave => "cm_waitable_leave",
            Self::CmCopyBuffer => "cm_copy_buffer",
            Self::CmCallSet => "cm_call_set",
            Self::F16Widen => "f16_widen",
            Self::Bf16Widen => "bf16_widen",
            Self::F16FromF64 => "f16_from_f64",
            Self::Bf16FromF64 => "bf16_from_f64",
            Self::Bf16FromI64 => "bf16_from_i64",
            Self::Bf16FromU64 => "bf16_from_u64",
            Self::Bf16FromI128 => "bf16_from_i128",
            Self::Bf16FromU128 => "bf16_from_u128",
            Self::ReflectVariantDiscriminant => "reflect_variant_discriminant",
            Self::ReflectVariantMembers => "reflect_variant_members",
            Self::ReflectVariantWireTag => "reflect_variant_wire_tag",
            Self::ReflectEnumDiscriminant => "reflect_enum_discriminant",
            Self::ReflectEnumFromDiscriminant => "reflect_enum_from_discriminant",
            Self::ReflectEnumMembers => "reflect_enum_members",
            Self::ReflectFlagsBits => "reflect_flags_bits",
            Self::ReflectFlagsFromBits => "reflect_flags_from_bits",
            Self::ReflectFlagsMembers => "reflect_flags_members",
            Self::StringFormat => "string_format",
            Self::StringPushStr => "string_push_str",
            Self::StringPushChar => "string_push_char",
            Self::StringPushAscii => "string_push_ascii",
            Self::StringLen => "string_len",
            Self::StringCapacity => "string_capacity",
            Self::StringView => "string_view",
            Self::StringReserveUninit => "string_reserve_uninit",
            Self::StringSetByteUnchecked => "string_set_byte_unchecked",
            Self::StringWriteStrAt => "string_write_str_at",
            Self::ByteSliceIndex => "byte_slice_index",
            Self::ByteSliceLen => "byte_slice_len",
            Self::I128FromI64 => "i128_from_i64",
            Self::I128FromU64 => "i128_from_u64",
            Self::I128FromF64 => "i128_from_f64",
            Self::I128FromPair => "i128_from_pair",
            Self::U128FromU64 => "u128_from_u64",
            Self::U128FromI64 => "u128_from_i64",
            Self::U128FromF64 => "u128_from_f64",
            Self::U128FromPair => "u128_from_pair",
            Self::I128FromU128 => "i128_from_u128",
            Self::U128FromI128 => "u128_from_i128",
            Self::I128Low => "i128_low",
            Self::U128Low => "u128_low",
            Self::I128AsF64 => "i128_as_f64",
            Self::I128AsF32 => "i128_as_f32",
            Self::U128AsF64 => "u128_as_f64",
            Self::U128AsF32 => "u128_as_f32",
            Self::SerializerBeginSeq => "serializer_begin_seq",
            Self::SerializerBeginStruct => "serializer_begin_struct",
            Self::SerializerSerializeUnitVariant => "serializer_serialize_unit_variant",
            Self::SerializerBeginVariant => "serializer_begin_variant",
            Self::SerializeSeqElement => "serialize_seq_element",
            Self::SerializeSeqEnd => "serialize_seq_end",
            Self::SerializeStructField => "serialize_struct_field",
            Self::SerializeStructEnd => "serialize_struct_end",
            Self::SerializeVariantPayload => "serialize_variant_payload",
            Self::SerializeVariantEnd => "serialize_variant_end",
            Self::DeserializerBeginSeq => "deserializer_begin_seq",
            Self::DeserializerBeginStruct => "deserializer_begin_struct",
            Self::DeserializerBeginVariant => "deserializer_begin_variant",
            Self::DeserializeSeqNextElement => "deserialize_seq_next_element",
            Self::DeserializeSeqEnd => "deserialize_seq_end",
            Self::DeserializeStructNextField => "deserialize_struct_next_field",
            Self::DeserializeStructValue => "deserialize_struct_value",
            Self::DeserializeStructSkip => "deserialize_struct_skip",
            Self::DeserializeStructEnd => "deserialize_struct_end",
            Self::DeserializeVariantVariantName => "deserialize_variant_variant_name",
            Self::DeserializeVariantDisc => "deserialize_variant_disc",
            Self::DeserializeVariantPayload => "deserialize_variant_payload",
            Self::DeserializeVariantEnd => "deserialize_variant_end",
            Self::Tuple => "tuple",
            Self::Array => "array",
            Self::Shared => "shared",
            Self::Borrow => "borrow",
        }
    }

    /// The fields of the struct `self` the compiler reads by index, each with
    /// the index it reads.
    #[must_use]
    pub const fn layout(self) -> &'static [(Self, u32)] {
        const LIST: &[(CompilerItem, u32)] = &[
            (CompilerItem::ListRepr, SeqField::Backing.index()),
            (CompilerItem::ListUsed, SeqField::Len.index()),
        ];
        const STRING: &[(CompilerItem, u32)] = &[
            (CompilerItem::StringRepr, SeqField::Backing.index()),
            (CompilerItem::StringUsed, SeqField::Len.index()),
        ];
        const FORMATTER: &[(CompilerItem, u32)] = &[
            (CompilerItem::FormatterFill, FormatterField::Fill.index()),
            (CompilerItem::FormatterAlign, FormatterField::Align.index()),
            (
                CompilerItem::FormatterSignPlus,
                FormatterField::SignPlus.index(),
            ),
            (
                CompilerItem::FormatterAlternate,
                FormatterField::Alternate.index(),
            ),
            (
                CompilerItem::FormatterZeroPad,
                FormatterField::ZeroPad.index(),
            ),
            (CompilerItem::FormatterWidth, FormatterField::Width.index()),
            (
                CompilerItem::FormatterPrecision,
                FormatterField::Precision.index(),
            ),
            (
                CompilerItem::FormatterIndent,
                FormatterField::Indent.index(),
            ),
            (CompilerItem::FormatterBuf, FormatterField::Buf.index()),
        ];
        const LIST_VIEW: &[(CompilerItem, u32)] = &[
            (CompilerItem::ListViewPtr, ListViewField::Ptr.index()),
            (CompilerItem::ListViewLen, ListViewField::Len.index()),
        ];
        match self {
            Self::List => LIST,
            Self::String => STRING,
            Self::Formatter => FORMATTER,
            Self::ListView => LIST_VIEW,
            _ => &[],
        }
    }

    /// Whether the compiler writes literals of the struct `self`, which then
    /// has no field but those of its [`Self::layout`].
    #[must_use]
    pub const fn is_built_by_field(self) -> bool {
        matches!(self, Self::List | Self::String | Self::Formatter)
    }

    /// Resolve a `#[compiler_item("...")]` attribute argument back to
    /// the typed variant. Returns `None` for unknown names; the
    /// caller emits a diagnostic.
    pub fn from_attr_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|i| i.attr_name() == name)
    }

    /// Whether the registry must hold this item for the target world to
    /// compile, given whether that world is a Kiln generator world. A
    /// `core::prelude` item always is; one from a world the user did not opt
    /// into is required only once that module is loaded, which keeps the
    /// validator from failing a CLI build that pulls in neither kiln nor serde.
    /// The scan runs after `annotate_modules`, ahead of any synthesis call.
    pub fn is_required(self, generator_world: bool) -> bool {
        match self {
            // Always loaded — `core:prelude` is auto-imported, and `core:rt`
            // carries the CM ABI helpers the binding synthesis calls.
            | Self::Panic
            | Self::Unreachable
            | Self::AssertFailed
            | Self::AssertSlot
            | Self::InspectSlot
            | Self::InspectSlotValue
            | Self::DebugPrintln
            | Self::DebugEprintln
            | Self::I64Add128Soft
            | Self::I64Sub128Soft
            | Self::I64MulWideUSoft
            | Self::I64MulWideSSoft
            | Self::CoverageProbe
            | Self::CoverageReport
            | Self::HandleClass
            | Self::HandleEq
            | Self::HandleIdentical
            | Self::ExternSlotPut
            | Self::ExternSlotGet
            | Self::ExternSlotTake
            | Self::ExternSlotFree
            | Self::InspectHandle
            | Self::MemoryToGcString
            | Self::MemoryToByteList
            | Self::CmLowerString
            | Self::CmLowerArrayU8
            | Self::CmAwaitBlocked
            | Self::CmFutureWriteResult
            | Self::CmCopyCount
            | Self::CmBufferBytes
            | Self::CmStreamReadU8
            | Self::CmStreamLiftU8
            | Self::CmStreamWriteU8
            | Self::CmStreamWriteRawAllU8
            | Self::CmErrorContextNew
            | Self::CmErrorContextDebugMessage
            | Self::CmWaitableSetWait
            | Self::CmWaitableSetPoll
            | Self::CmWaitableJoin
            | Self::CmWaitableLeave
            | Self::CmCopyBuffer
            | Self::CmCallSet
            | Self::F16Widen
            | Self::Bf16Widen
            | Self::F16FromF64
            | Self::Bf16FromF64
            | Self::Bf16FromI64
            | Self::Bf16FromU64
            | Self::Bf16FromI128
            | Self::Bf16FromU128
            | Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Div
            | Self::Rem
            | Self::Neg
            | Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::BitNot
            | Self::Shl
            | Self::Shr
            | Self::List
            | Self::I128
            | Self::U128
            | Self::RangeExclusive
            | Self::RangeInclusive
            | Self::String
            | Self::NumberLiteral
            | Self::StrSlice
            | Self::Option
            | Self::WaitOn
            | Self::Result
            | Self::Ordering
            | Self::CopyResult
            | Self::FutureWriteResult
            | Self::FutureWrite
            | Self::StartedRead
            | Self::StartedWrite
            | Self::CaseStyle
            | Self::CaseStyleIdentity
            | Self::CaseStyleCamel
            | Self::CaseStyleSnake
            | Self::CaseStyleScreamingSnake
            | Self::CaseStylePascal
            | Self::CaseStyleKebab
            | Self::CaseStyleScreamingKebab
            | Self::Default
            | Self::Drop
            | Self::FromLeBytes
            | Self::Reflect
            | Self::ReflectStruct
            | Self::ReflectVariant
            | Self::ReflectVariantCase
            | Self::ReflectStructField
            | Self::ReflectEnumCase
            | Self::ReflectFlagsBit
            | Self::ReflectTemplateHole
            | Self::Slice
            | Self::AsyncCall
            | Self::ResultBuffer
            | Self::ArgBuffer
            | Self::CopyBuffer
            | Self::ReadInto
            | Self::Future
            | Self::FutureWritable
            | Self::Subtask
            | Self::WaitableSet
            | Self::ExternObject
            | Self::Stream
            | Self::StreamWritable
            | Self::ByteList
            | Self::ByteSlice
            | Self::ReflectEnum
            | Self::ReflectFlags
            | Self::ReflectNewtype
            | Self::ReflectTemplate
            | Self::Member
            | Self::Resource
            | Self::AffineResource
            | Self::ExternHandle
            | Self::AnyBits
            | Self::Waitable
            | Self::Copyable
            | Self::Index
            | Self::IndexMut
            | Self::IndexAssign
            | Self::IndexSwap
            | Self::Indexed
            | Self::LiteralSpread
            | Self::Eq
            | Self::Ord
            | Self::Hash
            | Self::From
            | Self::ListPush
            | Self::ListSplitOff
            | Self::ListWithCapacity
            | Self::ListLen
            | Self::ListCapacity
            | Self::ListIndex
            | Self::ListIndexAssign
            | Self::ListFromLeBytes
            | Self::ListLoaded
            | Self::ReflectDeclName
            | Self::ReflectWireNamePolicy
            | Self::ReflectDoc
            | Self::IteratorNext
            | Self::IndexedLen
            | Self::ReflectStructMembers
            | Self::ReflectStructFromFields
            | Self::ReflectStructDefaultSlot
            | Self::ReflectStructEmptySlots
            | Self::ReflectTemplateMembers
            | Self::ReflectTemplateTail
            | Self::ReflectTemplateRawTail
            | Self::ReflectTemplateHashes
            | Self::FormatterWriteLiteral
            | Self::FormatterWriteStr
            | Self::InspectAsOperand
            | Self::ReflectVariantDiscriminant
            | Self::ReflectVariantMembers
            | Self::ReflectVariantWireTag
            | Self::ReflectEnumDiscriminant
            | Self::ReflectEnumFromDiscriminant
            | Self::ReflectEnumMembers
            | Self::ReflectFlagsBits
            | Self::ReflectFlagsFromBits
            | Self::ReflectFlagsMembers
            | Self::StringFormat
            | Self::StringPushStr
            | Self::StringPushChar
            | Self::StringPushAscii
            | Self::StringLen
            | Self::StringCapacity
            | Self::StringView
            | Self::StringReserveUninit
            | Self::StringSetByteUnchecked
            | Self::StringWriteStrAt
            | Self::ByteSliceIndex
            | Self::ByteSliceLen
            | Self::I128FromI64
            | Self::I128FromU64
            | Self::I128FromF64
            | Self::I128FromPair
            | Self::U128FromU64
            | Self::U128FromI64
            | Self::U128FromF64
            | Self::U128FromPair
            | Self::I128FromU128
            | Self::U128FromI128
            | Self::I128Low
            | Self::U128Low
            | Self::I128AsF64
            | Self::I128AsF32
            | Self::U128AsF64
            | Self::U128AsF32
            | Self::Tuple
            | Self::Array
            | Self::Shared
            | Self::Borrow
            // Variant cases of always-loaded variants/enums travel with
            // their parents — Option, Result, and Ordering are all in
            // the auto-loaded prelude, so their cases are always
            // required too.
            | Self::OptionSome
            | Self::OptionNone
            | Self::ResultOk
            | Self::ResultErr
            | Self::OrderingLess
            | Self::OrderingEqual
            | Self::OrderingGreater
            // The format module is part of `core:prelude` so its
            // structs / enums / traits / cases are always required.
            | Self::Formatter
            | Self::ListRepr
            | Self::ListUsed
            | Self::StringRepr
            | Self::StringUsed
            | Self::FormatterFill
            | Self::FormatterAlign
            | Self::FormatterSignPlus
            | Self::FormatterAlternate
            | Self::FormatterZeroPad
            | Self::FormatterWidth
            | Self::FormatterPrecision
            | Self::FormatterIndent
            | Self::FormatterBuf
            | Self::Alignment
            | Self::AlignmentLeft
            | Self::AlignmentCenter
            | Self::AlignmentRight
            | Self::Display
            | Self::Inspect
            | Self::Binary
            | Self::Octal
            | Self::LowerHex
            | Self::UpperHex
            | Self::LowerExp
            | Self::UpperExp
            | Self::Iterator
            | Self::IntoIterator
            | Self::ForOf => true,
            // Kiln generator world only.
            Self::KilnRequest
            | Self::KilnNoOptions
            | Self::KilnInputFile
            | Self::KilnLogSink => generator_world,
            // Loaded only when a module imports `core:linear`, which every one
            // declaring a `&ListView<T>` parameter does.
            Self::ListArg
            | Self::ListView
            | Self::ListViewPtr
            | Self::ListViewLen
            | Self::LinearArray
            | Self::LinearArrayLen => false,
            // Loaded only when a module imports `core:worker`.
            Self::WorkerEntryIndex
            | Self::WorkerRespond
            | Self::MessageRespondTyped => false,
            // Loaded only when the user imports `core:collections`.
            Self::HashMap
            | Self::MapEntriesIter
            | Self::HashMapIndexAssign
            | Self::MapEntriesIterNext
            | Self::HashMapLen
            | Self::HashMapEntries
            | Self::HashMapNew => false,
            // Loaded only when the user imports `core:serde` (which
            // happens implicitly for kiln-options decoding). The
            // validator skips the check; downstream synthesis ICEs
            // with a clear message if the items are reached for
            // without being registered.
            Self::Serialize
            | Self::Deserialize
            | Self::Serializer
            | Self::Deserializer
            | Self::SerializeStruct
            | Self::SerializeSeq
            | Self::SerializeVariant
            | Self::DeserializeStruct
            | Self::DeserializeSeq
            | Self::DeserializeVariant
            | Self::FieldSchema
            | Self::SerializeError
            | Self::SerializeErrorKind
            | Self::DeserializeError
            | Self::DeserializeErrorKind
            | Self::SerializeErrorKindCustom
            | Self::DeserializeErrorKindMissingField
            | Self::DeserializeErrorKindUnknownVariant
            | Self::DeserializeErrorKindInvalidValue
            | Self::SerializerBeginSeq
            | Self::SerializerBeginStruct
            | Self::SerializerSerializeUnitVariant
            | Self::SerializerBeginVariant
            | Self::SerializeSeqElement
            | Self::SerializeSeqEnd
            | Self::SerializeStructField
            | Self::SerializeStructEnd
            | Self::SerializeVariantPayload
            | Self::SerializeVariantEnd
            | Self::DeserializerBeginSeq
            | Self::DeserializerBeginStruct
            | Self::DeserializerBeginVariant
            | Self::DeserializeSeqNextElement
            | Self::DeserializeSeqEnd
            | Self::DeserializeStructNextField
            | Self::DeserializeStructValue
            | Self::DeserializeStructSkip
            | Self::DeserializeStructEnd
            | Self::DeserializeVariantVariantName
            | Self::DeserializeVariantDisc
            | Self::DeserializeVariantPayload
            | Self::DeserializeVariantEnd => false,
        }
    }

    /// Whether a synthesis pass mints the calls to this trait's impls, after
    /// `liveness` has run, leaving no edge for its graph to follow. Such a
    /// block's methods are roots.
    ///
    /// The serde and reflect faces behind a derive are *not* here: a source
    /// body calls them through a generic bound, and `liveness` carries that
    /// edge to every impl. Listing one would keep its impls alive for nothing.
    pub fn dispatched_by_synthesis(self) -> bool {
        matches!(
            self,
            // Called by what a derived `Inspect`, an assertion's message and a
            // closure's `Inspect` render.
            Self::Inspect
                // Implemented by `VariantCase`, `EnumCase`, `FlagsBit` and
                // `StructField` for the calls `synthesis::reflect_bridge`
                // mints. The sealed `Reflect*` faces need no entry: that pass
                // writes them at TIR level, where no AST block exists.
                | Self::Member
                // Called by every drop `synthesis::affine_drop` writes.
                | Self::Drop
                // Called at every argument converted to a `&ListView<T>`.
                | Self::ListArg
        )
    }

    /// The primitive whose casts this function lowers, which only a program
    /// holding a value of that type calls. `None` for any other item.
    pub fn casts_primitive(self) -> Option<PrimitiveType> {
        let to_bf16 = matches!(
            self,
            Self::Bf16FromF64
                | Self::Bf16FromI64
                | Self::Bf16FromU64
                | Self::Bf16FromI128
                | Self::Bf16FromU128
        );
        if to_bf16 || self == Self::Bf16Widen {
            Some(PrimitiveType::Bf16)
        } else if matches!(self, Self::F16Widen | Self::F16FromF64) {
            Some(PrimitiveType::F16)
        } else {
            None
        }
    }

    /// Whether what this item's function performs goes to the host past every
    /// installed handler. Only what its own body writes does: a function it
    /// calls may serve a caller whose handlers must answer.
    pub fn bypasses_handlers(self) -> bool {
        matches!(self, Self::DebugPrintln | Self::DebugEprintln)
    }

    /// Whether a phase from `lower` on calls this item's function with no TIR
    /// body naming it, so `prelower_reach` must keep the function. Every other
    /// one is called from code the elaborator or synthesis wrote, which its walk
    /// follows. `lower`'s `Interner::resolve` catches an omission.
    pub fn minted_after_tir(self) -> bool {
        matches!(
            self,
            // `lower`
            Self::AssertFailed
                | Self::FormatterWriteLiteral
                | Self::HandleIdentical
                | Self::I128FromF64
                | Self::I128FromI64
                | Self::I128FromPair
                | Self::I128FromU64
                | Self::I64Add128Soft
                | Self::I64MulWideSSoft
                | Self::I64MulWideUSoft
                | Self::I64Sub128Soft
                | Self::ListIndexAssign
                | Self::U128FromF64
                | Self::U128FromI64
                | Self::U128FromPair
                | Self::U128FromU64
                // `optimize` recognises these calls, rewriting them to the
                // functions `#[optimizer_callee(from = ...)]` names them in.
                | Self::StringPushChar
                | Self::StringPushStr
        )
    }

    /// The kind of declaration this item must be attached to. Used by
    /// the elaborator to reject misuse like
    /// `#[compiler_item("option")]` on a trait.
    pub fn expected_kind(self) -> CompilerItemKind {
        match self {
            Self::FormatterWriteLiteral | Self::FormatterWriteStr | Self::InspectAsOperand => {
                CompilerItemKind::Method
            }
            Self::Panic
            | Self::Unreachable
            | Self::AssertFailed
            | Self::AssertSlot
            | Self::InspectSlot
            | Self::InspectSlotValue
            | Self::DebugPrintln
            | Self::DebugEprintln
            | Self::WorkerEntryIndex
            | Self::WorkerRespond
            | Self::MessageRespondTyped
            | Self::I64Add128Soft
            | Self::I64Sub128Soft
            | Self::I64MulWideUSoft
            | Self::I64MulWideSSoft
            | Self::CoverageProbe
            | Self::CoverageReport
            | Self::HandleClass
            | Self::HandleEq
            | Self::HandleIdentical
            | Self::ExternSlotPut
            | Self::ExternSlotGet
            | Self::ExternSlotTake
            | Self::ExternSlotFree
            | Self::InspectHandle
            | Self::MemoryToGcString
            | Self::MemoryToByteList
            | Self::CmLowerString
            | Self::CmLowerArrayU8
            | Self::CmAwaitBlocked
            | Self::CmFutureWriteResult
            | Self::CmCopyCount
            | Self::CmBufferBytes
            | Self::CmStreamReadU8
            | Self::CmStreamLiftU8
            | Self::CmStreamWriteU8
            | Self::CmStreamWriteRawAllU8
            | Self::CmErrorContextNew
            | Self::CmErrorContextDebugMessage
            | Self::CmWaitableSetWait
            | Self::CmWaitableSetPoll
            | Self::CmWaitableJoin
            | Self::CmWaitableLeave
            | Self::CmCopyBuffer
            | Self::CmCallSet
            | Self::F16Widen
            | Self::Bf16Widen
            | Self::F16FromF64
            | Self::Bf16FromF64
            | Self::Bf16FromI64
            | Self::Bf16FromU64
            | Self::Bf16FromI128
            | Self::Bf16FromU128 => CompilerItemKind::Function,
            Self::List
            | Self::HashMap
            | Self::MapEntriesIter
            | Self::I128
            | Self::U128
            | Self::RangeExclusive
            | Self::RangeInclusive
            | Self::KilnRequest
            | Self::KilnNoOptions
            | Self::KilnInputFile
            | Self::KilnLogSink
            | Self::String
            | Self::NumberLiteral
            | Self::StrSlice
            | Self::ReflectVariantCase
            | Self::ReflectStructField
            | Self::ReflectEnumCase
            | Self::ReflectFlagsBit
            | Self::ReflectTemplateHole
            | Self::Slice
            | Self::AsyncCall
            | Self::ResultBuffer
            | Self::ArgBuffer
            | Self::CopyBuffer
            | Self::ReadInto
            | Self::ListView
            | Self::LinearArray
            | Self::Shared
            | Self::Borrow => CompilerItemKind::Struct,
            Self::Future
            | Self::FutureWritable
            | Self::Stream
            | Self::StreamWritable
            | Self::Subtask
            | Self::WaitableSet
            | Self::ExternObject => CompilerItemKind::Resource,
            Self::ByteList | Self::ByteSlice => CompilerItemKind::Newtype,
            Self::Option | Self::Result | Self::WaitOn => CompilerItemKind::Variant,
            Self::Ordering
            | Self::Alignment
            | Self::CaseStyle
            | Self::CopyResult
            | Self::FutureWriteResult => CompilerItemKind::Enum,
            Self::FutureWrite | Self::StartedRead | Self::StartedWrite => CompilerItemKind::Struct,
            Self::SerializeError | Self::DeserializeError => CompilerItemKind::Struct,
            Self::SerializeErrorKind | Self::DeserializeErrorKind => CompilerItemKind::Enum,
            Self::Formatter => CompilerItemKind::Struct,
            Self::Default
            | Self::Drop
            | Self::FromLeBytes
            | Self::Reflect
            | Self::ReflectStruct
            | Self::ReflectVariant
            | Self::ReflectEnum
            | Self::ReflectFlags
            | Self::ReflectNewtype
            | Self::ReflectTemplate
            | Self::Member
            | Self::Resource
            | Self::AffineResource
            | Self::ExternHandle
            | Self::AnyBits
            | Self::Waitable
            | Self::Copyable
            | Self::Index
            | Self::IndexMut
            | Self::IndexAssign
            | Self::IndexSwap
            | Self::Indexed
            | Self::LiteralSpread
            | Self::Eq
            | Self::Ord
            | Self::Hash
            | Self::From
            | Self::Serialize
            | Self::Deserialize
            | Self::Serializer
            | Self::Deserializer
            | Self::SerializeStruct
            | Self::SerializeSeq
            | Self::SerializeVariant
            | Self::DeserializeStruct
            | Self::DeserializeSeq
            | Self::DeserializeVariant
            | Self::FieldSchema
            | Self::Iterator
            | Self::IntoIterator
            | Self::ForOf
            | Self::Display
            | Self::Inspect
            | Self::Binary
            | Self::Octal
            | Self::LowerHex
            | Self::UpperHex
            | Self::LowerExp
            | Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Div
            | Self::Rem
            | Self::Neg
            | Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::BitNot
            | Self::Shl
            | Self::Shr
            | Self::ListArg
            | Self::UpperExp => CompilerItemKind::Trait,
            Self::ListPush
            | Self::ListSplitOff
            | Self::ListWithCapacity
            | Self::ListLen
            | Self::ListCapacity
            | Self::ListIndex
            | Self::ListIndexAssign
            | Self::ListFromLeBytes
            | Self::ListLoaded
            | Self::ReflectDeclName
            | Self::ReflectWireNamePolicy
            | Self::ReflectDoc
            | Self::HashMapIndexAssign
            | Self::MapEntriesIterNext
            | Self::HashMapLen
            | Self::HashMapEntries
            | Self::HashMapNew
            | Self::IteratorNext
            | Self::IndexedLen
            | Self::ReflectStructMembers
            | Self::ReflectStructFromFields
            | Self::ReflectStructDefaultSlot
            | Self::ReflectStructEmptySlots
            | Self::ReflectTemplateMembers
            | Self::ReflectTemplateTail
            | Self::ReflectTemplateRawTail
            | Self::ReflectTemplateHashes
            | Self::ReflectVariantDiscriminant
            | Self::ReflectVariantMembers
            | Self::ReflectVariantWireTag
            | Self::ReflectEnumDiscriminant
            | Self::ReflectEnumFromDiscriminant
            | Self::ReflectEnumMembers
            | Self::ReflectFlagsBits
            | Self::ReflectFlagsFromBits
            | Self::ReflectFlagsMembers
            | Self::StringFormat
            | Self::StringPushStr
            | Self::StringPushChar
            | Self::StringPushAscii
            | Self::StringLen
            | Self::StringCapacity
            | Self::StringView
            | Self::StringReserveUninit
            | Self::StringSetByteUnchecked
            | Self::StringWriteStrAt
            | Self::ByteSliceIndex
            | Self::ByteSliceLen
            | Self::I128FromI64
            | Self::I128FromU64
            | Self::I128FromF64
            | Self::I128FromPair
            | Self::U128FromU64
            | Self::U128FromI64
            | Self::U128FromF64
            | Self::U128FromPair
            | Self::I128FromU128
            | Self::U128FromI128
            | Self::I128Low
            | Self::U128Low
            | Self::I128AsF64
            | Self::I128AsF32
            | Self::U128AsF64
            | Self::U128AsF32
            | Self::SerializerBeginSeq
            | Self::SerializerBeginStruct
            | Self::SerializerSerializeUnitVariant
            | Self::SerializerBeginVariant
            | Self::SerializeSeqElement
            | Self::SerializeSeqEnd
            | Self::SerializeStructField
            | Self::SerializeStructEnd
            | Self::SerializeVariantPayload
            | Self::SerializeVariantEnd
            | Self::DeserializerBeginSeq
            | Self::DeserializerBeginStruct
            | Self::DeserializerBeginVariant
            | Self::DeserializeSeqNextElement
            | Self::DeserializeSeqEnd
            | Self::DeserializeStructNextField
            | Self::DeserializeStructValue
            | Self::DeserializeStructSkip
            | Self::DeserializeStructEnd
            | Self::DeserializeVariantVariantName
            | Self::DeserializeVariantDisc
            | Self::DeserializeVariantPayload
            | Self::DeserializeVariantEnd => CompilerItemKind::Method,
            Self::LinearArrayLen
            | Self::ListRepr
            | Self::ListUsed
            | Self::StringRepr
            | Self::StringUsed
            | Self::FormatterFill
            | Self::FormatterAlign
            | Self::FormatterSignPlus
            | Self::FormatterAlternate
            | Self::FormatterZeroPad
            | Self::FormatterWidth
            | Self::FormatterPrecision
            | Self::FormatterIndent
            | Self::FormatterBuf
            | Self::ListViewPtr
            | Self::ListViewLen => CompilerItemKind::Field,
            Self::Tuple => CompilerItemKind::TupleFamily,
            Self::Array => CompilerItemKind::BuiltinType,
            Self::OptionSome | Self::OptionNone | Self::ResultOk | Self::ResultErr => {
                CompilerItemKind::VariantCase
            }
            Self::OrderingLess
            | Self::OrderingEqual
            | Self::OrderingGreater
            | Self::AlignmentLeft
            | Self::AlignmentCenter
            | Self::AlignmentRight
            | Self::CaseStyleIdentity
            | Self::CaseStyleCamel
            | Self::CaseStyleSnake
            | Self::CaseStyleScreamingSnake
            | Self::CaseStylePascal
            | Self::CaseStyleKebab
            | Self::CaseStyleScreamingKebab
            | Self::SerializeErrorKindCustom
            | Self::DeserializeErrorKindMissingField
            | Self::DeserializeErrorKindUnknownVariant
            | Self::DeserializeErrorKindInvalidValue => CompilerItemKind::EnumCase,
        }
    }
}

impl fmt::Display for CompilerItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.attr_name())
    }
}

/// The category of declaration a [`CompilerItem`] is attached to.
///
/// Kept separate from [`CompilerItem`] so the elaborator can validate
/// the attribute placement (e.g. `Option` must be on a `variant`,
/// `Default` must be on a `trait`) and so the registry can offer
/// kind-specific accessors.
#[derive(Copy, Clone, Debug, Eq, Hash, PartialEq)]
pub enum CompilerItemKind {
    /// A `struct` declaration (`Range*`, `KilnRequest`).
    Struct,
    /// A `variant` declaration (`Option`, `Result`).
    Variant,
    /// An `enum` declaration (`Ordering`).
    Enum,
    /// A `resource` declaration (`Future`, `Stream`).
    Resource,
    /// A `type X = Y;` declaration (`ByteList`, `ByteSlice`).
    Newtype,
    /// A `trait` declaration.
    Trait,
    /// A free `fn` declaration.
    Function,
    /// A method inside an `impl` block.
    Method,
    /// One field of a `struct` declaration (`LinearArray`'s `len`).
    Field,
    /// The `pub type [..T];` declaration that owns the tuple family.
    TupleFamily,
    /// A named, definition-less builtin type (`pub type Array<T>;`).
    BuiltinType,
    /// One case of a `variant` declaration (e.g. `Option::Some`).
    VariantCase,
    /// One case of an `enum` declaration (e.g. `Ordering::Less`).
    EnumCase,
}

impl fmt::Display for CompilerItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Struct => "struct",
            Self::Variant => "variant",
            Self::Enum => "enum",
            Self::Resource => "resource",
            Self::Newtype => "type declaration",
            Self::Trait => "trait",
            Self::Function => "function",
            Self::Method => "method",
            Self::Field => "field",
            Self::TupleFamily => "tuple type family",
            Self::BuiltinType => "builtin type",
            Self::VariantCase => "variant case",
            Self::EnumCase => "enum case",
        })
    }
}

/// One associated type declared on a registered trait, carrying its source-side
/// name and those of its bounds — `type SeqSerializer: SerializeSeq;` becomes
/// `{ name: "SeqSerializer", bound_names: ["SerializeSeq"] }`. The bound list is
/// what makes [`CompilerItems::trait_assoc_type_by_bound`] rename-stable: it
/// asks which assoc type `SerializeSeq` bounds, not for one named by spelling.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TraitAssocType {
    pub name: String,
    pub bound_names: Vec<String>,
}

///
/// One enum with a variant per [`CompilerItemKind`]. Each variant
/// carries enough information for downstream consumers to reconstruct
/// the lookup keys they need — most often the [`ModuleSource`] plus
/// the declared name (and, for methods, the owning type's name).
///
/// Consumers should generally not match on `Resolved` directly; use
/// the kind-checked accessors on [`CompilerItems`]
/// (e.g. `CompilerItems::require_trait_module`) instead.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Resolved {
    Struct {
        module_source: ModuleSource,
        name: String,
        /// The declaring node — see [`Self::Variant`]'s.
        decl: AstId,
    },
    Variant {
        module_source: ModuleSource,
        name: String,
        /// The declaring node, so "is this type the compiler's `Result`" is a
        /// question about a declaration rather than about a spelling that
        /// another module's `Result` answers just as well.
        decl: AstId,
    },
    Enum {
        module_source: ModuleSource,
        name: String,
        /// The declaring node — see [`Self::Variant`]'s.
        decl: AstId,
    },
    /// A `resource` declaration (`Future<T>`, `Stream<T>`, …).
    Resource {
        module_source: ModuleSource,
        name: String,
        /// The declaring node — see [`Self::Variant`]'s.
        decl: AstId,
    },
    /// A `type X = Y;` declaration. Wado's `type` mints a nominal newtype, so
    /// this is a declaration like any other, not an alias.
    Newtype {
        module_source: ModuleSource,
        name: String,
        /// The declaring node — see [`Self::Variant`]'s.
        decl: AstId,
    },
    Trait {
        module_source: ModuleSource,
        name: String,
        /// The trait declaration's own node. A compiler item is a declaration
        /// the compiler knows by construction, so a consumer asking "is this
        /// that trait?" compares this rather than the spelling
        /// (WEP 2026-08-12).
        decl: AstId,
        /// The trait as a mangled name's trait segment names it, rendered once
        /// at registration from the declaration itself. `None` only where the
        /// declaration is not in the table — a registry entry minted by a test.
        /// Every synthesis site reads this rather than spelling the trait, so
        /// none of them can spell the wrong one.
        fq: Option<FqTraitName>,
        /// Name of the one method the trait requires, captured when the
        /// elaborator registers its annotation; `None` for a trait that requires
        /// several, such as `Serializer`, or none. Lets the synthesiser read the
        /// name of a format trait's method rather than hard-coding `"fmt"`. Read via
        /// [`CompilerItems::trait_method_name`].
        method_name: Option<String>,
        /// That method's declaration, read via
        /// [`CompilerItems::trait_method_def`]. `None` also where a test mints
        /// the entry.
        method_def: Option<DefId>,
        /// The trait's associated types in source order, each a
        /// [`TraitAssocType`], captured when the elaborator registers the
        /// annotation. The serde synthesiser identifies one by its *bound* trait
        /// rather than its spelling, so renaming either end keeps resolving. Read
        /// via [`CompilerItems::trait_assoc_type_by_bound`].
        assoc_types: Vec<TraitAssocType>,
    },
    /// A free function the compiler calls by name — the CM ABI helpers the
    /// binding synthesis reaches for. It has no receiver, so `Method` cannot
    /// stand in for it.
    Function {
        module_source: ModuleSource,
        name: String,
        /// The declaration. `None` only where a test mints the entry.
        def: Option<DefId>,
    },
    Method {
        module_source: ModuleSource,
        /// The type the method is defined on (e.g. `"String"`).
        owner_type: String,
        /// That type's head, as the impl block's own frame resolved it — the
        /// receiver a synthesised call to this method hangs off. `None` only
        /// where a registry entry is minted by a test.
        owner_head: Option<FqTypeName>,
        name: String,
        /// The declaration, and the `impl` block declaring it — `None` for a
        /// trait's. `None` only where a test mints the entry.
        def: Option<DefId>,
        block: Option<DefId>,
    },
    /// One field of a `struct` declaration.
    Field {
        module_source: ModuleSource,
        /// The struct declaring it.
        owner: DefId,
        /// Zero-based index of the field in declaration order.
        field_index: u32,
    },
    /// The module that owns the tuple type family. Tuples have no
    /// user-visible declared name on the Wado side, only an owning
    /// module and the declaring node.
    TupleFamily {
        module_source: ModuleSource,
        /// The declaring node — see [`Self::Variant`]'s.
        decl: AstId,
    },
    /// A named, definition-less builtin type (`Array<T>`). Carries the
    /// owning module and the user-facing name so the type resolver can
    /// bind the name to its builtin `ResolvedType`.
    BuiltinType {
        module_source: ModuleSource,
        name: String,
        /// The declaring node — see [`Self::Variant`]'s.
        decl: AstId,
    },
    /// One case of a `variant` declaration. Carries the owning
    /// variant's name (`Option`, `Result`) so downstream consumers can
    /// reconstruct the `TirPattern::Variant.enum_type` / lookup keys,
    /// plus the case's own name and zero-based index.
    VariantCase {
        module_source: ModuleSource,
        /// The variant type the case belongs to (e.g. `"Option"`).
        parent_type: String,
        /// The case name (e.g. `"Some"`).
        name: String,
        /// Zero-based index of the case in declaration order.
        case_index: u32,
    },
    /// One case of an `enum` declaration. Same shape as
    /// [`Self::VariantCase`] but for payload-less `enum` cases
    /// (`Ordering::Less`, `Alignment::Right`, …).
    EnumCase {
        module_source: ModuleSource,
        /// The enum type the case belongs to (e.g. `"Ordering"`).
        parent_type: String,
        /// The case name (e.g. `"Less"`).
        name: String,
        /// Zero-based index of the case in declaration order.
        case_index: u32,
    },
}

impl Resolved {
    /// The kind of this resolution. Always matches
    /// [`CompilerItem::expected_kind`] for the registered item.
    pub fn kind(&self) -> CompilerItemKind {
        match self {
            Self::Struct { .. } => CompilerItemKind::Struct,
            Self::Variant { .. } => CompilerItemKind::Variant,
            Self::Enum { .. } => CompilerItemKind::Enum,
            Self::Resource { .. } => CompilerItemKind::Resource,
            Self::Newtype { .. } => CompilerItemKind::Newtype,
            Self::Trait { .. } => CompilerItemKind::Trait,
            Self::Function { .. } => CompilerItemKind::Function,
            Self::Method { .. } => CompilerItemKind::Method,
            Self::Field { .. } => CompilerItemKind::Field,
            Self::TupleFamily { .. } => CompilerItemKind::TupleFamily,
            Self::BuiltinType { .. } => CompilerItemKind::BuiltinType,
            Self::VariantCase { .. } => CompilerItemKind::VariantCase,
            Self::EnumCase { .. } => CompilerItemKind::EnumCase,
        }
    }

    /// The defining module of this item. Always set, including for
    /// the tuple family.
    pub fn module_source(&self) -> &ModuleSource {
        match self {
            Self::Struct { module_source, .. }
            | Self::Variant { module_source, .. }
            | Self::Enum { module_source, .. }
            | Self::Resource { module_source, .. }
            | Self::Newtype { module_source, .. }
            | Self::Trait { module_source, .. }
            | Self::Function { module_source, .. }
            | Self::Method { module_source, .. }
            | Self::Field { module_source, .. }
            | Self::TupleFamily { module_source, .. }
            | Self::BuiltinType { module_source, .. }
            | Self::VariantCase { module_source, .. }
            | Self::EnumCase { module_source, .. } => module_source,
        }
    }

    /// The node that declares this item, for the kinds that name a type
    /// declaration of their own. A case belongs to its parent's declaration
    /// and a method to its impl block, so neither answers here.
    pub fn decl(&self) -> Option<AstId> {
        match self {
            Self::Struct { decl, .. }
            | Self::Variant { decl, .. }
            | Self::Enum { decl, .. }
            | Self::Resource { decl, .. }
            | Self::Newtype { decl, .. }
            | Self::Trait { decl, .. }
            | Self::TupleFamily { decl, .. }
            | Self::BuiltinType { decl, .. } => Some(*decl),
            Self::Function { .. }
            | Self::Method { .. }
            | Self::Field { .. }
            | Self::VariantCase { .. }
            | Self::EnumCase { .. } => None,
        }
    }
}

/// Registry that binds each [`CompilerItem`] to a [`Resolved`].
///
/// Populated by the elaborator during the annotate phase as it walks
/// stdlib modules and discovers `#[compiler_item("...")]` attributes.
/// Downstream passes (lower, synthesis, optimize, codegen) read from
/// the registry instead of hard-coding stdlib paths.
///
/// Storage is a dense array indexed by [`CompilerItem`] (cast via
/// [`CompilerItem::ALL`]'s declaration order); every lookup is O(1).
#[derive(Clone, Debug)]
pub struct CompilerItems {
    items: Vec<Option<Resolved>>,
    /// The inverse of [`CompilerItems::trait_decl`], maintained by `register`.
    /// Recognising a compiler item is on the hot trait-query path, so it is a
    /// lookup rather than a scan.
    trait_by_decl: hashmap::IndexMap<AstId, CompilerItem>,
    /// The inverse of [`CompilerItems::decl`] for every other kind.
    type_by_decl: hashmap::IndexMap<AstId, CompilerItem>,
}

impl Default for CompilerItems {
    /// Must delegate to [`Self::new`]. Deriving `Default` would
    /// produce an empty `items` vector and every accessor would
    /// panic with an out-of-bounds index — `index_of` returns
    /// `0..CompilerItem::COUNT`.
    fn default() -> Self {
        Self::new()
    }
}

/// Discriminant → slot in [`CompilerItems::items`]. `ALL` groups the variants
/// by kind, not by discriminant, so the registry cannot index by `item as
/// usize`; a variant missing from `ALL` fails the assertion below at compile.
const SLOT_OF_ITEM: [usize; CompilerItem::COUNT] = {
    let mut table = [usize::MAX; CompilerItem::COUNT];
    let mut i = 0;
    while i < CompilerItem::COUNT {
        table[CompilerItem::ALL[i] as usize] = i;
        i += 1;
    }
    let mut i = 0;
    while i < CompilerItem::COUNT {
        assert!(table[i] != usize::MAX, "every CompilerItem must be in ALL");
        i += 1;
    }
    table
};

impl CompilerItems {
    pub fn new() -> Self {
        Self {
            items: vec![None; CompilerItem::COUNT],
            trait_by_decl: hashmap::IndexMap::default(),
            type_by_decl: hashmap::IndexMap::default(),
        }
    }

    /// Internal: convert a [`CompilerItem`] to its dense index.
    /// `CompilerItem::ALL` is the source of truth for the ordering.
    fn index_of(item: CompilerItem) -> usize {
        SLOT_OF_ITEM[item as usize]
    }

    /// Get the resolved data for `item`, or `None` if the stdlib has
    /// not yet registered it. Most call sites should prefer
    /// [`Self::require`] or the kind-specific `require_*` helpers.
    pub fn get(&self, item: CompilerItem) -> Option<&Resolved> {
        self.items[Self::index_of(item)].as_ref()
    }

    /// Return the resolved data, panicking with a clear ICE message
    /// if the item was not registered. Use this when a downstream
    /// pass cannot proceed without the item — the registry is
    /// validated at the end of stdlib loading, so a missing item
    /// here indicates a bug in either the stdlib or the validator.
    pub fn require(&self, item: CompilerItem) -> &Resolved {
        self.get(item).unwrap_or_else(|| {
            panic!(
                "compiler item `{item}` is not registered; \
                 expected a `#[compiler_item(\"{name}\")]` annotation \
                 on a {kind} in `core::*`",
                name = item.attr_name(),
                kind = item.expected_kind(),
            )
        })
    }

    /// Register `item` with `resolved`. Returns an error if the kind
    /// of `resolved` does not match [`CompilerItem::expected_kind`]
    /// or if the slot is already filled with a different resolution.
    ///
    /// Re-registering the same `Resolved` value is a no-op — this
    /// matches existing elaborator behaviour where the same module may
    /// be visited multiple times during the annotate pass.
    pub fn register(
        &mut self,
        item: CompilerItem,
        resolved: Resolved,
    ) -> Result<(), RegisterError> {
        if resolved.kind() != item.expected_kind() {
            return Err(RegisterError::KindMismatch {
                item,
                expected: item.expected_kind(),
                actual: resolved.kind(),
            });
        }
        let idx = Self::index_of(item);
        match &self.items[idx] {
            Some(existing) if existing == &resolved => Ok(()),
            Some(existing) => Err(RegisterError::Duplicate {
                item,
                existing_module: Box::new(existing.module_source().clone()),
                new_module: Box::new(resolved.module_source().clone()),
            }),
            None => {
                let inverse = match &resolved {
                    Resolved::Trait { .. } => &mut self.trait_by_decl,
                    _ => &mut self.type_by_decl,
                };
                if let Some(decl) = resolved.decl() {
                    let previous = inverse.insert(decl, item);
                    assert!(
                        previous.is_none(),
                        "`{item}` and `{previous:?}` name one declaration"
                    );
                }
                self.items[idx] = Some(resolved);
                Ok(())
            }
        }
    }

    // ─── Kind-checked accessors ──────────────────────────────────────
    //
    // Each one panics on kind mismatch — that would mean
    // `CompilerItem::expected_kind` and the variant of `Resolved`
    // disagreed, which is impossible if `register` succeeded.

    /// Module + struct name of a [`CompilerItemKind::Struct`] item.
    pub fn require_struct(&self, item: CompilerItem) -> (&ModuleSource, &str) {
        match self.require(item) {
            Resolved::Struct {
                module_source,
                name,
                ..
            } => (module_source, name.as_str()),
            other => kind_mismatch_ice(item, "Struct", other),
        }
    }

    /// Module + variant name of a [`CompilerItemKind::Variant`] item
    /// (`Option`, `Result`).
    pub fn require_variant(&self, item: CompilerItem) -> (&ModuleSource, &str) {
        match self.require(item) {
            Resolved::Variant {
                module_source,
                name,
                ..
            } => (module_source, name.as_str()),
            other => kind_mismatch_ice(item, "Variant", other),
        }
    }

    /// Module + trait name of a [`CompilerItemKind::Trait`] item.
    pub fn require_trait(&self, item: CompilerItem) -> (&ModuleSource, &str) {
        match self.require(item) {
            Resolved::Trait {
                module_source,
                name,
                ..
            } => (module_source, name.as_str()),
            other => kind_mismatch_ice(item, "Trait", other),
        }
    }

    /// Name-only convenience for a [`CompilerItemKind::Trait`] item.
    /// Equivalent to `require_trait(item).1`; the dedicated helper
    /// keeps use sites readable when only the trait name is needed
    /// (e.g. when constructing a synthesised `LocalMethodName`).
    pub fn trait_name(&self, item: CompilerItem) -> &str {
        self.require_trait(item).1
    }

    /// The trait as a mangled name's trait segment names it — by the module
    /// that declares it. This is what a synthesised `LocalMethodName` takes:
    /// the registry holds the declaration, so no synthesis site has to spell
    /// the trait and none can spell the wrong one.
    #[must_use]
    pub fn trait_fq(&self, item: CompilerItem) -> FqTraitName {
        self.trait_fq_opt(item)
            .cloned()
            .unwrap_or_else(|| panic!("compiler item `{item}` is not a registered trait"))
    }

    /// The trait's declaration identity, which is what an impl of it is matched
    /// by: an impl writes the trait with its own type arguments (`Add<String>`),
    /// so the spelling does not settle which trait it is.
    #[must_use]
    pub fn trait_def(&self, item: CompilerItem) -> Option<DefId> {
        self.trait_fq_opt(item)?.canonical()
    }

    /// Which of `items` is the trait `def` declares, if any.
    #[must_use]
    pub fn trait_among(&self, def: DefId, items: &[CompilerItem]) -> Option<CompilerItem> {
        items
            .iter()
            .copied()
            .find(|&item| self.trait_def(item) == Some(def))
    }

    /// Non-panicking [`Self::trait_fq`]: `None` when the item is not
    /// registered. Private, so matching an impl goes through [`Self::trait_def`]
    /// rather than through a spelling.
    fn trait_fq_opt(&self, item: CompilerItem) -> Option<&FqTraitName> {
        match self.get(item)? {
            Resolved::Trait { fq, .. } => fq.as_ref(),
            _ => None,
        }
    }

    /// The node that declares this trait item. A compiler item is a
    /// declaration the compiler knows by construction, so a consumer asking
    /// "is this that trait?" resolves this to a `DefId` and compares that,
    /// rather than matching the spelling a user trait can share.
    #[must_use]
    pub fn trait_decl(&self, item: CompilerItem) -> Option<AstId> {
        match self.get(item)? {
            Resolved::Trait { decl, .. } => Some(*decl),
            _ => None,
        }
    }

    /// Which compiler item `decl` is the trait of. The inverse of
    /// [`Self::trait_decl`].
    #[must_use]
    pub fn trait_item_of_decl(&self, decl: AstId) -> Option<CompilerItem> {
        self.trait_by_decl.get(&decl).copied()
    }

    /// Which compiler item `decl` declares, for every kind but a trait.
    #[must_use]
    pub fn type_item_of_decl(&self, decl: AstId) -> Option<CompilerItem> {
        self.type_by_decl.get(&decl).copied()
    }

    /// The declaring node of a [`CompilerItemKind::Variant`] item.
    pub fn variant_decl(&self, item: CompilerItem) -> Option<AstId> {
        match self.get(item)? {
            Resolved::Variant { decl, .. } => Some(*decl),
            _ => None,
        }
    }

    /// The declaring node of a [`CompilerItemKind::Struct`] item.
    pub fn struct_decl(&self, item: CompilerItem) -> Option<AstId> {
        match self.get(item)? {
            Resolved::Struct { decl, .. } => Some(*decl),
            _ => None,
        }
    }

    /// The node that declares `item`'s type, whatever kind of declaration it
    /// is. This is how a consumer holding only the item reaches an identity —
    /// [`crate::type_table::TypeTable::compiler_item_def`] resolves it — so no stdlib
    /// type has to be reached for by spelling its name.
    pub fn decl(&self, item: CompilerItem) -> Option<AstId> {
        self.get(item)?.decl()
    }

    /// The one method the trait `item` requires, called on `receiver`.
    pub fn trait_method_on(&self, item: CompilerItem, receiver: FqTypeName) -> LocalMethodName {
        LocalMethodName::new(
            receiver,
            Some(self.trait_fq(item)),
            self.trait_method_name(item).to_string(),
        )
    }

    /// Resolved name of the one method a trait requires — `"fmt"` for
    /// `Display`, `"inspect"` for `Inspect`. Routing the synthesiser's call
    /// construction through here is what removes its last dependency on the
    /// source-side spelling. Panics for a trait that requires several or none,
    /// whose `method_name` was never captured; those, and a method with a
    /// default, need a dedicated method [`CompilerItem`].
    pub fn trait_method_name(&self, item: CompilerItem) -> &str {
        match self.require(item) {
            Resolved::Trait {
                method_name: Some(name),
                ..
            } => name.as_str(),
            Resolved::Trait { name, .. } => panic!(
                "compiler item `{item}` (trait `{name}`) has no captured \
                 method name; `trait_method_name` is only valid for a trait \
                 that requires one method"
            ),
            other => kind_mismatch_ice(item, "Trait", other),
        }
    }

    /// The declaration of the one method a trait requires, where
    /// [`Self::trait_method_name`] is its name.
    pub fn trait_method_def(&self, item: CompilerItem) -> DefId {
        match self.require(item) {
            Resolved::Trait {
                method_def: Some(def),
                ..
            } => *def,
            Resolved::Trait { name, .. } => {
                panic!("compiler item `{item}` (trait `{name}`) records no one required method")
            }
            other => kind_mismatch_ice(item, "Trait", other),
        }
    }

    /// Whether field `index` of the struct `owner` is the
    /// [`CompilerItemKind::Field`] item `item`.
    #[must_use]
    pub fn is_field(&self, item: CompilerItem, owner: DefId, index: u32) -> bool {
        match self.get(item) {
            Some(Resolved::Field {
                owner: declaring,
                field_index,
                ..
            }) => *declaring == owner && *field_index == index,
            Some(other) => kind_mismatch_ice(item, "Field", other),
            None => false,
        }
    }

    /// All associated types declared on a trait, in source order, with
    /// their names and trait bounds. Auto-captured when the trait's
    /// `#[compiler_item("...")]` is registered.
    pub fn trait_assoc_types(&self, item: CompilerItem) -> &[TraitAssocType] {
        match self.require(item) {
            Resolved::Trait { assoc_types, .. } => assoc_types.as_slice(),
            other => kind_mismatch_ice(item, "Trait", other),
        }
    }

    /// The associated type a given trait bound identifies. Both the bound's
    /// spelling and the returned name come from the registry, so a stdlib rename
    /// at either end flows through without hand-edits. Panics when no assoc type
    /// carries that bound: the only way to reach it is to break the trait's
    /// structural shape, which the synthesiser handles silently nowhere else.
    pub fn trait_assoc_type_by_bound(&self, item: CompilerItem, bound_trait_name: &str) -> &str {
        let assoc = self
            .trait_assoc_types(item)
            .iter()
            .find(|a| a.bound_names.iter().any(|b| b == bound_trait_name));
        match assoc {
            Some(a) => a.name.as_str(),
            None => panic!(
                "compiler item `{item}` has no associated type bound by `{bound_trait_name}`; \
                 declared associated types: {:?}",
                self.trait_assoc_types(item)
            ),
        }
    }

    /// Name-only convenience for a [`CompilerItemKind::Struct`] item.
    pub fn struct_name(&self, item: CompilerItem) -> &str {
        self.require_struct(item).1
    }

    /// [`Self::struct_name`] for an item whose module may not be loaded, such as
    /// `HashMap`: `core:collections` is not auto-imported.
    pub fn struct_name_opt(&self, item: CompilerItem) -> Option<&str> {
        if let Resolved::Struct { name, .. } = self.get(item)? {
            return Some(name.as_str());
        }
        None
    }

    /// Name-only convenience for a [`CompilerItemKind::Variant`] item.
    pub fn variant_name(&self, item: CompilerItem) -> &str {
        self.require_variant(item).1
    }

    /// Name-only convenience for a [`CompilerItemKind::Method`] item.
    /// Returns the unmangled method name (e.g. `"push_str"`).
    pub fn method_name(&self, item: CompilerItem) -> &str {
        self.require_method(item).2
    }

    /// The declaration of a [`CompilerItemKind::Method`] item.
    pub fn method_def(&self, item: CompilerItem) -> DefId {
        match self.require(item) {
            Resolved::Method { def: Some(def), .. } => *def,
            Resolved::Method { .. } => panic!("compiler item `{item}` records no declaration"),
            other => kind_mismatch_ice(item, "Method", other),
        }
    }

    /// The declaration of a [`CompilerItemKind::Function`] item.
    pub fn function_def(&self, item: CompilerItem) -> DefId {
        match self.require(item) {
            Resolved::Function { def: Some(def), .. } => *def,
            Resolved::Function { .. } => panic!("compiler item `{item}` records no declaration"),
            other => kind_mismatch_ice(item, "Function", other),
        }
    }

    /// The template a synthesised call to a [`CompilerItemKind::Method`] or
    /// [`CompilerItemKind::Function`] item instantiates.
    pub fn require_template(&self, item: CompilerItem) -> TemplateId {
        let (def, block) = match self.require(item) {
            Resolved::Method {
                def,
                block: Some(block),
                ..
            } => (*def, Some(*block)),
            Resolved::Method { block: None, .. } => panic!(
                "compiler item `{item}` is a trait's declaration, which no body answers: \
                 the receiver's impl does"
            ),
            Resolved::Function { def, .. } => (*def, None),
            other => kind_mismatch_ice(item, "Method or Function", other),
        };
        let def = def.unwrap_or_else(|| panic!("compiler item `{item}` records no declaration"));
        TemplateId::Declared { def, block }
    }

    /// [`Self::require_template`], or `None` where the item is not registered.
    pub fn template(&self, item: CompilerItem) -> Option<TemplateId> {
        self.get(item)?;
        Some(self.require_template(item))
    }

    /// Module + name of a [`CompilerItemKind::Function`] item.
    pub fn require_function(&self, item: CompilerItem) -> (&ModuleSource, &str) {
        match self.require(item) {
            Resolved::Function {
                module_source,
                name,
                ..
            } => (module_source, name.as_str()),
            other => kind_mismatch_ice(item, "Function", other),
        }
    }

    /// Module + owner-type name + method name of a
    /// [`CompilerItemKind::Method`] item.
    pub fn require_method(&self, item: CompilerItem) -> (&ModuleSource, &str, &str) {
        match self.require(item) {
            Resolved::Method {
                module_source,
                owner_type,
                name,
                ..
            } => (module_source, owner_type.as_str(), name.as_str()),
            other => kind_mismatch_ice(item, "Method", other),
        }
    }

    /// The head of the type a [`CompilerItemKind::Method`] item is defined on,
    /// as the impl block's own frame resolved it. This is what a synthesised
    /// call hangs off, so no synthesis site spells the owner.
    pub fn require_method_owner(&self, item: CompilerItem) -> &FqTypeName {
        match self.require(item) {
            Resolved::Method { owner_head, .. } => owner_head
                .as_ref()
                .unwrap_or_else(|| panic!("compiler item `{item}` records no owner head")),
            other => kind_mismatch_ice(item, "Method", other),
        }
    }

    /// Module that owns the tuple type family.
    pub fn tuple_module(&self) -> Option<&ModuleSource> {
        match self.get(CompilerItem::Tuple)? {
            Resolved::TupleFamily { module_source, .. } => Some(module_source),
            _ => None,
        }
    }

    /// Module + parent-type name + case name + case index of a
    /// [`CompilerItemKind::VariantCase`] item.
    pub fn require_variant_case(&self, item: CompilerItem) -> (&ModuleSource, &str, &str, u32) {
        match self.require(item) {
            Resolved::VariantCase {
                module_source,
                parent_type,
                name,
                case_index,
            } => (
                module_source,
                parent_type.as_str(),
                name.as_str(),
                *case_index,
            ),
            other => kind_mismatch_ice(item, "VariantCase", other),
        }
    }

    /// Module + parent-type name + case name + case index of a
    /// [`CompilerItemKind::EnumCase`] item.
    pub fn require_enum_case(&self, item: CompilerItem) -> (&ModuleSource, &str, &str, u32) {
        match self.require(item) {
            Resolved::EnumCase {
                module_source,
                parent_type,
                name,
                case_index,
            } => (
                module_source,
                parent_type.as_str(),
                name.as_str(),
                *case_index,
            ),
            other => kind_mismatch_ice(item, "EnumCase", other),
        }
    }

    /// Case name of a [`CompilerItemKind::VariantCase`] item.
    pub fn variant_case_name(&self, item: CompilerItem) -> &str {
        self.require_variant_case(item).2
    }

    /// Zero-based case index of a [`CompilerItemKind::VariantCase`] item.
    pub fn variant_case_index(&self, item: CompilerItem) -> u32 {
        self.require_variant_case(item).3
    }

    /// Case name of a [`CompilerItemKind::EnumCase`] item.
    pub fn enum_case_name(&self, item: CompilerItem) -> &str {
        self.require_enum_case(item).2
    }

    /// Zero-based case index of a [`CompilerItemKind::EnumCase`] item.
    pub fn enum_case_index(&self, item: CompilerItem) -> u32 {
        self.require_enum_case(item).3
    }

    /// List every required-but-missing [`CompilerItem`] for the target world,
    /// as [`CompilerItem::is_required`] scopes them. The elaborator calls this
    /// after `annotate_modules` so an unregistered prelude item (or
    /// world-specific item for the active world) fails the compile with a
    /// clear diagnostic instead of an ICE deep inside synthesis.
    pub fn missing_required(&self, generator_world: bool) -> Vec<CompilerItem> {
        CompilerItem::ALL
            .iter()
            .copied()
            .filter(|item| item.is_required(generator_world) && self.get(*item).is_none())
            .collect()
    }
}

#[cold]
#[inline(never)]
fn kind_mismatch_ice(item: CompilerItem, expected_variant: &str, got: &Resolved) -> ! {
    panic!(
        "compiler item `{item}` registered as {got_kind:?}, \
         but require_{expected_variant} was called",
        got_kind = got.kind(),
    )
}

/// Errors returned from [`CompilerItems::register`]. The elaborator
/// converts these into user-facing diagnostics (or compiler ICEs
/// when the violation is in stdlib code).
#[derive(Clone, Debug)]
pub enum RegisterError {
    /// The annotated declaration is the wrong kind for this item —
    /// e.g. `#[compiler_item("option")]` was placed on a struct
    /// instead of a variant.
    KindMismatch {
        item: CompilerItem,
        expected: CompilerItemKind,
        actual: CompilerItemKind,
    },
    /// Two different declarations both claim the same item. The
    /// stdlib must contain exactly one `#[compiler_item("x")]`
    /// annotation for each `x`.
    Duplicate {
        item: CompilerItem,
        existing_module: Box<ModuleSource>,
        new_module: Box<ModuleSource>,
    },
}

impl fmt::Display for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KindMismatch {
                item,
                expected,
                actual,
            } => write!(
                f,
                "`#[compiler_item(\"{item}\")]` expects a {expected}, \
                 but it is attached to a {actual}"
            ),
            Self::Duplicate {
                item,
                existing_module,
                new_module,
            } => write!(
                f,
                "duplicate `#[compiler_item(\"{item}\")]`: already registered \
                 from `{existing_module}`, redeclared in `{new_module}`"
            ),
        }
    }
}

/// Parse a declaration's `#[compiler_item("…")]` arguments, returning the
/// matched [`CompilerItem`]s in encounter order plus the unrecognised argument
/// strings, so the elaborator can report one without losing its spelling. Valid
/// stdlib code carries at most one such attribute per declaration, but multiple
/// matches are not rejected here — the elaborator decides.
pub fn parse_compiler_item_attrs(attrs: &[Attribute]) -> (Vec<CompilerItem>, Vec<String>) {
    let mut items = Vec::new();
    let mut unknown = Vec::new();
    for attr in attrs {
        if attr.name != COMPILER_ITEM {
            continue;
        }
        for arg in &attr.args {
            let raw = arg.as_str();
            match CompilerItem::from_attr_name(raw) {
                Some(item) => items.push(item),
                None => unknown.push(raw.to_string()),
            }
        }
    }
    (items, unknown)
}

/// The node declaring `item`, for a pass that runs ahead of the
/// [`CompilerItems`] registry. `None` where no module of `modules` declares it.
/// A program's own mark is an error the attribute check reports, and claims
/// nothing here, since such a pass may run ahead of that check too.
pub fn declaration_of(
    modules: &hashmap::IndexMap<ModuleSource, Module>,
    item: CompilerItem,
) -> Option<&Item> {
    modules
        .iter()
        .filter(|(source, _)| !source.is_program())
        .flat_map(|(_, module)| &module.items)
        .find(|decl| parse_compiler_item_attrs(decl.attrs()).0.contains(&item))
}

/// The type `item` declares, for code written into a module of `modules`. The
/// caller has seen that a module declaring it is loaded.
#[must_use]
pub fn named_decl_of(
    modules: &hashmap::IndexMap<ModuleSource, Module>,
    item: CompilerItem,
) -> NamedDecl {
    declaration_of(modules, item)
        .and_then(NamedDecl::of)
        .unwrap_or_else(|| panic!("no loaded module declares the type `{item}`"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::AstId;
    use crate::module_source::ModuleSourceInterner;
    use std::assert_matches;

    fn option_module() -> ModuleSource {
        ModuleSourceInterner::new().core("prelude/option.wado")
    }

    fn traits_module() -> ModuleSource {
        ModuleSourceInterner::new().core("prelude/traits.wado")
    }

    #[test]
    fn all_variants_have_unique_attr_names() {
        let mut names: Vec<&str> = CompilerItem::ALL.iter().map(|i| i.attr_name()).collect();
        names.sort_unstable();
        let len_before = names.len();
        names.dedup();
        assert_eq!(
            names.len(),
            len_before,
            "duplicate attr_name across CompilerItem variants"
        );
    }

    #[test]
    fn attr_name_roundtrips() {
        for &item in CompilerItem::ALL {
            assert_eq!(CompilerItem::from_attr_name(item.attr_name()), Some(item));
        }
    }

    #[test]
    fn count_matches_all_len() {
        assert_eq!(CompilerItem::COUNT, CompilerItem::ALL.len());
    }

    #[test]
    fn register_rejects_kind_mismatch() {
        let mut reg = CompilerItems::new();
        let err = reg
            .register(
                CompilerItem::Option,
                Resolved::Trait {
                    decl: AstId::fresh(),
                    fq: None,
                    module_source: option_module(),
                    name: "Option".into(),
                    method_name: None,
                    method_def: None,
                    assoc_types: Vec::new(),
                },
            )
            .unwrap_err();
        assert_matches!(err, RegisterError::KindMismatch { .. });
    }

    #[test]
    fn register_rejects_duplicate() {
        let mut reg = CompilerItems::new();
        let first = Resolved::Variant {
            module_source: option_module(),
            name: "Option".into(),
            decl: AstId::fresh(),
        };
        let second = Resolved::Variant {
            module_source: ModuleSource::prelude(),
            name: "Option".into(),
            decl: AstId::fresh(),
        };
        reg.register(CompilerItem::Option, first).unwrap();
        let err = reg.register(CompilerItem::Option, second).unwrap_err();
        assert_matches!(err, RegisterError::Duplicate { .. });
    }

    #[test]
    fn register_same_value_is_noop() {
        let mut reg = CompilerItems::new();
        let resolved = Resolved::Variant {
            module_source: option_module(),
            name: "Option".into(),
            decl: AstId::fresh(),
        };
        reg.register(CompilerItem::Option, resolved.clone())
            .unwrap();
        reg.register(CompilerItem::Option, resolved).unwrap();
    }

    #[test]
    fn require_kind_checked_accessors_work() {
        let mut reg = CompilerItems::new();
        reg.register(
            CompilerItem::Default,
            Resolved::Trait {
                decl: AstId::fresh(),
                fq: None,
                module_source: traits_module(),
                name: "Default".into(),
                method_name: Some("default".into()),
                method_def: None,
                assoc_types: Vec::new(),
            },
        )
        .unwrap();
        let (module, name) = reg.require_trait(CompilerItem::Default);
        assert_eq!(name, "Default");
        assert_eq!(module, &traits_module());
    }

    /// Regression: a `Default`-constructed registry must be usable
    /// like one from `new()`. A naive `#[derive(Default)]` would
    /// leave `items` empty and every accessor would index out of
    /// bounds.
    #[test]
    fn default_constructor_matches_new() {
        let reg = CompilerItems::default();
        for &item in CompilerItem::ALL {
            assert!(reg.get(item).is_none(), "{item} should start empty");
        }
    }

    /// Regression for issue #1077: the Rust side must not depend on
    /// the source-level method name. Register `StringPushStr` with a
    /// name that does *not* match the conventional `push_str` spelling
    /// and verify the registry hands that name back through
    /// [`CompilerItems::require_method`]. This locks in the contract:
    /// a Wado-side rename of a stdlib method is transparent to the
    /// Rust compiler as long as `#[compiler_item("...")]` stays put.
    #[test]
    fn method_name_round_trips_through_registry_even_when_renamed() {
        let mut reg = CompilerItems::new();
        reg.register(
            CompilerItem::StringPushStr,
            Resolved::Method {
                module_source: ModuleSource::string(),
                owner_type: "String".to_string(),
                owner_head: None,
                name: "push_str_v2".to_string(),
                def: None,
                block: None,
            },
        )
        .unwrap();
        let (module, owner, name) = reg.require_method(CompilerItem::StringPushStr);
        assert_eq!(module, &ModuleSource::string());
        assert_eq!(owner, "String");
        assert_eq!(name, "push_str_v2");
    }

    /// Trait associated type names round-trip through the registry by
    /// **bound trait**: if the stdlib renamed
    /// `Serializer::SeqSerializer` to `Serializer::SeqWriter` (bound
    /// unchanged), or renamed the bound itself from `SerializeSeq` to
    /// `SeqWriterTrait`, the synthesiser still resolves the correct
    /// associated type by asking
    /// [`CompilerItems::trait_assoc_type_by_bound`] with the bound
    /// trait's current spelling (also looked up from the registry).
    #[test]
    fn assoc_types_round_trip_by_bound_even_when_renamed() {
        let mut reg = CompilerItems::new();
        reg.register(
            CompilerItem::Serializer,
            Resolved::Trait {
                decl: AstId::fresh(),
                fq: None,
                module_source: ModuleSourceInterner::new().core("serde"),
                name: "Serializer".to_string(),
                method_name: None,
                method_def: None,
                assoc_types: vec![
                    TraitAssocType {
                        name: "SeqWriter".to_string(),
                        bound_names: vec!["SerializeSeq".to_string()],
                    },
                    TraitAssocType {
                        name: "StructWriter".to_string(),
                        bound_names: vec!["SerializeStruct".to_string()],
                    },
                    TraitAssocType {
                        name: "VariantWriter".to_string(),
                        bound_names: vec!["SerializeVariant".to_string()],
                    },
                ],
            },
        )
        .unwrap();
        // Bound-based lookup finds the renamed assoc type:
        assert_eq!(
            reg.trait_assoc_type_by_bound(CompilerItem::Serializer, "SerializeSeq"),
            "SeqWriter"
        );
        assert_eq!(
            reg.trait_assoc_type_by_bound(CompilerItem::Serializer, "SerializeStruct"),
            "StructWriter"
        );
        // The captured `assoc_types` are also inspectable.
        assert_eq!(reg.trait_assoc_types(CompilerItem::Serializer).len(), 3);
    }

    /// Counterpart to the rename-rewrite test: omitting the
    /// `#[compiler_item("...")]` annotation entirely leaves the
    /// registry empty for that item, so `get()` returns `None`. The
    /// documented ICE in `require_method` only fires when a downstream
    /// pass reaches for the item — the validator detects the missing
    /// registration before that point. This test pins both halves of
    /// the contract.
    #[test]
    fn missing_registration_returns_none() {
        let reg = CompilerItems::new();
        assert!(reg.get(CompilerItem::StringPushStr).is_none());
    }

    /// `require_method` is documented to panic with a clear ICE
    /// message when the item is unregistered. Lock that message
    /// shape so the validator's failure mode and the post-validator
    /// ICE remain consistent.
    #[test]
    #[should_panic(expected = "compiler item `string_push_str` is not registered")]
    fn require_panics_on_unregistered() {
        let reg = CompilerItems::new();
        let _ = reg.require_method(CompilerItem::StringPushStr);
    }

    /// Variant case round-trip: register a `VariantCase` item under a
    /// non-default case name and confirm the registry hands the same
    /// `(parent, name, index)` triple back. Pins the contract that
    /// stdlib renames of variant cases flow through the registry the
    /// same way method / trait renames already do (issues #1086 /
    /// #1090 / #1091).
    #[test]
    fn variant_case_round_trips_through_registry_even_when_renamed() {
        let mut reg = CompilerItems::new();
        reg.register(
            CompilerItem::OptionSome,
            Resolved::VariantCase {
                module_source: option_module(),
                parent_type: "Option".to_string(),
                name: "SomeV2".to_string(),
                case_index: 0,
            },
        )
        .unwrap();
        let (module, parent, name, index) = reg.require_variant_case(CompilerItem::OptionSome);
        assert_eq!(module, &option_module());
        assert_eq!(parent, "Option");
        assert_eq!(name, "SomeV2");
        assert_eq!(index, 0);
    }

    /// Mirror of [`variant_case_round_trips_through_registry_even_when_renamed`]
    /// for `EnumCase` items. Locks in that `Ordering::Less` /
    /// `Alignment::Left` and friends — payload-less enum cases — are
    /// just as renameable as their variant-with-payload counterparts.
    #[test]
    fn enum_case_round_trips_through_registry_even_when_renamed() {
        let mut reg = CompilerItems::new();
        reg.register(
            CompilerItem::OrderingLess,
            Resolved::EnumCase {
                module_source: traits_module(),
                parent_type: "Ordering".to_string(),
                name: "LessV2".to_string(),
                case_index: 0,
            },
        )
        .unwrap();
        let (module, parent, name, index) = reg.require_enum_case(CompilerItem::OrderingLess);
        assert_eq!(module, &traits_module());
        assert_eq!(parent, "Ordering");
        assert_eq!(name, "LessV2");
        assert_eq!(index, 0);
    }

    /// `VariantCase` items must reject being attached to an `EnumCase`
    /// resolved value — the kind mismatch surface that protected the
    /// earlier kinds (`Variant` vs `Trait`) needs to extend to the new
    /// case kinds too.
    #[test]
    fn register_rejects_variant_case_with_enum_case_resolved() {
        let mut reg = CompilerItems::new();
        let err = reg
            .register(
                CompilerItem::OptionSome,
                Resolved::EnumCase {
                    module_source: option_module(),
                    parent_type: "Option".to_string(),
                    name: "Some".to_string(),
                    case_index: 0,
                },
            )
            .unwrap_err();
        assert_matches!(err, RegisterError::KindMismatch { .. });
    }

    /// Validator covers every required item in `ALL`. With an empty
    /// registry, every prelude-required item should appear in
    /// `missing_required`; world-specific items (`KilnRequest`,
    /// Serialize, Deserialize) should appear only for their world.
    #[test]
    fn missing_required_scopes_by_world() {
        let reg = CompilerItems::new();
        let cli_missing = reg.missing_required(false);
        let kiln_missing = reg.missing_required(true);
        assert!(
            !cli_missing.contains(&CompilerItem::KilnRequest),
            "KilnRequest is kiln-specific and must not be required in CLI builds",
        );
        assert!(
            kiln_missing.contains(&CompilerItem::KilnRequest),
            "KilnRequest must be required when targeting kiln/generator",
        );
        // Prelude items must show up regardless of world.
        for &core in &[
            CompilerItem::Option,
            CompilerItem::Result,
            CompilerItem::Eq,
            CompilerItem::From,
            CompilerItem::String,
            CompilerItem::List,
            CompilerItem::I128,
            CompilerItem::U128,
        ] {
            assert!(
                cli_missing.contains(&core),
                "{core} should be required in CLI world"
            );
            assert!(
                kiln_missing.contains(&core),
                "{core} should be required in kiln world"
            );
        }
    }
}
