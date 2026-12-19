//! The relative form of a `use` path. A path itself folds by its spelling, in
//! [`wado_path_pattern::spelling`], which `docs/spec-paths.md` specifies.

/// Wado's relative-path notation matches gitignore / shell convention:
/// `./` is "next to me" and `../` is "up one". Anything else is interpreted
/// by the host (`core:`, `wasi:`, absolute, ...) and is not our concern.
#[must_use]
pub fn is_cwd_relative(path: &str) -> bool {
    path.starts_with("./") || path.starts_with("../")
}
