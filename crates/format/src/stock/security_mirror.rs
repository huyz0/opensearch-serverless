//! The security config mirror's pointer: the small register that names the
//! immutable body holding the stock cluster's security config, and the order
//! that keeps every swap of it monotonic (ADR 0218, section 10).
//!
//! The body is `<stock base>security-mirror/body/<sha256 hex>-<nonce>`, so a
//! key is never named twice, and the pointer is
//! `<stock base>security-mirror/pointer`, a few short text lines.

use sha2::{Digest, Sha256};

/// The pointer's first line.
const HEADER: &str = "security-mirror 1";
/// The longest pointer: its fixed lines, eight documents and eight retired
/// keys, each a short line.
pub const MAX_POINTER_BYTES: usize = 4096;
/// The most retired body keys a pointer keeps.
pub const MAX_RETIRED: usize = 8;
/// The security plugin's config types the mirror copies, in the pointer's
/// order. `audit` is never copied: its sinks hold credentials.
pub const MIRROR_TYPES: [&str; 8] = [
    "config",
    "internalusers",
    "roles",
    "rolesmapping",
    "actiongroups",
    "tenants",
    "nodesdn",
    "allowlist",
];
/// The longest name or key in a pointer line.
const MAX_WORD: usize = 128;

/// Where one config document was when it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocOrder {
    /// The document's primary term.
    pub primary_term: u64,
    /// The document's sequence number.
    pub seq_no: u64,
}

/// What a pointer says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorPointer {
    /// The body's key under `security-mirror/body/`: `<sha256 hex>-<nonce>`.
    pub body: String,
    /// The body's length in bytes.
    pub body_len: u64,
    /// The stock cluster's uuid.
    pub cluster_uuid: String,
    /// The security config index's uuid the documents were read from.
    pub index_uuid: String,
    /// The `(term, version)` of the cluster state applied at the read.
    pub state: (u64, u64),
    /// Each of [`MIRROR_TYPES`], in order: where its document was, or `None`
    /// when the index held none.
    pub docs: [Option<DocOrder>; 8],
    /// When the read of the stock cluster that matched this body began, in
    /// milliseconds since the epoch on the writer's clock.
    pub checked_at_millis: u64,
    /// How often the writer swaps `checked_at_millis`, in seconds.
    pub heartbeat_seconds: u32,
    /// Bodies no longer named, oldest first, with when each was retired.
    pub retired: Vec<(String, u64)>,
}

/// How a proposed pointer compares with the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorOrder {
    /// A strictly newer read: the swap goes ahead.
    Newer,
    /// The same read again: only a heartbeat with the same body may swap.
    Same,
    /// Not newer: the swap is dropped.
    NotNewer,
}

impl MirrorPointer {
    /// How `self`, a proposed pointer, compares with `current`.
    ///
    /// Under the same config index, only the documents order: newer when
    /// none went back and one went forward, a missing document ranking below
    /// any present one. Across config indices, only the cluster state does,
    /// since a recreated index publishes a newer one. Another stock cluster
    /// is never newer.
    #[must_use]
    pub fn order(&self, current: &Self) -> MirrorOrder {
        if self.cluster_uuid != current.cluster_uuid {
            return MirrorOrder::NotNewer;
        }
        if self.index_uuid != current.index_uuid {
            return if self.state > current.state {
                MirrorOrder::Newer
            } else {
                MirrorOrder::NotNewer
            };
        }
        let mut forward = false;
        for (new, old) in self.docs.iter().zip(&current.docs) {
            match new.cmp(old) {
                std::cmp::Ordering::Less => return MirrorOrder::NotNewer,
                std::cmp::Ordering::Greater => forward = true,
                std::cmp::Ordering::Equal => {}
            }
        }
        if forward {
            MirrorOrder::Newer
        } else {
            MirrorOrder::Same
        }
    }

    /// The pointer's bytes, or `None` when a field holds what a line cannot
    /// (whitespace, an empty or long word, too many retired keys).
    #[must_use]
    pub fn encode(&self) -> Option<Vec<u8>> {
        let words = [&self.body, &self.cluster_uuid, &self.index_uuid];
        if !words.into_iter().all(|w| is_word(w))
            || self.retired.len() > MAX_RETIRED
            || !self.retired.iter().all(|(key, _)| is_word(key))
        {
            return None;
        }
        use std::fmt::Write as _;
        // ALLOC: one pointer, at most MAX_POINTER_BYTES.
        let mut out = String::with_capacity(1024);
        // Writing to a String cannot fail.
        let _ = writeln!(out, "{HEADER}");
        let _ = writeln!(out, "body {} {}", self.body, self.body_len);
        let _ = writeln!(out, "cluster {}", self.cluster_uuid);
        let _ = writeln!(out, "index {}", self.index_uuid);
        let _ = writeln!(out, "state {} {}", self.state.0, self.state.1);
        for (name, doc) in MIRROR_TYPES.iter().zip(&self.docs) {
            if let Some(doc) = doc {
                let _ = writeln!(out, "doc {name} {} {}", doc.primary_term, doc.seq_no);
            }
        }
        let _ = writeln!(out, "checked {}", self.checked_at_millis);
        let _ = writeln!(out, "heartbeat {}", self.heartbeat_seconds);
        for (key, at) in &self.retired {
            let _ = writeln!(out, "retired {key} {at}");
        }
        (out.len() <= MAX_POINTER_BYTES).then(|| out.into_bytes())
    }

    /// The pointer in `value`, or `None` when it is not one this code wrote.
    #[must_use]
    pub fn parse(value: &[u8]) -> Option<Self> {
        if value.len() > MAX_POINTER_BYTES {
            return None;
        }
        let text = std::str::from_utf8(value).ok()?;
        let mut lines = text.lines().peekable();
        if lines.next()? != HEADER {
            return None;
        }
        let [body, len] = fields(lines.next()?, "body")?;
        let [cluster] = fields(lines.next()?, "cluster")?;
        let [index] = fields(lines.next()?, "index")?;
        let [term, version] = fields(lines.next()?, "state")?;
        let mut docs = [None; 8];
        let mut next_type = 0;
        while let Some(line) = lines.next_if(|l| l.starts_with("doc ")) {
            let [name, primary_term, seq_no] = fields(line, "doc")?;
            let at = MIRROR_TYPES.iter().position(|t| *t == name)?;
            if at < next_type {
                return None;
            }
            next_type = at.checked_add(1)?;
            *docs.get_mut(at)? = Some(DocOrder {
                primary_term: primary_term.parse().ok()?,
                seq_no: seq_no.parse().ok()?,
            });
        }
        let [checked] = fields(lines.next()?, "checked")?;
        let [heartbeat] = fields(lines.next()?, "heartbeat")?;
        // ALLOC: at most MAX_RETIRED short keys, within the value read.
        let mut retired = Vec::new();
        for line in lines {
            let [key, at] = fields(line, "retired")?;
            if retired.len() == MAX_RETIRED {
                return None;
            }
            // ALLOC: one key, at most MAX_WORD bytes.
            retired.push((key.to_owned(), at.parse().ok()?));
        }
        Some(Self {
            // ALLOC: three short words, within the value read.
            body: body.to_owned(),
            body_len: len.parse().ok()?,
            cluster_uuid: cluster.to_owned(),
            // ALLOC: one short word, within the value read.
            index_uuid: index.to_owned(),
            state: (term.parse().ok()?, version.parse().ok()?),
            docs,
            checked_at_millis: checked.parse().ok()?,
            heartbeat_seconds: heartbeat.parse().ok()?,
            retired,
        })
    }
}

/// The body key for `body`'s bytes and a `nonce` fresh for this write.
#[must_use]
pub fn mirror_body_key(body: &[u8], nonce: &str) -> String {
    // ALLOC: one key, a 64-character hash and the nonce.
    format!("{}-{nonce}", sha256_hex(body))
}

/// Whether `body` is the bytes `key` was made for.
#[must_use]
pub fn mirror_body_matches(key: &str, body: &[u8]) -> bool {
    key.split_once('-')
        .is_some_and(|(hash, _)| hash == sha256_hex(body))
}

/// The lowercase hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    // ALLOC: one 64-character hash.
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Whether `word` fits on a pointer line as one field.
fn is_word(word: &str) -> bool {
    !word.is_empty() && word.len() <= MAX_WORD && !word.bytes().any(|b| b.is_ascii_whitespace())
}

/// The `N` fields after `name` on `line`, or `None` if the line is another.
fn fields<'a, const N: usize>(line: &'a str, name: &str) -> Option<[&'a str; N]> {
    let mut words = line.strip_prefix(name)?.strip_prefix(' ')?.split(' ');
    let mut out = [""; N];
    for slot in &mut out {
        let word = words.next()?;
        if !is_word(word) {
            return None;
        }
        *slot = word;
    }
    words.next().is_none().then_some(out)
}

#[cfg(test)]
#[path = "security_mirror_tests.rs"]
mod tests;
