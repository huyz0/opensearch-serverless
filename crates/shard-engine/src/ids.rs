//! Fresh ids for a shard's first commit, as `UUIDs.randomBase64UUID` makes
//! them: 16 random bytes in URL-safe base64 without padding.

/// The OS had no randomness to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoRandomness;

impl std::fmt::Display for NoRandomness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the operating system gave no randomness")
    }
}

/// A fresh id, 22 symbols.
///
/// # Errors
///
/// [`NoRandomness`] when the OS has no randomness.
pub fn new_id() -> Result<String, NoRandomness> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| NoRandomness)?;
    Ok(encode(&bytes))
}

/// 16 bytes as 22 URL-safe base64 symbols, without padding.
fn encode(bytes: &[u8; 16]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    // ALLOC: one id, 22 bytes, at most twice on a shard's first commit.
    let mut id = String::with_capacity(22);
    for chunk in bytes.chunks(3) {
        let mut word = 0u32;
        for (byte, shift) in chunk.iter().zip([16u32, 8, 0]) {
            word |= u32::from(*byte) << shift;
        }
        // A chunk of n bytes gives n + 1 symbols.
        for shift in [18u32, 12, 6, 0]
            .into_iter()
            .take(chunk.len().saturating_add(1))
        {
            let sextet = usize::try_from((word >> shift) & 0x3f).unwrap_or(0);
            id.push(char::from(ALPHABET.get(sextet).copied().unwrap_or(b'A')));
        }
    }
    id
}

#[cfg(test)]
mod tests {
    use super::{encode, new_id};

    #[test]
    fn ids_are_22_url_safe_symbols_and_differ() {
        let (a, b) = (new_id().unwrap(), new_id().unwrap());
        assert_eq!(a.len(), 22);
        assert_ne!(a, b);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
    }

    #[test]
    fn encoding_matches_base64_url_without_padding() {
        assert_eq!(encode(&[0u8; 16]), "AAAAAAAAAAAAAAAAAAAAAA");
        assert_eq!(encode(&[0xffu8; 16]), "_____________________w");
    }
}
