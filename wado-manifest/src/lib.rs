pub mod cache;
pub mod dependency;
mod lockfile;
mod manifest;
mod metadata;
mod provider;
mod resolve;
mod validate;
mod version;
pub mod workspace;

pub use dependency::RegistryComponentNeed;
pub use lockfile::{
    LOCK_FILENAME, LockFile, LockFileError, LockedGit, LockedPackage, LockedRemote, LockedSource,
    PinKey,
};
pub use manifest::{
    Dependency, DependencySource, DevDependencies, FormatSettings, GitPin, Manifest, ManifestError,
    ManifestWarning, Package, TestSettings, Workspace, WorkspaceManifest, WorkspacePackage,
    WorldEntry, check_git_directory, read_workspace_members, registry_url, resolve_member,
};
pub use metadata::{
    LICENSE_SECTION, MetadataSection, REPOSITORY_DIRECTORY_SECTION, license_ref_id,
    metadata_sections,
};
pub use provider::{
    DependencyProvider, GitTagInfo, InMemoryDependencyProvider, ProviderError, RegistryPackageInfo,
};
pub use resolve::{ResolveError, Solution, resolve, resolve_with_beyond};
pub use validate::{PublishError, validate_dep_key, validate_for_publish};
pub use version::{Version, VersionError, VersionSpecifier};
pub use workspace::{MANIFEST_FILENAME, WORKSPACE_FILENAME};
