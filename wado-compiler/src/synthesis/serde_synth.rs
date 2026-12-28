//! Serde synthesis phase.
//!
//! Generates the `FieldSchema` a struct's `Deserialize` reads, for each struct
//! a bound or marker demands one of (WEP 2026-06-25). Every body of `Serialize`
//! and `Deserialize` is derived in Wado, by the `Reflect*` blankets in
//! `core:serde` (WEP 2026-06-13).

use std::cell::RefCell;
use std::rc::Rc;

use crate::compiler_item::CompilerItem;
use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::{NamePolicy, Visibility};
use crate::compiler_item::CompilerItems;
use crate::module_source::ModuleSource;
use crate::name::{FqTraitName, FqTypeName, LocalMethodName, Receiver, TypeHead, minted_name};
use crate::package::Package;
use crate::tir;
use crate::tir::{
    CallArg, FunctionKind, FunctionRef, InlineHint, ResolvedType, StructDef, TirBinaryOp, TirExpr,
    TirExprKind, TirField, TirFunction, TirLocal, TirParam, TirStmt, TirStruct, TypeId,
};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::common::{
    alloc_local, alloc_named_local, block, convert_at, deref_expr, i32_const, if_stmt, let_stmt,
    local_ref, option_none, option_some, param_local, return_stmt, synth_span,
};

/// Wire-form name for a struct field.
///
/// Single source of truth for the serialized key: an explicit
/// `#[wire(name = "...")]` wins; otherwise `#[wire(name_policy = "...")]`
/// applies its case strategy; otherwise the Wado source field name is used
/// verbatim (identity — `user_id` stays `"user_id"`, `userId` stays
/// `"userId"`). Used by both the serialize and deserialize synthesisers so the
/// two never disagree.
fn serialized_field_name(f: &TirField, struct_def: &TirStruct) -> String {
    NamePolicy::wire_name(
        f.wire_name_override.as_deref(),
        struct_def.wire_name_policy,
        &f.name,
    )
}

pub fn synthesize_serde(project: &mut Package) {
    let Some(type_table) = project
        .tir_modules
        .values()
        .next()
        .map(|m| m.type_table.clone())
    else {
        return;
    };

    // `core:serde` declares both, so a program that does not load it has neither.
    let traits = {
        let tt = type_table.borrow();
        let items = tt.compiler_items();
        [CompilerItem::Deserialize, CompilerItem::FieldSchema].map(|item| items.trait_def(item))
    };
    let requests =
        (type_table.borrow()).bound_driven_synth_requests(|key| traits.contains(&Some(*key)));
    if requests.is_empty() {
        return;
    }
    let traits = traits.map(|trait_| trait_.expect("a request names a loaded trait"));

    // Keyed by the head the request recorded, so two modules' same-named
    // declarations stay apart.
    let declared: IndexMap<TypeHead, (StructDef, FqTypeName)> = {
        let tt = type_table.borrow();
        tt.all_types()
            .filter_map(|(id, resolved)| match resolved {
                ResolvedType::Struct { def, type_args } if type_args.is_empty() => {
                    let name = tt.fq_base_type_name(id);
                    Some((name.head().clone(), (*def, name)))
                }
                _ => None,
            })
            .collect()
    };
    let field_schema = type_table
        .borrow()
        .compiler_trait_fq(CompilerItem::FieldSchema);
    let solver = type_table.borrow().solver();
    let trait_env = &project.trait_env;

    // A struct's `FieldSchema` is synthesized with its `Deserialize`, so a
    // request for either asks the same synthesis, once.
    let asked: IndexSet<(TypeHead, ModuleSource)> = (requests.into_iter())
        .map(|(head, module, _)| (head, module))
        .collect();
    for (head, module_source) in &asked {
        let Some((def, name)) = declared.get(head) else {
            continue;
        };
        let Some(module) = project.tir_modules.get_mut(module_source) else {
            continue;
        };
        let receiver = Receiver::Type(name.clone());
        // An impl reaching only some instances leaves the rest to the
        // derivation.
        let written = traits.iter().any(|&trait_| {
            trait_env.has_covering_methodful_impl_by_receiver(&receiver, trait_, None, |block| {
                solver.impl_covers_every_instance(block)
            })
        });
        if written {
            continue;
        }
        let Some(target) = module.struct_of(*def) else {
            continue;
        };
        let schema = generate_field_schema(target, name, &field_schema, &type_table);
        module
            .functions
            .extend(schema.into_iter().map(|func| Rc::new(RefCell::new(func))));
    }
}

/// Generate the `FieldSchema` impl a struct's `Deserialize` derivation reads:
/// `lookup` maps a wire key's bytes to a field index, and `positional_at` maps
/// an ordinal rank to one. The deserialize body itself is derived in Wado, by
/// the `ReflectStruct` blanket in `core:serde` (WEP 2026-06-13).
///
/// `next_field::<Type>()` resolves `FieldSchema::lookup` by substituting the
/// concrete receiver, so the definition carries the same `target_fq` the
/// substitution builds.
fn generate_field_schema(
    struct_def: &TirStruct,
    target_fq: &FqTypeName,
    field_schema: &FqTraitName,
    type_table: &RefCell<TypeTable>,
) -> Vec<TirFunction> {
    let span = synth_span();

    let mut tt = type_table.borrow_mut();
    let option_i32 = tt.make_option(TypeTable::I32);
    // `FieldSchema::lookup(key: ByteSlice)`: the slice module comes from the
    // byte-read compiler item, wrapped in the `ByteSlice` newtype to match the
    // trait signature.
    let key_slice_type = {
        let base = {
            let def = tt.require_compiler_item_def(CompilerItem::Slice);
            tt.make_generic_instance(def, vec![TypeTable::U8])
        };
        let def = tt.require_compiler_item_def(CompilerItem::ByteSlice);
        tt.make_newtype(def, base)
    };
    let byte_ref_type = tt.make_ref(TypeTable::U8);
    let fields: Vec<(String, String, TypeId, u32)> = struct_def
        .fields
        .iter()
        .map(|f| {
            let serialized_name = serialized_field_name(f, struct_def);
            (f.name.clone(), serialized_name, f.type_id, f.index)
        })
        .collect();
<<<<<<< HEAD
    let compiler_items = tt.compiler_items().clone();
    drop(tt);
||||||| 635146898c86
    // `next_field::<Type>()` resolves `FieldSchema::lookup` by substituting the
    // concrete receiver, so the definition must carry the same fq receiver the
    // substitution builds.
    let target_fq = tt.fq_base_type_name(req.target_type_id);
    let compiler_items = tt.compiler_items().clone();
    drop(tt);
=======
    // `next_field::<Type>()` resolves `FieldSchema::lookup` by substituting the
    // concrete receiver, so the definition must carry the same fq receiver the
    // substitution builds.
    let target_fq = tt.fq_base_type_name(req.target_type_id);
    let compiler_items = tt.compiler_items();
>>>>>>> origin/main

    // `#[wire(positional)]` flags, aligned with `fields` (enumerate index ==
    // the field index the derivation writes). A positional field is ordinal:
    // `lookup` omits it, `positional_at` enumerates it.
    let positional_flags: Vec<bool> = struct_def
        .fields
        .iter()
        .map(|f| f.serde_positional)
        .collect();

    let lookup_func = generate_lookup_function(
        target_fq,
        field_schema,
        &fields,
        &positional_flags,
        key_slice_type,
        byte_ref_type,
        option_i32,
        span,
        compiler_items,
    );
    let positional_at_func = generate_positional_at_function(
        target_fq,
        field_schema,
        &positional_flags,
        option_i32,
        span,
        compiler_items,
    );
    // A generic struct's schema is one impl over `S<T, …>`, like its reflect
    // impls: the derivation calls `next_field::<T>()` with the instance, so the
    // methods must instantiate alongside it. No body reads the parameters.
    let mut schema = vec![lookup_func, positional_at_func];
    for method in &mut schema {
        method.impl_type_params.clone_from(&struct_def.type_params);
    }
    schema
}

/// Build a `vouched key[index_expr] as i32` expression on a `ByteSlice`
/// (`Slice<u8>`) key, whose length the caller has already tested.
fn key_get_byte_as_i32_expr(
    key_ref: TirExpr,
    index_expr: TirExpr,
    byte_ref_type: TypeId,
    span: Span,
    compiler_items: &CompilerItems,
) -> TirExpr {
    let index = compiler_items
        .trait_fq(CompilerItem::Index)
        .with_args(vec![FqTypeName::builtin("i32")]);
    let mut func = byte_slice_method(CompilerItem::ByteSliceIndex, Some(index), compiler_items);
    func.retarget_to_unchecked_twin();
    let lent = TirExpr::new(
        TirExprKind::method_call(key_ref, func, vec![], vec![CallArg::new(index_expr, false)]),
        byte_ref_type,
        span,
    );
    convert_at(deref_expr(lent, TypeTable::U8, span), TypeTable::I32, span)
}

/// Build a `key.len()` expression on a `ByteSlice` (`Slice<u8>`) key,
/// returning the byte length as `i32`.
fn byte_slice_len_expr(key_ref: TirExpr, span: Span, compiler_items: &CompilerItems) -> TirExpr {
    let func = byte_slice_method(CompilerItem::ByteSliceLen, None, compiler_items);
    TirExpr::new(
        TirExprKind::method_call(key_ref, func, vec![], vec![]),
        TypeTable::I32,
        span,
    )
}

/// The generic `Slice<T>` method `item`, of the impl of `trait_` where it
/// has one, on a `ByteSlice` (`Slice<u8>`) receiver, monomorphized at `T = u8`.
///
/// The method is resolved via `#[compiler_item]` (rename-safe, per issue
/// #1077) and called with `impl_type_args = [u8]` so the monomorphizer
/// instantiates the `u8` specialization instead of inheriting the enclosing
/// function's type parameters — the same shape as the generic `default()`
/// call synthesised for field defaults.
fn byte_slice_method(
    item: CompilerItem,
    trait_: Option<FqTraitName>,
    compiler_items: &CompilerItems,
) -> FunctionRef {
    let (module_source, _, name) = compiler_items.require_method(item);
    let method_info = LocalMethodName::new(
        compiler_items.require_method_owner(item).clone(),
        trait_,
        name.to_string(),
    )
    .with_struct_type_args(&[FqTypeName::builtin("u8")]);
    let monomorph_info = tir::MonomorphInfo {
        generic_name: method_info.base_struct_name(),
        impl_type_args: vec![TypeTable::U8],
        method_type_args: vec![],
    };
    FunctionRef {
        module_source: module_source.clone(),
        name: method_info.to_mangled_name(),
        template: Some(compiler_items.require_template(item)),
        monomorph_info: Some(monomorph_info),
        method_info: Some(method_info),
    }
}

/// Build `left op right` over two `bool` operands.
fn bool_expr(left: TirExpr, op: TirBinaryOp, right: TirExpr, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Binary {
            left: Box::new(left),
            op,
            right: Box::new(right),
        },
        TypeTable::BOOL,
        span,
    )
}

/// Build `left == right` expression for i32 operands.
fn i32_eq(left: TirExpr, right: TirExpr, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Binary {
            left: Box::new(left),
            op: TirBinaryOp::Eq,
            right: Box::new(right),
        },
        TypeTable::BOOL,
        span,
    )
}

/// Assemble a static `FieldSchema` method (`lookup` / `positional_at`): a
/// no-`self`, single-`i32`-or-bytes-param function returning `Option<i32>`.
/// Both methods share this boilerplate; only the name, parameter, and body
/// differ.
fn field_schema_method_fn(
    type_name: &FqTypeName,
    field_schema_trait: &FqTraitName,
    method: &str,
    param_name: &str,
    param_type: TypeId,
    return_type: TypeId,
    locals: Vec<TirLocal>,
    local_count: u32,
    body: Vec<TirStmt>,
    span: Span,
) -> TirFunction {
    TirFunction {
        module_source: ModuleSource::default(),
        name: LocalMethodName::format_local(type_name, Some(field_schema_trait), method),
        def_id: None,
        visibility: Visibility::Public,
        is_export: false,
        is_cm_export: false,
        is_async: false,
        type_params: Vec::new(),
        impl_type_params: Vec::new(),
        effect_params: Vec::new(),
        impl_effect_params: Vec::new(),
        impl_origin: None,
        monomorph_info: None,
        method_info: Some(LocalMethodName::new(
            type_name.clone(),
            Some(field_schema_trait.clone()),
            method.to_string(),
        )),
        params: vec![TirParam {
            name: param_name.to_string(),
            type_id: param_type,
            local_index: 0,
            is_mut: false,
            span,
        }],
        return_type,
        task_return_type: None,
        effects: Vec::new(),
        immediates: vec![],
        declared: None,
        body: Some(block(body)),
        span,
        local_count,
        locals,
        address_taken_locals: IndexSet::default(),
        is_cm_binding: false,
        inline_hint: InlineHint::Auto,
        compiler_item: None,
        optimizer_callee: None,
        export_name: None,
        allocator_tag: None,
        kind: FunctionKind::Regular,
        return_abi: tir::ReturnAbi::default(),
    }
}

/// A wire key and the field index it selects.
#[derive(Clone, Copy)]
struct Key<'a> {
    bytes: &'a [u8],
    index: i32,
}

/// Emits `lookup` as a decision tree over the key's bytes, so a key costs one
/// walk down the tree rather than one test per declared field.
struct LookupTree<'a> {
    key_slice_type: TypeId,
    byte_ref_type: TypeId,
    option_i32: TypeId,
    span: Span,
    compiler_items: &'a CompilerItems,
    locals: Vec<TirLocal>,
    next_local: u32,
}

impl LookupTree<'_> {
    fn byte_at(&self, pos: usize) -> TirExpr {
        key_get_byte_as_i32_expr(
            local_ref(0, "$key", self.key_slice_type),
            i32_const(pos as i32),
            self.byte_ref_type,
            self.span,
            self.compiler_items,
        )
    }

    fn found(&self, index: i32) -> TirStmt {
        return_stmt(Some(option_some(
            i32_const(index),
            self.option_i32,
            self.compiler_items,
        )))
    }

    fn not_found(&self) -> TirStmt {
        return_stmt(Some(option_none(self.option_i32, self.compiler_items)))
    }

    /// Confirm the positions the walk has not already decided, then report the
    /// field. Falls through when one of them differs.
    fn confirm(&self, key: &Key, decided: &[usize]) -> TirStmt {
        let found = self.found(key.index);
        match self.byte_tests(key, undecided(key.bytes.len(), decided)) {
            Some(condition) => if_stmt(condition, block(vec![found]), None),
            None => found,
        }
    }

    /// The condition testing that `positions` hold `key`'s own bytes. `None`
    /// when `positions` is empty.
    fn byte_tests(&self, key: &Key, positions: impl Iterator<Item = usize>) -> Option<TirExpr> {
        let mut tests = positions.map(|pos| {
            i32_eq(
                self.byte_at(pos),
                i32_const(i32::from(key.bytes[pos])),
                self.span,
            )
        });
        // wasmtime shares `array.get` checks across the gets of one block, up to four.
        std::iter::from_fn(|| {
            tests
                .by_ref()
                .take(4)
                .reduce(|acc, eq| bool_expr(acc, TirBinaryOp::BitAnd, eq, self.span))
        })
        .reduce(|acc, block| bool_expr(acc, TirBinaryOp::And, block, self.span))
    }

    /// Statements that return whichever of `keys` the wire key names, or fall
    /// through. `decided` holds the positions the walk has pinned to one byte.
    fn dispatch(&mut self, keys: &[Key], decided: &mut Vec<usize>) -> Vec<TirStmt> {
        if let [only] = keys {
            return vec![self.confirm(only, decided)];
        }
        assert!(
            keys.iter().all(|k| k.bytes.len() == keys[0].bytes.len()),
            "a subtree stays inside one length bucket: skipping a decided \
             position is sound only because the length branch above pinned it \
             for every key still in play"
        );
        // A position the whole group agrees on costs one test for the group. A
        // leaf would pay it once per key.
        let shared: Vec<usize> = undecided(keys[0].bytes.len(), decided)
            .filter(|&p| keys.iter().all(|k| k.bytes[p] == keys[0].bytes[p]))
            .collect();
        let Some(condition) = self.byte_tests(&keys[0], shared.iter().copied()) else {
            return self.split(keys, decided);
        };
        decided.extend(&shared);
        let body = self.split(keys, decided);
        decided.truncate(decided.len() - shared.len());
        vec![if_stmt(condition, block(body), None)]
    }

    /// Branch `keys` on the byte that tells them apart best.
    fn split(&mut self, keys: &[Key], decided: &mut Vec<usize>) -> Vec<TirStmt> {
        let Some(pos) = split_position(keys, decided) else {
            // Two fields share a wire name, so nothing tells them apart. The
            // first declared wins.
            return keys.iter().map(|k| self.confirm(k, decided)).collect();
        };
        let groups = group_by_byte(keys, pos);
        let name = minted_name("b", pos);
        let local = alloc_named_local(
            &mut self.next_local,
            &mut self.locals,
            Some(name.clone()),
            TypeTable::I32,
            false,
        );
        // Bound to a local rather than read inside each guard: `if_chain_to_match`
        // fuses a run of `if K == <local>` into one `Match`, which lowers to a
        // switch.
        let mut stmts = vec![let_stmt(&name, local, TypeTable::I32, self.byte_at(pos))];
        decided.push(pos);
        for (byte, group) in groups {
            let condition = i32_eq(
                local_ref(local, &name, TypeTable::I32),
                i32_const(i32::from(byte)),
                self.span,
            );
            let mut body = self.dispatch(&group, decided);
            body.push(self.not_found());
            stmts.push(if_stmt(condition, block(body), None));
        }
        decided.pop();
        stmts
    }
}

/// The positions of a `len`-byte key the walk has not pinned to one byte yet.
fn undecided(len: usize, decided: &[usize]) -> impl Iterator<Item = usize> + '_ {
    (0..len).filter(|p| !decided.contains(p))
}

/// The undecided position splitting `keys` into the most groups; ties go to the
/// lowest. `None` when no position splits them, which needs two equal keys.
fn split_position(keys: &[Key], decided: &[usize]) -> Option<usize> {
    undecided(keys[0].bytes.len(), decided)
        .map(|p| (group_by_byte(keys, p).len(), p))
        .filter(|&(groups, _)| groups > 1)
        .max_by_key(|&(groups, p)| (groups, std::cmp::Reverse(p)))
        .map(|(_, p)| p)
}

/// `keys` bucketed by their byte at `pos`. Buckets and contents both keep
/// declaration order.
fn group_by_byte<'a>(keys: &[Key<'a>], pos: usize) -> IndexMap<u8, Vec<Key<'a>>> {
    let mut groups: IndexMap<u8, Vec<Key<'a>>> = IndexMap::default();
    for key in keys {
        groups.entry(key.bytes[pos]).or_default().push(*key);
    }
    groups
}

fn generate_lookup_function(
    type_name: &FqTypeName,
    field_schema_trait: &FqTraitName,
    fields: &[(String, String, TypeId, u32)],
    positional_flags: &[bool],
    key_slice_type: TypeId,
    byte_ref_type: TypeId,
    option_i32: TypeId,
    span: Span,
    compiler_items: &CompilerItems,
) -> TirFunction {
    let mut tree = LookupTree {
        key_slice_type,
        byte_ref_type,
        option_i32,
        span,
        compiler_items,
        locals: vec![param_local("$key", key_slice_type, false)],
        next_local: 1,
    };

    let len_local = alloc_local(&mut tree.next_local, &mut tree.locals, TypeTable::I32);
    let len_expr = byte_slice_len_expr(local_ref(0, "$key", key_slice_type), span, compiler_items);
    let mut stmts = vec![let_stmt("$len", len_local, TypeTable::I32, len_expr)];

    // A positional field is ordinal, never matched by name, so the tree omits
    // it. `positional_at` enumerates it instead.
    let mut by_len: IndexMap<usize, Vec<Key>> = IndexMap::default();
    for (index, (_, wire_name, _, _)) in fields.iter().enumerate() {
        if positional_flags.get(index).copied().unwrap_or(false) {
            continue;
        }
        let key = Key {
            bytes: wire_name.as_bytes(),
            index: index as i32,
        };
        by_len.entry(key.bytes.len()).or_default().push(key);
    }
    // Length roots the tree. It discriminates without reading a byte, and every
    // byte the branches below it read is in range only because it ran first.
    for (len, group) in by_len {
        let condition = i32_eq(
            local_ref(len_local, "$len", TypeTable::I32),
            i32_const(len as i32),
            span,
        );
        let mut body = tree.dispatch(&group, &mut Vec::new());
        body.push(tree.not_found());
        stmts.push(if_stmt(condition, block(body), None));
    }
    stmts.push(tree.not_found());

    field_schema_method_fn(
        type_name,
        field_schema_trait,
        "lookup",
        "$key",
        key_slice_type,
        option_i32,
        tree.locals,
        tree.next_local,
        stmts,
        span,
    )
}

/// `impl FieldSchema for <Type> { fn positional_at(rank: i32) -> Option<i32> }`
/// — the static, per-type ordinal-field matcher. Maps the `rank`-th
/// `#[wire(positional)]` field (in declaration order) to its field index;
/// returns `null` for an out-of-range rank, and for every rank when the type
/// has no positional fields. `positional_flags` is aligned with the deserialize
/// loop's field indices, so the returned index drives the same `field == i`
/// assignment as `lookup`.
fn generate_positional_at_function(
    type_name: &FqTypeName,
    field_schema_trait: &FqTraitName,
    positional_flags: &[bool],
    option_i32: TypeId,
    span: Span,
    compiler_items: &CompilerItems,
) -> TirFunction {
    let locals = vec![param_local("$rank", TypeTable::I32, false)];
    let next_local: u32 = 1;

    let mut stmts = Vec::new();

    // For each positional field (in declaration order), generate:
    //   if $rank == R { return Some(field_index); }
    let mut rank: i32 = 0;
    for (field_index, &is_positional) in positional_flags.iter().enumerate() {
        if !is_positional {
            continue;
        }
        let condition = i32_eq(local_ref(0, "$rank", TypeTable::I32), i32_const(rank), span);
        stmts.push(if_stmt(
            condition,
            block(vec![return_stmt(Some(option_some(
                i32_const(field_index as i32),
                option_i32,
                compiler_items,
            )))]),
            None,
        ));
        rank += 1;
    }
    stmts.push(return_stmt(Some(option_none(option_i32, compiler_items))));

    field_schema_method_fn(
        type_name,
        field_schema_trait,
        "positional_at",
        "$rank",
        TypeTable::I32,
        option_i32,
        locals,
        next_local,
        stmts,
        span,
    )
}

#[cfg(test)]
mod tests {
    use super::NamePolicy;

    /// Ground-truth heck outputs for an edge corpus. `core:serde::apply_case`
    /// (the library port used by reflect-based derivations) must match these
    /// exact strings — the same vectors are asserted in `serde_test.wado`. If
    /// heck changes, this fails first and the Wado vectors are updated in step.
    #[test]
    fn rename_all_edge_corpus_locks_heck_output() {
        let snake = |s: &str| NamePolicy::Snake.apply(s);
        assert_eq!(snake("userID"), "user_id");
        assert_eq!(snake("HTTPStatus"), "http_status");
        assert_eq!(snake("parseHTTP"), "parse_http");
        assert_eq!(snake("IOError"), "io_error");
        assert_eq!(snake("iOS"), "i_os");
        assert_eq!(snake("field2Name"), "field2_name");
        assert_eq!(snake("Apple2Banana"), "apple2_banana");
        assert_eq!(NamePolicy::Camel.apply("HTTPStatus"), "httpStatus");
        assert_eq!(NamePolicy::Pascal.apply("userID"), "UserId");
    }

    #[test]
    fn rename_all_from_snake_field() {
        assert_eq!(NamePolicy::Camel.apply("user_name"), "userName");
        assert_eq!(NamePolicy::Snake.apply("user_name"), "user_name");
        assert_eq!(NamePolicy::Pascal.apply("user_name"), "UserName");
        assert_eq!(NamePolicy::Kebab.apply("user_name"), "user-name");
        assert_eq!(NamePolicy::ScreamingSnake.apply("user_name"), "USER_NAME");
    }

    #[test]
    fn rename_all_from_pascal_case() {
        // PascalCase source, not the snake_case of struct fields.
        assert_eq!(NamePolicy::Kebab.apply("AddRemote"), "add-remote");
        assert_eq!(NamePolicy::Snake.apply("AddRemote"), "add_remote");
        assert_eq!(NamePolicy::Camel.apply("AddRemote"), "addRemote");
        assert_eq!(NamePolicy::Kebab.apply("List"), "list");
    }
}
