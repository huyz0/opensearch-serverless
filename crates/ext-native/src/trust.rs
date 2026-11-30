//! Whether a library's bytes are trusted: its SHA-256 is on the policy's
//! allow-list. Nothing of the library has run when this is asked.

use std::fmt;

use sha2::{Digest, Sha256};

/// The most bytes a library may be.
pub const MAX_LIBRARY_BYTES: usize = 128 * 1024 * 1024;

/// Why a library's bytes are not trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustError {
    /// Larger than [`MAX_LIBRARY_BYTES`], refused before hashing.
    TooLarge,
    /// The SHA-256 is not on the allow-list; it is given so an operator can
    /// add it.
    NotAllowed(String),
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "library larger than {MAX_LIBRARY_BYTES} bytes"),
            Self::NotAllowed(hash) => write!(f, "library sha256 {hash} is not on the allow-list"),
        }
    }
}

impl std::error::Error for TrustError {}

/// The lowercase hex SHA-256 of `bytes`.
pub fn hash_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    // ALLOC: one 64-character hash per load.
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The lowercase hex SHA-256 of everything `reader` yields, read in chunks.
///
/// # Errors
///
/// What the reader fails with.
pub fn hash_reader(mut reader: impl std::io::Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0_u8; 64 * 1024]; // ALLOC: one chunk per hash.
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        hasher.update(chunk.get(..n).unwrap_or_default());
    }
    // ALLOC: one 64-character hash per load.
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Reads the library at `path` once, stopping past [`MAX_LIBRARY_BYTES`], so a file over the ceiling is seen as over it without being
/// read whole (it returns once it holds more than the ceiling).
///
/// # Errors
///
/// What the disk fails with.
pub fn read_library(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    read_library_within(path, MAX_LIBRARY_BYTES)
}

/// [`read_library`] with the ceiling chosen.
///
/// # Errors
///
/// What the disk fails with.
pub fn read_library_within(path: &std::path::Path, max: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new(); // ALLOC: at most MAX_LIBRARY_BYTES plus one chunk, one load.
    let mut chunk = vec![0_u8; 64 * 1024]; // ALLOC: one chunk per load.
    while bytes.len() <= max {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
    Ok(bytes)
}

/// The hash of `bytes` when it is on `allowed` (lowercase hex digests).
///
/// # Errors
///
/// [`TrustError`]: too large, or not allowed.
pub fn verified_hash(bytes: &[u8], allowed: &[String]) -> Result<String, TrustError> {
    verified_hash_within(bytes, allowed, MAX_LIBRARY_BYTES)
}

/// [`verified_hash`] with the ceiling chosen.
///
/// # Errors
///
/// [`TrustError`]: over `max` bytes, or not allowed.
pub fn verified_hash_within(
    bytes: &[u8],
    allowed: &[String],
    max: usize,
) -> Result<String, TrustError> {
    if bytes.len() > max {
        return Err(TrustError::TooLarge);
    }
    let hash = hash_hex(bytes);
    if allowed.contains(&hash) {
        Ok(hash)
    } else {
        Err(TrustError::NotAllowed(hash))
    }
}
