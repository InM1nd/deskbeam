//! Minimal SemVer 2.0: `MAJOR.MINOR.PATCH[-prerelease][+build]`, leading `v` accepted.

use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    /// Accepts 1-4 numeric parts (a 4th `System.Version`-style part is ignored), like DeskBeam 0.x did.
    pub fn parse(value: &str) -> Option<Version> {
        let mut s = value.trim();
        if let Some(rest) = s.strip_prefix('v').or_else(|| s.strip_prefix('V')) {
            s = rest;
        }
        if let Some(plus) = s.find('+') {
            s = &s[..plus];
        }
        let mut pre = None;
        if let Some(dash) = s.find('-') {
            let p = &s[dash + 1..];
            if p.is_empty() {
                return None;
            }
            pre = Some(p.to_string());
            s = &s[..dash];
        }
        let parts: Vec<&str> = s.split('.').collect();
        if parts.is_empty() || parts.len() > 4 {
            return None;
        }
        let mut n = [0u64; 3];
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let v: u64 = part.parse().ok()?;
            if i < 3 {
                n[i] = v;
            }
        }
        Some(Version { major: n[0], minor: n[1], patch: n[2], pre })
    }
}

// SemVer §11: a release ranks above any pre-release; identifiers compare numerically or ordinally.
fn compare_pre(a: &Option<String>, b: &Option<String>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let x: Vec<&str> = a.split('.').collect();
            let y: Vec<&str> = b.split('.').collect();
            for (p, q) in x.iter().zip(y.iter()) {
                let c = match (p.parse::<u64>(), q.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    _ => p.cmp(q),
                };
                if c != Ordering::Equal {
                    return c;
                }
            }
            x.len().cmp(&y.len())
        }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| compare_pre(&self.pre, &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(p) = &self.pre {
            write!(f, "-{p}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn parses_tags() {
        assert_eq!(v("v1.2.3"), Version { major: 1, minor: 2, patch: 3, pre: None });
        assert_eq!(v("V1.0.0-beta.2+sha.abc").pre.as_deref(), Some("beta.2"));
        assert_eq!(v("0.1.0+abcdef").to_string(), "0.1.0");
        assert_eq!(v("1.2"), v("1.2.0"));
        assert_eq!(v("0.2.0.0"), v("0.2.0"));
        assert!(Version::parse("").is_none());
        assert!(Version::parse("1.2.3-").is_none());
        assert!(Version::parse("x.1.2").is_none());
        assert!(Version::parse("1.2.3.4.5").is_none());
    }

    #[test]
    fn orders_like_semver() {
        assert!(v("1.0.0") > v("0.2.0"));
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.9"));
        assert!(v("1.0.0-beta") > v("1.0.0-alpha.1"));
        assert!(v("1.0.0-alpha.1") > v("1.0.0-alpha"));
        assert!(v("1.0.0-alpha.beta") > v("1.0.0-alpha.1"));
        assert_eq!(v("v1.0.0+build.1").cmp(&v("1.0.0")), Ordering::Equal);
    }
}
