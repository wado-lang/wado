//! A [`DependencyProvider`] for `wado update`: path deps from disk, git deps
//! from their repositories (via [`crate::git`]), and registry deps from an OCI
//! registry (via [`crate::oci`]).

use std::future::{Future, ready};
use std::path::PathBuf;

use wado_manifest::{
    DependencyProvider, GitTagInfo, Manifest, ProviderError, RegistryPackageInfo, Version,
};

use crate::compile::empty_manifest;
use crate::git::{fetch_manifest, resolve_ref};
use crate::graph_access::provider_may_reach;
use crate::{git, oci};
use wado_host::sync::joined;

/// Parse an image tag into a semver [`Version`], stripping an optional leading
/// letter prefix (`v1.2.3`, `release1.2.3`) as the manifest WEP's git-tag rule
/// does. Tags that are not semver (e.g. `latest`) yield `None` and are ignored.
pub(crate) fn parse_version_tag(tag: &str) -> Option<Version> {
    if let Ok(version) = Version::parse(tag) {
        return Some(version);
    }
    let rest = tag.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    (rest.len() < tag.len())
        .then(|| Version::parse(rest).ok())
        .flatten()
}

pub struct FilesystemProvider {
    root: PathBuf,
}

impl FilesystemProvider {
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn read_path_manifest(&self, path: &str) -> Result<(String, Manifest), ProviderError> {
        let full = self.root.join(path);
        let place = std::fs::canonicalize(&full).map_err(|e| git::io_err(&full, &e))?;
        let toml_path = place.join("wado.toml");
        // A single-file path dep (or a dir without a wado.toml) has no transitive deps.
        let manifest = if toml_path.is_file() {
            git::read_package_manifest(&place)?
        } else {
            empty_manifest()
        };
        Ok((place.display().to_string(), manifest))
    }
}

// Run a blocking git operation on the blocking pool.
async fn on_blocking<T, F>(f: F) -> Result<T, ProviderError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ProviderError> + Send + 'static,
{
    joined(tokio::task::spawn_blocking(f).await)
}

impl DependencyProvider for FilesystemProvider {
    fn list_registry_versions(
        &self,
        registry_url: &str,
        package: &str,
    ) -> impl Future<Output = Result<Vec<Version>, ProviderError>> + Send {
        let registry_url = registry_url.to_string();
        let package = package.to_string();
        async move {
            let source = format!("{registry_url}/{package}");
            provider_may_reach(&source)?;
            let reference =
                oci::reference(&registry_url, &package, "0.0.0").map_err(|message| {
                    ProviderError::NotFound {
                        source: source.clone(),
                        message,
                    }
                })?;
            let tags =
                oci::list_tags(&reference)
                    .await
                    .map_err(|e| ProviderError::NetworkError {
                        url: source,
                        message: e.to_string(),
                    })?;
            Ok(tags.iter().filter_map(|t| parse_version_tag(t)).collect())
        }
    }

    fn fetch_registry_package(
        &self,
        registry_url: &str,
        package: &str,
        version: &Version,
    ) -> impl Future<Output = Result<RegistryPackageInfo, ProviderError>> + Send {
        let registry_url = registry_url.to_string();
        let package = package.to_string();
        let version = version.clone();
        async move {
            let source = format!("{registry_url}/{package}@{version}");
            provider_may_reach(&source)?;
            let reference = oci::reference(&registry_url, &package, &version.to_string()).map_err(
                |message| ProviderError::NotFound {
                    source: source.clone(),
                    message,
                },
            )?;
            let integrity = oci::manifest_digest(&reference).await.map_err(|e| {
                let message = e.to_string();
                if oci::is_manifest_unknown(&e) {
                    ProviderError::NotFound { source, message }
                } else {
                    ProviderError::NetworkError {
                        url: source,
                        message,
                    }
                }
            })?;
            // A published Wado package is a standalone Component Model artifact:
            // no transitive Wado dependencies and no source entry module. The
            // lock records the resolved version and the manifest digest.
            Ok(RegistryPackageInfo {
                manifest: empty_manifest(),
                integrity,
            })
        }
    }

    fn list_git_tags(
        &self,
        url: &str,
    ) -> impl Future<Output = Result<Vec<GitTagInfo>, ProviderError>> + Send {
        let url = url.to_string();
        on_blocking(move || git::list_tags(&url))
    }

    fn resolve_git_ref(
        &self,
        url: &str,
        ref_name: &str,
    ) -> impl Future<Output = Result<String, ProviderError>> + Send {
        let url = url.to_string();
        let ref_name = ref_name.to_string();
        on_blocking(move || resolve_ref(&url, &ref_name))
    }

    fn fetch_git_manifest(
        &self,
        url: &str,
        sha: &str,
        directory: Option<&str>,
    ) -> impl Future<Output = Result<Manifest, ProviderError>> + Send {
        let url = url.to_string();
        let sha = sha.to_string();
        let directory = directory.map(str::to_string);
        on_blocking(move || fetch_manifest(&url, &sha, directory.as_deref()))
    }

    fn fetch_git_path_manifest(
        &self,
        url: &str,
        version: &Version,
        sha: &str,
        directory: &str,
        path: &str,
    ) -> impl Future<Output = Result<Option<(String, Manifest)>, ProviderError>> + Send {
        let (url, version, sha) = (url.to_string(), version.to_string(), sha.to_string());
        let (directory, path) = (directory.to_string(), path.to_string());
        on_blocking(move || git::path_manifest(&url, &version, &sha, &directory, &path))
    }

    fn load_path_manifest(
        &self,
        path: &str,
    ) -> impl Future<Output = Result<(String, Manifest), ProviderError>> + Send {
        ready(self.read_path_manifest(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::resolve_manifest;
    use std::assert_matches;
    use std::future::Future;
    use wado_lsp::host::discovery::Disk;

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn path_dep_resolves_to_empty_lock() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("wado.toml"),
            r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"lib:shared" = { path = "shared" }
"#,
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join("shared")).unwrap();
        std::fs::write(
            tmp.path().join("shared/wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"shared\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        let manifest: Manifest = std::fs::read_to_string(tmp.path().join("wado.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let provider = FilesystemProvider::new(tmp.path().to_path_buf());
        let locked = block_on(wado_manifest::resolve(
            &[(&manifest, "")],
            &[],
            &[],
            &provider,
        ))
        .unwrap();
        assert!(locked.is_empty(), "path deps are not locked: {locked:?}");
    }

    // A directory is one place however a path spells it, and two directories
    // are two places whatever they declare.
    #[cfg(unix)]
    #[test]
    fn a_path_names_the_directory_it_reaches() {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["a", "b"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
            std::fs::write(
                tmp.path().join(dir).join("wado.toml"),
                "[package]\nnamespace = \"acme\"\nname = \"c\"\nversion = \"0.1.0\"\n",
            )
            .unwrap();
        }
        std::os::unix::fs::symlink(tmp.path().join("a"), tmp.path().join("link")).unwrap();
        let provider = FilesystemProvider::new(tmp.path().to_path_buf());
        let place = |path| provider.read_path_manifest(path).unwrap().0;
        assert_eq!(place("a"), place("b/../link"));
        assert_ne!(place("a"), place("b"));
        assert_matches!(
            provider.read_path_manifest("missing"),
            Err(ProviderError::NotFound { .. })
        );
    }

    #[test]
    fn path_dep_that_is_a_workspace_member_inherits_version() {
        // A path dependency pointing at a workspace member resolves: the member
        // force-inherits `version` from `[workspace.package]`, so loading it must
        // apply inheritance rather than fail a standalone parse on missing
        // `version`.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("wado-workspace.toml"),
            r#"
[workspace]
members = ["app", "member"]

[workspace.package]
version = "0.3.0"
namespace = "acme"
"#,
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join("app")).unwrap();
        std::fs::write(
            tmp.path().join("app/wado.toml"),
            r#"
[package]
name = "app"

[dependencies]
"lib:member" = { path = "../member" }
"#,
        )
        .unwrap();
        // The dependency member omits `version` (inherited from the workspace).
        std::fs::create_dir(tmp.path().join("member")).unwrap();
        std::fs::write(
            tmp.path().join("member/wado.toml"),
            "[package]\nname = \"member\"\n",
        )
        .unwrap();

        let app_dir = tmp.path().join("app");
        let manifest = resolve_manifest(
            &app_dir,
            &std::fs::read_to_string(app_dir.join("wado.toml")).unwrap(),
            &Disk,
        )
        .unwrap();
        let provider = FilesystemProvider::new(app_dir);
        let locked = block_on(wado_manifest::resolve(
            &[(&manifest, "")],
            &[],
            &[],
            &provider,
        ))
        .unwrap();
        assert!(locked.is_empty(), "path deps are not locked: {locked:?}");
    }

    #[test]
    fn non_oci_registry_url_is_rejected() {
        // A registry dependency needs an `oci://` registry; anything else is
        // rejected before any network access.
        let provider = FilesystemProvider::new(".".into());
        let err = block_on(provider.list_registry_versions("https://wa.dev", "mizchi:brotli"))
            .unwrap_err();
        assert_matches!(err, ProviderError::NotFound { .. });
    }

    #[test]
    fn parses_semver_tags_and_ignores_others() {
        assert_eq!(parse_version_tag("0.0.9"), Version::parse("0.0.9").ok());
        assert_eq!(parse_version_tag("v1.2.3"), Version::parse("1.2.3").ok());
        assert_eq!(
            parse_version_tag("release2.0.0"),
            Version::parse("2.0.0").ok()
        );
        assert_eq!(parse_version_tag("latest"), None);
        assert_eq!(parse_version_tag("overwrite-test"), None);
    }
}
