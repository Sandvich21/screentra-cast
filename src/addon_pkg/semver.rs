//! Strict semantic-version parsing and ordering (including pre-releases such
//! as `0.1.5-rc.3`).  Build metadata (`+...`) is accepted and ignored for
//! precedence, as in SemVer 2.0.0 section 10.

use super::{PkgError, PkgResult};
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ident {
    Num(u64),
    Alpha(String),
}

impl Ord for Ident {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Ident::Num(a), Ident::Num(b)) => a.cmp(b),
            (Ident::Num(_), Ident::Alpha(_)) => Ordering::Less,
            (Ident::Alpha(_), Ident::Num(_)) => Ordering::Greater,
            (Ident::Alpha(a), Ident::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for Ident {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<Ident>,
}

const MAX_VERSION_LEN: usize = 64;

fn bad(input: &str) -> PkgError {
    let shown: String = input.chars().take(40).collect();
    PkgError::new("invalid_version", format!("invalid version '{shown}'"))
}

fn parse_numeric(part: &str, input: &str) -> PkgResult<u64> {
    if part.is_empty()
        || !part.bytes().all(|b| b.is_ascii_digit())
        || (part.len() > 1 && part.starts_with('0'))
    {
        return Err(bad(input));
    }
    part.parse::<u64>().map_err(|_| bad(input))
}

impl Version {
    pub fn parse(input: &str) -> PkgResult<Version> {
        if input.is_empty() || input.len() > MAX_VERSION_LEN {
            return Err(bad(input));
        }
        let without_build = match input.split_once('+') {
            Some((core, build)) => {
                if build.is_empty()
                    || !build
                        .split('.')
                        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
                {
                    return Err(bad(input));
                }
                core
            }
            None => input,
        };
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };
        let mut numbers = core.split('.');
        let (major, minor, patch) = (numbers.next(), numbers.next(), numbers.next());
        if numbers.next().is_some() {
            return Err(bad(input));
        }
        let (Some(major), Some(minor), Some(patch)) = (major, minor, patch) else {
            return Err(bad(input));
        };
        let mut idents = Vec::new();
        if let Some(pre) = pre {
            if pre.is_empty() {
                return Err(bad(input));
            }
            for part in pre.split('.') {
                if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(bad(input));
                }
                if part.bytes().all(|b| b.is_ascii_digit()) {
                    idents.push(Ident::Num(parse_numeric(part, input)?));
                } else {
                    idents.push(Ident::Alpha(part.to_string()));
                }
            }
        }
        Ok(Version {
            major: parse_numeric(major, input)?,
            minor: parse_numeric(minor, input)?,
            patch: parse_numeric(patch, input)?,
            pre: idents,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then(self.minor.cmp(&other.minor))
            .then(self.patch.cmp(&other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                // A release is greater than any of its pre-releases.
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compare two version strings; both must parse.
pub fn compare(a: &str, b: &str) -> PkgResult<Ordering> {
    Ok(Version::parse(a)?.cmp(&Version::parse(b)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn follows_the_semver_precedence_example() {
        let ordered = [
            "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2",
            "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0",
        ];
        for pair in ordered.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
    }

    #[test]
    fn numeric_not_lexical_and_rc_below_release() {
        assert!(v("0.1.10") > v("0.1.9"));
        assert!(v("0.1.5-rc.3") < v("0.1.5"));
        assert!(v("0.1.5-rc.3") > v("0.1.5-rc.2"));
        assert!(v("0.1.5-rc.10") > v("0.1.5-rc.9"));
        assert!(v("0.1.5-rc.3") > v("0.1.4"));
        assert!(v("1.0.0") > v("0.99.99"));
    }

    #[test]
    fn build_metadata_is_ignored_for_precedence() {
        assert_eq!(v("1.2.3+abc").cmp(&v("1.2.3+xyz")), Ordering::Equal);
    }

    #[test]
    fn rejects_malformed_versions() {
        for bad in [
            "", "1", "1.2", "1.2.3.4", "01.2.3", "1.02.3", "1.2.03", "v1.2.3", "1.2.3-", "1.2.3-a..b",
            "1.2.3-01", "1.2.3+", "a.b.c", "1.2.-3", " 1.2.3", "1.2.3 ", "99999999999999999999.0.0",
        ] {
            assert!(Version::parse(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(Version::parse(&format!("1.2.3-{}", "a".repeat(80))).is_err());
    }
}
