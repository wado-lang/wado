//! What a page says, as data: one struct per kind of item. It serializes as
//! `wado doc --format json` prints it.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DocModule {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub synopsis: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub traits: Vec<DocTrait>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub structs: Vec<DocStruct>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<DocType>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub globals: Vec<DocGlobal>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub enums: Vec<DocEnum>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<DocVariant>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<DocFlags>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<DocEffect>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<DocResource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<DocFunction>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub primitive_types: Vec<DocPrimitiveType>,
}

/// What the `impl` blocks on a type declare. Every kind of type carries one,
/// so no kind can leave its methods off the page.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DocImplMembers {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub constants: Vec<DocFunction>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<DocFunction>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trait_impls: Vec<DocTraitImpl>,
}

impl DocImplMembers {
    pub(crate) fn is_empty(&self) -> bool {
        self.constants.is_empty() && self.methods.is_empty() && self.trait_impls.is_empty()
    }

    /// What the inherent blocks declare: the constants, then the methods.
    pub fn inherent(&self) -> impl Iterator<Item = &DocFunction> {
        self.constants.iter().chain(&self.methods)
    }

    /// The inherent members, then each trait impl's methods.
    pub fn functions(&self) -> impl Iterator<Item = &DocFunction> {
        self.inherent()
            .chain(self.trait_impls.iter().flat_map(|ti| &ti.methods))
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.constants.extend(other.constants);
        self.methods.extend(other.methods);
        self.trait_impls.extend(other.trait_impls);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DocPrimitiveType {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(flatten)]
    pub impls: DocImplMembers,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocTrait {
    pub name: String,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub associated_types: Vec<DocAssocType>,
    pub methods: Vec<DocFunction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocAssocType {
    /// As declared: `affine type Buf<E: Elem>: Len`.
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocStruct {
    pub name: String,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    pub fields: Vec<DocField>,
    pub has_private_fields: bool,
    #[serde(flatten)]
    pub impls: DocImplMembers,
}

impl DocStruct {
    /// The signature without its fields: `pub struct Pair<T>`.
    #[must_use]
    pub fn head(&self) -> &str {
        before_body(&self.signature)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DocTraitImpl {
    pub signature: String,
    pub methods: Vec<DocFunction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocField {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocFunction {
    pub name: String,
    pub signature: String,
    /// The declaration's attributes, rendered as written. Beside the signature
    /// rather than in it: a signature is one line, and a reader wants both.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<String>,
    /// The `contract` clauses, one line of source each: what a caller owes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocType {
    pub name: String,
    /// `None` for a type the compiler builds, which has no base.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_type: Option<String>,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(flatten)]
    pub impls: DocImplMembers,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocGlobal {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub mutable: bool,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocEnum {
    pub name: String,
    pub signature: String,
    pub cases: Vec<DocEnumCase>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(flatten)]
    pub impls: DocImplMembers,
}

impl DocEnum {
    /// The signature without its cases: `pub enum Color`.
    #[must_use]
    pub fn head(&self) -> &str {
        before_body(&self.signature)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DocEnumCase {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocVariant {
    pub name: String,
    pub signature: String,
    pub cases: Vec<DocVariantCase>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(flatten)]
    pub impls: DocImplMembers,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocVariantCase {
    pub name: String,
    /// The case as declared: `Some(T)`, or `None` with no payload.
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocEffect {
    pub name: String,
    pub signature: String,
    pub methods: Vec<DocFunction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocResource {
    pub name: String,
    pub signature: String,
    /// The operations the resource declares; its `impl` blocks are `impls`.
    pub operations: Vec<DocFunction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(flatten)]
    pub impls: DocImplMembers,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocFlags {
    pub name: String,
    pub signature: String,
    pub members: Vec<DocFlagsMember>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(flatten)]
    pub impls: DocImplMembers,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocFlagsMember {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

fn before_body(signature: &str) -> &str {
    signature
        .split_once(" { ")
        .map_or(signature, |(head, _)| head)
}
