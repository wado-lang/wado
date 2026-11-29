//! Wado's path patterns: the globs a manifest, a CLI filter and a path-scoped
//! `internal(…)` take. The syntax is specified in `docs/spec-packages.md`
//! § Path Patterns; this is its one implementation.

use std::fmt;
use std::path::{Component, Path};

/// A parsed path pattern, matched against a path one component at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPattern {
    components: Vec<PatternComponent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternComponent {
    /// `**`: zero or more whole components.
    AnyDepth,
    /// Literal text with `*` wildcards, matched against one component.
    Segment(Vec<SegmentPiece>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SegmentPiece {
    Literal(String),
    /// `*`: any run of characters, possibly empty, within one component.
    Star,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathPatternError {
    Empty,
    /// `a//b`, or a leading or trailing `/`.
    EmptyComponent,
    /// `**` with other text in its component, such as `a**` or `**b`.
    DoubleStarInComponent(String),
    /// `..`, which no path a pattern is matched against holds.
    ParentComponent,
}

impl fmt::Display for PathPatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathPatternError::Empty => write!(f, "a path pattern must not be empty"),
            PathPatternError::EmptyComponent => {
                write!(f, "a path pattern must not hold an empty component")
            }
            PathPatternError::DoubleStarInComponent(component) => write!(
                f,
                "`**` must be a whole component, not part of `{component}`"
            ),
            PathPatternError::ParentComponent => {
                write!(f, "a path pattern must not hold a `..` component")
            }
        }
    }
}

impl std::error::Error for PathPatternError {}

impl PathPattern {
    /// A `.` component is skipped, as it is in a path.
    pub fn parse(pattern: &str) -> Result<Self, PathPatternError> {
        if pattern.is_empty() {
            return Err(PathPatternError::Empty);
        }
        let components = pattern
            .split('/')
            .filter(|component| *component != ".")
            .map(parse_component)
            .collect::<Result<Vec<_>, _>>()?;
        if components.is_empty() {
            return Err(PathPatternError::Empty);
        }
        Ok(Self { components })
    }

    /// Whether `path` matches the whole pattern. A `.` component of the path is
    /// skipped, and an absolute path's root is an empty first component, which
    /// only `**` matches.
    #[must_use]
    pub fn matches(&self, path: &Path) -> bool {
        path_names(path).is_some_and(|names| match_components(&self.components, &names))
    }

    /// Whether some path strictly below `dir` may match, so a walk looking for
    /// matches needs to enter `dir`.
    #[must_use]
    pub fn may_match_below(&self, dir: &Path) -> bool {
        path_names(dir).is_some_and(|names| match_leading(&self.components, &names))
    }
}

/// `path` as the components a pattern is matched against, or `None` where one
/// is not UTF-8 and so matches nothing.
fn path_names(path: &Path) -> Option<Vec<&str>> {
    let mut names: Vec<&str> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::RootDir => names.push(""),
            Component::ParentDir => names.push(".."),
            Component::Prefix(prefix) => names.push(prefix.as_os_str().to_str()?),
            Component::Normal(name) => names.push(name.to_str()?),
        }
    }
    Some(names)
}

fn parse_component(component: &str) -> Result<PatternComponent, PathPatternError> {
    if component.is_empty() {
        return Err(PathPatternError::EmptyComponent);
    }
    if component == "**" {
        return Ok(PatternComponent::AnyDepth);
    }
    if component == ".." {
        return Err(PathPatternError::ParentComponent);
    }
    if component.contains("**") {
        return Err(PathPatternError::DoubleStarInComponent(
            component.to_string(),
        ));
    }
    let mut pieces: Vec<SegmentPiece> = Vec::new();
    for (i, literal) in component.split('*').enumerate() {
        if i > 0 {
            pieces.push(SegmentPiece::Star);
        }
        if !literal.is_empty() {
            pieces.push(SegmentPiece::Literal(literal.to_string()));
        }
    }
    Ok(PatternComponent::Segment(pieces))
}

fn match_components(pattern: &[PatternComponent], names: &[&str]) -> bool {
    match pattern.split_first() {
        None => names.is_empty(),
        Some((PatternComponent::AnyDepth, rest)) => {
            (0..=names.len()).any(|skip| match_components(rest, &names[skip..]))
        }
        Some((PatternComponent::Segment(pieces), rest)) => match names.split_first() {
            Some((name, names)) => match_segment(pieces, name) && match_components(rest, names),
            None => false,
        },
    }
}

/// Whether `names` can be the leading components of a longer matching path.
fn match_leading(pattern: &[PatternComponent], names: &[&str]) -> bool {
    match (pattern.split_first(), names.split_first()) {
        (None, _) => false,
        (Some((PatternComponent::AnyDepth, _)), _) | (Some(_), None) => true,
        (Some((PatternComponent::Segment(pieces), rest)), Some((name, names))) => {
            match_segment(pieces, name) && match_leading(rest, names)
        }
    }
}

fn match_segment(pieces: &[SegmentPiece], name: &str) -> bool {
    match pieces.split_first() {
        None => name.is_empty(),
        Some((SegmentPiece::Literal(literal), rest)) => name
            .strip_prefix(literal.as_str())
            .is_some_and(|tail| match_segment(rest, tail)),
        Some((SegmentPiece::Star, rest)) => name
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(name.len()))
            .any(|i| match_segment(rest, &name[i..])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, path: &str) -> bool {
        PathPattern::parse(pattern)
            .expect("the pattern must parse")
            .matches(Path::new(path))
    }

    #[test]
    fn a_literal_matches_only_itself() {
        assert!(matches("src/main.wado", "src/main.wado"));
        assert!(!matches("src/main.wado", "src/main.wado.bak"));
        assert!(!matches("src/main.wado", "lib/src/main.wado"));
    }

    #[test]
    fn a_match_is_case_sensitive() {
        assert!(!matches("src/Main.wado", "src/main.wado"));
    }

    #[test]
    fn a_star_stays_inside_one_component() {
        assert!(matches("src/*.wado", "src/main.wado"));
        assert!(matches("src/*_test.wado", "src/_test.wado"));
        assert!(!matches("src/*.wado", "src/a/main.wado"));
        assert!(!matches("*", "a/b"));
    }

    #[test]
    fn stars_and_literals_mix_in_one_component() {
        assert!(matches("pkg-*-rs", "pkg-gale-rs"));
        assert!(matches("*a*b*", "xaybz"));
        assert!(!matches("*a*b*", "xbya"));
    }

    #[test]
    fn a_double_star_spans_zero_or_more_components() {
        assert!(matches("build/**", "build"));
        assert!(matches("build/**", "build/a"));
        assert!(matches("build/**", "build/a/b.wado"));
        assert!(!matches("build/**", "builder/a"));
        assert!(matches("**/foo.wado", "foo.wado"));
        assert!(matches("**/foo.wado", "a/b/foo.wado"));
        assert!(matches("a/**/b", "a/b"));
        assert!(matches("a/**/b", "a/x/y/b"));
        assert!(matches(
            "lib/**/*_test.wado",
            "lib/core/prelude/x_test.wado"
        ));
    }

    #[test]
    fn a_leading_dot_is_not_special() {
        assert!(matches("*", ".hidden"));
        assert!(matches("**/*.wado", ".git/x.wado"));
    }

    #[test]
    fn a_question_mark_and_a_bracket_are_literal() {
        assert!(matches("a?b", "a?b"));
        assert!(!matches("a?b", "axb"));
        assert!(matches("[ab]", "[ab]"));
        assert!(!matches("[ab]", "a"));
    }

    #[test]
    fn a_dot_component_is_skipped_in_the_path_and_in_the_pattern() {
        assert!(matches("src/*.wado", "./src/main.wado"));
        assert!(matches("./packages/*", "packages/a"));
        assert!(matches("a/./b", "a/b"));
    }

    #[test]
    fn an_absolute_path_is_matched_through_a_leading_double_star() {
        assert!(matches("**/*foo*", "/home/u/foo_test.wado"));
        assert!(!matches("*foo*", "/home/u/foo_test.wado"));
    }

    fn may_match_below(pattern: &str, dir: &str) -> bool {
        PathPattern::parse(pattern)
            .expect("the pattern must parse")
            .may_match_below(Path::new(dir))
    }

    #[test]
    fn a_directory_is_worth_entering_only_on_the_pattern_s_way() {
        assert!(may_match_below("packages/*", ""));
        assert!(may_match_below("packages/*", "packages"));
        assert!(!may_match_below("packages/*", "packages/a"));
        assert!(!may_match_below("packages/*", "target"));
        assert!(may_match_below("a/**/b", "a/x/y"));
        assert!(!may_match_below("a/**/b", "c"));
    }

    #[test]
    fn malformed_patterns_are_errors() {
        assert_eq!(PathPattern::parse(""), Err(PathPatternError::Empty));
        assert_eq!(
            PathPattern::parse("a//b"),
            Err(PathPatternError::EmptyComponent)
        );
        assert_eq!(
            PathPattern::parse("a/"),
            Err(PathPatternError::EmptyComponent)
        );
        assert_eq!(
            PathPattern::parse("a**"),
            Err(PathPatternError::DoubleStarInComponent("a**".to_string()))
        );
        assert_eq!(
            PathPattern::parse("**b/c"),
            Err(PathPatternError::DoubleStarInComponent("**b".to_string()))
        );
        assert_eq!(
            PathPattern::parse("../a"),
            Err(PathPatternError::ParentComponent)
        );
        assert_eq!(PathPattern::parse("."), Err(PathPatternError::Empty));
    }
}
