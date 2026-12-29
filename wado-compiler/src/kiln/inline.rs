//! Inline-invocation collection for `use ... with { generator: { ... } }`. Every
//! Kiln invocation is declared at its import site, never in the manifest, so
//! this walks the parsed [`UseDecl`]s and builds [`crate::kiln::Invocation`]s
//! ahead of [`crate::kiln::plan::build_plan`]. Identical clauses merge; two
//! sharing `from` but disagreeing elsewhere produce a diagnostic on both spans.

use sha2::{Digest, Sha256};

use crate::ast::{AttrEntry, AttrObject, AttrValue, ImportAttributes, Module, UseDecl, attr_value};
use crate::compiler_host::{Code, Diagnostic, Severity};
use crate::hashmap::IndexMap;
use crate::module_path::{
    is_package_namespace, relative_from, resolve_module_path, split_exported_file,
};
use crate::path::is_cwd_relative;
use crate::remote::{Integrity, is_remote, pin_of, url_fault};
use wado_path_pattern::WadoPath;
use wado_path_pattern::wado_path::PathError;

use super::cache::{encode_written_options, hex_digest};
use super::invocation::{
    ClausePackage, DeclSite, GeneratorModule, Invocation, InvocationInput, InvocationPath,
    SpecParts, parse_spec,
};
use super::options_check::{CanonicalOptions, clause_error};

/// Default output-directory prefix for inline invocations: each clause lands
/// under `build/kiln/<synthetic_id>` unless it declares its own `output_dir`.
pub const DEFAULT_INLINE_OUTPUT_DIR_PREFIX: &str = "build/kiln";

/// Where the clause named `synthetic_id` writes when it declares no
/// `output_dir`.
#[must_use]
pub fn default_output_dir(synthetic_id: &str) -> InvocationPath {
    InvocationPath::normalize(&format!(
        "{DEFAULT_INLINE_OUTPUT_DIR_PREFIX}/{synthetic_id}"
    ))
}

/// The fields a `generator` object may carry.
const GENERATOR_FIELDS: [&str; 6] = [
    "module",
    "version",
    "registry",
    "options",
    "inputs",
    "output_dir",
];

/// Elaborator-side lookup table redirecting a `use ... from "<from>"` that
/// matches an inline Kiln invocation's primary source to the generated entry
/// module. Built once per compilation unit, after the pipeline populates
/// `build/kiln/…`, or in consume-only mode from the lockfile's `output.entry`
/// path. Keyed by `(declaring_file, from_path)`, both normalized.
#[derive(Debug, Default, Clone)]
pub struct InvocationIndex {
    /// Entries mapping `(decl_file, from_path)` → entry module URI. The URI
    /// is an opaque resource identifier (typically a `file:` URI
    /// produced by the CLI pipeline) that the loader hands verbatim to
    /// `CompilerHost::load_source` — it is not normalized as a path.
    entries: IndexMap<(String, String), String>,
}

impl InvocationIndex {
    /// Create an empty index.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: IndexMap::default(),
        }
    }

    /// Record that a `use ... from "<from>"` inside `decl_file` redirects to
    /// `entry_uri`. Both keys are normalized for matching; `entry_uri` is
    /// stored opaquely.
    ///
    /// Silently overwrites a prior entry with the same key. The caller is
    /// responsible for keeping the set of recorded invocations conflict-free
    /// (see [`collect_inline_invocations`]).
    pub fn insert(&mut self, decl_file: &str, from: &str, entry_uri: &str) {
        let from = InvocationPath::literal(from).0;
        self.entries
            .insert((decl_file.to_string(), from), entry_uri.to_string());
    }

    /// Record `entry_uri` for every module that declared `invocation`, each
    /// under the literal that module wrote.
    pub fn insert_invocation(&mut self, invocation: &Invocation, entry_uri: &str) {
        for site in &invocation.decl_sites {
            self.insert(&site.module, site.source.as_str(), entry_uri);
        }
    }

    /// Record every redirect of `other`, over any of this index's.
    pub fn extend(&mut self, other: InvocationIndex) {
        self.entries.extend(other.entries);
    }

    /// Look up the entry URI for a `(decl_file, from)` pair. Returns the
    /// opaque URI of the entry module, or `None` if no invocation
    /// matches.
    #[must_use]
    pub fn redirect(&self, decl_file: &str, from: &str) -> Option<&str> {
        let from = InvocationPath::literal(from).0;
        self.entries
            .get(&(decl_file.to_string(), from))
            .map(String::as_str)
    }

    /// Returns `true` when no invocations have been recorded. Consumers
    /// (e.g. the elaborator) can short-circuit the redirect check.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterate over recorded entries as `(decl_file, from, entry_uri)`.
    ///
    /// For tooling that runs generators against a file's real path but then
    /// resolves that file under a different module identity (e.g. the
    /// synthetic entry of a `wado query --symbol` request): read the entries
    /// out, rewrite `decl_file` to the identity the loader will use, and
    /// rebuild a fresh index with [`insert`](Self::insert).
    pub fn entries(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.entries
            .iter()
            .map(|((decl, from), uri)| (decl.as_str(), from.as_str(), uri.as_str()))
    }
}

/// A file a dependency exports, as a clause names it: the package reference
/// the invocation's identity holds (`ns:pkg@ver/path`), and where it is read,
/// spelled as a module's key is, so it lies where a local path does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedInput {
    pub reference: String,
    pub path: String,
}

/// Resolves a clause's `"<package>/<file>"` path, given the module declaring
/// the clause as `modules` keys it, the package and the file, or says why the
/// module reaches no such file.
pub type ExportedFiles<'a> = &'a dyn Fn(&str, &str, &str) -> Result<ExportedInput, String>;

/// Whether a `./` or `../` path a clause writes stays in the package of the
/// module declaring the clause, given that module as `modules` keys it, or why
/// it does not.
pub type OwnFiles<'a> = &'a dyn Fn(&str, &str) -> Result<(), String>;

/// How the clauses of a walk's modules reach files.
#[derive(Clone, Copy)]
pub struct ClauseFiles<'a> {
    pub exported: ExportedFiles<'a>,
    pub own: OwnFiles<'a>,
}

/// Scan every `UseDecl` in `modules` for an inline `with { generator: { … } }`
/// clause and lower it to a canonical [`Invocation`], with `options` left for
/// the driver to type once the generator is known.
///
/// Every module in `modules` is of `package`: what a clause names, it names
/// from that package's root. `manifest_dir` is where the manifest root lies,
/// absolute: a path leaving the package's root through a `..` is named through
/// the directories it holds. It is read only where `package` is not the
/// build's own.
///
/// Returns what lowered alongside the diagnostics, so one malformed clause
/// costs its own invocation and no other. A batch build refuses to proceed on
/// an `Error`; an editor keeps the redirects it has.
pub fn collect_inline_invocations<'a, I>(
    modules: I,
    files: ClauseFiles<'_>,
    manifest_root: &str,
    manifest_dir: &str,
    package: &ClausePackage,
) -> (Vec<Invocation>, Vec<Diagnostic>)
where
    I: IntoIterator<Item = (&'a str, &'a Module)>,
{
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut by_tuple: IndexMap<String, Invocation> = IndexMap::default();

    for (module_path, module) in modules {
        for use_decl in module.use_decls() {
            let Some(attrs) = use_decl.attributes.as_ref().filter(|a| a.is_generated()) else {
                continue;
            };

            let clause = Clause {
                module_path,
                manifest_root,
                manifest_dir,
                package,
                use_decl,
                files,
            };
            match lower_inline(&clause, attrs) {
                Ok(invocation) => {
                    let tuple_key = identity_key(&invocation);
                    if let Some(existing) = by_tuple.get_mut(&tuple_key) {
                        if let Some(reference) = existing.located_apart(&invocation) {
                            diagnostics.push(use_error(
                                module_path,
                                use_decl,
                                located_apart_message(reference, existing, &invocation),
                            ));
                            continue;
                        }
                        let site = invocation.decl_site().clone();
                        if !existing.decl_sites.contains(&site) {
                            existing.decl_sites.push(site);
                        }
                        continue;
                    }
                    if let Some(prior) = disagreeing(by_tuple.values(), &invocation) {
                        diagnostics.push(use_error(
                            module_path,
                            use_decl,
                            disagree_message(prior, &invocation),
                        ));
                        continue;
                    }
                    by_tuple.insert(tuple_key, invocation);
                }
                Err(mut errs) => diagnostics.append(&mut errs),
            }
        }
    }

    (by_tuple.into_iter().map(|(_, v)| v).collect(), diagnostics)
}

/// The refusal of two clauses of one package that read one `from` but disagree
/// elsewhere, naming the file as each clause does.
fn disagree_message(first: &Invocation, second: &Invocation) -> String {
    let [first, second] = [first, second].map(Invocation::decl_site);
    format!(
        "kiln: two inline generator clauses disagree over one file, \
         `from \"{}\"` in {} and `from \"{}\"` in {}",
        first.source, first.module, second.source, second.module,
    )
}

/// The invocation of `invocations` of `invocation`'s package that reads its
/// primary file but disagrees elsewhere: the two cannot both generate it. One
/// file may be named two ways, by a path and by a package reference, so the
/// file read is compared, not its name.
#[must_use]
pub fn disagreeing<'a>(
    invocations: impl IntoIterator<Item = &'a Invocation>,
    invocation: &Invocation,
) -> Option<&'a Invocation> {
    let file = invocation.read_path(&invocation.from);
    invocations.into_iter().find(|other| {
        other.package == invocation.package
            && other.read_path(&other.from) == file
            && other.identity_tuple() != invocation.identity_tuple()
    })
}

/// The file `invocation` reads first, as its clause names it.
#[must_use]
pub fn primary_from(invocation: &Invocation) -> String {
    invocation.from.as_str().to_string()
}

/// The refusal of `second`, which [`disagreeing`] found `first` for.
#[must_use]
pub fn disagreement(first: &Invocation, second: &Invocation) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        code: Code::Log,
        message: disagree_message(first, second),
        span: None,
    }
}

/// The refusal of two clauses naming one package reference that lies in two
/// places.
#[must_use]
pub fn located_apart_message(
    reference: &InvocationPath,
    first: &Invocation,
    second: &Invocation,
) -> String {
    format!(
        "kiln: `{reference}` names two files, `{}` (first in {}) and `{}` (second in {}): \
         two checkouts claim one package",
        first.read_path(reference),
        first.decl_site().module,
        second.read_path(reference),
        second.decl_site().module,
    )
}

/// One generated import: the module declaring it, the manifest root its paths
/// are read from and where that lies, the package whose root they are named
/// from, the `use`, and how a `"<package>/<file>"` path resolves.
struct Clause<'a> {
    module_path: &'a str,
    manifest_root: &'a str,
    manifest_dir: &'a str,
    package: &'a ClausePackage,
    use_decl: &'a UseDecl,
    files: ClauseFiles<'a>,
}

/// Lower the clause of one generated import (`attrs` names a `generator`) to
/// its invocation, or every error the clause carries.
fn lower_inline(
    clause: &Clause<'_>,
    attrs: &ImportAttributes,
) -> Result<Invocation, Vec<Diagnostic>> {
    let Clause {
        module_path,
        use_decl,
        ..
    } = *clause;
    let mut errors: Vec<Diagnostic> = Vec::new();
    let mut located = IndexMap::default();

    for (key, entry) in &attrs.entries {
        if ![
            ImportAttributes::GENERATOR,
            ImportAttributes::TYPE,
            ImportAttributes::INTEGRITY,
        ]
        .contains(&key.as_str())
        {
            errors.push(clause_error(
                module_path,
                &entry.key_span,
                format!(
                    "kiln: unknown key `{key}` beside `generator`; a generated import's \
                     `with` holds `generator`, and may hold `type` and `integrity`"
                ),
            ));
        }
    }
    let use_type = match attrs.entries.get(ImportAttributes::TYPE) {
        None => None,
        Some(AttrEntry {
            value: AttrValue::String(t),
            ..
        }) => Some(t.value.clone()),
        Some(entry) => {
            errors.push(clause_error(
                module_path,
                &entry.key_span,
                format!("kiln: `type` must be a string, got {}", entry.value.kind()),
            ));
            None
        }
    };
    let generator = &attrs.entries[ImportAttributes::GENERATOR];
    let Some(cfg) = generator.value.as_object() else {
        errors.push(clause_error(
            module_path,
            &generator.key_span,
            format!(
                "kiln: `generator` must be an object, got {}",
                generator.value.kind()
            ),
        ));
        return Err(errors);
    };
    let [other_fields @ .., last_field] = GENERATOR_FIELDS;
    for (key, entry) in cfg {
        if !GENERATOR_FIELDS.contains(&key.as_str()) {
            errors.push(clause_error(
                module_path,
                &entry.key_span,
                format!(
                    "kiln: unknown `generator` field `{key}`; the fields are `{}`, and \
                     `{last_field}`",
                    other_fields.join("`, `"),
                ),
            ));
        }
    }

    // `module` accepts the same module-specifier shape as a `use ...
    // from "<source>"` clause:
    //   - "./..." / "../..." → relative path resolved against the
    //     importing file (same as a regular `use`).
    //   - "<ns>:<name>[@<ver>]" → registry / stdlib namespace spec.
    // Anything else is rejected. The author is already writing
    // path-relative imports a few characters earlier
    // (`use ... from "./schema.g4"`), so the inline `module` field
    // follows the same rule.
    let module = match attr_value(cfg, "module") {
        Some(AttrValue::String(s)) => lower_module_specifier(clause, s, &mut errors),
        Some(other) => {
            errors.push(use_error(
                module_path,
                use_decl,
                format!(
                    "kiln: `generator.module` must be a module specifier string \
                     (\"./path/to/generator.wado\" or \"ns:name@ver\"), got {}",
                    other.kind(),
                ),
            ));
            None
        }
        None => {
            errors.push(use_error(
                module_path,
                use_decl,
                "kiln: inline `with { generator: {...} }` requires a `module` field".to_string(),
            ));
            None
        }
    };

    // `version` / `registry` supply a registry generator's source inline (single-
    // file mode, no `wado.toml`). They attach only to a specifier `module`; a
    // relative-path `module` rejects them.
    let inline_version = optional_source_string("version", cfg, module_path, use_decl, &mut errors);
    let inline_registry =
        optional_source_string("registry", cfg, module_path, use_decl, &mut errors);
    let module = match module {
        Some(GeneratorModule::Spec(mut s)) => {
            s.version = inline_version;
            s.registry = inline_registry;
            Some(GeneratorModule::Spec(s))
        }
        other => {
            if inline_version.is_some() || inline_registry.is_some() {
                errors.push(use_error(
                    module_path,
                    use_decl,
                    "kiln: `generator.version` / `generator.registry` apply only to a \
                     `[build-dependencies]` specifier `module`, not a relative path"
                        .to_string(),
                ));
            }
            other
        }
    };

    // The literal source string keys the loader redirect (frame-independent);
    // `from` is the same path resolved relative to the declaring file.
    let from = resolve_source(clause, &use_decl.source, "from", &mut located, &mut errors);
    let source = InvocationPath::literal(&use_decl.source);
    let integrity = from.as_ref().and_then(|from| {
        lower_pin(
            attrs
                .entries
                .get(ImportAttributes::INTEGRITY)
                .map(|e| &e.value),
            from,
            ImportAttributes::INTEGRITY,
            &mut |message| errors.push(use_error(module_path, use_decl, message)),
        )
    });
    let inputs = match attr_value(cfg, "inputs") {
        None => Vec::new(),
        Some(AttrValue::Array(items)) => items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let field = format!("generator.inputs[{i}]");
                lower_input(clause, &field, &item.value, &mut located, &mut errors)
            })
            .collect(),
        Some(other) => {
            errors.push(use_error(
                module_path,
                use_decl,
                format!(
                    "kiln: `generator.inputs` must be an array of paths, got {}",
                    other.kind(),
                ),
            ));
            Vec::new()
        }
    };

    let options_entry = cfg.get("options");
    let options_span = options_entry.map_or(use_decl.span, |entry| entry.key_span);

    let output_dir_override = match attr_value(cfg, "output_dir") {
        None => None,
        Some(AttrValue::String(_)) if is_remote(module_path) => {
            errors.push(use_error(
                module_path,
                use_decl,
                "kiln: a remote module's clause writes into the build's own tree, so it \
                 names no `generator.output_dir`"
                    .to_string(),
            ));
            None
        }
        Some(AttrValue::String(s)) => {
            resolve_or_reject(clause, s, "generator.output_dir", &mut errors)
        }
        Some(other) => {
            errors.push(use_error(
                module_path,
                use_decl,
                format!(
                    "kiln: `generator.output_dir` must be a string, got {}",
                    other.kind(),
                ),
            ));
            None
        }
    };

    if !errors.is_empty() {
        return Err(errors);
    }
    let module = module.expect("module was validated above");
    let from = from.expect("a rejected `from` is an error");

    let invoked_as = match &module {
        GeneratorModule::LocalPath(path) => clause.named(path).as_str().to_string(),
        GeneratorModule::Spec(_) => module.as_written(),
    };
    let written_options = encode_written_options(options_entry.map(|entry| &entry.value));
    let digest = clause_digest(
        &module_key(&module, &invoked_as),
        use_type.as_deref(),
        from.as_str(),
        &inputs,
        None,
        &written_options,
        &clause.package.name,
    );
    let synthetic_id = format!("kiln-{}", &digest[..16]);

    let output_dir = output_dir_override.unwrap_or_else(|| default_output_dir(&synthetic_id));

    Ok(Invocation {
        decl_sites: vec![DeclSite {
            module: module_path.to_string(),
            source,
            synthetic_id,
        }],
        invoked_as,
        package: clause.package.name.clone(),
        module,
        use_type,
        from,
        integrity,
        inputs,
        located,
        output_dir,
        options: CanonicalOptions::default(),
        raw_options: options_entry.map(|entry| entry.value.clone()),
        options_span,
    })
}

/// One `generator.inputs` element: a path, or `{ path, type, integrity }`
/// naming how the generator reads it and pinning a remote one.
fn lower_input(
    clause: &Clause<'_>,
    field: &str,
    value: &AttrValue,
    located: &mut IndexMap<InvocationPath, String>,
    errors: &mut Vec<Diagnostic>,
) -> Option<InvocationInput> {
    let Clause {
        module_path,
        use_decl,
        ..
    } = *clause;
    let mut error = |message: String| errors.push(use_error(module_path, use_decl, message));
    let (path, use_type, pin) = match value {
        AttrValue::String(path) => (path, None, None),
        AttrValue::Object(fields) => {
            for key in fields.keys() {
                if !["path", ImportAttributes::TYPE, ImportAttributes::INTEGRITY]
                    .contains(&key.as_str())
                {
                    error(format!(
                        "kiln: unknown `{field}` field `{key}`; the fields are `path`, `type`, \
                         and `integrity`"
                    ));
                }
            }
            let use_type = match attr_value(fields, ImportAttributes::TYPE) {
                None => None,
                Some(AttrValue::String(t)) => Some(t.value.clone()),
                Some(other) => {
                    error(format!(
                        "kiln: `{field}.type` must be a string, got {}",
                        other.kind()
                    ));
                    None
                }
            };
            match attr_value(fields, "path") {
                Some(AttrValue::String(path)) => (
                    path,
                    use_type,
                    attr_value(fields, ImportAttributes::INTEGRITY),
                ),
                Some(other) => {
                    error(format!(
                        "kiln: `{field}.path` must be a string, got {}",
                        other.kind()
                    ));
                    return None;
                }
                None => {
                    error(format!("kiln: `{field}` names no `path`"));
                    return None;
                }
            }
        }
        other => {
            error(format!(
                "kiln: `{field}` must be a path or `{{ path, type }}`, got {}",
                other.kind()
            ));
            return None;
        }
    };
    let path = resolve_source(clause, path, field, located, errors)?;
    let integrity = lower_pin(pin, &path, &format!("{field}.integrity"), &mut |message| {
        errors.push(use_error(module_path, use_decl, message));
    });
    Some(InvocationInput {
        path,
        use_type,
        integrity,
    })
}

/// A `from` or `inputs` path: a URL as written, a path relative to the remote
/// module declaring it, a file a dependency exports by its package reference,
/// or a `./` / `../` path relative to the declaring file. A reference and a
/// local path are recorded in `located` with where each lies. The two never
/// share a name: a folded local path starts with `./`, `../` or a root, and a
/// reference with its package. `None` for a path rejected in `errors`.
fn resolve_source(
    clause: &Clause<'_>,
    raw: &str,
    field: &str,
    located: &mut IndexMap<InvocationPath, String>,
    errors: &mut Vec<Diagnostic>,
) -> Option<InvocationPath> {
    let Clause {
        module_path,
        manifest_root,
        use_decl,
        files,
        ..
    } = *clause;
    let mut place = |path: &InvocationPath, at: String| {
        let known = located.entry(path.clone()).or_insert_with(|| at.clone());
        assert_eq!(*known, at, "one name, one place");
    };
    if let Some((package, file)) = split_exported_file(raw) {
        return match (files.exported)(module_path, package, file) {
            Ok(ExportedInput { reference, path }) => {
                let reference = InvocationPath(reference);
                place(&reference, from_manifest_root(manifest_root, &path).0);
                Some(reference)
            }
            Err(reason) => {
                errors.push(use_error(
                    module_path,
                    use_decl,
                    format!("kiln: `{field}`: {reason}"),
                ));
                None
            }
        };
    }
    if is_remote(raw) {
        if let Some(reason) = url_fault(raw) {
            errors.push(use_error(
                module_path,
                use_decl,
                format!("kiln: `{field}` {reason}, got `{raw}`"),
            ));
            return None;
        }
        return Some(InvocationPath(raw.to_string()));
    }
    if is_remote(module_path) && is_cwd_relative(raw) {
        let resolved = resolve_module_path(module_path, raw).expect("a URL base joins as a URL");
        return Some(InvocationPath(resolved));
    }
    let local = resolve_or_reject(clause, raw, field, errors)?;
    let named = clause.named(&local);
    place(&named, local.as_str().to_string());
    Some(named)
}

impl Clause<'_> {
    /// Where the relative path `raw`, a file of the clause's own package, lies
    /// from the build's root, or why the clause may not name it.
    fn own_file(&self, raw: &str) -> Result<InvocationPath, String> {
        let path = resolve_decl_relative(self.module_path, raw, self.manifest_root)
            .map_err(|reason| format!("`{raw}`: {reason}"))?;
        (self.files.own)(self.module_path, raw)?;
        Ok(path)
    }

    /// `path`, which lies where the build's root spells it, named from the root
    /// of the clause's package.
    fn named(&self, path: &InvocationPath) -> InvocationPath {
        let root = &self.package.root;
        if root.is_empty() {
            return path.clone();
        }
        assert!(
            !self.manifest_dir.is_empty(),
            "a package root needs its anchor"
        );
        let manifest_dir = WadoPath::parse(self.manifest_dir).expect("checked where read");
        let anchored = |path: &str| {
            manifest_dir
                .join(path)
                .expect("both paths were checked where read")
        };
        let (root, path) = (anchored(root), anchored(path.as_str()));
        let named = path
            .relative_to(&root)
            .expect("a clause's path lies in its package");
        InvocationPath(named.into_string())
    }
}

/// The pin `value` writes for `path`, reporting through `error` a value that
/// is not one, or one on a local file.
fn lower_pin(
    value: Option<&AttrValue>,
    path: &InvocationPath,
    field: &str,
    error: &mut impl FnMut(String),
) -> Option<Integrity> {
    let pin = pin_of(value?)
        .map_err(|reason| error(format!("kiln: `{field}` {reason}")))
        .ok()?;
    if !is_remote(path.as_str()) {
        error(format!(
            "kiln: `{field}` pins a remote file, and `{path}` is not one"
        ));
        return None;
    }
    Some(pin)
}

/// Resolve a `./` or `../` path written in a `use` clause relative to the
/// declaring file (`module_path`), then re-anchor it to the manifest root so
/// the provider/pipeline can read it as `manifest_root.join(path)`. Callers
/// must ensure `raw` is `./`/`../`-prefixed (the `module` form gates on the
/// prefix; `from`/`inputs`/`output_dir` go through [`resolve_or_reject`]).
fn resolve_decl_relative(
    module_path: &str,
    raw: &str,
    manifest_root: &str,
) -> Result<InvocationPath, PathError> {
    Ok(from_manifest_root(
        manifest_root,
        &resolve_module_path(module_path, raw)?,
    ))
}

/// `path`, spelled as a module's key is, re-anchored to the manifest root.
fn from_manifest_root(manifest_root: &str, path: &str) -> InvocationPath {
    InvocationPath(relative_from(manifest_root, path))
}

/// Resolve a `from` / `inputs` / `output_dir` path, enforcing the Wado path
/// convention: a path relative to the declaring file must be written with a
/// `./` or `../` prefix (matching local module imports), and stay in its
/// package. A bare path is rejected. `None` for a path rejected in `errors`.
fn resolve_or_reject(
    clause: &Clause<'_>,
    raw: &str,
    field: &str,
    errors: &mut Vec<Diagnostic>,
) -> Option<InvocationPath> {
    let Clause {
        module_path,
        use_decl,
        ..
    } = *clause;
    let message = if is_cwd_relative(raw) {
        match clause.own_file(raw) {
            Ok(path) => return Some(path),
            Err(reason) => format!("kiln: `{field}`: {reason}"),
        }
    } else {
        format!("kiln: `{field}` must be a relative path starting with `./` or `../`, got `{raw}`")
    };
    errors.push(use_error(module_path, use_decl, message));
    None
}

/// Read an optional string field (`version` / `registry`) from the inline
/// `generator` object. Absent → `None`; a non-string value pushes a diagnostic
/// and yields `None`.
fn optional_source_string(
    field: &str,
    cfg: &AttrObject,
    module_path: &str,
    use_decl: &UseDecl,
    errors: &mut Vec<Diagnostic>,
) -> Option<String> {
    match attr_value(cfg, field) {
        None => None,
        Some(AttrValue::String(s)) => Some(s.value.clone()),
        Some(other) => {
            errors.push(use_error(
                module_path,
                use_decl,
                format!(
                    "kiln: `generator.{field}` must be a string, got {}",
                    other.kind(),
                ),
            ));
            None
        }
    }
}

/// Lower an inline `module: "<specifier>"` to a [`GeneratorModule`], accepting
/// the same shapes as a regular `use … from "<source>"`: a `./` or `../` path,
/// resolved against the file carrying the clause, or a `<ns>:<name>[@<ver>]`
/// identifier, stored verbatim as a [`GeneratorModule::Spec`]. A bare relative
/// name without `./` is rejected with the same hint `use` gives.
fn lower_module_specifier(
    clause: &Clause<'_>,
    spec: &str,
    errors: &mut Vec<Diagnostic>,
) -> Option<GeneratorModule> {
    let Clause {
        module_path,
        use_decl,
        ..
    } = *clause;
    // Relative path: resolve against the inline-clause's owning file the
    // same way the loader resolves a normal `use` import. This keeps the
    // author writing one consistent style of path inside a single `use`.
    //
    // The resolved path is then re-anchored to the manifest root so the
    // resulting `LocalPath` is reliably reachable from the consuming
    // project — the provider resolves it as `manifest_root.join(path)`
    // when reading the file on disk and computing a stable cache key.
    if is_cwd_relative(spec) {
        if is_remote(module_path) {
            errors.push(use_error(
                module_path,
                use_decl,
                format!(
                    "kiln: a remote module names its generator by a `[build-dependencies]` \
                     specifier, not a relative path, got `{spec}`"
                ),
            ));
            return None;
        }
        return match clause.own_file(spec) {
            Ok(path) => Some(GeneratorModule::LocalPath(path)),
            Err(reason) => {
                errors.push(use_error(
                    module_path,
                    use_decl,
                    format!("kiln: `generator.module`: {reason}"),
                ));
                None
            }
        };
    }
    // A `[build-dependencies]` specifier: an open coordinate (`ns:name[@ver]`)
    // or a `lib:nickname` indirection, which the host resolves against
    // `[build-dependencies]`, dispatching on the matched entry's source. The
    // host reads the version; only its characters are held here.
    let SpecParts { key, version } = parse_spec(spec);
    let version_chars = |v: &str| {
        !v.is_empty()
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    };
    if let Some((namespace, name)) = key.split_once(':')
        && is_package_namespace(namespace)
        && is_package_namespace(name)
        && version.is_none_or(version_chars)
    {
        return Some(GeneratorModule::Spec(spec.into()));
    }
    errors.push(use_error(
        module_path,
        use_decl,
        format!(
            "kiln: `generator.module` must be a relative path (\"./generator.wado\") \
             or a `[build-dependencies]` specifier — an open coordinate (\"ns:name@ver\") \
             or a `lib:` nickname (\"lib:gale\") — got `{spec}`"
        ),
    ));
    None
}

/// The generator as a clause's identity names it: a path generator by the path
/// its clause names, `invoked_as`, which does not depend on where a checkout
/// lies.
fn module_key(module: &GeneratorModule, invoked_as: &str) -> String {
    match module {
        GeneratorModule::Spec(s) => format!("spec:{}", s.identity()),
        GeneratorModule::LocalPath(_) => format!("path:{invoked_as}"),
    }
}

/// Two clauses that pin one file differently are two invocations, so each
/// stays held to its own pin.
fn identity_key(inv: &Invocation) -> String {
    let (module, invoked_as, use_type, from, integrity, inputs, output_dir, options, package) =
        inv.identity_tuple();
    let mut key = clause_digest(
        &module_key(module, invoked_as),
        use_type,
        from,
        inputs,
        Some(output_dir),
        &options,
        package,
    );
    for pin in std::iter::once(integrity).chain(inputs.iter().map(|input| input.integrity)) {
        key.push(' ');
        key.push_str(&pin.map_or_else(|| "-".to_string(), |pin| pin.to_string()));
    }
    key
}

/// The hex SHA-256 of what a clause names, its pins aside: a pin follows the
/// content, as a local file's digest does. The synthetic id leaves out the
/// output directory, since by default the directory is named for it. Two
/// packages name their files alike, so the [`ClausePackage::name`] of a package
/// other than the build's keeps their clauses apart; the build's own adds
/// nothing.
fn clause_digest(
    module: &str,
    use_type: Option<&str>,
    from: &str,
    inputs: &[InvocationInput],
    output_dir: Option<&str>,
    options: &[u8],
    package: &str,
) -> String {
    let mut h = Sha256::new();
    h.update(module.as_bytes());
    hash_type(&mut h, use_type);
    h.update(from.as_bytes());
    for input in inputs {
        h.update(input.path.as_str().as_bytes());
        hash_type(&mut h, input.use_type.as_deref());
        h.update([0u8]);
    }
    if let Some(dir) = output_dir {
        h.update(dir.as_bytes());
    }
    h.update(options);
    if !package.is_empty() {
        h.update([2u8]);
        h.update(package.as_bytes());
    }
    let digest: [u8; 32] = h.finalize().into();
    hex_digest(&digest)
}

/// Only a `type` adds bytes, so a file without one keeps the id it had.
fn hash_type(h: &mut Sha256, use_type: Option<&str>) {
    if let Some(t) = use_type {
        h.update([1u8]);
        h.update((t.len() as u64).to_le_bytes());
        h.update(t.as_bytes());
    }
}

/// A clause error with no key of its own, blamed on the whole `use`.
fn use_error(module_path: &str, use_decl: &UseDecl, message: String) -> Diagnostic {
    clause_error(module_path, &use_decl.span, message)
}

#[cfg(test)]
mod tests {
    use super::{collect_inline_invocations as collect_clauses, *};
    use crate::ast::{AstId, AttrItem, Item, StrLit, UseItem, Visibility};
    use crate::compiler_host::{Code, Severity};
    use crate::token::Span;
    use std::assert_matches;

    fn span() -> Span {
        Span::new(0, 0, 1, 1)
    }

    /// The clauses of `package`, each path of which stays in it.
    fn collect_in_package<'a>(
        modules: impl IntoIterator<Item = (&'a str, &'a Module)>,
        exported: ExportedFiles<'_>,
        manifest_root: &str,
        manifest_dir: &str,
        package: &ClausePackage,
    ) -> (Vec<Invocation>, Vec<Diagnostic>) {
        let files = ClauseFiles {
            exported,
            own: &|_, _| Ok(()),
        };
        collect_clauses(modules, files, manifest_root, manifest_dir, package)
    }

    /// The clauses of the build's own package.
    fn collect_inline_invocations<'a>(
        modules: impl IntoIterator<Item = (&'a str, &'a Module)>,
        exported: ExportedFiles<'_>,
        manifest_root: &str,
    ) -> (Vec<Invocation>, Vec<Diagnostic>) {
        collect_in_package(
            modules,
            exported,
            manifest_root,
            "",
            &ClausePackage::default(),
        )
    }

    /// A clause of another package names its files and a path generator from
    /// that package's root, and reads them where the build's root spells them.
    /// Its id follows the package's name, not where the package lies, and a
    /// clause naming the same files in the build's own package is another.
    #[test]
    fn a_clause_of_another_package_names_from_its_root() {
        let attrs = attr_with_generator(&[("module", AttrValue::string("./gen.wado".to_string()))]);
        let module = module_with_use("./schema.idl", attrs.clone());
        let at = |root: &str, decl: &str| {
            expect_ok(collect_in_package(
                [(decl, &module)],
                &no_exports,
                "",
                "/r/app",
                &ClausePackage::new(root.to_string(), Some("acme:lib@0.1.0".to_string())),
            ))
        };
        let theirs = at("../lib", "../lib/src/lib.wado");
        let [theirs] = theirs.as_slice() else {
            panic!("one clause, one invocation: {theirs:?}");
        };
        let elsewhere = at("../cache/lib", "../cache/lib/src/lib.wado");
        assert_eq!(
            elsewhere[0].decl_site().synthetic_id,
            theirs.decl_site().synthetic_id
        );
        assert_eq!(theirs.from.as_str(), "./src/schema.idl");
        assert_eq!(theirs.read_path(&theirs.from), "../lib/src/schema.idl");
        assert_eq!(theirs.invoked_as, "./src/gen.wado");
        assert_eq!(
            theirs.module,
            GeneratorModule::LocalPath(InvocationPath::normalize("../lib/src/gen.wado"))
        );

        let module = module_with_use("./schema.idl", attrs);
        let ours = expect_ok(collect_inline_invocations(
            [("src/lib.wado", &module)],
            &no_exports,
            "",
        ));
        assert_eq!(ours[0].from, theirs.from);
        assert_ne!(
            ours[0].decl_site().synthetic_id,
            theirs.decl_site().synthetic_id
        );
    }

    /// `C:bad` joins to no root, the clause's package's included.
    #[test]
    fn a_drive_relative_from_is_an_error_in_another_package() {
        let attrs = attr_with_generator(&[("module", AttrValue::string("./gen.wado".to_string()))]);
        let module = module_with_use("C:bad", attrs);
        let errs = expect_errors(collect_in_package(
            [("../lib/src/lib.wado", &module)],
            &no_exports,
            "",
            "/r/app",
            &ClausePackage::new("../lib".to_string(), Some("acme:lib@0.1.0".to_string())),
        ));
        assert!(
            errs.iter()
                .any(|d| d.message.contains("`from` must be a relative path"))
        );
    }

    /// A dependency graph with nothing in it.
    fn no_exports(_: &str, package: &str, _: &str) -> Result<ExportedInput, String> {
        Err(format!("no package `{package}`"))
    }

    /// The invocations of a collect that was meant to succeed.
    fn expect_ok(collected: (Vec<Invocation>, Vec<Diagnostic>)) -> Vec<Invocation> {
        let (invocations, diagnostics) = collected;
        assert!(
            diagnostics.is_empty(),
            "expected a clean collect, got {diagnostics:#?}",
        );
        invocations
    }

    /// The diagnostics of a collect that was meant to reject a clause.
    fn expect_errors(collected: (Vec<Invocation>, Vec<Diagnostic>)) -> Vec<Diagnostic> {
        let (_, diagnostics) = collected;
        assert!(
            diagnostics.iter().any(|d| d.severity == Severity::Error),
            "expected an error diagnostic, got {diagnostics:#?}",
        );
        diagnostics
    }

    fn module_with_use(source: &str, attrs: ImportAttributes) -> Module {
        let use_decl = UseDecl {
            id: AstId::fresh(),
            attrs: Vec::new(),
            visibility: Visibility::Private,
            is_export: false,
            source: StrLit::new(source),
            source_span: span(),
            source_id: AstId::fresh(),
            items: vec![UseItem::Wildcard],
            items_span: None,
            attributes: Some(attrs),
            span: span(),
        };
        Module::new(vec![Item::Use(use_decl)])
    }

    /// An attribute entry at a placeholder span: these tests exercise the
    /// lowering, not where a key sits.
    fn entry(value: AttrValue) -> AttrEntry {
        AttrEntry {
            key_span: span(),
            value_span: span(),
            value,
        }
    }

    fn attr_with_generator(entries: &[(&str, AttrValue)]) -> ImportAttributes {
        let mut gen_obj = AttrObject::default();
        for (k, v) in entries {
            gen_obj.insert((*k).to_string(), entry(v.clone()));
        }
        let mut entries_map = AttrObject::default();
        entries_map.insert("generator".to_string(), entry(AttrValue::Object(gen_obj)));
        ImportAttributes {
            entries: entries_map,
            span: span(),
        }
    }

    #[test]
    fn extracts_invocation_from_inline_clause() {
        let attrs =
            attr_with_generator(&[("module", AttrValue::string("ns:gen@1.0.0".to_string()))]);
        let module = module_with_use("./schema.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert_eq!(result.len(), 1);
        // `from` is resolved relative to the declaring file (`src/main.wado`).
        assert_eq!(result[0].from.as_str(), "./src/schema.proto");
        // The literal source string is preserved for the loader redirect key.
        assert_eq!(result[0].decl_site().source.as_str(), "./schema.proto");
        assert_matches!(&result[0].module, GeneratorModule::Spec(s) if s.spec == "ns:gen@1.0.0");
        assert_eq!(result[0].decl_site().module, "src/main.wado");
    }

    #[test]
    fn lib_nickname_module_is_a_spec() {
        // A `lib:` nickname is a `[build-dependencies]` specifier like an open
        // coordinate; the host dispatches it on the entry's source.
        let attrs = attr_with_generator(&[("module", AttrValue::string("lib:gen".to_string()))]);
        let module = module_with_use("./schema.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert_matches!(&result[0].module, GeneratorModule::Spec(s) if s.spec == "lib:gen");
        assert_eq!(result[0].invoked_as, "lib:gen");
    }

    #[test]
    fn a_local_directory_spelled_as_a_package_reference_is_another_file() {
        let schemas = |_: &str, _: &str, file: &str| {
            Ok(ExportedInput {
                reference: format!("acme:schemas@0.2.0/{file}"),
                path: format!("/dep/{file}"),
            })
        };
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("lib:gen".to_string())),
            (
                "inputs",
                AttrValue::Array(vec![AttrItem {
                    span: span(),
                    value: AttrValue::string("lib:schemas/a.idl".to_string()),
                }]),
            ),
        ]);
        let module = module_with_use("./acme:schemas@0.2.0/a.idl", attrs);
        let [invocation] = expect_ok(collect_inline_invocations(
            [("main.wado", &module)],
            &schemas,
            "",
        ))
        .try_into()
        .expect("one clause, one invocation");
        let reference = &invocation.inputs[0].path;
        assert_eq!(invocation.from.as_str(), "./acme:schemas@0.2.0/a.idl");
        assert_eq!(reference.as_str(), "acme:schemas@0.2.0/a.idl");
        assert_eq!(
            invocation.read_path(&invocation.from),
            "./acme:schemas@0.2.0/a.idl"
        );
        assert_eq!(invocation.read_path(reference), "/dep/a.idl");
    }

    /// An exported file is spelled as a local path is, so a path and a
    /// reference naming one file are one primary, and two generators of it
    /// disagree.
    #[test]
    fn a_path_and_a_reference_to_one_file_must_agree() {
        let exported = |_: &str, _: &str, file: &str| {
            Ok(ExportedInput {
                reference: format!("acme:dep@0.1.0/{file}"),
                path: format!("../dep/{file}"),
            })
        };
        let by = |from: &str, generator: &str| {
            module_with_use(
                from,
                attr_with_generator(&[("module", AttrValue::string(generator.to_string()))]),
            )
        };
        let local = by("../dep/a.idl", "./a.wado");
        let reference = by("lib:dep/a.idl", "./b.wado");
        let errs = expect_errors(collect_inline_invocations(
            [("main.wado", &local), ("other.wado", &reference)],
            &exported,
            "",
        ));
        assert!(
            errs.iter().any(|d| d.message.contains("disagree")
                && d.message.contains("\"../dep/a.idl\"` in main.wado")
                && d.message.contains("\"lib:dep/a.idl\"` in other.wado")),
            "{errs:?}"
        );
    }

    #[test]
    fn a_module_that_is_no_specifier_is_rejected() {
        // Only relative paths and `[build-dependencies]` specifiers (coordinate
        // / `lib:` nickname) name a generator.
        for spec in [
            "gen",
            "ns:gen/sub",
            "lib:gen/sub",
            "ns:gen@1.0/sub",
            "ns:gen@",
        ] {
            let attrs = attr_with_generator(&[("module", AttrValue::string(spec.to_string()))]);
            let module = module_with_use("./schema.proto", attrs);
            let mut mods: IndexMap<String, Module> = IndexMap::default();
            mods.insert("src/main.wado".to_string(), module);

            let errs = expect_errors(collect_inline_invocations(
                mods.iter().map(|(k, v)| (k.as_str(), v)),
                &no_exports,
                "",
            ));
            assert!(
                errs.iter()
                    .any(|d| d.message.contains("must be a relative path")),
                "{spec}: {errs:?}"
            );
        }
    }

    #[test]
    fn inline_source_fields_attach_to_a_spec_module() {
        // `version` / `registry` on a specifier `module` supply the inline
        // (single-file) source.
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("wado-lang:gale".to_string())),
            ("version", AttrValue::string("^0.0.9".to_string())),
            ("registry", AttrValue::string("oci://ghcr.io".to_string())),
        ]);
        let module = module_with_use("./schema.g4", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        match &result[0].module {
            GeneratorModule::Spec(s) => {
                assert_eq!(s.spec, "wado-lang:gale");
                assert_eq!(s.version.as_deref(), Some("^0.0.9"));
                assert_eq!(s.registry.as_deref(), Some("oci://ghcr.io"));
            }
            other => panic!("expected Spec, got {other:?}"),
        }
    }

    #[test]
    fn inline_source_on_a_relative_path_is_rejected() {
        // `version` / `registry` make no sense on a relative-path generator.
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("./gen.wado".to_string())),
            ("version", AttrValue::string("^0.0.9".to_string())),
        ]);
        let module = module_with_use("./schema.g4", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let errs = expect_errors(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert!(
            errs.iter().any(|d| d
                .message
                .contains("apply only to a `[build-dependencies]` specifier")),
            "{errs:?}"
        );
    }

    #[test]
    fn missing_module_field_rejected() {
        let attrs = attr_with_generator(&[]);
        let module = module_with_use("./x.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let errs = expect_errors(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert!(
            errs.iter()
                .any(|d| d.message.contains("requires a `module` field"))
        );
    }

    /// An entry whose key sits at `line:column`, for a test that pins where a
    /// diagnostic points.
    fn entry_at(line: usize, column: usize, value: AttrValue) -> AttrEntry {
        AttrEntry {
            key_span: Span::new(0, 0, line, column),
            value_span: span(),
            value,
        }
    }

    /// The one diagnostic of collecting `attrs` on a `use` in `src/main.wado`,
    /// with where it points.
    fn only_error(attrs: ImportAttributes) -> (String, usize, usize) {
        let module = module_with_use("./value.txt", attrs);
        let errs = expect_errors(collect_inline_invocations(
            [("src/main.wado", &module)],
            &no_exports,
            "",
        ));
        assert_eq!(errs.len(), 1, "{errs:#?}");
        assert_eq!(errs[0].code, Code::GeneratorOptionsInvalid);
        let at = errs[0]
            .span
            .as_ref()
            .expect("a clause error carries a span");
        (errs[0].message.clone(), at.line, at.column)
    }

    #[test]
    fn unknown_generator_field_is_an_error_on_its_key() {
        let mut attrs =
            attr_with_generator(&[("module", AttrValue::string("./inner.wado".to_string()))]);
        let generator = attrs.entries.get_mut("generator").expect("built above");
        let AttrValue::Object(fields) = &mut generator.value else {
            panic!("built as an object");
        };
        fields.insert(
            "input".to_string(),
            entry_at(4, 13, AttrValue::Array(Vec::new())),
        );

        assert_eq!(
            only_error(attrs),
            (
                "kiln: unknown `generator` field `input`; the fields are `module`, `version`, \
                 `registry`, `options`, `inputs`, and `output_dir`"
                    .to_string(),
                4,
                13,
            ),
        );
    }

    #[test]
    fn a_key_beside_generator_is_an_error_on_its_key() {
        let mut attrs =
            attr_with_generator(&[("module", AttrValue::string("./inner.wado".to_string()))]);
        attrs.entries.insert(
            "provider".to_string(),
            entry_at(3, 9, AttrValue::string("./ext.wado".to_string())),
        );

        assert_eq!(
            only_error(attrs),
            (
                "kiln: unknown key `provider` beside `generator`; a generated import's `with` \
                 holds `generator`, and may hold `type` and `integrity`"
                    .to_string(),
                3,
                9,
            ),
        );
    }

    /// The invocation a `use` of `./model.onnx` in `src/main.wado` lowers to,
    /// with `type` beside its generator where one is given.
    fn invocation_typed(use_type: Option<&str>) -> Invocation {
        let mut attrs =
            attr_with_generator(&[("module", AttrValue::string("lib:gen".to_string()))]);
        if let Some(t) = use_type {
            attrs
                .entries
                .insert("type".to_string(), entry(AttrValue::string(t)));
        }
        let module = module_with_use("./model.onnx", attrs);
        let mut result = expect_ok(collect_inline_invocations(
            [("src/main.wado", &module)],
            &no_exports,
            "",
        ));
        assert_eq!(result.len(), 1);
        result.remove(0)
    }

    #[test]
    fn a_type_beside_generator_is_handed_to_it() {
        assert_eq!(
            invocation_typed(Some("tokenizer")).use_type.as_deref(),
            Some("tokenizer")
        );
        assert_eq!(invocation_typed(None).use_type, None);
    }

    /// The inputs a `use` of `./Calc.g4` lowers to, its `generator.inputs`
    /// being `inputs`.
    fn lowered_inputs(inputs: Vec<AttrValue>) -> Vec<InvocationInput> {
        let items = inputs
            .into_iter()
            .map(|value| AttrItem {
                span: span(),
                value,
            })
            .collect();
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("lib:gen".to_string())),
            ("inputs", AttrValue::Array(items)),
        ]);
        let module = module_with_use("./Calc.g4", attrs);
        let mut result = expect_ok(collect_inline_invocations(
            [("src/main.wado", &module)],
            &no_exports,
            "",
        ));
        result.remove(0).inputs
    }

    fn input_object(fields: &[(&str, &str)]) -> AttrValue {
        let mut object = AttrObject::default();
        for (key, value) in fields {
            object.insert((*key).to_string(), entry(AttrValue::string(*value)));
        }
        AttrValue::Object(object)
    }

    #[test]
    fn an_input_may_carry_a_type() {
        let inputs = lowered_inputs(vec![
            AttrValue::string("./Lexer.g4".to_string()),
            input_object(&[("path", "./Calc.highlights.scm"), ("type", "highlights")]),
        ]);
        assert_eq!(
            inputs,
            [
                InvocationInput {
                    path: InvocationPath::normalize("src/Lexer.g4"),
                    use_type: None,
                    integrity: None,
                },
                InvocationInput {
                    path: InvocationPath::normalize("src/Calc.highlights.scm"),
                    use_type: Some("highlights".to_string()),
                    integrity: None,
                },
            ]
        );
    }

    const PIN: &str = "sha256:164934fab162dfbe7d27aa4662174d5f4f6763ea3f6106ab5272de10f0497513";

    #[test]
    fn a_remote_input_is_kept_as_written_with_its_pin() {
        let url = "https://huggingface.co/o/m/resolve/0123/tokenizer.json";
        let inputs = lowered_inputs(vec![input_object(&[("path", url), ("integrity", PIN)])]);
        assert_eq!(
            inputs,
            [InvocationInput {
                path: InvocationPath(url.to_string()),
                use_type: None,
                integrity: Integrity::parse(PIN),
            }]
        );
    }

    #[test]
    fn a_remote_from_carries_the_pin_written_beside_generator() {
        let url = "https://huggingface.co/o/m/resolve/0123/model.onnx";
        let mut attrs =
            attr_with_generator(&[("module", AttrValue::string("lib:gen".to_string()))]);
        attrs
            .entries
            .insert("integrity".to_string(), entry(AttrValue::string(PIN)));
        let module = module_with_use(url, attrs);
        let invocation = expect_ok(collect_inline_invocations(
            [("src/main.wado", &module)],
            &no_exports,
            "",
        ))
        .remove(0);
        assert_eq!(invocation.from.as_str(), url);
        assert_eq!(invocation.integrity, Integrity::parse(PIN));
    }

    #[test]
    fn a_pin_on_a_local_input_is_an_error() {
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("lib:gen".to_string())),
            (
                "inputs",
                AttrValue::Array(vec![AttrItem {
                    span: span(),
                    value: input_object(&[("path", "./Lexer.g4"), ("integrity", PIN)]),
                }]),
            ),
        ]);
        let errors = expect_errors(collect_inline_invocations(
            [("src/main.wado", &module_with_use("./Calc.g4", attrs))],
            &no_exports,
            "",
        ));
        assert_eq!(
            errors[0].message,
            "kiln: `generator.inputs[0].integrity` pins a remote file, and `./src/Lexer.g4` is not one"
        );
    }

    #[test]
    fn a_plain_http_input_off_this_machine_is_an_error() {
        let errors = expect_errors(collect_inline_invocations(
            [(
                "src/main.wado",
                &module_with_use(
                    "http://example.com/model.onnx",
                    attr_with_generator(&[("module", AttrValue::string("lib:gen".to_string()))]),
                ),
            )],
            &no_exports,
            "",
        ));
        assert!(
            errors[0]
                .message
                .starts_with("kiln: `from` `http://` names only"),
            "{}",
            errors[0].message
        );
    }

    #[test]
    fn an_input_object_names_its_path_and_type_and_nothing_else() {
        let attrs_with = |input: AttrValue| {
            attr_with_generator(&[
                ("module", AttrValue::string("lib:gen".to_string())),
                (
                    "inputs",
                    AttrValue::Array(vec![AttrItem {
                        span: span(),
                        value: input,
                    }]),
                ),
            ])
        };
        let errors = |input: AttrValue| {
            let module = module_with_use("./Calc.g4", attrs_with(input));
            expect_errors(collect_inline_invocations(
                [("src/main.wado", &module)],
                &no_exports,
                "",
            ))
            .into_iter()
            .map(|d| d.message)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            errors(input_object(&[("type", "highlights")])),
            ["kiln: `generator.inputs[0]` names no `path`"]
        );
        assert_eq!(
            errors(input_object(&[("path", "./a.scm"), ("kind", "highlights")])),
            [
                "kiln: unknown `generator.inputs[0]` field `kind`; the fields are `path`, `type`, \
                 and `integrity`"
            ]
        );
    }

    #[test]
    fn an_input_type_is_part_of_the_invocation() {
        let digest_of = |input: AttrValue| {
            let attrs = attr_with_generator(&[
                ("module", AttrValue::string("lib:gen".to_string())),
                (
                    "inputs",
                    AttrValue::Array(vec![AttrItem {
                        span: span(),
                        value: input,
                    }]),
                ),
            ]);
            let module = module_with_use("./Calc.g4", attrs);
            expect_ok(collect_inline_invocations(
                [("src/main.wado", &module)],
                &no_exports,
                "",
            ))
            .remove(0)
            .decl_site()
            .synthetic_id
            .clone()
        };
        assert_eq!(
            digest_of(AttrValue::string("./a.scm".to_string())),
            digest_of(input_object(&[("path", "./a.scm")])),
        );
        assert_ne!(
            digest_of(input_object(&[("path", "./a.scm")])),
            digest_of(input_object(&[("path", "./a.scm"), ("type", "highlights")])),
        );
    }

    /// A pin follows the content, as a local file's digest does, so re-pinning
    /// leaves the output where it was.
    #[test]
    fn a_pin_leaves_the_output_directory_where_it_was() {
        let url = "https://huggingface.co/o/m/resolve/0123/model.onnx";
        let invocation = |pin: Option<&str>| {
            let mut attrs = attr_with_generator(&[
                ("module", AttrValue::string("lib:gen".to_string())),
                (
                    "inputs",
                    AttrValue::Array(vec![AttrItem {
                        span: span(),
                        value: match pin {
                            Some(pin) => input_object(&[("path", url), ("integrity", pin)]),
                            None => input_object(&[("path", url)]),
                        },
                    }]),
                ),
            ]);
            if let Some(pin) = pin {
                attrs
                    .entries
                    .insert("integrity".to_string(), entry(AttrValue::string(pin)));
            }
            expect_ok(collect_inline_invocations(
                [("src/main.wado", &module_with_use(url, attrs))],
                &no_exports,
                "",
            ))
            .remove(0)
        };
        let repinned = Integrity::of(b"").to_string();
        assert_eq!(
            invocation(None).output_dir,
            invocation(Some(PIN)).output_dir
        );
        assert_eq!(
            invocation(Some(PIN)).output_dir,
            invocation(Some(&repinned)).output_dir
        );
    }

    #[test]
    fn a_type_beside_generator_is_part_of_the_invocation() {
        let ids: Vec<String> = [None, Some("onnx"), Some("tokenizer")]
            .into_iter()
            .map(|t| invocation_typed(t).decl_site().synthetic_id.clone())
            .collect();
        assert_ne!(ids[0], ids[1]);
        assert_ne!(ids[1], ids[2]);
        assert_ne!(ids[0], ids[2]);
    }

    #[test]
    fn a_type_beside_generator_that_is_not_a_string_is_an_error_on_its_key() {
        let mut attrs =
            attr_with_generator(&[("module", AttrValue::string("lib:gen".to_string()))]);
        attrs
            .entries
            .insert("type".to_string(), entry_at(2, 5, AttrValue::Bool(true)));

        assert_eq!(
            only_error(attrs),
            ("kiln: `type` must be a string, got bool".to_string(), 2, 5),
        );
    }

    #[test]
    fn a_generator_that_is_not_an_object_is_an_error() {
        let mut entries = AttrObject::default();
        entries.insert(
            "generator".to_string(),
            entry_at(2, 5, AttrValue::string("./inner.wado".to_string())),
        );
        let attrs = ImportAttributes {
            entries,
            span: span(),
        };

        assert_eq!(
            only_error(attrs),
            (
                "kiln: `generator` must be an object, got string".to_string(),
                2,
                5
            ),
        );
    }

    #[test]
    fn dedup_merges_identical_clauses() {
        let mk = || {
            let attrs =
                attr_with_generator(&[("module", AttrValue::string("ns:gen@1.0.0".to_string()))]);
            module_with_use("./schema.proto", attrs)
        };
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/a.wado".to_string(), mk());
        mods.insert("src/b.wado".to_string(), mk());

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert_eq!(result.len(), 1);
    }

    #[test]
    fn conflict_detected_when_same_from_different_module() {
        let a = module_with_use(
            "./schema.proto",
            attr_with_generator(&[("module", AttrValue::string("ns:a@1.0.0".to_string()))]),
        );
        let b = module_with_use(
            "./schema.proto",
            attr_with_generator(&[("module", AttrValue::string("ns:b@1.0.0".to_string()))]),
        );
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/a.wado".to_string(), a);
        mods.insert("src/b.wado".to_string(), b);

        let errs = expect_errors(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert!(errs.iter().any(|d| d.message.contains("disagree")));
    }

    /// A clause importing `./model.onnx` through a local generator, whose options
    /// descriptor the collect does not know.
    fn with_option_n(n: i64) -> Module {
        with_option_n_into(n, &[])
    }

    fn with_option_n_into(n: i64, extra: &[(&str, AttrValue)]) -> Module {
        let mut options = AttrObject::default();
        options.insert("n".to_string(), entry(AttrValue::Int(n)));
        let mut generator = vec![
            ("module", AttrValue::string("./gen.wado".to_string())),
            ("options", AttrValue::Object(options)),
        ];
        generator.extend(extra.iter().cloned());
        module_with_use("./model.onnx", attr_with_generator(&generator))
    }

    #[test]
    fn options_as_written_give_an_invocation_its_own_output() {
        let output_dir = |module: Module| {
            let result = expect_ok(collect_inline_invocations(
                [("src/a.wado", &module)],
                &no_exports,
                "",
            ));
            result[0].output_dir.clone()
        };
        assert_ne!(output_dir(with_option_n(4)), output_dir(with_option_n(32)));
    }

    #[test]
    fn clauses_disagreeing_on_options_are_an_error() {
        let shared_dir = [("output_dir", AttrValue::string("./gen".to_string()))];
        for extra in [&[][..], &shared_dir[..]] {
            let mut mods: IndexMap<String, Module> = IndexMap::default();
            mods.insert("src/a.wado".to_string(), with_option_n_into(4, extra));
            mods.insert("src/b.wado".to_string(), with_option_n_into(32, extra));

            let errs = expect_errors(collect_inline_invocations(
                mods.iter().map(|(k, v)| (k.as_str(), v)),
                &no_exports,
                "",
            ));
            assert!(errs.iter().any(|d| d.message.contains("disagree")));
        }
    }

    #[test]
    fn no_options_keep_the_empty_table_id() {
        let module = module_with_use(
            "./model.onnx",
            attr_with_generator(&[("module", AttrValue::string("./gen.wado".to_string()))]),
        );
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/a.wado".to_string(), module);

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert_eq!(result[0].decl_site().synthetic_id, "kiln-8fdc5ff26fd158bd");
    }

    /// A malformed clause costs its own invocation and no other, so an editor
    /// keeps the redirects it can still resolve.
    #[test]
    fn a_malformed_clause_leaves_the_others_standing() {
        let good = module_with_use(
            "./ok.proto",
            attr_with_generator(&[("module", AttrValue::string("ns:gen@1.0.0".to_string()))]),
        );
        let bad = module_with_use(
            "./broken.proto",
            attr_with_generator(&[("module", AttrValue::string("gen".to_string()))]),
        );
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/good.wado".to_string(), good);
        mods.insert("src/bad.wado".to_string(), bad);

        let (invocations, diagnostics) =
            collect_inline_invocations(mods.iter().map(|(k, v)| (k.as_str(), v)), &no_exports, "");

        assert_eq!(invocations.len(), 1, "the sound clause still lowers");
        assert_eq!(invocations[0].decl_site().module, "src/good.wado");
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.contains("must be a relative path")),
            "{diagnostics:#?}"
        );
    }

    /// Clauses that agree collapse to one invocation, but each declaring module
    /// keeps a site: the redirect index is keyed per module, and two modules may
    /// spell the same schema differently.
    #[test]
    fn identical_clauses_in_two_modules_keep_both_sites() {
        let attrs =
            attr_with_generator(&[("module", AttrValue::string("ns:gen@1.0.0".to_string()))]);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert(
            "src/a.wado".to_string(),
            module_with_use("./schema.proto", attrs.clone()),
        );
        mods.insert(
            "src/sub/b.wado".to_string(),
            module_with_use("../schema.proto", attrs),
        );

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));

        assert_eq!(result.len(), 1, "one schema, one generator run");
        let sites: Vec<(&str, &str)> = result[0]
            .decl_sites
            .iter()
            .map(|s| (s.module.as_str(), s.source.as_str()))
            .collect();
        assert_eq!(
            sites,
            [
                ("src/a.wado", "./schema.proto"),
                ("src/sub/b.wado", "../schema.proto"),
            ],
        );
    }

    #[test]
    fn relative_module_specifier_resolved_against_importing_file() {
        let attrs =
            attr_with_generator(&[("module", AttrValue::string("../gen.wado".to_string()))]);
        let module = module_with_use("./x.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert_eq!(result.len(), 1);
        match &result[0].module {
            GeneratorModule::LocalPath(p) => assert_eq!(p.as_str(), "./gen.wado"),
            other => panic!("expected LocalPath, got {other:?}"),
        }
        assert_eq!(result[0].invoked_as, "./gen.wado");
    }

    #[test]
    fn output_dir_override_relative_with_dot_slash() {
        // `./generated` resolves relative to the declaring file (`src/main.wado`).
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("ns:gen@1.0.0".to_string())),
            ("output_dir", AttrValue::string("./generated".to_string())),
        ]);
        let module = module_with_use("./schema.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].output_dir.as_str(), "./src/generated");
        assert_eq!(result[0].decl_site().source.as_str(), "./schema.proto");
    }

    #[test]
    fn bare_output_dir_is_rejected() {
        // A bare (non-`./`/`../`) path is rejected; relative paths must be
        // explicit, matching local module imports.
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("ns:gen@1.0.0".to_string())),
            (
                "output_dir",
                AttrValue::string("tests/generated/calc".to_string()),
            ),
        ]);
        let module = module_with_use("./schema.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("tests/deep/nested/calc_test.wado".to_string(), module);

        let errs = expect_errors(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert!(errs.iter().any(|d| {
            d.message.contains("generator.output_dir")
                && d.message
                    .contains("must be a relative path starting with `./` or `../`")
        }));
    }

    #[test]
    fn bare_from_is_rejected() {
        let attrs =
            attr_with_generator(&[("module", AttrValue::string("ns:gen@1.0.0".to_string()))]);
        // `from` without a `./` prefix.
        let module = module_with_use("schema.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let errs = expect_errors(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert!(
            errs.iter()
                .any(|d| d.message.contains("`from` must be a relative path"))
        );
    }

    #[test]
    fn output_dir_non_string_rejected() {
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("ns:gen@1.0.0".to_string())),
            ("output_dir", AttrValue::Int(42)),
        ]);
        let module = module_with_use("./schema.proto", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("src/main.wado".to_string(), module);

        let errs = expect_errors(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            "",
        ));
        assert!(errs.iter().any(|d| {
            d.message
                .contains("`generator.output_dir` must be a string")
        }));
    }

    #[test]
    fn invocation_index_redirects_on_match() {
        let mut idx = InvocationIndex::new();
        idx.insert(
            "src/main.wado",
            "./grammar.g4",
            "file:///abs/build/kiln/proto/grammar.wado",
        );
        assert_eq!(
            idx.redirect("src/main.wado", "./grammar.g4"),
            Some("file:///abs/build/kiln/proto/grammar.wado"),
        );
        assert_eq!(idx.redirect("src/main.wado", "./other.g4"), None);
    }

    #[test]
    fn invocation_index_normalizes_from_path() {
        let mut idx = InvocationIndex::new();
        idx.insert(
            "src/main.wado",
            "./grammar.g4",
            "file:///abs/build/kiln/x/g.wado",
        );
        assert_eq!(
            idx.redirect("src/main.wado", "./x/.././grammar.g4"),
            Some("file:///abs/build/kiln/x/g.wado"),
        );
    }

    #[test]
    fn invocation_index_does_not_leak_across_files() {
        let mut idx = InvocationIndex::new();
        idx.insert("src/main.wado", "./grammar.g4", "file:///abs/g.wado");
        assert_eq!(
            idx.redirect("src/main.wado", "./grammar.g4"),
            Some("file:///abs/g.wado"),
        );
        // A different file does not pick up the redirect — that file would
        // need its own inline `with { ... }` clause.
        assert_eq!(idx.redirect("tests/other.wado", "./grammar.g4"), None);
    }

    #[test]
    fn resolve_decl_relative_keeps_an_absolute_declaring_module_absolute() {
        let p = resolve_decl_relative("/home/u/dep/main.wado", "./x.g4", "a/b").unwrap();
        assert_eq!(p.as_str(), "/home/u/dep/x.g4");
    }

    #[test]
    fn resolve_decl_relative_refuses_a_drive_relative_path() {
        assert!(resolve_decl_relative("main.wado", "./C:x.g4", ".").is_err());
    }

    #[test]
    fn resolve_decl_relative_reanchors_to_the_manifest_root() {
        let cases = [
            (
                "project/sub/main.wado",
                "./dir/gen.wado",
                "project/sub",
                "./dir/gen.wado",
            ),
            (
                "package-gale/main.wado",
                "./src/generator.wado",
                "wasm-size/sqlite_highlight",
                "../../package-gale/src/generator.wado",
            ),
            (
                "a/x/main.wado",
                "./y/gen.wado",
                "a/b/c",
                "../../x/y/gen.wado",
            ),
            (
                "package/main.wado",
                "./src/gen.wado",
                "",
                "./package/src/gen.wado",
            ),
            // A `.` root must not emit a spurious `..` that escapes the project.
            ("main.wado", "./generated", ".", "./generated"),
            ("main.wado", "./schema.g4", "./", "./schema.g4"),
        ];
        for (module, raw, root, expected) in cases {
            let path = resolve_decl_relative(module, raw, root).unwrap();
            assert_eq!(path.as_str(), expected);
        }
    }

    #[test]
    fn output_dir_override_relative_to_root_entry() {
        // Regression: entry at the manifest root → manifest_root is `.`; a
        // `./`-relative `output_dir` must stay inside the project, not resolve
        // to `../` (the `.` segment must not become a spurious `..`).
        let attrs = attr_with_generator(&[
            ("module", AttrValue::string("ns:gen@1.0.0".to_string())),
            ("output_dir", AttrValue::string("./generated".to_string())),
        ]);
        let module = module_with_use("./schema.g4", attrs);
        let mut mods: IndexMap<String, Module> = IndexMap::default();
        mods.insert("main.wado".to_string(), module);

        let result = expect_ok(collect_inline_invocations(
            mods.iter().map(|(k, v)| (k.as_str(), v)),
            &no_exports,
            ".",
        ));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].output_dir.as_str(), "./generated");
        assert_eq!(result[0].from.as_str(), "./schema.g4");
    }
}
