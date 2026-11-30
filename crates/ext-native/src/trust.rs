//! Whether a library's bytes are trusted: its SHA-256 is on the policy's
//! allow-list, or an Ed25519 key the policy names signed its hash for its id.
//! Nothing of the library has run when this is asked.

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
    /// The signature is not the named key's over this library for this id, or
    /// the key or signature is not well formed.
    BadSignature,
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "library larger than {MAX_LIBRARY_BYTES} bytes"),
            Self::NotAllowed(hash) => write!(f, "library sha256 {hash} is not on the allow-list"),
            Self::BadSignature => {
                write!(f, "library is not signed by the policy's key for this id")
            }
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

/// The bytes of the library at `path`, at most one more than
/// [`MAX_LIBRARY_BYTES`] so that [`verified_hash`] still sees it is too large
/// without the file ever being read whole.
///
/// # Errors
///
/// The file could not be opened or read.
pub fn read_library(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    read_library_within(path, MAX_LIBRARY_BYTES)
}

/// [`read_library`] with the ceiling chosen.
///
/// # Errors
///
/// The file could not be opened or read.
pub fn read_library_within(path: &std::path::Path, max: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let len = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
    let mut bytes = vec![0u8; len.min(max.saturating_add(1))]; // ALLOC: one library, at most the ceiling plus one byte.
    file.read_exact(&mut bytes)?;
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

/// The bytes of a lowercase hex string of exactly `len` bytes.
fn unhex(text: &str, len: usize) -> Option<Vec<u8>> {
    if text.len() != len.saturating_mul(2) {
        return None;
    }
    // ALLOC: `len` bytes, 32 or 64.
    let mut out = Vec::with_capacity(len);
    for pair in text.as_bytes().chunks(2) {
        let hi = char::from(pair[0]).to_digit(16)?;
        let lo = char::from(pair[1]).to_digit(16)?;
        out.push(u8::try_from(hi.saturating_mul(16).saturating_add(lo)).ok()?);
    }
    Some(out)
}

/// The hash of `bytes` when `signature_hex` is `public_key_hex`'s Ed25519
/// signature over `oss-plugin-v1`, the plugin `id` and that hash, each
/// separated by a zero byte. The id is signed so a library signed for one
/// plugin is not another's.
///
/// # Errors
///
/// [`TrustError`]: too large, or the key or signature is malformed or does not
/// verify.
pub fn verified_signature(
    bytes: &[u8],
    id: &str,
    public_key_hex: &str,
    signature_hex: &str,
) -> Result<String, TrustError> {
    if bytes.len() > MAX_LIBRARY_BYTES {
        return Err(TrustError::TooLarge);
    }
    let (Some(key), Some(sig)) = (unhex(public_key_hex, 32), unhex(signature_hex, 64)) else {
        return Err(TrustError::BadSignature);
    };
    let hash = hash_hex(bytes);
    let message = format!("oss-plugin-v1\0{id}\0{hash}"); // ALLOC: one short message per load.
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(message.as_bytes(), &sig)
        .map_err(|_| TrustError::BadSignature)?;
    Ok(hash)
}
