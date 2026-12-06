//! `wado update` — resolve the project's dependency graph and write `wado.lock`.

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use wado_lsp::host::discovery::Disk;
use wado_manifest::{LockFile, LockedPackage, Manifest};

use crate::args::{self, CliExit};
use crate::build_dep::resolve_build_dependencies;
use crate::manifest::{LockScope, discover, emit_manifest_warnings, hold_lock_file};
use crate::registry::FilesystemProvider;

#[derive(Debug)]
pub struct UpdateOptions {}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado update [options]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Resolve the project's dependencies and write wado.lock."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    writeln!(buf, "  -h, --help  Show this help message").unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<UpdateOptions, CliExit> {
    let usage = format_usage();
    if let Some(arg) = args::next_arg(&mut parser)? {
        return match arg {
            lexopt::Arg::Long("help") | lexopt::Arg::Short('h') => Err(CliExit::help(usage)),
            other => Err(args::unexpected_arg(other, &usage)),
        };
    }
    Ok(UpdateOptions {})
}

pub async fn run(_opts: UpdateOptions) -> Result<(), CliExit> {
    let cwd = std::env::current_dir()
        .map_err(|e| CliExit::error(format!("cannot get current directory: {e}")))?;
    if let Some(project) = discover(&cwd, &Disk).map_err(CliExit::error)? {
        emit_manifest_warnings(&project);
    }
    let scope = LockScope::discover(&cwd)
        .map_err(CliExit::error)?
        .ok_or_else(|| CliExit::error("no wado.toml or wado-workspace.toml found"))?;
    let (lock_path, count) = write_lock(&scope).await.map_err(CliExit::error)?;
    eprintln!("Locked {count} package(s) → {}", lock_path.display());
    Ok(())
}

/// Resolve `scope` afresh and write its lock, answering where and how many
/// packages it pins.
///
/// # Errors
///
/// What resolving or writing fails with.
pub(crate) async fn write_lock(scope: &LockScope) -> Result<(PathBuf, usize), String> {
    let packages = resolve_scope(scope).await?;
    // Build-dependencies resolve fresh (empty lock) so a new published version
    // is picked up, then each is pinned with its integrity digest.
    let mut build_dependencies: Vec<LockedPackage> = Vec::new();
    for (_, manifest) in &scope.packages {
        let resolved = resolve_build_dependencies(manifest, &indexmap::IndexMap::new())
            .await
            .map_err(|e| format!("resolving build-dependencies: {e}"))?;
        for dep in &resolved {
            let integrity = dep
                .integrity()
                .await
                .map_err(|e| format!("resolving build-dependencies: {e}"))?;
            let locked = dep.locked_package(integrity);
            if !build_dependencies
                .iter()
                .any(|b| b.id == locked.id && b.version == locked.version)
            {
                build_dependencies.push(locked);
            }
        }
    }
    build_dependencies.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.version.cmp(&b.version)));

    let lock_path = scope.lock_path();
    let count = packages.len() + build_dependencies.len();
    // A remote pin is dropped: the next build records what it reads then, as
    // only a build knows how far a Kiln probe reads.
    let lock = LockFile {
        version: 1,
        deps_hash: scope.deps_hash(),
        packages,
        build_dependencies,
        remotes: Vec::new(),
    };
    let _held = hold_lock_file(&scope.dir).map_err(|e| format!("holding wado.lock: {e}"))?;
    fs::write(&lock_path, lock.to_toml()).map_err(|e| format!("writing wado.lock: {e}"))?;
    Ok((lock_path, count))
}

/// Resolve every package of `scope` as one graph.
///
/// # Errors
///
/// What resolution fails with.
pub(crate) async fn resolve_scope(scope: &LockScope) -> Result<Vec<LockedPackage>, String> {
    let provider = FilesystemProvider::new(scope.dir.clone());
    let roots: Vec<(&Manifest, &str)> = scope
        .packages
        .iter()
        .map(|(relative, manifest)| (manifest, relative.as_str()))
        .collect();
    wado_manifest::resolve_together(&roots, &provider)
        .await
        .map_err(|e| format!("resolving dependencies: {e}"))
}
