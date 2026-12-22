//! Canonical, compiler-internal representation of a Kiln generator invocation.
//!
//! All invocations come from inline `use ... with { generator: ... }` clauses;
//! the manifest no longer declares any. See WEP 2026-04-12 §"Use-site syntax".

use crate::ast::AttrValue;
use crate::hashmap::IndexMap;
use crate::kiln::cache::{encode_options_canonical, encode_written_options};
use crate::kiln::inline::default_output_dir;
use crate::kiln::options_check::CanonicalOptions;
use crate::path::is_cwd_relative;
use crate::remote::{Integrity, is_remote};
use crate::token::Span;
use std::fmt;
use wado_path_pattern::WadoPath;
use wado_path_pattern::wado_path::PathError;

/// The `core:kiln/generator` world FQ name: what a generator package declares
/// in `[world]`, and the target world its source is analyzed under.
pub const GENERATOR_WORLD_FQ: &str = "core:kiln/generator";

/// The parts of a `module:` build-dependency specifier: the
/// `[build-dependencies]` lookup key (`ns:name` or `lib:nick`) and an optional
/// pinned `@version`. The `@` split only applies to a key carrying a `:`.
pub struct SpecParts<'a> {
    pub key: &'a str,
    pub version: Option<&'a str>,
}

/// Parse a `module:` specifier into its [`SpecParts`].
#[must_use]
pub fn parse_spec(spec: &str) -> SpecParts<'_> {
    let (key, version) = match spec.split_once('@') {
        Some((k, v)) if k.contains(':') => (k, Some(v)),
        _ => (spec, None),
    };
    SpecParts { key, version }
}

/// The `[build-dependencies]` lookup key for a `module:` specifier.
#[must_use]
pub fn spec_key(spec: &str) -> &str {
    parse_spec(spec).key
}

/// A folded, NFC-normalized file path relative to the manifest root, or
/// rooted where no relative path reaches it: a file in a module whose own
/// identity is rooted.
///
/// Wrapped to keep cache-key hashing consistent regardless of where the path
/// was typed (manifest vs. inline).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InvocationPath(pub String);

impl InvocationPath {
    /// `raw` folded by its text ([`WadoPath::parse`]), refused where the fold
    /// refuses it. Full NFC normalization happens in [`crate::kiln::cache`] at
    /// cache-key time. A URL is kept as written: its `//` and its trailing `/`
    /// are the server's.
    pub fn parse(raw: &str) -> Result<Self, PathError> {
        if is_remote(raw) {
            return Ok(Self(raw.to_string()));
        }
        WadoPath::parse(raw).map(|path| Self(path.into_string()))
    }

    /// The literal a `use` wrote, as the key its redirect is found by: a `./`
    /// or `../` path folded where it folds, and anything else as written, a
    /// package reference being no path. Whether a relative literal folds alone
    /// says nothing of the path it names joined onto its module (`./C:x` folds
    /// onto `dir/m.wado`), so it is not refused here.
    #[must_use]
    pub fn literal(raw: &str) -> Self {
        is_cwd_relative(raw)
            .then(|| WadoPath::parse(raw).ok())
            .flatten()
            .map_or_else(|| Self(raw.to_string()), |path| Self(path.into_string()))
    }

    /// [`Self::parse`] on a path the caller knows folds: one the compiler
    /// built, or one already read where a refusal is reported.
    #[must_use]
    pub fn normalize(raw: &str) -> Self {
        Self::parse(raw).expect("the path was checked where it was read")
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InvocationPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One supplementary input of an invocation: its path, the `type` the use
/// site gave it, which says how the generator reads it, and the `integrity`
/// pinning a remote one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvocationInput {
    pub path: InvocationPath,
    pub use_type: Option<String>,
    pub integrity: Option<Integrity>,
}

/// Where a generator invocation was declared in the source tree.
///
/// Never part of the cache key. `(module, source)` is the redirect key the
/// loader looks an import up by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclSite {
    /// Relative path of the Wado file containing the inline `with` clause.
    pub module: String,
    /// The literal `from "<source>"` this clause wrote, only normalized. The
    /// loader matches it unresolved, so it stays frame-independent: two modules
    /// may reach one schema by different spellings.
    pub source: InvocationPath,
    /// Synthesized id derived from the canonical invocation tuple.
    pub synthetic_id: String,
}

impl fmt::Display for DeclSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (inline: {})", self.module, self.synthetic_id)
    }
}

/// A reference to the generator module source.
///
/// Comes from the `module: "..."` string at the inline `with` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeneratorModule {
    /// A `[build-dependencies]` specifier — an open coordinate
    /// (`"ns:name[@version]"`) or a `"lib:nickname"` indirection. Resolved by
    /// the host against
    /// `[build-dependencies]`, dispatching on the matched entry's source: a
    /// path entry is rewritten to [`GeneratorModule::LocalPath`] (compiled from
    /// source) before it reaches the provider; a registry entry is pulled as a
    /// prebuilt component. Bare names are rejected at lowering.
    Spec(GeneratorSpec),
    /// Resolved local path, already joined against the consuming file's directory.
    LocalPath(InvocationPath),
}

impl GeneratorModule {
    /// The generator's name as the use site wrote it, before any host rewrite.
    #[must_use]
    pub fn as_written(&self) -> String {
        match self {
            Self::Spec(s) => s.spec.clone(),
            Self::LocalPath(p) => p.as_str().to_string(),
        }
    }
}

/// A `[build-dependencies]` specifier plus any inline registry source supplied
/// at the `use` site for single-file mode (no `wado.toml`). The compiler stores
/// the fields opaquely; the host resolves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratorSpec {
    /// The specifier string (`ns:name[@ver]` or `lib:nick`).
    pub spec: String,
    /// Inline semver requirement (`generator.version`); single-file only.
    pub version: Option<String>,
    /// Inline registry URL (`generator.registry`); single-file only.
    pub registry: Option<String>,
    /// The lock id of the generator the host resolved this clause to, through
    /// the manifest of the package writing it; the host runs that pin and reads
    /// no manifest again.
    pub pin: Option<String>,
}

impl From<&str> for GeneratorSpec {
    /// A plain specifier with no inline source (the common case).
    fn from(spec: &str) -> Self {
        spec.to_string().into()
    }
}

impl From<String> for GeneratorSpec {
    fn from(spec: String) -> Self {
        Self {
            spec,
            version: None,
            registry: None,
            pin: None,
        }
    }
}

impl GeneratorSpec {
    /// A stable identity string. With no inline source it is just the specifier
    /// (so the common case keeps a clean `ns:name@ver` identity); an inline
    /// registry/version is folded in so two clauses with the same specifier but
    /// a different inline source resolve to distinct generators.
    #[must_use]
    pub fn identity(&self) -> String {
        let source = match (&self.version, &self.registry) {
            (None, None) => self.spec.clone(),
            (v, r) => format!(
                "{}|{}|{}",
                self.spec,
                v.as_deref().unwrap_or(""),
                r.as_deref().unwrap_or(""),
            ),
        };
        match &self.pin {
            Some(pin) => format!("{source}|{pin}"),
            None => source,
        }
    }
}

/// Compiler-internal canonical form of a Kiln generator invocation.
///
/// Two [`Invocation`]s are considered equivalent — and may be deduplicated by
/// [`crate::kiln::plan`] — iff their `module`, `from`, `inputs`, `output_dir`
/// and `options_canonical` are byte-equal.
#[derive(Debug, Clone)]
pub struct Invocation {
    /// Every clause that declared this invocation: agreeing clauses collapse so
    /// the generator runs once, and each keeps the site its own redirect is
    /// keyed by. Non-empty; the first is what diagnostics name.
    pub decl_sites: Vec<DeclSite>,
    pub module: GeneratorModule,
    /// How the use site named the generator, handed to it as `Request.module`:
    /// a specifier verbatim, or a path from the root of the clause's package.
    pub invoked_as: String,
    /// The clause's package, as [`ClausePackage::name`] names it. Every local
    /// path the invocation names is named from that package's root, and
    /// `located` says where it lies.
    pub package: String,
    /// The use site's `type` beside `generator`, handed to it as the primary
    /// input's `type`.
    pub use_type: Option<String>,
    /// Primary schema file, resolved relative to the declaring `.wado` file
    /// and named from the root of [`Self::package`]. Drives input loading, the
    /// cache key, and the default `output_dir`. A URL where the primary is
    /// remote.
    pub from: InvocationPath,
    /// The use site's `integrity` beside `generator`: what the part of a remote
    /// `from` the generator reads hashes to.
    pub integrity: Option<Integrity>,
    /// Supplementary schema files, resolved relative to the declaring `.wado`
    /// file, preserving declaration order.
    pub inputs: Vec<InvocationInput>,
    /// Where each local file the invocation names is read, as the walk's root
    /// spells it, by the path or package reference (`ns:pkg@ver/path`) naming
    /// it. One spelling for both is what lets a path and a reference to one
    /// file be compared.
    /// Excluded from [`Invocation::identity_tuple`], which must not depend on
    /// where a dependency's checkout lies.
    pub located: IndexMap<InvocationPath, String>,
    /// Resolved output directory (default: `build/kiln/<synthesized-id>`).
    pub output_dir: InvocationPath,
    /// Validated, typed options for this invocation. Crosses to the generator
    /// as a typed WIT argument (the host builds a Component-Model value from
    /// it); its canonical byte encoding ([`Self::options_canonical`]) feeds the
    /// invocation cache key. Empty until the driver's typed-encode pass knows
    /// the generator's `OptionsDescriptor`.
    pub options: CanonicalOptions,
    /// Raw `options` `AttrValue` recovered from the inline
    /// `with { generator: { options: { ... } } }` clause. Stashed so the
    /// driver's typed-encode pass can re-validate against the generator's
    /// `OptionsDescriptor` once it becomes available without re-reading or
    /// re-parsing the source. `None` when no `options` clause was supplied.
    /// [`Invocation::identity_tuple`] reads it, since `options` may not be typed yet.
    pub raw_options: Option<AttrValue>,
    /// Span of the inline `options:` key, or of the whole `use` clause when
    /// the clause wrote none: what the driver blames when it re-validates
    /// `raw_options`, long after the AST is gone. Diagnostics only; excluded
    /// from [`Invocation::identity_tuple`].
    pub options_span: Span,
}

impl Invocation {
    /// The site diagnostics name. Every site shares the synthesized id, which
    /// is derived from the identity tuple.
    ///
    /// # Panics
    /// If `decl_sites` is empty, which construction forbids.
    #[must_use]
    pub fn decl_site(&self) -> &DeclSite {
        self.decl_sites
            .first()
            .expect("an invocation has at least one declaring site")
    }

    /// Write into the consuming build's tree, whatever `output_dir` the clause
    /// gives: a clause of another package never writes to that package's.
    pub fn write_into_consumer(&mut self) {
        self.output_dir = default_output_dir(&self.decl_site().synthetic_id);
    }

    /// Every file the generator reads, primary first, each with its `type` and
    /// pin. This is the order a probe answers in and the order extents are
    /// recorded in.
    pub fn files(
        &self,
    ) -> impl Iterator<Item = (&InvocationPath, Option<&String>, Option<Integrity>)> {
        std::iter::once((&self.from, self.use_type.as_ref(), self.integrity)).chain(
            self.inputs
                .iter()
                .map(|input| (&input.path, input.use_type.as_ref(), input.integrity)),
        )
    }

    /// Where the file the invocation names `path` is read: a local file where
    /// it lies, a URL as named.
    #[must_use]
    pub fn read_path<'a>(&'a self, path: &'a InvocationPath) -> &'a str {
        self.located.get(path).map_or(path.as_str(), String::as_str)
    }

    /// A path both invocations name that lies in a different place for each:
    /// two checkouts claiming one coordinate, since a local path lies where it
    /// says.
    #[must_use]
    pub fn located_apart(&self, other: &Self) -> Option<&InvocationPath> {
        self.located
            .iter()
            .find(|&(reference, at)| other.located.get(reference).is_some_and(|o| o != at))
            .map(|(reference, _)| reference)
    }

    /// Canonical byte encoding of [`Self::options`], for the invocation cache
    /// key. Nothing decodes it.
    #[must_use]
    pub fn options_canonical(&self) -> Vec<u8> {
        encode_options_canonical(&self.options)
    }

    /// The tuple used for dedup and cycle detection.
    ///
    /// Does not include `decl_sites`: clauses with identical invocation tuples
    /// merge into one invocation, wherever they were written.
    #[must_use]
    pub fn identity_tuple(
        &self,
    ) -> (
        &GeneratorModule,
        &str,
        Option<&str>,
        &str,
        Option<Integrity>,
        &[InvocationInput],
        &str,
        Vec<u8>,
        &str,
    ) {
        (
            &self.module,
            &self.invoked_as,
            self.use_type.as_deref(),
            self.from.as_str(),
            self.integrity,
            self.inputs.as_slice(),
            self.output_dir.as_str(),
            encode_written_options(self.raw_options.as_ref()),
            &self.package,
        )
    }
}

/// The package a clause is written in: where its root lies, which its paths
/// are named from, and what names it in the clause's identity.
#[derive(Debug, Clone, Copy)]
pub struct ClausePackage<'a> {
    /// The package root, spelled from the walk's root and normalized; empty
    /// for the walk's own package and for no package.
    pub root: &'a str,
    /// The manifest root, absolute, which `root` and the paths of a clause are
    /// spelled from: a path leaving `root` through a `..` is named through the
    /// directories this holds. Empty only where `root` is.
    pub manifest_dir: &'a str,
    /// The package's coordinate, or where it has none, its root: a name that
    /// does not depend on where a checkout lies wherever one exists. Empty for
    /// the walk's own package, whose clauses keep the ids they had.
    pub name: &'a str,
}

impl ClausePackage<'_> {
    /// The walk's own package, and the modules in no package.
    pub const OWN: Self = Self {
        root: "",
        manifest_dir: "",
        name: "",
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiln::options_check::CanonicalOptions;
    use crate::token::Span;

    #[test]
    fn parse_spec_splits_version() {
        let bare = parse_spec("wado-lang:gale");
        assert_eq!(bare.key, "wado-lang:gale");
        assert_eq!(bare.version, None);

        let versioned = parse_spec("wado-lang:gale@0.0.9");
        assert_eq!(versioned.key, "wado-lang:gale");
        assert_eq!(versioned.version, Some("0.0.9"));

        let nick = parse_spec("lib:gen");
        assert_eq!(nick.key, "lib:gen");
        assert_eq!(nick.version, None);
    }

    #[test]
    fn a_path_folds_by_its_text() {
        assert_eq!(InvocationPath::normalize("foo/./bar").as_str(), "./foo/bar");
        assert_eq!(
            InvocationPath::normalize("C:/pkg/./g.wado").as_str(),
            "C:/pkg/g.wado"
        );
        assert!(InvocationPath::parse("./C:g.wado").is_err());
    }

    #[test]
    fn a_url_is_kept_as_written() {
        let url = "https://huggingface.co/o/m/resolve/0123//model.onnx/";
        assert_eq!(InvocationPath::normalize(url).as_str(), url);
    }

    #[test]
    fn decl_site_display_inline() {
        let site = DeclSite {
            module: "main.wado".to_string(),
            source: InvocationPath::normalize("./s.proto"),
            synthetic_id: "kiln-deadbeef".to_string(),
        };
        assert_eq!(format!("{site}"), "main.wado (inline: kiln-deadbeef)");
    }

    #[test]
    fn identity_tuple_ignores_decl_site() {
        let inv_a = Invocation {
            decl_sites: vec![DeclSite {
                module: "a.wado".to_string(),
                source: InvocationPath::normalize("./s.proto"),
                synthetic_id: "kiln-aaaa".to_string(),
            }],
            module: GeneratorModule::Spec("ns:x@1.0.0".into()),
            invoked_as: "ns:x@1.0.0".to_string(),
            package: String::new(),
            use_type: None,
            from: InvocationPath::normalize("s.proto"),
            integrity: None,
            inputs: vec![],
            located: IndexMap::default(),
            output_dir: InvocationPath::normalize("build/kiln/a"),
            options: CanonicalOptions::default(),
            raw_options: None,
            options_span: Span::default(),
        };
        let inv_b = Invocation {
            decl_sites: vec![DeclSite {
                module: "b.wado".to_string(),
                source: InvocationPath::normalize("./s.proto"),
                synthetic_id: "kiln-bbbb".to_string(),
            }],
            ..inv_a.clone()
        };
        assert_eq!(inv_a.identity_tuple(), inv_b.identity_tuple());
    }
}
