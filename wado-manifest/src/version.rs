use std::fmt;

pub use semver::Version;

/// A version requirement: `latest`, or one of the `^`/`~`/`=` forms. A bare
/// version is rejected (the WEP requires an explicit operator).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSpecifier(Requirement);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Requirement {
    /// Every release, across major versions: the lock holds the one taken
    /// until `wado update` takes the newest.
    Latest,
    Range(semver::VersionReq),
}

impl VersionSpecifier {
    /// # Errors
    /// `VersionError::BareVersion` for a missing operator, `Star` for `*`,
    /// `InvalidFormat` otherwise.
    pub fn parse(s: &str) -> Result<Self, VersionError> {
        match s {
            "latest" => return Ok(Self(Requirement::Latest)),
            "*" => {
                return Err(VersionError::Star {
                    input: s.to_string(),
                });
            }
            _ => {}
        }
        if !matches!(s.chars().next(), Some('^' | '~' | '=')) {
            return Err(VersionError::BareVersion {
                input: s.to_string(),
            });
        }
        let req = semver::VersionReq::parse(s).map_err(|e| VersionError::InvalidFormat {
            input: s.to_string(),
            reason: e.to_string(),
        })?;
        Ok(Self(Requirement::Range(req)))
    }

    /// Whether `version` meets the requirement. `latest` takes no pre-release,
    /// as no range does unless it names one.
    #[must_use]
    pub fn matches(&self, version: &Version) -> bool {
        match &self.0 {
            Requirement::Latest => version.pre.is_empty(),
            Requirement::Range(req) => req.matches(version),
        }
    }
}

impl fmt::Display for VersionSpecifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Requirement::Latest => f.write_str("latest"),
            Requirement::Range(req) => write!(f, "{req}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionError {
    InvalidFormat {
        input: String,
        reason: String,
    },
    BareVersion {
        input: String,
    },
    /// `*`, which Wado spells `latest`.
    Star {
        input: String,
    },
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VersionError::InvalidFormat { input, reason } => {
                write!(f, "invalid version {input:?}: {reason}")
            }
            VersionError::BareVersion { input } => {
                write!(
                    f,
                    "bare version {input:?} requires explicit prefix (^, ~, or =)"
                )
            }
            VersionError::Star { input } => {
                write!(
                    f,
                    "{input:?} is not a version requirement; write \"latest\""
                )
            }
        }
    }
}

impl std::error::Error for VersionError {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn bare_version_rejected() {
        assert_matches!(
            VersionSpecifier::parse("1.0.0"),
            Err(VersionError::BareVersion { .. })
        );
    }

    #[test]
    fn star_points_at_latest() {
        let err = VersionSpecifier::parse("*").unwrap_err();
        assert_eq!(
            err.to_string(),
            "\"*\" is not a version requirement; write \"latest\""
        );
    }

    #[test]
    fn latest_takes_every_release_across_majors() {
        let s = VersionSpecifier::parse("latest").unwrap();
        assert!(s.matches(&v("0.1.0")));
        assert!(s.matches(&v("3.0.0")));
        assert!(!s.matches(&v("3.1.0-rc.1")));
        assert_eq!(s.to_string(), "latest");
    }

    #[test]
    fn invalid_specifier_rejected() {
        assert_matches!(
            VersionSpecifier::parse("^not.a.version"),
            Err(VersionError::InvalidFormat { .. })
        );
    }

    #[test]
    fn caret_matches() {
        let s = VersionSpecifier::parse("^1.2.3").unwrap();
        assert!(s.matches(&v("1.2.3")));
        assert!(s.matches(&v("1.9.0")));
        assert!(!s.matches(&v("1.2.2")));
        assert!(!s.matches(&v("2.0.0")));
        assert!(!s.matches(&v("0.9.0")));
    }

    #[test]
    fn caret_pre_1_0() {
        let s = VersionSpecifier::parse("^0.2.3").unwrap();
        assert!(s.matches(&v("0.2.9")));
        assert!(!s.matches(&v("0.3.0")));
        assert!(!s.matches(&v("0.2.2")));
    }

    #[test]
    fn tilde_matches() {
        let s = VersionSpecifier::parse("~1.2.3").unwrap();
        assert!(s.matches(&v("1.2.9")));
        assert!(!s.matches(&v("1.3.0")));
        assert!(!s.matches(&v("1.2.2")));
    }

    #[test]
    fn exact_matches() {
        let s = VersionSpecifier::parse("=1.2.3").unwrap();
        assert!(s.matches(&v("1.2.3")));
        assert!(!s.matches(&v("1.2.4")));
    }
}
