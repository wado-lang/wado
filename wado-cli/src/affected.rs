//! Which packages of a workspace a change reaches: each one holding a changed
//! file, and each one depending on such a package, directly or through others.
//!
//! A path in a package's source stays in the package, so its manifest and the
//! inline sources its modules write name every other package it reads. A test
//! opens files under its package's root, where another package may be nested.

use std::path::{Path, PathBuf};

use wado_compiler::ast::{ImportAttributes, Item, UseDecl};
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_lsp::host::discovery::{Disk, PackageFiles, absolute, nearest_manifest_dir};
use wado_manifest::{DependencySource, LOCK_FILENAME, MANIFEST_FILENAME, WORKSPACE_FILENAME};

use crate::args::CliExit;
use crate::discover::{self, checkout_root, no_filters};
use crate::git;
use crate::init::current_dir;
use crate::manifest::{enclosing_workspace, manifest_in};

/// What changed in a workspace, and which of its packages that reaches.
#[derive(Debug)]
pub struct Affected {
    /// The directory holding `wado-workspace.toml`.
    pub workspace: PathBuf,
    changes: Changes,
    /// What each package asked about depends on.
    dependencies: IndexMap<PathBuf, Dependencies>,
    /// The package each directory asked about lies in.
    owners: IndexMap<PathBuf, Option<PathBuf>>,
}

/// The change, as the packages it touches itself.
#[derive(Debug, Default)]
struct Changes {
    /// Whether any file changed.
    any: bool,
    packages: IndexSet<PathBuf>,
    /// The directories in which every package is touched: a workspace whose
    /// manifest or lock changed, and a submodule or another nested repository,
    /// which git reports as its directory.
    trees: IndexSet<PathBuf>,
    /// The packages with a change anywhere under their root, a nested package
    /// included. Their own tests may open it, and what depends on them does not.
    around: IndexSet<PathBuf>,
}

/// What a package names as its sources.
#[derive(Debug, Default)]
struct Dependencies {
    packages: IndexSet<PathBuf>,
    /// It names a path with no manifest to say what lies behind it: a single
    /// file, or a package that is gone.
    unknown: bool,
}

impl Affected {
    /// What changed in the workspace holding the working directory since the
    /// branch parted from `revision`, the working tree included.
    ///
    /// # Errors
    ///
    /// No workspace or git checkout holds the working directory, or git finds
    /// no commit where the branch parted.
    pub fn since(revision: &str) -> Result<Self, CliExit> {
        let cwd = current_dir()?;
        let workspace = enclosing_workspace(&cwd).ok_or_else(|| {
            CliExit::error(format!(
                "--since reads a workspace, and no {WORKSPACE_FILENAME} is at or above {}",
                cwd.display()
            ))
        })?;
        let checkout = checkout_root(&workspace).ok_or_else(|| {
            CliExit::error(format!(
                "--since asks git what changed, and {} is in no checkout",
                workspace.display()
            ))
        })?;
        let changed: Vec<PathBuf> = git::changed_since(checkout, revision)
            .map_err(CliExit::error)?
            .into_iter()
            .map(|file| checkout.join(file))
            .collect();
        let mut affected = Self {
            workspace,
            changes: Changes::default(),
            dependencies: IndexMap::default(),
            owners: IndexMap::default(),
        };
        for file in changed {
            affected.record(&file);
        }
        Ok(affected)
    }

    /// Record a path git reports as changed.
    fn record(&mut self, path: &Path) {
        let dir = path.parent().expect("a file has a directory");
        let is = |name: &str| path.file_name().is_some_and(|n| n == name);
        self.changes.any = true;
        let owner = self.owner(dir);
        self.changes.packages.extend(owner);
        for around in dir.ancestors() {
            if Disk.find(&around.join(MANIFEST_FILENAME)).is_some() {
                self.changes.around.insert(around.to_path_buf());
            }
        }
        if path.is_dir() {
            self.changes.trees.insert(path.to_path_buf());
        }
        if is(WORKSPACE_FILENAME)
            || is(LOCK_FILENAME) && Disk.find(&dir.join(WORKSPACE_FILENAME)).is_some()
        {
            self.changes.trees.insert(dir.to_path_buf());
        }
        // A manifest that appears or goes moves files between its package and
        // the one around it.
        if is(MANIFEST_FILENAME)
            && let Some(around) = dir.parent()
        {
            let owner = self.owner(around);
            self.changes.packages.extend(owner);
        }
    }

    /// The root of the package the files directly in `dir` belong to.
    fn owner(&mut self, dir: &Path) -> Option<PathBuf> {
        self.owners
            .entry(dir.to_path_buf())
            .or_insert_with(|| nearest_manifest_dir(dir, &Disk))
            .clone()
    }

    /// Whether the change reaches the package at `root`.
    ///
    /// # Errors
    ///
    /// The manifest of a package it depends on cannot be read.
    pub fn reaches(&mut self, root: &Path) -> Result<bool, CliExit> {
        if !self.changes.any {
            return Ok(false);
        }
        let root = absolute(root);
        if self.changes.around.contains(&root) {
            return Ok(true);
        }
        let mut seen = IndexSet::<PathBuf>::from_iter([root]);
        let mut next = 0;
        while let Some(package) = seen.get_index(next).cloned() {
            next += 1;
            let changes = &self.changes;
            if changes.packages.contains(&package)
                || changes.trees.iter().any(|tree| package.starts_with(tree))
            {
                return Ok(true);
            }
            if !self.dependencies.contains_key(&package) {
                let read = Dependencies::of(&package)?;
                self.dependencies.insert(package.clone(), read);
            }
            let dependencies = &self.dependencies[&package];
            if dependencies.unknown {
                return Ok(true);
            }
            seen.extend(dependencies.packages.iter().cloned());
        }
        Ok(false)
    }

    /// Keep the files of the packages the change reaches. A path in no package
    /// may name any file, so any change reaches a file in none.
    ///
    /// # Errors
    ///
    /// As [`Self::reaches`].
    pub fn retain(&mut self, files: &mut Vec<String>) -> Result<(), CliExit> {
        let mut kept = Vec::with_capacity(files.len());
        for file in files.drain(..) {
            let path = absolute(Path::new(&file));
            let dir = path.parent().expect("a file has a directory");
            let reached = match self.owner(dir) {
                Some(package) => self.reaches(&package)?,
                None => self.changes.any,
            };
            if reached {
                kept.push(file);
            }
        }
        *files = kept;
        Ok(())
    }
}

impl Dependencies {
    fn of(package: &Path) -> Result<Self, CliExit> {
        let manifest = manifest_in(package, &Disk)
            .map_err(|e| CliExit::error(format!("{}: {e}", package.display())))?
            .expect("a package holds a manifest");
        let mut found = Self::default();
        let declared = [
            &manifest.dependencies,
            &manifest.dev_dependencies,
            &manifest.build_dependencies,
        ];
        for dependency in declared.into_iter().flat_map(|table| table.values()) {
            if let DependencySource::Path { path, .. } = &dependency.source {
                found.add(&package.join(path));
            }
        }
        for file in discover::package_files(package, &no_filters)? {
            let text = Disk
                .read(&file)
                .map_err(|e| CliExit::error(format!("{}: {e}", file.display())))?;
            // The parse is the cost, and few modules hold a `path` field: the
            // name, then a colon, with nothing but space and comments between.
            let mut names = text.match_indices(ImportAttributes::PATH);
            if !names.any(|(at, name)| text[at + name.len()..].trim_start().starts_with([':', '/']))
            {
                continue;
            }
            let dir = file.parent().expect("a file has a directory");
            for item in &wado_compiler::parse(&text).ast.items {
                if let Item::Use(UseDecl {
                    attributes: Some(attributes),
                    ..
                }) = item
                    && let Some(path) = attributes.path()
                {
                    found.add(&dir.join(path));
                }
            }
        }
        Ok(found)
    }

    fn add(&mut self, path: &Path) {
        let path = absolute(path);
        if Disk.find(&path.join(MANIFEST_FILENAME)).is_some() {
            self.packages.insert(path);
        } else {
            self.unknown = true;
        }
    }
}
