use std::assert_matches;
use wado_manifest::{DependencySource, GitPin, Manifest, ManifestError, WorkspaceManifest};

#[test]
fn package_lib_entry_parsed() {
    let toml = r#"
[package]
namespace = "acme"
name = "greet"
version = "0.1.0"
lib = "src/lib.wado"
"#;
    let m: Manifest = toml.parse().unwrap();
    assert_eq!(m.package.unwrap().lib.as_deref(), Some("src/lib.wado"));
}

#[test]
fn package_lib_absent_is_none() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
"#;
    let m: Manifest = toml.parse().unwrap();
    assert!(m.package.unwrap().lib.is_none());
}

#[test]
fn full_manifest_from_wep() {
    let toml = r#"
[package]
namespace = "myorg"
name = "my-app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"

[registries]
default = "https://wa.dev"

[dependencies]
"user:router" = { git = "https://github.com/user/router.git", version = "^1.0.0" }
"lib:regex" = { package = "docs:regex", version = "^0.1.0" }
"lib:shared" = { path = "../shared" }

[dev-dependencies]
"user:bench" = { git = "https://gitlab.com/user/bench.git", ref = "main" }
"#;
    let m: Manifest = toml.parse().unwrap();
    let pkg = m.package.as_ref().unwrap();
    assert_eq!(pkg.namespace, "myorg");
    assert_eq!(pkg.name, "my-app");
    assert_eq!(pkg.version, "0.1.0");
    assert_eq!(m.world_entry("wasi:cli/command"), Some("src/main.wado"));
    assert!(m.world_entry("wasi:http/service").is_none());

    assert_eq!(m.registries["default"], "https://wa.dev");

    // Git dep with version
    assert_matches!(
        &m.dependencies["user:router"].source,
        DependencySource::Git {
            url,
            pin: GitPin::Version(v),
            ..
        } if url == "https://github.com/user/router.git" && v == "^1.0.0"
    );

    // Registry dep
    assert_matches!(
        &m.dependencies["lib:regex"].source,
        DependencySource::Registry {
            registry: None,
            package,
            version,
        } if package == "docs:regex" && version == "^0.1.0"
    );

    // Path dep
    assert_matches!(
        &m.dependencies["lib:shared"].source,
        DependencySource::Path {
            path,
            publish_source: None,
        } if path == "../shared"
    );

    // Dev dep with ref
    assert_matches!(
        &m.dev_dependencies["user:bench"].source,
        DependencySource::Git {
            url,
            pin: GitPin::Ref(r),
            ..
        } if url == "https://gitlab.com/user/bench.git" && r == "main"
    );
}

#[test]
fn workspace_manifest() {
    let toml = r#"
[workspace]
members = ["packages/*"]

[workspace.dependencies]
"std:json" = { package = "std:json", version = "^1.0.0" }

[workspace.dev-dependencies]
"user:bench" = { git = "https://gitlab.com/user/bench.git", version = "^0.1.0" }

[registries]
default = "https://wa.dev"
"#;
    let m: WorkspaceManifest = toml.parse().unwrap();
    let ws = &m.workspace;
    assert_eq!(ws.members, vec!["packages/*"]);
    assert!(ws.dependencies.contains_key("std:json"));
    assert!(ws.dev_dependencies.contains_key("user:bench"));
    assert_eq!(m.registries["default"], "https://wa.dev");
}

#[test]
fn a_workspace_dependency_key_is_a_coordinate_or_a_nickname() {
    for section in ["dependencies", "dev-dependencies"] {
        let toml = format!(
            r#"
[workspace]
members = ["packages/*"]

[workspace.{section}]
json = {{ path = "json" }}
"#
        );
        assert_matches!(
            toml.parse::<WorkspaceManifest>(),
            Err(ManifestError::InvalidName { ref value, .. }) if value == "json",
            "[workspace.{section}]"
        );
    }
}

#[test]
fn a_workspace_has_no_package() {
    let toml = r#"
[workspace]
members = ["packages/*"]

[package]
namespace = "acme"
name = "monorepo-root"
version = "0.1.0"
"#;
    assert_matches!(
        toml.parse::<WorkspaceManifest>(),
        Err(ManifestError::PackageInWorkspace)
    );
}

#[test]
fn a_workspace_table_in_a_manifest_points_to_the_workspace_file() {
    let toml = r#"
[workspace]
members = ["packages/*"]
"#;
    let err = toml.parse::<Manifest>().unwrap_err();
    assert_matches!(err, ManifestError::WorkspaceInManifest);
    assert!(err.to_string().contains("wado-workspace.toml"));
}

#[test]
fn generator_world_absent_default() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "main.wado"
"#;
    let m: Manifest = toml.parse().unwrap();
    assert!(m.world_entry("core:kiln/generator").is_none());
}

#[test]
fn generator_world_accepted() {
    let toml = r#"
[package]
namespace = "acme"
name = "gen"
version = "0.1.0"

[world]
"core:kiln/generator" = "src/generator.wado"
"#;
    let m: Manifest = toml.parse().unwrap();
    assert_eq!(
        m.world_entry("core:kiln/generator"),
        Some("src/generator.wado")
    );
}

#[test]
fn generator_and_command_coexist() {
    let toml = r#"
[package]
namespace = "acme"
name = "dual"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"
"core:kiln/generator" = "src/generator.wado"
"#;
    let m = toml.parse::<Manifest>().unwrap();
    assert_eq!(m.world_entry("wasi:cli/command"), Some("src/main.wado"));
    assert_eq!(
        m.world_entry("core:kiln/generator"),
        Some("src/generator.wado")
    );
}

#[test]
fn missing_package_name() {
    let toml = r#"
[package]
version = "0.1.0"
"#;
    let err = toml.parse::<Manifest>().unwrap_err();
    assert_matches!(
        err,
        ManifestError::MissingField {
            section,
            field,
        } if section == "package" && field == "name"
    );
}

#[test]
fn missing_package_version() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
"#;
    let err = toml.parse::<Manifest>().unwrap_err();
    assert_matches!(
        err,
        ManifestError::MissingField {
            section,
            field,
        } if section == "package" && field == "version"
    );
}

#[test]
fn no_source_specified() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
command = "main.wado"

[dependencies]
"lib:oops" = {}
"#;
    let err = toml.parse::<Manifest>().unwrap_err();
    assert_matches!(err, ManifestError::ConflictingSource { .. });
}

#[test]
fn git_and_package_conflict() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
command = "main.wado"

[dependencies]
"ns:x" = { git = "https://example.com/x.git", package = "ns:x", version = "^1.0.0" }
"#;
    let err = toml.parse::<Manifest>().unwrap_err();
    assert_matches!(err, ManifestError::ConflictingSource { .. });
}

#[test]
fn workspace_combined_with_path_rejected() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
command = "main.wado"

[dependencies]
"ns:x" = { workspace = true, path = "../x" }
"#;
    let err = toml.parse::<Manifest>().unwrap_err();
    assert_matches!(err, ManifestError::ConflictingSource { .. });
}

#[test]
fn git_neither_version_nor_ref() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
command = "main.wado"

[dependencies]
"ns:x" = { git = "https://example.com/x.git" }
"#;
    let err = toml.parse::<Manifest>().unwrap_err();
    assert_matches!(err, ManifestError::GitVersionRefConflict { .. });
}

#[test]
fn version_specifier_types() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
command = "main.wado"

[registries]
default = "https://wa.dev"

[dependencies]
"ns:a" = { version = "^1.0.0" }
"ns:b" = { version = "~2.3.0" }
"ns:c" = { version = "=0.5.1" }
"#;
    let m: Manifest = toml.parse().unwrap();
    assert_matches!(
        &m.dependencies["ns:a"].source,
        DependencySource::Registry { version, .. } if version == "^1.0.0"
    );
    assert_matches!(
        &m.dependencies["ns:b"].source,
        DependencySource::Registry { version, .. } if version == "~2.3.0"
    );
    assert_matches!(
        &m.dependencies["ns:c"].source,
        DependencySource::Registry { version, .. } if version == "=0.5.1"
    );
}

#[test]
fn path_with_git_publish_source() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
command = "main.wado"

[dependencies]
"org:shared" = { path = "../shared", git = "https://github.com/org/shared.git", version = "^0.1.0" }
"#;
    let m: Manifest = toml.parse().unwrap();
    match &m.dependencies["org:shared"].source {
        DependencySource::Path {
            path,
            publish_source,
        } => {
            assert_eq!(path, "../shared");
            assert_matches!(
                publish_source.as_deref(),
                Some(DependencySource::Git { .. })
            );
        }
        other => panic!("expected Path, got {other:?}"),
    }
}

#[test]
fn registry_with_named_registry() {
    let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"
command = "main.wado"

[registries]
custom = "https://registry.example.com"

[dependencies]
"lib:special" = { registry = "custom", package = "ns:lib", version = "^1.0.0" }
"#;
    let m: Manifest = toml.parse().unwrap();
    assert_matches!(
        &m.dependencies["lib:special"].source,
        DependencySource::Registry {
            registry: Some(reg),
            package,
            version,
        } if reg == "custom" && package == "ns:lib" && version == "^1.0.0"
    );
}

#[test]
fn multiple_entry_points() {
    let toml = r#"
[package]
namespace = "acme"
name = "devtool"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/cli.wado"
"wasi:http/service" = "src/dashboard.wado"
"#;
    let m: Manifest = toml.parse().unwrap();
    assert_eq!(m.world_entry("wasi:cli/command"), Some("src/cli.wado"));
    assert_eq!(
        m.world_entry("wasi:http/service"),
        Some("src/dashboard.wado")
    );
}

#[test]
fn error_display() {
    let err = ManifestError::BareVersion {
        dep_name: "regex".to_string(),
        version: "1.0.0".to_string(),
    };
    let msg = err.to_string();
    assert!(msg.contains("regex"));
    assert!(msg.contains("1.0.0"));
    assert!(msg.contains("prefix"));
}
