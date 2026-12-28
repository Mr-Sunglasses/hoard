//! The two checksums Hugging Face publishes: SHA-256 for large (LFS) files, git blob ids for the rest.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Checksum {
    Sha256(String),
    Git(String),
}

impl Checksum {
    pub fn hex(&self) -> &str {
        let (Self::Sha256(hex) | Self::Git(hex)) = self;
        hex
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Sha256(hex) => write!(f, "sha256:{hex}"),
            Self::Git(hex) => write!(f, "git:{hex}"),
        }
    }
}

impl From<Checksum> for String {
    fn from(checksum: Checksum) -> Self {
        checksum.to_string()
    }
}

impl TryFrom<String> for Checksum {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        match text.split_once(':') {
            Some(("sha256", hex)) => Ok(Self::Sha256(hex.into())),
            Some(("git", hex)) => Ok(Self::Git(hex.into())),
            _ => Err(format!("unknown checksum {text:?}")),
        }
    }
}

/// Computes whichever checksum a file is going to be compared with.
pub enum Hasher {
    Sha256(Sha256),
    Git(Sha1),
    None,
}

impl Hasher {
    /// `size` is the size of the complete file: git includes it in the hash.
    pub fn new(expected: Option<&Checksum>, size: u64) -> Self {
        match expected {
            Some(Checksum::Sha256(_)) => Self::Sha256(Sha256::new()),
            Some(Checksum::Git(_)) => Self::Git(Sha1::new().chain_update(format!("blob {size}\0"))),
            None => Self::None,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha256(h) => h.update(data),
            Self::Git(h) => h.update(data),
            Self::None => {}
        }
    }

    /// True when there's nothing to compare with.
    pub fn matches(self, expected: Option<&Checksum>) -> bool {
        let actual = match self {
            Self::Sha256(h) => hex(&h.finalize()),
            Self::Git(h) => hex(&h.finalize()),
            Self::None => return true,
        };
        expected.is_some_and(|e| e.hex().eq_ignore_ascii_case(&actual))
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_checksums() {
        // `printf hello | git hash-object --stdin` and `printf hello | sha256sum`
        let git = Checksum::Git("b6fc4c620b67d95f953a5c1c1230aaab5db5a1b0".into());
        let sha = Checksum::Sha256("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into());
        for expected in [git, sha] {
            let mut hasher = Hasher::new(Some(&expected), 5);
            hasher.update(b"hel");
            hasher.update(b"lo");
            assert!(hasher.matches(Some(&expected)));
            assert!(!Hasher::new(Some(&expected), 5).matches(Some(&expected)));
            assert_eq!(Checksum::try_from(expected.to_string()), Ok(expected));
        }
    }
}
