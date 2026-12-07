//! A sharded directory set: the root register that names which of 65,536
//! shard sets changed ([ADR 0190](../../../docs/adr/0190-sharded-security-directory-sets.md)).
//!
//! The root is `{"version":n,"shard_bits":16,"nonempty":"<hex>","log":[[v,shard],..]}`.
//! `nonempty` is a bitmap of shards that ever held a name (a stale 1 only costs
//! a listing one GET), and `log` the last [`LOG_LEN`] changes, so a reader
//! that last saw version `v` drops only the shards changed since.

use crate::doc_set::DocKind;
use crate::error::{FormatError, corrupt};
use crate::json::{Reader, Token};

const WHAT: &str = "directory root";

/// How many bits of a name's hash pick its shard.
pub const SHARD_BITS: u8 = 16;

/// The number of shards.
pub const SHARD_COUNT: usize = 1 << SHARD_BITS;

const _: () = assert!(SHARD_BITS == 16, "shard_of masks 16 bits");

/// The most names one shard holds; a name past it is refused.
pub const SHARD_CAP: usize = 64;

/// The changes a root remembers.
pub const LOG_LEN: usize = 128;

/// The longest root: the bitmap in hex, the log and the field names.
pub const MAX_ROOT_BYTES: usize = 64 * 1024;

/// The entry that marks a flat set as moved to shards. A document name cannot
/// start with `_`, so it never collides with one.
pub const MOVED_ENTRY: &str = "_moved";

/// The content a moved marker's entry names (a plain path segment).
pub const MOVED_CONTENT: &str = "directory";

/// The shard of `name`: FNV-1a over its bytes, folded.
pub fn shard_of(name: &str) -> u32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 29;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 32;
    u32::try_from(h & 0xFFFF).unwrap_or(0)
}

/// The key of a kind's root register, beside its flat marker.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a base that is not empty and does not end in `/`.
pub fn directory_root_key(base: &str, kind: DocKind) -> Result<String, FormatError> {
    check_base(base)?;
    // ALLOC: one key, the length of its parts.
    Ok([base, kind.dir(), "_root"].concat())
}

/// The base of shard `shard`'s own document set.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a base that is not empty and does not end in `/`.
pub fn shard_base(base: &str, kind: DocKind, shard: u32) -> Result<String, FormatError> {
    check_base(base)?;
    // ALLOC: one key, the length of its parts.
    Ok(format!("{base}shards/{}{shard:04x}/", kind.dir()))
}

fn check_base(base: &str) -> Result<(), FormatError> {
    if base.is_empty() || base.ends_with('/') {
        Ok(())
    } else {
        Err(corrupt(WHAT, "a base is empty or ends in '/'"))
    }
}

/// A root, as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// Changes made.
    pub version: i64,
    /// One bit a shard, set once the shard held a name.
    pub nonempty: Vec<u8>,
    /// The last changes, oldest first: version after the change, and shard.
    pub log: Vec<(i64, u32)>,
}

impl Default for Root {
    fn default() -> Self {
        Self::new()
    }
}

impl Root {
    /// An empty root at version 1.
    pub fn new() -> Self {
        Self {
            version: 1,
            // ALLOC: one bitmap, SHARD_COUNT / 8 bytes, a root.
            nonempty: vec![0; SHARD_COUNT / 8],
            // ALLOC: none until a change.
            log: Vec::new(),
        }
    }

    /// Whether `shard` ever held a name.
    pub fn is_nonempty(&self, shard: u32) -> bool {
        let at = shard as usize;
        self.nonempty
            .get(at / 8)
            .is_some_and(|b| b & (1 << (at % 8)) != 0)
    }

    /// Marks `shard` as having held a name; whether the bit changed.
    pub fn mark(&mut self, shard: u32) -> bool {
        let at = shard as usize;
        match self.nonempty.get_mut(at / 8) {
            Some(b) if *b & (1 << (at % 8)) == 0 => {
                *b |= 1 << (at % 8);
                true
            }
            _ => false,
        }
    }

    /// Records a change to `shard`: the version moves and the log keeps it.
    pub fn record(&mut self, shard: u32) {
        self.version = self.version.saturating_add(1);
        self.log.push((self.version, shard));
        if self.log.len() > LOG_LEN {
            self.log.remove(0);
        }
    }

    /// The shards changed after `seen`, or `None` when the log no longer
    /// reaches back that far (the reader must drop everything).
    pub fn changed_since(&self, seen: i64) -> Option<Vec<u32>> {
        if seen == self.version {
            // ALLOC: none.
            return Some(Vec::new());
        }
        if seen > self.version {
            return None;
        }
        let first = self.log.first().map(|(v, _)| *v)?;
        if seen.saturating_add(1) < first {
            return None;
        }
        // ALLOC: one shard each, at most LOG_LEN.
        Some(
            self.log
                .iter()
                .filter(|(v, _)| *v > seen)
                .map(|(_, s)| *s)
                // ALLOC: one shard each, at most LOG_LEN.
                .collect(),
        )
    }

    /// Parses a root.
    ///
    /// # Errors
    ///
    /// [`FormatError::Corrupt`] for anything this crate does not write.
    pub fn parse(value: &[u8]) -> Result<Self, FormatError> {
        let mut json = Reader::new(value, WHAT);
        json.start_object("a root is an object")?;
        let mut root = Self::new();
        root.version = 0;
        let mut bits_ok = false;
        while let Some(field) = json.next_field()? {
            match field.as_ref() {
                "version" => match json.expect_token()? {
                    Token::Int(n) => root.version = n,
                    _ => return Err(json.error("version is an integer")),
                },
                "shard_bits" => match json.expect_token()? {
                    Token::Int(n) if n == i64::from(SHARD_BITS) => bits_ok = true,
                    _ => return Err(json.error("shard_bits is not the one this reader knows")),
                },
                "nonempty" => match json.expect_token()? {
                    Token::Str(hex) => root.nonempty = unhex(&hex, SHARD_COUNT / 8, &json)?,
                    _ => return Err(json.error("nonempty is a string")),
                },
                "log" => {
                    if !matches!(json.expect_token()?, Token::StartArray) {
                        return Err(json.error("log is an array"));
                    }
                    loop {
                        match json.expect_token()? {
                            Token::EndArray => break,
                            Token::StartArray => {
                                let (Token::Int(v), Token::Int(s)) =
                                    (json.expect_token()?, json.expect_token()?)
                                else {
                                    return Err(json.error("a log entry is two integers"));
                                };
                                if !matches!(json.expect_token()?, Token::EndArray) {
                                    return Err(json.error("a log entry is two integers"));
                                }
                                let shard = u32::try_from(s)
                                    .ok()
                                    .filter(|s| (*s as usize) < SHARD_COUNT)
                                    .ok_or_else(|| json.error("a log shard is out of range"))?;
                                if root.log.len() >= LOG_LEN {
                                    return Err(json.error("the log is too long"));
                                }
                                // ALLOC: one entry, at most LOG_LEN.
                                root.log.push((v, shard));
                            }
                            _ => return Err(json.error("a log entry is an array")),
                        }
                    }
                }
                _ => json.skip_value()?,
            }
        }
        json.finish()?;
        if !bits_ok || root.version < 1 {
            return Err(corrupt(WHAT, "version or shard_bits is missing"));
        }
        Ok(root)
    }

    /// The root as bytes.
    pub fn write(&self) -> Vec<u8> {
        // ALLOC: one root's worth, at most MAX_ROOT_BYTES.
        let mut out = Vec::with_capacity(SHARD_COUNT / 4 + 4096);
        out.extend_from_slice(
            format!(
                "{{\"version\":{},\"shard_bits\":{SHARD_BITS},\"nonempty\":\"",
                self.version
            )
            .as_bytes(),
        );
        for b in &self.nonempty {
            // ALLOC: two bytes a bitmap byte, in a root of at most MAX_ROOT_BYTES.
            out.extend_from_slice(format!("{b:02x}").as_bytes());
        }
        out.extend_from_slice(b"\",\"log\":[");
        for (i, (v, s)) in self.log.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            // ALLOC: one entry, at most LOG_LEN.
            out.extend_from_slice(format!("[{v},{s}]").as_bytes());
        }
        out.extend_from_slice(b"]}");
        out
    }
}

fn unhex(hex: &str, bytes: usize, json: &Reader<'_>) -> Result<Vec<u8>, FormatError> {
    if hex.len() != bytes.saturating_mul(2) {
        return Err(json.error("nonempty has the wrong length"));
    }
    // ALLOC: one bitmap, SHARD_COUNT / 8 bytes.
    let mut out = Vec::with_capacity(bytes);
    for pair in hex.as_bytes().chunks(2) {
        let text = std::str::from_utf8(pair).map_err(|_| json.error("nonempty is not hex"))?;
        out.push(u8::from_str_radix(text, 16).map_err(|_| json.error("nonempty is not hex"))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_round_trips_with_its_log() {
        let mut root = Root::new();
        assert!(root.mark(7));
        assert!(!root.mark(7));
        root.record(7);
        root.record(65_535);
        let back = Root::parse(&root.write()).unwrap();
        assert_eq!(back, root);
        assert!(back.is_nonempty(7) && !back.is_nonempty(8));
        assert!(root.write().len() <= MAX_ROOT_BYTES);
    }

    #[test]
    fn the_log_names_what_changed_and_forgets_the_old() {
        let mut root = Root::new();
        for s in 0..200u32 {
            root.record(s);
        }
        let v = root.version;
        assert_eq!(root.changed_since(v), Some(vec![]));
        assert_eq!(root.changed_since(v - 2), Some(vec![198, 199]));
        assert_eq!(root.changed_since(v - 128), Some((72..200).collect()));
        assert_eq!(root.changed_since(v - 129), None, "older than the log");
        assert_eq!(root.changed_since(v + 1), None, "a root that went back");
    }

    #[test]
    fn a_shard_is_stable_and_spread() {
        assert_eq!(shard_of("alice"), shard_of("alice"));
        let mut seen = std::collections::HashSet::new();
        for i in 0..20_000 {
            seen.insert(shard_of(&format!("user-{i}")));
        }
        assert!(seen.len() > 15_000, "{}", seen.len());
    }

    #[test]
    fn a_malformed_root_is_refused() {
        for bad in [
            &b"{}"[..],
            br#"{"version":1,"shard_bits":8,"nonempty":"","log":[]}"#,
            br#"{"version":1,"shard_bits":16,"nonempty":"zz","log":[]}"#,
            br#"{"version":1,"shard_bits":16,"log":[[1,70000]]}"#,
            b"3",
        ] {
            assert!(
                Root::parse(bad).is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn keys_sit_beside_the_flat_marker() {
        let kind = DocKind::SecurityInternalUsers;
        assert_eq!(
            directory_root_key("b/", kind).unwrap(),
            "b/security/internalusers/_root"
        );
        assert_eq!(
            shard_base("b/", kind, 0xab).unwrap(),
            "b/shards/security/internalusers/00ab/"
        );
        assert!(directory_root_key("b", kind).is_err());
    }
}
