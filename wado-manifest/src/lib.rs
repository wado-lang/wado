pub mod cache;
pub mod dependency;
mod lockfile;
mod manifest;
mod metadata;
mod path_pattern;
mod provider;
mod resolve;
mod validate;
mod version;
pub mod workspace;

pub use dependency::RegistryComponentNeed;
pub use lockfile::{LOCK_FILENAME, LockFile, LockFileError, LockedPackage, LockedRemote};
pub use manifest::{
    Dependency, DependencySource, FormatSettings, GitPin, Manifest, ManifestError, ManifestWarning,
    Package, TestSettings, Workspace, WorkspaceManifest, WorkspacePackage, WorldEntry,
    read_workspace_members, registry_url, resolve_member,
};
pub use metadata::{
    LICENSE_SECTION, MetadataSection, REPOSITORY_DIRECTORY_SECTION, license_ref_id,
    metadata_sections,
};
pub use path_pattern::{PathPattern, PathPatternError};
pub use provider::{
    DependencyProvider, GitTagInfo, InMemoryDependencyProvider, ProviderError, RegistryPackageInfo,
};
pub use resolve::{ResolveError, resolve};
pub use validate::{PublishError, validate_for_publish};
pub use version::{Version, VersionError, VersionSpecifier};
pub use workspace::{MANIFEST_FILENAME, WALK_MATCH_OPTIONS, WORKSPACE_FILENAME};
