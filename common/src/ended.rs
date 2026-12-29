//! What both ways to connect have in common (see [`crate::net`]): how a server is known, how much
//! goes over a connection at once, and why it's over.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, str::FromStr};

/// How many files a client may send at once.
pub const MOST_UPLOADS: u32 = 3;

/// How many files a client may fetch at once.
pub const MOST_FETCHES: u32 = 6;

/// What the server closes a connection with whose user was taken off it.
pub const REMOVED: u32 = 4;

/// What it closes a browser's with that speaks no version that the server knows. (Others hear of
/// that from TLS.)
pub const OTHER_VERSION: u32 = 5;

/// Why a connection is over.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Ended {
    /// The other side ended it, and may have said why.
    #[error("the other side ended the connection ({code}: {reason})")]
    Closed { code: u32, reason: String },
    /// This side did.
    #[error("the connection was ended here")]
    Left,
    /// Nothing came from the other side for too long, or it knows nothing of the connection.
    #[error("the connection was lost")]
    Lost,
    #[error("{0}")]
    Broken(String),
}

/// What tells one server from all others: the SHA-256 hash of its certificate.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub(crate) fn of(certificate: &[u8]) -> Self {
        Self(Sha256::digest(certificate).into())
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (i, pair) in self.0.chunks(2).enumerate() {
            let separator = if i > 0 { "-" } else { "" };
            write!(f, "{separator}{:02x}{:02x}", pair[0], pair[1])?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a fingerprint")]
pub struct NotAFingerprint;

impl FromStr for Fingerprint {
    type Err = NotAFingerprint;

    fn from_str(s: &str) -> std::result::Result<Self, NotAFingerprint> {
        let digits: Vec<u8> = s
            .chars()
            .filter(|&c| c != '-')
            .map(|c| c.to_digit(16).map(|digit| digit as u8))
            .collect::<Option<_>>()
            .ok_or(NotAFingerprint)?;
        let (pairs, []) = digits.as_chunks::<2>() else {
            return Err(NotAFingerprint);
        };
        let bytes: Vec<u8> = pairs.iter().map(|[high, low]| high << 4 | low).collect();
        Ok(Self(bytes.try_into().map_err(|_| NotAFingerprint)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_read_as_written() {
        let fingerprint = Fingerprint::of(b"a certificate");
        assert_eq!(fingerprint.to_string().parse(), Ok(fingerprint));
        for wrong in ["", "abcd", "xyz", &"0".repeat(63), &"0".repeat(66)] {
            assert_eq!(
                wrong.parse::<Fingerprint>(),
                Err(NotAFingerprint),
                "{wrong}"
            );
        }
    }
}
