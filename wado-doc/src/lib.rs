//! The documentation of a Wado module. A host analyzes the program with
//! [`analyze`], extracts the page's [`DocModule`] from it, and renders that as
//! Markdown.
//!
//! The Markdown is not formatted: Marl does that, and each host runs Marl its
//! own way.

mod dom;
mod extract;
mod render;

use wado_compiler::kiln::InvocationIndex;
use wado_compiler::semantics::{Semantics, semantics_for_world};
use wado_compiler::{CompilerHost, EntryName, check_analyzed};

pub use dom::{
    DocAssocType, DocEffect, DocEnum, DocEnumCase, DocField, DocFlags, DocFlagsMember, DocFunction,
    DocGlobal, DocImplMembers, DocModule, DocPrimitiveType, DocResource, DocStruct, DocTrait,
    DocTraitImpl, DocType, DocVariant, DocVariantCase,
};
pub use extract::{extract_doc, extract_stdlib_doc, stdlib_doc_entry};
pub use render::{render_markdown, render_simple};

/// The analysis of `source`, entered as `entry`, that a page reads to resolve
/// the names its module uses. `None` where the program has an error, which
/// `host` was told of; `has_errors` says whether it was told of any.
pub async fn analyze<H: CompilerHost>(
    source: &str,
    host: &H,
    has_errors: impl FnOnce() -> bool,
    entry: impl Into<EntryName>,
    invocations: InvocationIndex,
) -> Option<Semantics> {
    let mut sem = semantics_for_world(source, host, entry, None, invocations).await;
    if has_errors() {
        return None;
    }
    assert!(
        sem.is_complete(),
        "an analysis that reports no error completes"
    );
    check_analyzed(&mut sem, host).ok()?;
    Some(sem)
}
