use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use indexmap::IndexMap;
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

use crate::dependency::key_coordinate;
use crate::validate;
use crate::version::VersionSpecifier;
use crate::workspace::{InvalidMember, member_dir};

/// A parsed `wado.toml` manifest.
#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub package: Option<Package>,
    /// The `[world]` table: CM world FQ name (e.g. `"wasi:cli/command"`,
    /// `"core:kiln/generator"`) → entry, one entry per hosted world the package
    /// targets. The library world is declared separately by `[package].lib`
    /// (its world name is the package name).
    pub world: IndexMap<String, WorldEntry>,
    pub registries: IndexMap<String, String>,
    pub dependencies: IndexMap<String, Dependency>,
    pub dev_dependencies: IndexMap<String, Dependency>,
    pub build_dependencies: IndexMap<String, Dependency>,
    pub test: TestSettings,
    pub format: FormatSettings,
    /// Unknown top-level keys/sections (typos, unsupported). Reported as
    /// warnings, never errors.
    pub unknown_sections: Vec<String>,
    /// Unknown `[workspace.package]` keys inherited from the workspace during
    /// member resolution. Surfaced as `workspace.package` warnings on the
    /// member. Empty otherwise.
    pub inherited_unknown_fields: Vec<String>,
}

/// A parsed `wado-workspace.toml`. A workspace is not a package, so the file has
/// no `[package]`.
#[derive(Debug, Clone)]
pub struct WorkspaceManifest {
    pub workspace: Workspace,
    pub registries: IndexMap<String, String>,
    /// Unknown top-level keys/sections. Reported as warnings.
    pub unknown_sections: Vec<String>,
}

impl WorkspaceManifest {
    #[must_use]
    pub fn warnings(&self) -> Vec<ManifestWarning> {
        let mut warnings: Vec<ManifestWarning> = self
            .unknown_sections
            .iter()
            .map(|field| ManifestWarning::UnknownField {
                section: None,
                field: field.clone(),
            })
            .collect();
        for field in self
            .workspace
            .package
            .iter()
            .flat_map(|p| &p.unknown_fields)
        {
            warnings.push(ManifestWarning::UnknownField {
                section: Some("workspace.package".to_string()),
                field: field.clone(),
            });
        }
        warnings
    }
}

impl FromStr for WorkspaceManifest {
    type Err = ManifestError;

    fn from_str(toml_str: &str) -> Result<Self, Self::Err> {
        let raw: RawWorkspaceManifest =
            toml::from_str(toml_str).map_err(|e| ManifestError::Toml(e.to_string()))?;
        if raw.package.is_some() {
            return Err(ManifestError::PackageInWorkspace);
        }
        let workspace = convert_workspace(raw.workspace.unwrap_or_default())?;
        if let Some(package) = &workspace.package {
            validate::validate_workspace_package(package)?;
        }
        Ok(Self {
            workspace,
            registries: raw.registries.unwrap_or_default(),
            unknown_sections: unknown_keys(&raw.unknown),
        })
    }
}

/// A `[world]` table entry: the world's entry-point path and whether it is
/// published. A bare string value (`"world" = "src/x.wado"`) means `publish =
/// true`; the table form (`{ entry = "…", publish = false }`) opts the single
/// world out of `wado publish`.
#[derive(Debug, Clone)]
pub struct WorldEntry {
    pub entry: String,
    pub publish: bool,
    /// Unknown keys in the table form (typos, unsupported). Reported as
    /// warnings so an opt-out typo like `publsh = false` is not silently
    /// ignored.
    pub unknown_fields: Vec<String>,
}

/// Whether a build of a package imports its `[dev-dependencies]`: `wado test`,
/// `wado tool` and the analysis commands do, and a build or run of what the
/// package ships does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DevDependencies {
    Imported,
    #[default]
    Excluded,
}

impl Manifest {
    /// The dependencies a build of this package imports by name: its
    /// `[dependencies]`, then each of its `[dev-dependencies]` they do not
    /// declare where `dev` imports them. A dependency's own build imports none
    /// of its dev-dependencies.
    pub fn imported(&self, dev: DevDependencies) -> impl Iterator<Item = (&String, &Dependency)> {
        let dev_only = match dev {
            DevDependencies::Imported => Some(self.dev_only()),
            DevDependencies::Excluded => None,
        };
        self.dependencies
            .iter()
            .chain(dev_only.into_iter().flatten())
    }

    /// The `[dev-dependencies]` that `[dependencies]` does not also declare.
    pub fn dev_only(&self) -> impl Iterator<Item = (&String, &Dependency)> {
        self.dev_dependencies
            .iter()
            .filter(|(key, _)| !self.dependencies.contains_key(*key))
    }

    /// Entry-point source path for the given CM world FQ name, if declared in
    /// the `[world]` table.
    #[must_use]
    pub fn world_entry(&self, world_fq: &str) -> Option<&str> {
        self.world.get(world_fq).map(|w| w.entry.as_str())
    }

    #[must_use]
    pub fn warnings(&self) -> Vec<ManifestWarning> {
        let mut warnings = Vec::new();
        for field in &self.unknown_sections {
            warnings.push(ManifestWarning::UnknownField {
                section: None,
                field: field.clone(),
            });
        }
        if let Some(pkg) = &self.package {
            for field in &pkg.unknown_fields {
                warnings.push(ManifestWarning::UnknownField {
                    section: Some("package".to_string()),
                    field: field.clone(),
                });
            }
        }
        for field in &self.inherited_unknown_fields {
            warnings.push(ManifestWarning::UnknownField {
                section: Some("workspace.package".to_string()),
                field: field.clone(),
            });
        }
        for (fq, entry) in &self.world {
            for field in &entry.unknown_fields {
                warnings.push(ManifestWarning::UnknownField {
                    section: Some(format!("world.{fq:?}")),
                    field: field.clone(),
                });
            }
        }
        warnings
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestWarning {
    /// Unknown key not recognized by the schema. `section` is the table it
    /// appeared in (`None` for a top-level key/section).
    UnknownField {
        section: Option<String>,
        field: String,
    },
}

impl std::fmt::Display for ManifestWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestWarning::UnknownField {
                section: Some(section),
                field,
            } => write!(f, "unknown field {field:?} in [{section}] (ignored)"),
            ManifestWarning::UnknownField {
                section: None,
                field,
            } => write!(f, "unknown top-level key {field:?} (ignored)"),
        }
    }
}

/// The `[format]` section of `wado.toml`.
///
/// Controls which `*.wado` files `wado format` discovers when given a
/// directory. Mirrors `[test]`: `exclude` drops paths, `include` carves them
/// back in. Typical use is excluding hand-authored e2e fixtures whose layout
/// is part of the test and must not be rewritten by the formatter.
#[derive(Debug, Clone, Default)]
pub struct FormatSettings {
    /// Path patterns (relative to the manifest root) for paths to exclude from
    /// format discovery.
    pub exclude: Vec<String>,
    /// Path patterns (relative to the manifest root) for paths to keep in
    /// format discovery even when they would otherwise be excluded. Patterns
    /// here win over `exclude`.
    pub include: Vec<String>,
}

/// The `[test]` section of `wado.toml`.
///
/// Controls how `wado test` discovers and runs `*.wado` files in the package.
#[derive(Debug, Clone, Default)]
pub struct TestSettings {
    /// Path patterns (relative to the package root) for paths to exclude from
    /// test discovery. See WEP 2026-05-02.
    pub exclude: Vec<String>,
    /// Path patterns (relative to the package root) for paths to keep in test
    /// discovery even when they would otherwise be excluded. Patterns here win
    /// over `exclude` — typical use is `lib/**/*_test.wado` inside a stdlib
    /// package whose non-test sources have to be excluded (e.g. because they
    /// re-export the prelude and can't compile as their own entry).
    pub include: Vec<String>,
}

/// The `[package]` section of `wado.toml`.
#[derive(Debug, Clone)]
pub struct Package {
    pub namespace: String,
    pub name: String,
    pub version: String,
    /// Entry-point module exposed when the package is consumed as a
    /// dependency (`use { … } from "<dep-name>"`). Its `pub` and `export`
    /// items are visible to a consumer of the source; a consumer of the built
    /// component sees the `export` items only.
    pub lib: Option<String>,
    /// The files a consumer may name as `"<specifier>/<path>"`, relative to the
    /// package root, NFC-normalized. Every other file is invisible to it.
    pub exports: Vec<String>,
    /// Short, human-readable summary (→ `org.opencontainers.image.description`).
    pub description: Option<String>,
    /// Project home page URL (→ `org.opencontainers.image.url`). Falls back to
    /// `repository` when unset; see [`Package::effective_homepage`].
    pub homepage: Option<String>,
    /// Source repository URL, bare (no subdirectory)
    /// (→ `org.opencontainers.image.source`).
    pub repository: Option<String>,
    /// Subdirectory holding the package within a monorepo. Wado-custom; not an
    /// OCI annotation.
    pub repository_directory: Option<String>,
    /// Documentation URL (→ `org.opencontainers.image.documentation`). Falls
    /// back to `repository`; see [`Package::effective_documentation`].
    pub documentation: Option<String>,
    /// SPDX License Expression (→ `org.opencontainers.image.licenses`).
    /// Mutually exclusive with `license_file`.
    pub license: Option<String>,
    /// Path to a non-standard license file. Mutually exclusive with `license`.
    pub license_file: Option<String>,
    /// Contact details of the people/organization responsible
    /// (→ `org.opencontainers.image.authors`).
    pub authors: Vec<String>,
    /// Minimum Wado compiler version required to build (a semver requirement,
    /// e.g. `">=0.5"`).
    pub wado_version: Option<String>,
    /// Whether the package may be published. Defaults to `true`.
    pub publish: bool,
    /// Unknown `[package]` keys (typos, unsupported). Reported as warnings.
    pub unknown_fields: Vec<String>,
}

impl Package {
    /// `namespace:name@version`.
    #[must_use]
    pub fn coordinate(&self) -> String {
        format!("{}@{}", self.unversioned_coordinate(), self.version)
    }

    /// `namespace:name`, the coordinate a dependency key names the package by.
    #[must_use]
    pub fn unversioned_coordinate(&self) -> String {
        format!("{}:{}", self.namespace, self.name)
    }

    /// Homepage, falling back to the repository URL when unset.
    #[must_use]
    pub fn effective_homepage(&self) -> Option<&str> {
        self.homepage.as_deref().or(self.repository.as_deref())
    }

    /// Documentation URL, falling back to the repository URL when unset.
    #[must_use]
    pub fn effective_documentation(&self) -> Option<&str> {
        self.documentation.as_deref().or(self.repository.as_deref())
    }
}

/// The `[workspace]` section of `wado-workspace.toml`.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub members: Vec<String>,
    pub dependencies: IndexMap<String, Dependency>,
    pub dev_dependencies: IndexMap<String, Dependency>,
    /// The `[workspace.package]` table: metadata members inherit.
    pub package: Option<WorkspacePackage>,
}

/// The `[workspace.package]` table: package metadata shared by members.
/// `version`/`repository`/`namespace` are force-inherited; the rest are
/// overridable defaults. See [`resolve_member`].
#[derive(Debug, Clone, Default)]
pub struct WorkspacePackage {
    pub version: Option<String>,
    pub repository: Option<String>,
    pub namespace: Option<String>,
    pub license: Option<String>,
    pub license_file: Option<String>,
    pub authors: Vec<String>,
    pub wado_version: Option<String>,
    /// Unknown keys in `[workspace.package]` (typos, or non-inheritable fields).
    /// Reported as warnings.
    pub unknown_fields: Vec<String>,
}

/// A single dependency declaration.
#[derive(Debug, Clone)]
pub struct Dependency {
    pub source: DependencySource,
}

/// The source of a dependency.
#[derive(Debug, Clone)]
pub enum DependencySource {
    /// Git repository dependency.
    Git {
        url: String,
        pin: GitPin,
        /// Subdirectory holding the package within the repository (monorepo).
        /// `None` means the repository root.
        directory: Option<String>,
    },
    /// Registry dependency.
    Registry {
        /// Registry alias name. `None` means use `"default"`.
        registry: Option<String>,
        /// Package identity in `namespace:name` format.
        package: String,
        /// Version specifier (e.g., `"^1.0.0"`).
        version: String,
    },
    /// Local path dependency.
    Path {
        path: String,
        /// Optional fallback source for publishing.
        publish_source: Option<Box<DependencySource>>,
    },
    /// Inherit from workspace.
    Workspace,
}

/// How a git dependency is pinned.
#[derive(Debug, Clone)]
pub enum GitPin {
    /// Semver range on git tags (e.g., `"^1.0.0"`).
    Version(String),
    /// Exact git ref (tag, branch, or commit SHA).
    Ref(String),
}

impl GitPin {
    /// Whether two packages built together may declare one git package by
    /// `self` and by `other`: two `version` requirements both hold, and a
    /// `ref` agrees only with itself, whatever commit either names.
    #[must_use]
    pub fn agrees_with(&self, other: &GitPin) -> bool {
        match (self, other) {
            (GitPin::Version(_), GitPin::Version(_)) => true,
            (GitPin::Ref(a), GitPin::Ref(b)) => a == b,
            (GitPin::Version(_), GitPin::Ref(_)) | (GitPin::Ref(_), GitPin::Version(_)) => false,
        }
    }
}

impl fmt::Display for GitPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitPin::Version(v) => write!(f, "version {v:?}"),
            GitPin::Ref(r) => write!(f, "ref {r:?}"),
        }
    }
}

impl FromStr for Manifest {
    type Err = ManifestError;

    /// Parse a `wado.toml` string into a `Manifest`.
    ///
    /// This performs both TOML parsing and semantic validation.
    fn from_str(toml_str: &str) -> Result<Self, Self::Err> {
        let raw: RawManifest = toml::from_str::<RawManifest>(toml_str)
            .map_err(|e| ManifestError::Toml(e.to_string()))?;
        let manifest = convert_raw(raw)?;
        validate::validate(&manifest)?;
        Ok(manifest)
    }
}

/// Errors from manifest parsing and validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// TOML syntax error.
    Toml(String),
    /// Name or namespace format violation.
    InvalidName {
        field: String,
        value: String,
        reason: String,
    },
    /// Missing required field.
    MissingField { section: String, field: String },
    /// Dependency has conflicting source types.
    ConflictingSource { dep_name: String, message: String },
    /// Git dependency needs exactly one of `version` or `ref`.
    GitVersionRefConflict { dep_name: String },
    /// A git dependency's `directory` is absolute or climbs out with `..`.
    GitDirectoryOutsideRepository { dep_name: String, directory: String },
    /// A git dependency's `directory` separates with `\`.
    GitDirectoryBackslash { dep_name: String, directory: String },
    /// Bare version without prefix.
    BareVersion { dep_name: String, version: String },
    /// Invalid version string.
    InvalidVersion {
        context: String,
        version: String,
        reason: String,
    },
    /// Registry dependency without a default registry defined.
    NoDefaultRegistry { dep_name: String },
    /// `[package]` set both `license` and `license-file` (mutually exclusive).
    ConflictingLicense,
    /// `[package].license` is not a valid SPDX license expression.
    InvalidLicense { value: String, reason: String },
    /// `[package].wado-version` is not a valid semver requirement.
    InvalidWadoVersion { value: String, reason: String },
    /// A workspace member set a field that is force-inherited from
    /// `[workspace.package]` (`version`, `repository`, or `namespace`).
    WorkspaceFieldOverride { field: String },
    /// `[workspace.package]` set both `license` and `license-file`.
    WorkspaceConflictingLicense,
    /// `[workspace.package].license` is not a valid SPDX expression.
    WorkspaceInvalidLicense { value: String, reason: String },
    /// `wado-workspace.toml` has a `[package]`, or a `wado.toml` beside it.
    PackageInWorkspace,
    /// A manifest file is there but cannot be read.
    Unreadable { path: String, reason: String },
    /// `wado.toml` has a `[workspace]`, which belongs in `wado-workspace.toml`.
    WorkspaceInManifest,
    /// A `[world]` value is neither an entry-path string nor a valid table.
    InvalidWorldEntry { world: String, reason: String },
    /// A `[package].exports` entry names no file the package can offer.
    InvalidExport { entry: String, reason: &'static str },
    /// A `[workspace].members` entry names no directory below the workspace.
    InvalidWorkspaceMember {
        member: String,
        source: InvalidMember,
    },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::Toml(msg) => write!(f, "TOML parse error: {msg}"),
            ManifestError::InvalidName {
                field,
                value,
                reason,
            } => write!(f, "invalid {field} {value:?}: {reason}"),
            ManifestError::MissingField { section, field } => {
                write!(f, "missing required field `{field}` in [{section}]")
            }
            ManifestError::ConflictingSource { dep_name, message } => {
                write!(f, "dependency {dep_name:?}: {message}")
            }
            ManifestError::GitVersionRefConflict { dep_name } => {
                write!(
                    f,
                    "dependency {dep_name:?}: git dependency must have exactly one of `version` or `ref`"
                )
            }
            ManifestError::GitDirectoryOutsideRepository {
                dep_name,
                directory,
            } => {
                write!(
                    f,
                    "dependency {dep_name:?}: `directory` {directory:?} must name a directory inside the repository"
                )
            }
            ManifestError::GitDirectoryBackslash {
                dep_name,
                directory,
            } => {
                write!(
                    f,
                    "dependency {dep_name:?}: `directory` {directory:?} must separate with `/`"
                )
            }
            ManifestError::BareVersion { dep_name, version } => {
                write!(
                    f,
                    "dependency {dep_name:?}: bare version {version:?} requires explicit prefix (^, ~, or =)"
                )
            }
            ManifestError::InvalidVersion {
                context,
                version,
                reason,
            } => write!(f, "{context}: invalid version {version:?}: {reason}"),
            ManifestError::NoDefaultRegistry { dep_name } => {
                write!(
                    f,
                    "dependency {dep_name:?}: registry dependency requires [registries].default"
                )
            }
            ManifestError::ConflictingLicense => write!(
                f,
                "[package]: `license` and `license-file` are mutually exclusive"
            ),
            ManifestError::InvalidLicense { value, reason } => write!(
                f,
                "[package].license {value:?} is not a valid SPDX expression: {reason}"
            ),
            ManifestError::InvalidWadoVersion { value, reason } => write!(
                f,
                "[package].wado-version {value:?} is not a valid version requirement: {reason}"
            ),
            ManifestError::WorkspaceFieldOverride { field } => write!(
                f,
                "[package].{field} is inherited from [workspace.package]; remove it from this member"
            ),
            ManifestError::WorkspaceConflictingLicense => write!(
                f,
                "[workspace.package]: `license` and `license-file` are mutually exclusive"
            ),
            ManifestError::WorkspaceInvalidLicense { value, reason } => write!(
                f,
                "[workspace.package].license {value:?} is not a valid SPDX expression: {reason}"
            ),
            ManifestError::PackageInWorkspace => write!(
                f,
                "a workspace is not a package: wado-workspace.toml has no [package] \
                 and no wado.toml beside it; put the package in a member directory"
            ),
            ManifestError::Unreadable { path, reason } => write!(f, "{path}: {reason}"),
            ManifestError::WorkspaceInManifest => write!(
                f,
                "[workspace] does not belong in wado.toml; \
                 move it to a wado-workspace.toml in this directory"
            ),
            ManifestError::InvalidWorldEntry { world, reason } => {
                write!(f, "[world].{world:?}: {reason}")
            }
            ManifestError::InvalidExport { entry, reason } => {
                write!(f, "[package].exports entry {entry:?} {reason}")
            }
            ManifestError::InvalidWorkspaceMember { member, source } => {
                write!(f, "[workspace].members {member:?}: {source}")
            }
        }
    }
}

impl std::error::Error for ManifestError {}

// --- Raw serde types for TOML deserialization ---

/// Convert one `[world]` value — a bare entry-path string, or a table with
/// `entry` and an optional `publish` flag (default `true`) — into a
/// [`WorldEntry`]. A table's unknown keys are collected (not dropped) so a typo
/// like `publsh = false` surfaces as a warning instead of silently leaving the
/// world published. Done by hand rather than via an untagged enum so type
/// mismatches give a clear error and extra keys are recoverable.
fn convert_world_entry(world: &str, value: toml::Value) -> Result<WorldEntry, ManifestError> {
    let invalid = |reason: &str| ManifestError::InvalidWorldEntry {
        world: world.to_string(),
        reason: reason.to_string(),
    };
    let (entry, publish, unknown_fields) = match value {
        toml::Value::String(entry) => (entry, true, Vec::new()),
        toml::Value::Table(mut table) => {
            let entry = match table.remove("entry") {
                Some(toml::Value::String(s)) => s,
                Some(_) => return Err(invalid("`entry` must be a string")),
                None => return Err(invalid("table form requires an `entry` path")),
            };
            let publish = match table.remove("publish") {
                Some(toml::Value::Boolean(b)) => b,
                Some(_) => return Err(invalid("`publish` must be a boolean")),
                None => true,
            };
            (entry, publish, table.keys().cloned().collect())
        }
        _ => return Err(invalid("must be an entry-path string or a table")),
    };
    if entry.is_empty() {
        return Err(invalid("entry path must not be empty"));
    }
    Ok(WorldEntry {
        entry,
        publish,
        unknown_fields,
    })
}

#[derive(Deserialize)]
struct RawManifest {
    package: Option<RawPackage>,
    world: Option<IndexMap<String, toml::Value>>,
    registries: Option<IndexMap<String, String>>,
    dependencies: Option<IndexMap<String, RawDependency>>,
    #[serde(rename = "dev-dependencies")]
    dev_dependencies: Option<IndexMap<String, RawDependency>>,
    #[serde(rename = "build-dependencies")]
    build_dependencies: Option<IndexMap<String, RawDependency>>,
    test: Option<RawTestSettings>,
    format: Option<RawFormatSettings>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize)]
struct RawWorkspaceManifest {
    workspace: Option<RawWorkspace>,
    registries: Option<IndexMap<String, String>>,
    package: Option<toml::Value>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

fn unknown_keys(captured: &BTreeMap<String, toml::Value>) -> Vec<String> {
    captured.keys().cloned().collect()
}

#[derive(Deserialize)]
struct RawTestSettings {
    exclude: Option<Vec<String>>,
    include: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct RawFormatSettings {
    exclude: Option<Vec<String>>,
    include: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct RawPackage {
    namespace: Option<String>,
    name: Option<String>,
    version: Option<String>,
    lib: Option<String>,
    exports: Option<Vec<String>>,
    description: Option<String>,
    homepage: Option<String>,
    repository: Option<String>,
    #[serde(rename = "repository-directory")]
    repository_directory: Option<String>,
    documentation: Option<String>,
    license: Option<String>,
    #[serde(rename = "license-file")]
    license_file: Option<String>,
    authors: Option<Vec<String>>,
    #[serde(rename = "wado-version")]
    wado_version: Option<String>,
    publish: Option<bool>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize, Default)]
struct RawWorkspace {
    members: Option<Vec<String>>,
    package: Option<RawWorkspacePackage>,
    dependencies: Option<IndexMap<String, RawDependency>>,
    #[serde(rename = "dev-dependencies")]
    dev_dependencies: Option<IndexMap<String, RawDependency>>,
}

/// The `[workspace.package]` table: shared metadata inherited by members. Only
/// the inheritable fields are accepted; other keys are reported as warnings.
#[derive(Deserialize, Default)]
struct RawWorkspacePackage {
    version: Option<String>,
    repository: Option<String>,
    namespace: Option<String>,
    license: Option<String>,
    #[serde(rename = "license-file")]
    license_file: Option<String>,
    authors: Option<Vec<String>>,
    #[serde(rename = "wado-version")]
    wado_version: Option<String>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize)]
struct RawDependency {
    git: Option<String>,
    version: Option<String>,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    directory: Option<String>,
    registry: Option<String>,
    package: Option<String>,
    path: Option<String>,
    workspace: Option<bool>,
}

fn convert_raw(raw: RawManifest) -> Result<Manifest, ManifestError> {
    if raw.unknown.contains_key("workspace") {
        return Err(ManifestError::WorkspaceInManifest);
    }
    let unknown_sections = unknown_keys(&raw.unknown);
    let package = raw.package.map(convert_package).transpose()?;
    let mut world = IndexMap::new();
    for (fq, value) in raw.world.unwrap_or_default() {
        let entry = convert_world_entry(&fq, value)?;
        world.insert(fq, entry);
    }
    let registries = raw.registries.unwrap_or_default();
    let dependencies = convert_deps(raw.dependencies.unwrap_or_default())?;
    let dev_dependencies = convert_deps(raw.dev_dependencies.unwrap_or_default())?;
    let build_dependencies = convert_deps(raw.build_dependencies.unwrap_or_default())?;
    let test = raw.test.map(convert_test).unwrap_or_default();
    let format = raw.format.map(convert_format).unwrap_or_default();

    Ok(Manifest {
        package,
        world,
        registries,
        dependencies,
        dev_dependencies,
        build_dependencies,
        test,
        format,
        unknown_sections,
        inherited_unknown_fields: Vec::new(),
    })
}

/// Parse a workspace member's manifest, inheriting metadata from the
/// `[workspace.package]` of the `wado-workspace.toml` in `workspace_toml`.
///
/// `version`/`repository`/`namespace` are force-inherited: if the member sets
/// one (and the workspace defines it) it is a [`ManifestError::WorkspaceFieldOverride`].
/// `license`/`license-file`/`authors`/`wado-version` are defaults the member may
/// override. The merge runs before conversion, so required fields (e.g.
/// `version`) may be supplied by the workspace.
///
/// # Errors
/// Propagates TOML, inheritance, and validation errors for the merged member,
/// including problems in the workspace file itself.
pub fn resolve_member(member_toml: &str, workspace_toml: &str) -> Result<Manifest, ManifestError> {
    let mut member_raw: RawManifest =
        toml::from_str(member_toml).map_err(|e| ManifestError::Toml(e.to_string()))?;
    let ws_pkg = workspace_toml
        .parse::<WorkspaceManifest>()?
        .workspace
        .package;
    let inherited_unknown_fields = ws_pkg
        .as_ref()
        .map(|p| p.unknown_fields.clone())
        .unwrap_or_default();

    if let (Some(pkg), Some(ws)) = (member_raw.package.as_mut(), ws_pkg.as_ref()) {
        inherit_workspace_package(pkg, ws)?;
    }

    let mut manifest = convert_raw(member_raw)?;
    manifest.inherited_unknown_fields = inherited_unknown_fields;
    validate::validate(&manifest)?;
    Ok(manifest)
}

/// Read `[workspace].members` from a `wado-workspace.toml` without full
/// validation, so finding which workspace governs a member does not depend on
/// the workspace file being valid; [`resolve_member`] reports what is wrong
/// with it. Returns each member's directory, or `None` when `[workspace].members`
/// is missing or an entry names no directory: such a workspace governs every
/// directory under it, so the member's resolution reports the entry.
#[must_use]
pub fn read_workspace_members(content: &str) -> Option<Vec<PathBuf>> {
    let table: toml::Table = toml::from_str(content).ok()?;
    table
        .get("workspace")?
        .as_table()?
        .get("members")?
        .as_array()?
        .iter()
        .map(|v| member_dir(v.as_str()?).ok())
        .collect()
}

fn inherit_workspace_package(
    pkg: &mut RawPackage,
    ws: &WorkspacePackage,
) -> Result<(), ManifestError> {
    inherit_forced(&mut pkg.version, ws.version.as_ref(), "version")?;
    inherit_forced(&mut pkg.repository, ws.repository.as_ref(), "repository")?;
    inherit_forced(&mut pkg.namespace, ws.namespace.as_ref(), "namespace")?;
    if pkg.license.is_none() && pkg.license_file.is_none() {
        pkg.license.clone_from(&ws.license);
        pkg.license_file.clone_from(&ws.license_file);
    }
    if pkg.authors.is_none() && !ws.authors.is_empty() {
        pkg.authors = Some(ws.authors.clone());
    }
    if pkg.wado_version.is_none() {
        pkg.wado_version.clone_from(&ws.wado_version);
    }
    Ok(())
}

fn inherit_forced(
    field: &mut Option<String>,
    ws_value: Option<&String>,
    name: &'static str,
) -> Result<(), ManifestError> {
    if let Some(ws_value) = ws_value {
        if field.is_some() {
            return Err(ManifestError::WorkspaceFieldOverride {
                field: name.to_string(),
            });
        }
        *field = Some(ws_value.clone());
    }
    Ok(())
}

fn convert_test(raw: RawTestSettings) -> TestSettings {
    TestSettings {
        exclude: raw.exclude.unwrap_or_default(),
        include: raw.include.unwrap_or_default(),
    }
}

fn convert_format(raw: RawFormatSettings) -> FormatSettings {
    FormatSettings {
        exclude: raw.exclude.unwrap_or_default(),
        include: raw.include.unwrap_or_default(),
    }
}

fn convert_package(raw: RawPackage) -> Result<Package, ManifestError> {
    let name = raw.name.ok_or_else(|| ManifestError::MissingField {
        section: "package".to_string(),
        field: "name".to_string(),
    })?;
    let version = raw.version.ok_or_else(|| ManifestError::MissingField {
        section: "package".to_string(),
        field: "version".to_string(),
    })?;
    let namespace = raw.namespace.ok_or_else(|| ManifestError::MissingField {
        section: "package".to_string(),
        field: "namespace".to_string(),
    })?;
    Ok(Package {
        namespace,
        name,
        version,
        lib: raw.lib,
        exports: raw
            .exports
            .unwrap_or_default()
            .iter()
            .map(|entry| entry.nfc().collect())
            .collect(),
        description: raw.description,
        homepage: raw.homepage,
        repository: raw.repository,
        repository_directory: raw.repository_directory,
        documentation: raw.documentation,
        license: raw.license,
        license_file: raw.license_file,
        authors: raw.authors.unwrap_or_default(),
        wado_version: raw.wado_version,
        publish: raw.publish.unwrap_or(true),
        unknown_fields: unknown_keys(&raw.unknown),
    })
}

fn convert_workspace(raw: RawWorkspace) -> Result<Workspace, ManifestError> {
    let members = raw.members.ok_or_else(|| ManifestError::MissingField {
        section: "workspace".to_string(),
        field: "members".to_string(),
    })?;
    for member in &members {
        member_dir(member).map_err(|source| ManifestError::InvalidWorkspaceMember {
            member: member.clone(),
            source,
        })?;
    }
    let dependencies = convert_deps(raw.dependencies.unwrap_or_default())?;
    let dev_dependencies = convert_deps(raw.dev_dependencies.unwrap_or_default())?;
    Ok(Workspace {
        members,
        dependencies,
        dev_dependencies,
        package: raw.package.map(convert_workspace_package),
    })
}

fn convert_workspace_package(raw: RawWorkspacePackage) -> WorkspacePackage {
    WorkspacePackage {
        version: raw.version,
        repository: raw.repository,
        namespace: raw.namespace,
        license: raw.license,
        license_file: raw.license_file,
        authors: raw.authors.unwrap_or_default(),
        wado_version: raw.wado_version,
        unknown_fields: unknown_keys(&raw.unknown),
    }
}

fn convert_deps(
    raw: IndexMap<String, RawDependency>,
) -> Result<IndexMap<String, Dependency>, ManifestError> {
    let mut result = IndexMap::new();
    for (name, raw_dep) in raw {
        let dep = convert_dep(&name, raw_dep)?;
        result.insert(name, dep);
    }
    Ok(result)
}

fn convert_dep(name: &str, raw: RawDependency) -> Result<Dependency, ManifestError> {
    validate::validate_dep_key(name)?;
    let conflict = |message: &str| ManifestError::ConflictingSource {
        dep_name: name.to_string(),
        message: message.to_string(),
    };

    if raw.workspace == Some(true) {
        let RawDependency {
            git: None,
            version: None,
            git_ref: None,
            directory: None,
            registry: None,
            package: None,
            path: None,
            workspace: _,
        } = raw
        else {
            return Err(conflict("`workspace = true` takes no other field"));
        };
        return Ok(Dependency {
            source: DependencySource::Workspace,
        });
    }
    if raw.package.is_some() && key_coordinate(name).is_some() {
        return Err(conflict(
            "a coordinate key is its own package, so it takes no `package`; a `lib:` key does",
        ));
    }
    if raw.git.is_some() {
        if raw.package.is_some() {
            return Err(conflict("cannot have both `git` and `package` sources"));
        }
        if raw.registry.is_some() {
            return Err(conflict("`registry` is only valid with a registry source"));
        }
    } else {
        if raw.directory.is_some() {
            return Err(conflict("`directory` is only valid with a `git` source"));
        }
        if raw.git_ref.is_some() {
            return Err(conflict("`ref` is only valid with a `git` source"));
        }
    }

    // A path source builds from the directory; a git or registry source beside
    // it is what publishing replaces it with.
    let remote = if raw.git.is_some() {
        Some(build_git_source(name, &raw)?)
    } else if raw.package.is_some() || raw.version.is_some() || raw.registry.is_some() {
        let package = match (&raw.package, key_coordinate(name)) {
            (Some(package), _) => package.clone(),
            (None, Some(coordinate)) => coordinate.to_string(),
            (None, None) => {
                return Err(conflict(
                    "a `lib:` key with a registry source needs a `package = \"ns:pkg\"` field",
                ));
            }
        };
        Some(build_registry_source(name, package, &raw)?)
    } else {
        None
    };
    let source = match (raw.path, remote) {
        (Some(path), publish_source) => DependencySource::Path {
            path,
            publish_source: publish_source.map(Box::new),
        },
        (None, Some(source)) => source,
        (None, None) => {
            return Err(conflict(
                "dependency must specify one of: `git`, `path`, `version`, or `workspace = true`",
            ));
        }
    };
    Ok(Dependency { source })
}

/// The URL a registry alias names. An omitted alias means `default`.
#[must_use]
pub fn registry_url<'a>(
    registries: &'a IndexMap<String, String>,
    alias: Option<&str>,
) -> Option<&'a String> {
    registries.get(alias.unwrap_or("default"))
}

fn build_git_source(name: &str, raw: &RawDependency) -> Result<DependencySource, ManifestError> {
    let url = raw.git.clone().expect("caller checked git is Some");

    let has_version = raw.version.is_some();
    let has_ref = raw.git_ref.is_some();

    if has_version == has_ref {
        return Err(ManifestError::GitVersionRefConflict {
            dep_name: name.to_string(),
        });
    }

    let pin = if let Some(version) = &raw.version {
        // Validate version specifier format
        VersionSpecifier::parse(version).map_err(|e| ManifestError::InvalidVersion {
            context: format!("dependency {name:?}"),
            version: version.clone(),
            reason: e.to_string(),
        })?;
        GitPin::Version(version.clone())
    } else {
        GitPin::Ref(raw.git_ref.clone().unwrap())
    };

    if let Some(directory) = &raw.directory {
        check_git_directory(name, directory)?;
    }

    Ok(DependencySource::Git {
        url,
        pin,
        directory: raw.directory.clone(),
    })
}

/// A git source's `directory` must stay inside the repository it is read
/// against: separated by `/`, relative on every OS, and never stepping out
/// with `..`.
///
/// # Errors
/// [`ManifestError::GitDirectoryBackslash`] for a `directory` holding a `\`,
/// and [`ManifestError::GitDirectoryOutsideRepository`] for one outside the
/// repository.
pub fn check_git_directory(dep_name: &str, directory: &str) -> Result<(), ManifestError> {
    if directory.contains('\\') {
        return Err(ManifestError::GitDirectoryBackslash {
            dep_name: dep_name.to_string(),
            directory: directory.to_string(),
        });
    }
    if is_absolute(directory) || directory.split('/').any(|segment| segment == "..") {
        return Err(ManifestError::GitDirectoryOutsideRepository {
            dep_name: dep_name.to_string(),
            directory: directory.to_string(),
        });
    }
    Ok(())
}

/// Whether `path` names a place on its own, a POSIX root or a Windows drive
/// or share, rather than one relative to the manifest declaring it.
pub(crate) fn is_absolute(path: &str) -> bool {
    split_root(path).is_some()
}

/// What separates two segments of a path as the host OS reads one: Windows
/// takes `\` as well, and elsewhere it is a byte of a name.
const SEPARATORS: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };

/// The root `path` starts at, spelled with `/`, and the rest of it: `/` for a
/// POSIX root, `C:/` for a drive, `//server/share/` for a Windows share, and
/// `C:` for a drive's current directory. `None` for a relative path.
fn split_root(path: &str) -> Option<(String, &str)> {
    if cfg!(windows)
        && let Some(share) = path
            .strip_prefix(SEPARATORS)
            .and_then(|rest| rest.strip_prefix(SEPARATORS))
    {
        let mut parts = share.splitn(3, SEPARATORS);
        let server = parts.next().unwrap_or_default();
        let name = parts.next().unwrap_or_default();
        return Some((
            format!("//{server}/{name}/"),
            parts.next().unwrap_or_default(),
        ));
    }
    if let Some(rest) = path.strip_prefix(SEPARATORS) {
        return Some(("/".to_string(), rest));
    }
    let mut chars = path.chars();
    if cfg!(windows)
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.next() == Some(':')
    {
        let (drive, rest) = path.split_at(2);
        return Some(match rest.strip_prefix(SEPARATORS) {
            Some(rest) => (format!("{drive}/"), rest),
            None => (drive.to_string(), rest),
        });
    }
    None
}

/// `path` joined onto the directory `base` (`""` for none), with `.` and each
/// `name/..` folded out by text. An absolute `path` names itself. No separator
/// is added after a `base` that ends in one, or after a bare drive, whose
/// `C:shared` is under the drive's current directory.
pub(crate) fn join_path(base: &str, path: &str) -> String {
    if base.is_empty() || is_absolute(path) {
        return fold_path(path);
    }
    let bare_drive = split_root(base).is_some_and(|(root, rest)| root == base && rest.is_empty());
    let separator = if base.ends_with(SEPARATORS) || bare_drive {
        ""
    } else {
        "/"
    };
    fold_path(&format!("{base}{separator}{path}"))
}

/// `path` with `.` and each `name/..` folded out by text, `/` between its
/// segments. A `..` at a root stays there; one above a drive's current
/// directory is kept, since what it names is not in the text.
fn fold_path(path: &str) -> String {
    let (root, rest) = split_root(path).unwrap_or((String::new(), path));
    let at_root = root.ends_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in rest.split(SEPARATORS) {
        match segment {
            "" | "." => {}
            ".." if segments.last().is_some_and(|last| *last != "..") => {
                segments.pop();
            }
            ".." if at_root => {}
            _ => segments.push(segment),
        }
    }
    format!("{root}{}", segments.join("/"))
}

// `package` is the resolved identity: the `package` field, or the key itself
// for an open coordinate.
fn build_registry_source(
    name: &str,
    package: String,
    raw: &RawDependency,
) -> Result<DependencySource, ManifestError> {
    let version = raw
        .version
        .clone()
        .ok_or_else(|| ManifestError::MissingField {
            section: format!("dependencies.{name}"),
            field: "version".to_string(),
        })?;

    // Validate version specifier format
    VersionSpecifier::parse(&version).map_err(|e| ManifestError::InvalidVersion {
        context: format!("dependency {name:?}"),
        version: version.clone(),
        reason: e.to_string(),
    })?;

    Ok(DependencySource::Registry {
        registry: raw.registry.clone(),
        package,
        version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    // A path folds as the OS reads `base/path`, and no `..` climbs past a root.
    #[test]
    fn a_path_joins_and_folds_as_the_os_reads_it() {
        let cases = [
            ("pkgs/a", "../b", "pkgs/b"),
            ("", "a/./b/../c", "a/c"),
            ("a", "../../b", "../b"),
            ("/repo/app", "../b", "/repo/b"),
            ("/a", "../../x", "/x"),
            ("/repo", "/other/x", "/other/x"),
            ("/", "x", "/x"),
        ];
        for (base, path, folded) in cases {
            assert_eq!(join_path(base, path), folded, "{base:?} + {path:?}");
        }
        assert!(is_absolute("/x"));
        assert!(!is_absolute("x/y"));
    }

    // Elsewhere `\` and `:` are bytes of a name, as the host reads them.
    #[cfg(not(windows))]
    #[test]
    fn a_backslash_and_a_drive_are_names_off_windows() {
        assert_eq!(join_path("x", r"..\b"), r"x/..\b");
        assert_eq!(join_path("x", "C:/../b"), "x/b");
        for path in [r"\x", "C:/x", r"\\srv\share"] {
            assert!(!is_absolute(path), "{path:?}");
        }
    }

    // Windows reads `\` as a separator, and a drive or a share as a root.
    #[cfg(windows)]
    #[test]
    fn a_windows_path_joins_and_folds_as_windows_reads_it() {
        let cases = [
            (r"C:\repo\app", "../b", "C:/repo/b"),
            ("C:/a", "../../x", "C:/x"),
            (r"C:\repo", r"D:\x\..\y", "D:/y"),
            (r"\\srv\share\a", "../../x", "//srv/share/x"),
            (r"\repo\app", r"..\b", "/repo/b"),
            (r"C:\repo", "C:shared", "C:shared"),
            (r"C:\repo", r"C:..\x\.\y", "C:../x/y"),
            ("C:", "shared", "C:shared"),
            ("C:/", "x", "C:/x"),
            ("/", "x", "/x"),
            (r"\", "x", "/x"),
        ];
        for (base, path, folded) in cases {
            assert_eq!(join_path(base, path), folded, "{base:?} + {path:?}");
        }
        for path in [r"\x", r"C:\x", r"\\srv\share"] {
            assert!(is_absolute(path), "{path:?}");
        }
    }

    #[test]
    fn parse_minimal() {
        let toml = r#"
[package]
namespace = "acme"
name = "my-app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let pkg = m.package.as_ref().unwrap();
        assert_eq!(pkg.coordinate(), "acme:my-app@0.1.0");
        assert_eq!(m.world_entry("wasi:cli/command"), Some("src/main.wado"));
    }

    #[test]
    fn a_package_without_a_namespace_is_refused() {
        let toml = "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n";
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_eq!(
            err.to_string(),
            "missing required field `namespace` in [package]"
        );
    }

    #[test]
    fn world_entry_publish_defaults_true_and_opts_out_via_table() {
        let toml = r#"
[package]
namespace = "acme"
name = "tool"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"
"core:kiln/generator" = { entry = "src/gen.wado" }
"wasi:http/service" = { entry = "src/server.wado", publish = false }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        // Bare string and table-without-publish both default to published.
        assert!(m.world["wasi:cli/command"].publish);
        assert_eq!(m.world["core:kiln/generator"].entry, "src/gen.wado");
        assert!(m.world["core:kiln/generator"].publish);
        // Explicit publish = false opts the single world out.
        assert!(!m.world["wasi:http/service"].publish);
        assert_eq!(m.world_entry("wasi:http/service"), Some("src/server.wado"));
    }

    #[test]
    fn unknown_key_in_world_table_warns_instead_of_silently_dropping() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:http/service" = { entry = "src/server.wado", publsh = false }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        // The typo'd key must not silently opt the world out.
        assert!(m.world["wasi:http/service"].publish);
        let warnings = m.warnings();
        assert!(
            warnings.iter().any(|w| matches!(w,
                ManifestWarning::UnknownField { section: Some(s), field }
                if s == "world.\"wasi:http/service\"" && field == "publsh")),
            "expected an unknown-field warning for the typo, got {warnings:?}"
        );
    }

    #[test]
    fn world_table_with_non_string_entry_is_a_clear_error() {
        let toml = "[package]\nnamespace = \"acme\"\nname = \"a\"\nversion = \"0.1.0\"\n\n[world]\n\"wasi:cli/command\" = { entry = 123 }\n";
        let err = toml.parse::<Manifest>().unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("wasi:cli/command") && msg.contains("entry"),
            "expected a clear [world] error, got {msg:?}"
        );
    }

    #[test]
    fn world_entry_with_empty_path_is_rejected() {
        let toml = "[package]\nnamespace = \"acme\"\nname = \"a\"\nversion = \"0.1.0\"\n\n[world]\n\"wasi:cli/command\" = \"\"\n";
        let err = toml.parse::<Manifest>().unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
    }

    #[test]
    fn parse_git_dep_with_version() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[dependencies]
"user:router" = { git = "https://github.com/user/router.git", version = "^1.0.0" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let dep = &m.dependencies["user:router"];
        assert_matches!(
            &dep.source,
            DependencySource::Git {
                url,
                pin: GitPin::Version(v),
                directory: None,
            } if url == "https://github.com/user/router.git" && v == "^1.0.0"
        );
    }

    #[test]
    fn parse_git_dep_with_directory() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"org:foo" = { git = "https://github.com/org/monorepo.git", version = "^1.0.0", directory = "packages/foo" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        assert_matches!(
            &m.dependencies["org:foo"].source,
            DependencySource::Git {
                pin: GitPin::Version(v),
                directory: Some(dir),
                ..
            } if v == "^1.0.0" && dir == "packages/foo"
        );
    }

    #[test]
    fn directory_without_git_is_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"lib:shared" = { path = "../shared", directory = "packages/foo" }
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(
            &err,
            ManifestError::ConflictingSource { message, .. } if message.contains("directory")
        );
    }

    #[test]
    fn parse_open_coordinate_registry_dep() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[registries]
default = "https://wa.dev"

[dependencies]
"mizchi:brotli" = { version = "^0.2.0" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let dep = &m.dependencies["mizchi:brotli"];
        assert_matches!(
            &dep.source,
            DependencySource::Registry {
                registry: None,
                package,
                version,
            } if package == "mizchi:brotli" && version == "^0.2.0"
        );
    }

    #[test]
    fn a_key_neither_an_open_coordinate_nor_an_alias_is_rejected() {
        let entries = [
            r#"router = { path = "../router" }"#,
            r#"router = { version = "^1.0.0" }"#,
            r#""core:json" = { path = "../json" }"#,
            r#""wasi:io" = { path = "../io" }"#,
        ];
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for entry in entries {
                let toml = format!(
                    r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[{section}]
{entry}
"#
                );
                assert_matches!(
                    toml.parse::<Manifest>().unwrap_err(),
                    ManifestError::InvalidName { ref field, .. } if field == "dependency key",
                    "[{section}] {entry}"
                );
            }
        }
    }

    #[test]
    fn a_field_the_source_does_not_take_is_rejected() {
        let entries = [
            r#""acme:geo" = { package = "evil:other", version = "^1.0.0" }"#,
            r#""acme:geo" = { path = "../geo", package = "acme:geo", version = "^1.0.0" }"#,
            r#""acme:geo" = { workspace = true, version = "^9.0.0" }"#,
            r#""acme:geo" = { workspace = true, registry = "other" }"#,
            r#""acme:geo" = { git = "https://example.com/g.git", ref = "main", registry = "other" }"#,
            r#""acme:geo" = { version = "^1.0.0", ref = "main" }"#,
            r#""lib:geo" = { path = "../geo", ref = "main" }"#,
        ];
        for entry in entries {
            let toml = format!(
                "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
                 [registries]\ndefault = \"oci://ghcr.io/acme\"\n\n[dependencies]\n{entry}\n"
            );
            assert_matches!(
                toml.parse::<Manifest>().unwrap_err(),
                ManifestError::ConflictingSource { .. },
                "{entry}"
            );
        }
    }

    #[test]
    fn a_coordinate_keys_path_publishes_as_that_coordinate() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"acme:geo" = { path = "../geo", version = "^1.0.0" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let DependencySource::Path {
            publish_source: Some(publish),
            ..
        } = &m.dependencies["acme:geo"].source
        else {
            panic!("{:?}", m.dependencies["acme:geo"].source);
        };
        assert_matches!(
            publish.as_ref(),
            DependencySource::Registry { package, version, .. }
                if package == "acme:geo" && version == "^1.0.0"
        );
    }

    #[test]
    fn dependency_key_with_three_segments_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"acme:router:x" = { path = "../router" }
"#;
        assert_matches!(
            toml.parse::<Manifest>().unwrap_err(),
            ManifestError::InvalidName { ref value, .. } if value == "acme:router:x"
        );
    }

    #[test]
    fn parse_lib_nickname_path_dep() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"lib:shared" = { path = "../shared" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let dep = &m.dependencies["lib:shared"];
        assert_matches!(
            &dep.source,
            DependencySource::Path { path, publish_source: None } if path == "../shared"
        );
    }

    #[test]
    fn parse_open_coordinate_with_explicit_registry() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[registries]
custom = "https://registry.example.com"

[dependencies]
"mizchi:brotli" = { registry = "custom", version = "^0.2.0" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let dep = &m.dependencies["mizchi:brotli"];
        assert_matches!(
            &dep.source,
            DependencySource::Registry {
                registry: Some(reg),
                package,
                version,
            } if reg == "custom" && package == "mizchi:brotli" && version == "^0.2.0"
        );
    }

    #[test]
    fn open_coordinate_missing_version_reports_missing_field() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[registries]
default = "oci://ghcr.io/acme"

[dependencies]
"mizchi:brotli" = { registry = "default" }
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(&err, ManifestError::MissingField { field, .. } if field == "version");
    }

    #[test]
    fn an_alias_with_a_registry_source_needs_a_package() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[registries]
default = "oci://ghcr.io/acme"

[dependencies]
"lib:foo" = { version = "^1.0.0" }
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(
            &err,
            ManifestError::ConflictingSource { message, .. } if message.contains("`package = \"ns:pkg\"`")
        );
    }

    #[test]
    fn open_coordinate_without_default_registry_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"mizchi:brotli" = { version = "^0.2.0" }
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(err, ManifestError::NoDefaultRegistry { .. });
    }

    #[test]
    fn parse_git_dep_with_ref() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[dependencies]
"user:router" = { git = "https://github.com/user/router.git", ref = "main" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let dep = &m.dependencies["user:router"];
        assert_matches!(
            &dep.source,
            DependencySource::Git {
                pin: GitPin::Ref(r),
                ..
            } if r == "main"
        );
    }

    #[test]
    fn git_both_version_and_ref_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[dependencies]
"lib:router" = { git = "https://example.com/r.git", version = "^1.0.0", ref = "main" }
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(err, ManifestError::GitVersionRefConflict { .. });
    }

    #[test]
    fn git_directory_outside_the_repository_rejected() {
        for directory in ["../sibling", "pkgs/../../up", "/abs"] {
            let toml = format!(
                "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
                 [dependencies]\n\
                 \"lib:router\" = {{ git = \"https://example.com/r.git\", ref = \"main\", directory = \"{directory}\" }}\n"
            );
            let err = toml.parse::<Manifest>().unwrap_err();
            assert_matches!(err, ManifestError::GitDirectoryOutsideRepository { .. });
        }
    }

    // One directory has one spelling, so it has one package identity: Windows
    // reads `\` as `/`, and Unix reads it as part of a name.
    #[test]
    fn git_directory_separated_by_a_backslash_rejected() {
        let toml = "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [dependencies]\n\
             \"lib:router\" = { git = \"https://example.com/r.git\", ref = \"main\", directory = 'pkgs\\router' }\n";
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(err, ManifestError::GitDirectoryBackslash { .. });
    }

    #[test]
    fn bare_version_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[dependencies]
"lib:regex" = { package = "docs:regex", version = "1.0.0" }
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(err, ManifestError::InvalidVersion { .. });
    }

    #[test]
    fn path_with_publish_source() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[dependencies]
"lib:shared" = { path = "../shared", package = "myorg:shared", version = "^0.1.0" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let dep = &m.dependencies["lib:shared"];
        match &dep.source {
            DependencySource::Path {
                path,
                publish_source,
            } => {
                assert_eq!(path, "../shared");
                assert!(publish_source.is_some());
                assert_matches!(
                    publish_source.as_deref(),
                    Some(DependencySource::Registry { .. })
                );
            }
            other => panic!("expected Path, got {other:?}"),
        }
    }

    #[test]
    fn parse_test_exclude() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[test]
exclude = ["wado-compiler/tests/**", "vendor/**"]
"#;
        let m = toml.parse::<Manifest>().unwrap();
        assert_eq!(m.test.exclude, vec!["wado-compiler/tests/**", "vendor/**"]);
    }

    #[test]
    fn test_section_defaults_when_omitted() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"
"#;
        let m = toml.parse::<Manifest>().unwrap();
        assert!(m.test.exclude.is_empty(), "{:?}", m.test.exclude);
        assert!(m.test.include.is_empty(), "{:?}", m.test.include);
    }

    #[test]
    fn parse_test_include() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[test]
exclude = ["lib/core/prelude/**"]
include = ["lib/**/*_test.wado"]
"#;
        let m = toml.parse::<Manifest>().unwrap();
        assert_eq!(m.test.exclude, vec!["lib/core/prelude/**"]);
        assert_eq!(m.test.include, vec!["lib/**/*_test.wado"]);
    }

    #[test]
    fn parse_format_exclude_include() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"

[format]
exclude = ["wado-compiler/tests/fixtures/**"]
include = ["wado-compiler/tests/fixtures/keepme.wado"]
"#;
        let m = toml.parse::<Manifest>().unwrap();
        assert_eq!(m.format.exclude, vec!["wado-compiler/tests/fixtures/**"]);
        assert_eq!(
            m.format.include,
            vec!["wado-compiler/tests/fixtures/keepme.wado"]
        );
    }

    #[test]
    fn format_section_defaults_when_omitted() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"
"#;
        let m = toml.parse::<Manifest>().unwrap();
        assert!(m.format.exclude.is_empty(), "{:?}", m.format.exclude);
        assert!(m.format.include.is_empty(), "{:?}", m.format.include);
    }

    #[test]
    fn workspace_dep() {
        let toml = r#"
[package]
namespace = "acme"
name = "member"
version = "0.1.0"
lib = "src/lib.wado"

[dependencies]
"acme:json" = { workspace = true }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        assert_matches!(
            m.dependencies["acme:json"].source,
            DependencySource::Workspace
        );
    }

    #[test]
    fn parse_package_metadata() {
        let toml = r#"
[package]
namespace = "myorg"
name = "my-app"
version = "0.1.0"
description = "A fast widget toolkit"
homepage = "https://wado-lang.org"
repository = "https://github.com/myorg/my-app"
repository-directory = "packages/foo"
documentation = "https://docs.wado-lang.org"
license = "MIT OR Apache-2.0"
authors = ["Alice <a@example.com>", "Bob"]
wado-version = ">=0.5"
publish = false
"#;
        let pkg = toml.parse::<Manifest>().unwrap().package.unwrap();
        assert_eq!(pkg.description.as_deref(), Some("A fast widget toolkit"));
        assert_eq!(pkg.homepage.as_deref(), Some("https://wado-lang.org"));
        assert_eq!(
            pkg.repository.as_deref(),
            Some("https://github.com/myorg/my-app")
        );
        assert_eq!(pkg.repository_directory.as_deref(), Some("packages/foo"));
        assert_eq!(
            pkg.documentation.as_deref(),
            Some("https://docs.wado-lang.org")
        );
        assert_eq!(pkg.license.as_deref(), Some("MIT OR Apache-2.0"));
        assert_eq!(pkg.authors, vec!["Alice <a@example.com>", "Bob"]);
        assert_eq!(pkg.wado_version.as_deref(), Some(">=0.5"));
        assert!(!pkg.publish);
    }

    #[test]
    fn metadata_defaults_when_omitted() {
        let toml = "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n";
        let pkg = toml.parse::<Manifest>().unwrap().package.unwrap();
        assert!(pkg.description.is_none());
        assert!(pkg.authors.is_empty(), "{:?}", pkg.authors);
        assert!(pkg.wado_version.is_none());
        assert!(pkg.publish, "publish defaults to true");
        assert!(pkg.repository_directory.is_none());
    }

    #[test]
    fn homepage_and_documentation_fall_back_to_repository() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
repository = "https://github.com/org/app"
"#;
        let pkg = toml.parse::<Manifest>().unwrap().package.unwrap();
        assert_eq!(pkg.effective_homepage(), Some("https://github.com/org/app"));
        assert_eq!(
            pkg.effective_documentation(),
            Some("https://github.com/org/app")
        );
    }

    #[test]
    fn explicit_homepage_overrides_repository_fallback() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
homepage = "https://app.example"
repository = "https://github.com/org/app"
"#;
        let pkg = toml.parse::<Manifest>().unwrap().package.unwrap();
        assert_eq!(pkg.effective_homepage(), Some("https://app.example"));
    }

    #[test]
    fn unknown_package_field_warns_but_parses() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
descshunption = "typo"
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let warnings = m.warnings();
        assert!(
            warnings.iter().any(|w| matches!(
                w,
                ManifestWarning::UnknownField { section: Some(s), field }
                    if s == "package" && field == "descshunption"
            )),
            "got {warnings:?}"
        );
    }

    #[test]
    fn unknown_top_level_section_warns_but_parses() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependancies]
"ns:x" = { version = "^1.0.0" }
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let warnings = m.warnings();
        assert!(
            warnings.iter().any(|w| matches!(
                w,
                ManifestWarning::UnknownField { section: None, field } if field == "dependancies"
            )),
            "got {warnings:?}"
        );
    }

    #[test]
    fn license_and_license_file_conflict_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
license = "MIT"
license-file = "LICENSE"
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(err, ManifestError::ConflictingLicense);
    }

    #[test]
    fn invalid_wado_version_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
wado-version = "not a req"
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(err, ManifestError::InvalidWadoVersion { .. });
    }

    fn with_exports(exports: &str) -> Result<Manifest, ManifestError> {
        format!("[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\nexports = [{exports}]\n").parse()
    }

    #[test]
    fn exports_parse_nfc_normalized() {
        let manifest = with_exports("\"grammar/Wado.g4\", \"src/cafe\u{301}.wado\"").unwrap();
        let exports = manifest.package.unwrap().exports;
        assert_eq!(exports, ["grammar/Wado.g4", "src/caf\u{e9}.wado"]);
    }

    #[test]
    fn exports_reject_what_is_not_a_package_file() {
        for entry in [
            "../up.wado",
            "src/../x.wado",
            "./x.wado",
            "/abs.wado",
            "src\\\\x.wado",
            "src//x.wado",
            "src/",
            "Makefile",
            "src/.hidden",
            "",
        ] {
            let err = with_exports(&format!("\"{entry}\"")).unwrap_err();
            assert_matches!(err, ManifestError::InvalidExport { .. }, "{entry:?}");
        }
    }

    #[test]
    fn exports_reject_a_repeated_entry() {
        let err = with_exports("\"src/caf\u{e9}.wado\", \"src/cafe\u{301}.wado\"").unwrap_err();
        assert_matches!(err, ManifestError::InvalidExport { .. });
    }

    #[test]
    fn valid_spdx_license_accepted() {
        for license in ["MIT", "MIT OR Apache-2.0", "Apache-2.0 WITH LLVM-exception"] {
            let toml = format!(
                "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\nlicense = \"{license}\"\n"
            );
            assert!(
                toml.parse::<Manifest>().is_ok(),
                "expected {license:?} to be accepted"
            );
        }
    }

    #[test]
    fn license_ref_for_nonstandard_license_accepted() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
license = "LicenseRef-Commercial"
"#;
        assert!(toml.parse::<Manifest>().is_ok());
    }

    #[test]
    fn invalid_spdx_license_rejected() {
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
license = "Definitely Not A License"
"#;
        let err = toml.parse::<Manifest>().unwrap_err();
        assert_matches!(err, ManifestError::InvalidLicense { .. });
    }

    const ROOT_WS: &str = r#"
[workspace]
members = ["packages/core"]

[workspace.package]
version = "0.2.0"
repository = "https://github.com/org/monorepo"
namespace = "org"
license = "MIT"
authors = ["Alice <a@example.com>"]
"#;

    #[test]
    fn member_inherits_workspace_metadata() {
        let member = r#"
[package]
name = "core"
description = "Shared core"
lib = "src/lib.wado"
"#;
        let pkg = resolve_member(member, ROOT_WS).unwrap().package.unwrap();
        assert_eq!(pkg.version, "0.2.0");
        assert_eq!(
            pkg.repository.as_deref(),
            Some("https://github.com/org/monorepo")
        );
        assert_eq!(pkg.namespace, "org");
        assert_eq!(pkg.license.as_deref(), Some("MIT"));
        assert_eq!(pkg.authors, vec!["Alice <a@example.com>"]);
        assert_eq!(pkg.name, "core");
        assert_eq!(pkg.description.as_deref(), Some("Shared core"));
    }

    #[test]
    fn member_overriding_forced_field_is_error() {
        for (field, line) in [
            ("version", "version = \"9.9.9\""),
            ("repository", "repository = \"https://example.com/other\""),
            ("namespace", "namespace = \"other\""),
        ] {
            let member = format!("[package]\nname = \"core\"\nlib = \"src/lib.wado\"\n{line}\n");
            let err = resolve_member(&member, ROOT_WS).unwrap_err();
            assert_matches!(
                &err,
                ManifestError::WorkspaceFieldOverride { field: f } if f == field,
                "field {field}"
            );
        }
    }

    #[test]
    fn a_member_with_a_workspace_table_points_to_the_workspace_file() {
        let member = "[package]\nname = \"core\"\n\n[workspace]\nmembers = [\"a\"]\n";
        assert_matches!(
            resolve_member(member, ROOT_WS),
            Err(ManifestError::WorkspaceInManifest)
        );
    }

    #[test]
    fn member_may_override_default_fields() {
        let member = r#"
[package]
name = "core"
lib = "src/lib.wado"
license = "Apache-2.0"
authors = ["Bob"]
"#;
        let pkg = resolve_member(member, ROOT_WS).unwrap().package.unwrap();
        assert_eq!(pkg.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(pkg.authors, vec!["Bob"]);
        assert_eq!(pkg.version, "0.2.0");
    }

    #[test]
    fn member_license_file_overrides_inherited_license_slot() {
        let member = r#"
[package]
name = "core"
lib = "src/lib.wado"
license-file = "LICENSE-CUSTOM"
"#;
        let pkg = resolve_member(member, ROOT_WS).unwrap().package.unwrap();
        assert_eq!(pkg.license_file.as_deref(), Some("LICENSE-CUSTOM"));
        assert!(pkg.license.is_none(), "inherited license must not coexist");
    }

    #[test]
    fn member_missing_version_without_workspace_version_errors() {
        let root = r#"
[workspace]
members = ["packages/core"]

[workspace.package]
repository = "https://github.com/org/monorepo"
"#;
        let member = "[package]\nname = \"core\"\nlib = \"src/lib.wado\"\n";
        let err = resolve_member(member, root).unwrap_err();
        assert_matches!(&err, ManifestError::MissingField { field, .. } if field == "version");
    }

    #[test]
    fn member_resolution_surfaces_root_workspace_package_typo() {
        let root = r#"
[workspace]
members = ["packages/core"]

[workspace.package]
version = "0.1.0"
namespace = "org"
licence = "MIT"
"#;
        let member = "[package]\nname = \"core\"\nlib = \"src/lib.wado\"\n";
        let m = resolve_member(member, root).unwrap();
        let warnings = m.warnings();
        assert!(
            warnings.iter().any(|w| matches!(
                w,
                ManifestWarning::UnknownField { section: Some(s), field }
                    if s == "workspace.package" && field == "licence"
            )),
            "got {warnings:?}"
        );
    }

    #[test]
    fn workspace_package_conflicting_license_attributed_to_workspace() {
        let root = r#"
[workspace]
members = ["packages/core"]

[workspace.package]
version = "0.1.0"
license = "MIT"
license-file = "LICENSE"
"#;
        let member = "[package]\nname = \"core\"\nlib = \"src/lib.wado\"\n";
        let err = resolve_member(member, root).unwrap_err();
        assert_matches!(err, ManifestError::WorkspaceConflictingLicense);
        let err = root.parse::<WorkspaceManifest>().unwrap_err();
        assert_matches!(err, ManifestError::WorkspaceConflictingLicense);
    }

    #[test]
    fn workspace_package_invalid_spdx_rejected() {
        let root = r#"
[workspace]
members = ["packages/core"]

[workspace.package]
version = "0.1.0"
license = "Not A License"
"#;
        let err = root.parse::<WorkspaceManifest>().unwrap_err();
        assert_matches!(err, ManifestError::WorkspaceInvalidLicense { .. });
    }

    // A member that names no directory would govern nothing, and the package it
    // meant would silently fall outside the workspace.
    #[test]
    fn a_members_pattern_is_rejected() {
        let err = "[workspace]\nmembers = [\"packages/*\"]\n"
            .parse::<WorkspaceManifest>()
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "[workspace].members \"packages/*\": a member is a directory, not a pattern: list each one"
        );
    }

    #[test]
    fn unknown_workspace_package_field_warns() {
        let toml = r#"
[workspace]
members = ["packages/core"]

[workspace.package]
version = "0.1.0"
description = "not inheritable"
"#;
        let m = toml.parse::<WorkspaceManifest>().unwrap();
        let warnings = m.warnings();
        assert!(
            warnings.iter().any(|w| matches!(
                w,
                ManifestWarning::UnknownField { section: Some(s), field }
                    if s == "workspace.package" && field == "description"
            )),
            "got {warnings:?}"
        );
    }
}
