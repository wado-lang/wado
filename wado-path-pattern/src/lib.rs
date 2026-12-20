//! Wado's path patterns: the globs a manifest, a CLI filter and a path-scoped
//! `internal(…)` take. The syntax is specified in
//! `docs/spec-path-patterns.md`; `core:fs` implements it again for Wado
//! programs, and both read the cases they must agree on from
//! `wado-compiler/lib/core/fs/path_pattern_cases.json`.

mod language;
pub mod wado_path;

pub use language::path_outside;

use std::fmt;
use std::path::{Component, Path};

/// A parsed path pattern, matched against a path one component at a time.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PathPattern {
    components: Vec<PatternComponent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PatternComponent {
    /// `**`: zero or more whole components.
    AnyDepth,
    /// Literal characters and `*` wildcards, matched against one component.
    Segment(Vec<SegmentPiece>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SegmentPiece {
    Char(char),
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
    /// `..`, which steps out of what a pattern names rather than naming
    /// anything in it.
    ParentComponent,
    /// An unescaped `?` or `[`, which POSIX would read as a wildcard.
    Reserved(char),
    /// A `\` that is last in its component, or precedes another character
    /// than `*`, `?`, `[` and `\`.
    InvalidEscape(String),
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
            PathPatternError::Reserved(c) => {
                write!(f, "`{c}` is reserved in a path pattern; `\\{c}` matches it")
            }
            PathPatternError::InvalidEscape(component) => write!(
                f,
                "a `\\` must precede `*`, `?`, `[` or `\\`, in `{component}`"
            ),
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

    /// Whether `path` matches the whole pattern.
    #[must_use]
    pub fn matches(&self, path: &PathNames<'_>) -> bool {
        match_components(&self.components, &path.names)
    }

    /// The pattern matching exactly the path `names` spells, a `*` in a name
    /// included.
    #[must_use]
    pub fn literal(names: &[&str]) -> Self {
        assert!(!names.is_empty(), "a path holds at least one name");
        Self {
            components: Vec::new(),
        }
        .under(names)
    }

    /// This pattern, matched below the directory `names` spells rather than
    /// at the top.
    #[must_use]
    pub fn under(&self, names: &[&str]) -> Self {
        let mut components: Vec<PatternComponent> = names
            .iter()
            .map(|name| PatternComponent::Segment(name.chars().map(SegmentPiece::Char).collect()))
            .collect();
        components.extend(self.components.iter().cloned());
        Self { components }
    }
}

/// The names a path spells, which is what a pattern is matched against. A `.`
/// component is dropped, and an absolute path's root is an empty first name,
/// which only `**` matches. A path holding `..` spells no names: where a `..`
/// leads depends on the filesystem, so whoever trusts the path resolves it
/// there, and whoever does not refuses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathNames<'a> {
    names: Vec<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathNamesError {
    ParentComponent,
    NotUtf8,
}

impl fmt::Display for PathNamesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathNamesError::ParentComponent => {
                write!(f, "a path matched against a pattern must not hold `..`")
            }
            PathNamesError::NotUtf8 => {
                write!(f, "a path matched against a pattern must be UTF-8")
            }
        }
    }
}

impl std::error::Error for PathNamesError {}

impl<'a> PathNames<'a> {
    pub fn parse(path: &'a Path) -> Result<Self, PathNamesError> {
        let utf8 = |name: &'a std::ffi::OsStr| name.to_str().ok_or(PathNamesError::NotUtf8);
        let mut names: Vec<&str> = Vec::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::RootDir => names.push(""),
                Component::ParentDir => return Err(PathNamesError::ParentComponent),
                Component::Prefix(prefix) => names.push(utf8(prefix.as_os_str())?),
                Component::Normal(name) => names.push(utf8(name)?),
            }
        }
        Ok(Self { names })
    }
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
    let mut pieces = Vec::new();
    let mut chars = component.chars();
    while let Some(c) = chars.next() {
        pieces.push(match c {
            '*' => SegmentPiece::Star,
            '\\' => match chars.next() {
                Some(escaped @ ('*' | '?' | '[' | '\\')) => SegmentPiece::Char(escaped),
                _ => return Err(PathPatternError::InvalidEscape(component.to_string())),
            },
            '?' | '[' => return Err(PathPatternError::Reserved(c)),
            c => SegmentPiece::Char(c),
        });
    }
    if pieces
        .windows(2)
        .any(|pair| matches!(pair, [SegmentPiece::Star, SegmentPiece::Star]))
    {
        return Err(PathPatternError::DoubleStarInComponent(
            component.to_string(),
        ));
    }
    Ok(PatternComponent::Segment(pieces))
}

/// Whether `names` matches `pattern` whole, where a star element matches any
/// run of names and every other element matches one name it `accepts`. The
/// latest star is the only point retried, which is enough because a star
/// matches anything: retrying an earlier one cannot reach a state the latest
/// does not. So each name is retried at most once per star.
fn match_starred<P, N>(
    pattern: &[P],
    names: &[N],
    is_star: impl Fn(&P) -> bool,
    accepts: impl Fn(&P, &N) -> bool,
) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while n < names.len() {
        match pattern.get(p) {
            Some(element) if is_star(element) => {
                retry = Some((p, n));
                p += 1;
            }
            Some(element) if accepts(element, &names[n]) => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some((star, from)) = retry else {
                    return false;
                };
                retry = Some((star, from + 1));
                p = star + 1;
                n = from + 1;
            }
        }
    }
    pattern[p..].iter().all(is_star)
}

/// An absolute path's root is the empty name, which no segment matches.
fn match_components(pattern: &[PatternComponent], names: &[&str]) -> bool {
    match_starred(
        pattern,
        names,
        |c| matches!(c, PatternComponent::AnyDepth),
        |c, name| match c {
            PatternComponent::Segment(pieces) => !name.is_empty() && match_segment(pieces, name),
            PatternComponent::AnyDepth => unreachable!("a star is never asked to accept"),
        },
    )
}

fn match_segment(pieces: &[SegmentPiece], name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    match_starred(
        pieces,
        &chars,
        |piece| matches!(piece, SegmentPiece::Star),
        |piece, c| matches!(piece, SegmentPiece::Char(p) if p == c),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, path: &str) -> bool {
        PathPattern::parse(pattern)
            .expect("the pattern must parse")
            .matches(&PathNames::parse(Path::new(path)).expect("the path must spell names"))
    }

    #[derive(serde::Deserialize)]
    struct SharedCases {
        matches: Vec<MatchCase>,
        rooted_matches: Vec<MatchCase>,
        malformed: Vec<String>,
        not_names: Vec<String>,
    }

    #[derive(serde::Deserialize)]
    struct MatchCase {
        pattern: String,
        path: String,
        matches: bool,
    }

    #[test]
    fn the_shared_cases_hold() {
        let cases: SharedCases = serde_json::from_str(include_str!(
            "../../wado-compiler/lib/core/fs/path_pattern_cases.json"
        ))
        .expect("the shared cases must parse");
        for case in cases.matches.into_iter().chain(cases.rooted_matches) {
            assert_eq!(
                matches(&case.pattern, &case.path),
                case.matches,
                "{} on {}",
                case.pattern,
                case.path
            );
        }
        for pattern in cases.malformed {
            assert!(
                PathPattern::parse(&pattern).is_err(),
                "{pattern:?} is malformed"
            );
        }
        for path in cases.not_names {
            assert_eq!(
                PathNames::parse(Path::new(&path)),
                Err(PathNamesError::ParentComponent),
                "{path:?} spells no names"
            );
        }
    }

    // Each `*` and `**` is retried at most once per position, so a pattern
    // that fails late does not explode.
    #[test]
    fn a_late_mismatch_takes_linear_retries() {
        let stars = "*a".repeat(16) + "b.wado";
        assert!(!matches(&stars, &("a".repeat(32) + ".wado")));
        let deep = "**/".repeat(16) + "z.wado";
        assert!(!matches(&deep, &("d/".repeat(32) + "x.wado")));
    }

    fn patterns(raw: &[&str]) -> Vec<PathPattern> {
        raw.iter()
            .map(|p| PathPattern::parse(p).expect("the pattern must parse"))
            .collect()
    }

    fn outside(within: &[&[&str]], outside: &[&str]) -> Option<String> {
        let within: Vec<Vec<PathPattern>> = within.iter().map(|set| patterns(set)).collect();
        let within: Vec<&[PathPattern]> = within.iter().map(Vec::as_slice).collect();
        path_outside(&within, &patterns(outside))
    }

    #[test]
    fn a_narrower_set_has_no_path_outside_a_wider_one() {
        assert_eq!(outside(&[&["g4/a.wado"]], &["g4/**"]), None);
        assert_eq!(outside(&[&["g4/*.wado"]], &["g4/**/*.wado"]), None);
        assert_eq!(outside(&[&["a/**/b/*.wado"]], &["a/**"]), None);
        assert_eq!(outside(&[&["x.wado", "y.wado"]], &["*.wado"]), None);
    }

    // A pattern stands for every path it would match, whether or not such a
    // file exists, so a wider pattern is never inside a narrower one.
    #[test]
    fn a_wider_set_yields_a_path_the_narrower_one_misses() {
        let path = outside(&[&["g4/**"]], &["g4/a.wado"]).expect("g4/** reaches more");
        assert!(matches("g4/**", &path) && path != "g4/a.wado", "{path}");
    }

    // A module's path may end in any extension, or none.
    #[test]
    fn every_path_counts_whatever_it_ends_in() {
        assert!(
            outside(&[&["src/*"]], &["src/*.wado"]).is_some(),
            "src/* holds src/README"
        );
        assert_eq!(
            outside(&[&["g4/**"]], &["g4/*", "g4/*/**"]).as_deref(),
            Some("g4")
        );
    }

    // A path names no file by `.` or `..`, so neither is a witness, while a
    // name that only starts or ends with a dot is one.
    #[test]
    fn a_dot_name_is_no_path() {
        assert_eq!(outside(&[&["*."], &[".*"]], &[".*."]), None);
        assert_eq!(outside(&[&[".*"]], &[".*."]).as_deref(), Some(".a"));
    }

    #[test]
    fn a_path_must_lie_in_every_set_of_within() {
        assert_eq!(outside(&[&["a/**"], &["b/**"]], &[]), None);
        assert_eq!(
            outside(&[&["a/**"], &["**/x.wado"]], &["a/**/x.wado"]),
            None
        );
        let path = outside(&[&["a/**"], &["**/x.wado"]], &[]).expect("a/x.wado is in both");
        assert!(matches("a/**/x.wado", &path), "{path}");
    }

    #[test]
    fn a_union_covers_what_no_one_pattern_does() {
        assert_eq!(outside(&[&["a/**"]], &["a", "a/*", "a/*/**"]), None);
        assert_eq!(
            outside(&[&["a/**"]], &["a", "a/*", "a/*/*/*/**"]).map(|p| p.matches('/').count()),
            Some(2)
        );
    }

    // The automaton and the matcher are two readings of one syntax.
    #[test]
    fn a_literal_path_is_inside_exactly_the_patterns_that_match_it() {
        let pats = [
            "**",
            "*.wado",
            "a/**",
            "a/*/b.wado",
            "**/b.wado",
            "a/**/b.wado",
            "*a*.wado",
            "a*/**",
        ];
        let paths = [
            "a/b.wado",
            "a/x/b.wado",
            "b.wado",
            "ab.wado",
            "a/c.wado",
            "aa/x.wado",
        ];
        for path in paths {
            let names: Vec<&str> = path.split('/').collect();
            let one = [PathPattern::literal(&names)];
            for pat in pats {
                let inside = path_outside(&[&one], &patterns(&[pat])).is_none();
                assert_eq!(inside, matches(pat, path), "{path} in {pat}");
            }
        }
    }

    #[test]
    fn a_literal_pattern_names_one_path_whatever_it_holds() {
        let names = |path: &'static str| PathNames::parse(Path::new(path)).unwrap();
        let starred = PathPattern::literal(&["a*", "b.wado"]);
        assert!(starred.matches(&names("a*/b.wado")));
        assert!(!starred.matches(&names("ax/b.wado")));
        let base = PathPattern::parse("**/x.wado")
            .unwrap()
            .under(&["src", "g4"]);
        assert!(base.matches(&names("src/g4/x.wado")));
        assert!(base.matches(&names("src/g4/deep/x.wado")));
        assert!(!base.matches(&names("src/x.wado")));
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
        assert_eq!(
            PathPattern::parse("a/b?"),
            Err(PathPatternError::Reserved('?'))
        );
        assert_eq!(
            PathPattern::parse("*.[ch]"),
            Err(PathPatternError::Reserved('['))
        );
        assert_eq!(
            PathPattern::parse("a\\/b"),
            Err(PathPatternError::InvalidEscape("a\\".to_string()))
        );
        assert_eq!(
            PathPattern::parse("\\a"),
            Err(PathPatternError::InvalidEscape("\\a".to_string()))
        );
        assert_eq!(
            PathPattern::parse("x/***"),
            Err(PathPatternError::DoubleStarInComponent("***".to_string()))
        );
    }
}
