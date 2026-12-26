use std::cmp::Ordering;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::UpdateError;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_release: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VersionComparison {
    Upgrade,
    Same,
    Downgrade,
    PrereleaseSkipped,
}

fn parse_numeric_part(part: &str, raw: &str) -> Result<u64, UpdateError> {
    if part.is_empty()
        || (part.len() > 1 && part.starts_with('0'))
        || !part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(UpdateError::InvalidVersion {
            version: raw.to_owned(),
        });
    }
    part.parse::<u64>()
        .map_err(|_| UpdateError::InvalidVersion {
            version: raw.to_owned(),
        })
}

fn validate_prerelease(pre: &str, raw: &str) -> Result<String, UpdateError> {
    if pre.is_empty() {
        return Err(UpdateError::InvalidVersion {
            version: raw.to_owned(),
        });
    }
    for ident in pre.split('.') {
        if ident.is_empty()
            || !ident
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(UpdateError::InvalidVersion {
                version: raw.to_owned(),
            });
        }
        if ident.len() > 1 && ident.starts_with('0') && ident.bytes().all(|b| b.is_ascii_digit()) {
            return Err(UpdateError::InvalidVersion {
                version: raw.to_owned(),
            });
        }
    }
    Ok(pre.to_owned())
}

fn compare_prerelease_ident(left: &str, right: &str) -> Ordering {
    let left_num = left.parse::<u64>().ok();
    let right_num = right.parse::<u64>().ok();
    match (left_num, right_num) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => left.cmp(right),
    }
}

fn compare_prerelease(left: Option<&str>, right: Option<&str>) -> Ordering {
    match (left, right) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut left_parts = a.split('.');
            let mut right_parts = b.split('.');
            loop {
                match (left_parts.next(), right_parts.next()) {
                    (Some(l), Some(r)) => {
                        let ord = compare_prerelease_ident(l, r);
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                }
            }
        }
    }
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, UpdateError> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let without_build = without_v
            .split_once('+')
            .map_or(without_v, |(head, _)| head);
        let (core, pre_raw) = match without_build.split_once('-') {
            Some((head, pre)) => (head, Some(pre)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major_s = parts.next().ok_or_else(|| UpdateError::InvalidVersion {
            version: raw.to_owned(),
        })?;
        let minor_s = parts.next().ok_or_else(|| UpdateError::InvalidVersion {
            version: raw.to_owned(),
        })?;
        let patch_s = parts.next().ok_or_else(|| UpdateError::InvalidVersion {
            version: raw.to_owned(),
        })?;
        if parts.next().is_some() {
            return Err(UpdateError::InvalidVersion {
                version: raw.to_owned(),
            });
        }
        let major = parse_numeric_part(major_s, raw)?;
        let minor = parse_numeric_part(minor_s, raw)?;
        let patch = parse_numeric_part(patch_s, raw)?;
        let pre_release = match pre_raw {
            Some(pre) => Some(validate_prerelease(pre, raw)?),
            None => None,
        };
        Ok(Self {
            major,
            minor,
            patch,
            pre_release,
        })
    }

    #[must_use]
    pub const fn is_prerelease(&self) -> bool {
        self.pre_release.is_some()
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre_release {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| {
                compare_prerelease(self.pre_release.as_deref(), other.pre_release.as_deref())
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[must_use]
pub fn compare_versions(current: &SemVer, candidate: &SemVer) -> VersionComparison {
    if !current.is_prerelease() && candidate.is_prerelease() {
        return VersionComparison::PrereleaseSkipped;
    }
    match candidate.cmp(current) {
        Ordering::Greater => VersionComparison::Upgrade,
        Ordering::Equal => VersionComparison::Same,
        Ordering::Less => VersionComparison::Downgrade,
    }
}
