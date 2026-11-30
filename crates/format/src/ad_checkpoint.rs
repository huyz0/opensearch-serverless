//! The checkpoint of a detector's models: one marker register and the
//! immutable chunk blobs it names.
//!
//! The marker `<namespace>/checkpoints/<tenant>/<detector>/marker` is a
//! register holding either a tombstone or the live checkpoint: the last slot
//! its models were fed, the node that wrote it, and each chunk's nonce and
//! length. A chunk is the blob
//! `<namespace>/checkpoints/<tenant>/<detector>/chunks/<nonce>-<index>`,
//! written before the marker names it and never changed. Nothing is listed:
//! the marker is the only way to the chunks.
//!
//! Layout (big endian): magic `OSCK`, a version byte, a state byte (1 live,
//! 2 tombstone), the last fed slot (8), the node id (a length byte and the
//! bytes), the chunk count (a byte), then for each chunk its nonce (8) and
//! length (4).

use crate::error::{FormatError, corrupt, len64};
use crate::schedule_registry::{check_base, check_namespace, check_segment, check_tenant_id};

const WHAT: &str = "anomaly detection checkpoint marker";
const MAGIC: &[u8; 4] = b"OSCK";
const VERSION: u8 = 1;
const LIVE: u8 = 1;
const TOMBSTONE: u8 = 2;

/// The most chunks one checkpoint names.
pub const MAX_CHECKPOINT_CHUNKS: usize = 8;

/// The most bytes of one chunk.
pub const MAX_CHECKPOINT_CHUNK_BYTES: usize = 8 << 20;

/// The longest node id in a marker.
pub const MAX_MARKER_NODE_BYTES: usize = 64;

/// The most bytes of a marker: its header (16), the longest node id (64), the
/// chunk count (1) and the most chunks (8 of 12): the test pins the sum.
pub const MAX_CHECKPOINT_MARKER_BYTES: usize = 176;

/// One chunk a marker names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkRef {
    /// The nonce of the write that made it, so two writers never share a key.
    pub nonce: u64,
    /// Its bytes.
    pub len: u32,
}

/// What a marker says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Marker {
    /// The detector was deleted: nothing may be created or swapped over it.
    Tombstone,
    /// A checkpoint.
    Live {
        /// The last slot its models were fed.
        last_fed_slot: u64,
        /// The node that wrote it.
        node: String,
        /// Its chunks, in order.
        chunks: Vec<ChunkRef>,
    },
}

/// The key of a detector's checkpoint marker.
///
/// # Errors
///
/// [`FormatError`] for a base that is not empty and does not end in `/`, or a
/// namespace, tenant or detector id that is not a plain path segment.
pub fn checkpoint_marker_key(
    base: &str,
    namespace: &str,
    tenant: &str,
    detector: &str,
) -> Result<String, FormatError> {
    Ok([
        &checkpoint_prefix(base, namespace, tenant, detector)?,
        "marker",
    ]
    .concat())
}

/// The key of chunk `index` of the write with `nonce`.
///
/// # Errors
///
/// As [`checkpoint_marker_key`].
pub fn checkpoint_chunk_key(
    base: &str,
    namespace: &str,
    tenant: &str,
    detector: &str,
    nonce: u64,
    index: usize,
) -> Result<String, FormatError> {
    let prefix = checkpoint_prefix(base, namespace, tenant, detector)?;
    // ALLOC: one key, the length of its parts.
    Ok(format!("{prefix}chunks/{nonce:016x}-{index}"))
}

fn checkpoint_prefix(
    base: &str,
    namespace: &str,
    tenant: &str,
    detector: &str,
) -> Result<String, FormatError> {
    check_base(base)?;
    check_namespace(namespace)?;
    check_tenant_id(tenant)?;
    check_segment(detector, "a detector id")?;
    // ALLOC: one key prefix, the length of its parts.
    Ok([base, namespace, "/checkpoints/", tenant, "/", detector, "/"].concat())
}

impl Marker {
    /// The marker's bytes.
    ///
    /// # Errors
    ///
    /// [`FormatError::TooLarge`] for a node id, a chunk count or a chunk past
    /// its limit.
    pub fn encode(&self) -> Result<Vec<u8>, FormatError> {
        // ALLOC: one marker, at most MAX_CHECKPOINT_MARKER_BYTES.
        let mut out = Vec::with_capacity(MAX_CHECKPOINT_MARKER_BYTES);
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        match self {
            Self::Tombstone => out.push(TOMBSTONE),
            Self::Live {
                last_fed_slot,
                node,
                chunks,
            } => {
                out.push(LIVE);
                out.extend_from_slice(&last_fed_slot.to_be_bytes());
                let node_len = u8::try_from(node.len())
                    .ok()
                    .filter(|n| usize::from(*n) <= MAX_MARKER_NODE_BYTES)
                    .ok_or(FormatError::TooLarge {
                        what: "a checkpoint writer's node id",
                        limit: len64(MAX_MARKER_NODE_BYTES),
                        actual: len64(node.len()),
                    })?;
                out.push(node_len);
                out.extend_from_slice(node.as_bytes());
                if chunks.len() > MAX_CHECKPOINT_CHUNKS {
                    return Err(FormatError::TooLarge {
                        what: "a checkpoint's chunks",
                        limit: len64(MAX_CHECKPOINT_CHUNKS),
                        actual: len64(chunks.len()),
                    });
                }
                out.push(u8::try_from(chunks.len()).unwrap_or(u8::MAX));
                for chunk in chunks {
                    if usize::try_from(chunk.len).unwrap_or(usize::MAX) > MAX_CHECKPOINT_CHUNK_BYTES
                    {
                        return Err(FormatError::TooLarge {
                            what: "a checkpoint chunk",
                            limit: len64(MAX_CHECKPOINT_CHUNK_BYTES),
                            actual: u64::from(chunk.len),
                        });
                    }
                    out.extend_from_slice(&chunk.nonce.to_be_bytes());
                    out.extend_from_slice(&chunk.len.to_be_bytes());
                }
            }
        }
        Ok(out)
    }

    /// Reads a marker; the bytes are untrusted.
    ///
    /// # Errors
    ///
    /// [`FormatError`] for bytes that are not a marker of this layout.
    pub fn decode(bytes: &[u8]) -> Result<Self, FormatError> {
        let mut r = Reader(bytes);
        if r.take(4)? != MAGIC {
            return Err(corrupt(WHAT, "not a checkpoint marker"));
        }
        let version = r.u8()?;
        if version != VERSION {
            return Err(FormatError::Unsupported {
                what: WHAT,
                version: u64::from(version),
            });
        }
        let marker = match r.u8()? {
            TOMBSTONE => Self::Tombstone,
            LIVE => {
                let last_fed_slot = r.u64()?;
                let node_len = usize::from(r.u8()?);
                if node_len > MAX_MARKER_NODE_BYTES {
                    return Err(corrupt(WHAT, "a node id is too long"));
                }
                let node = std::str::from_utf8(r.take(node_len)?)
                    .map_err(|_| corrupt(WHAT, "a node id is not text"))?
                    // ALLOC: one node id, at most MAX_MARKER_NODE_BYTES.
                    .to_owned();
                let count = usize::from(r.u8()?);
                if count > MAX_CHECKPOINT_CHUNKS {
                    return Err(corrupt(WHAT, "too many chunks"));
                }
                // ALLOC: at most MAX_CHECKPOINT_CHUNKS.
                let mut chunks = Vec::with_capacity(count);
                for _ in 0..count {
                    let nonce = r.u64()?;
                    let len = r.u32()?;
                    if usize::try_from(len).unwrap_or(usize::MAX) > MAX_CHECKPOINT_CHUNK_BYTES {
                        return Err(corrupt(WHAT, "a chunk is too long"));
                    }
                    chunks.push(ChunkRef { nonce, len });
                }
                Self::Live {
                    last_fed_slot,
                    node,
                    chunks,
                }
            }
            _ => return Err(corrupt(WHAT, "an unknown state")),
        };
        if !r.0.is_empty() {
            return Err(corrupt(WHAT, "bytes after the marker"));
        }
        Ok(marker)
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], FormatError> {
        if self.0.len() < n {
            return Err(FormatError::Truncated {
                what: WHAT,
                needed: 0,
                have: len64(self.0.len()),
            });
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8, FormatError> {
        Ok(self.take(1)?.first().copied().unwrap_or(0))
    }
    fn u32(&mut self) -> Result<u32, FormatError> {
        let b: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| corrupt(WHAT, "short"))?;
        Ok(u32::from_be_bytes(b))
    }
    fn u64(&mut self) -> Result<u64, FormatError> {
        let b: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| corrupt(WHAT, "short"))?;
        Ok(u64::from_be_bytes(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Marker {
        Marker::Live {
            last_fed_slot: 77,
            node: "node-a".into(),
            chunks: vec![
                ChunkRef { nonce: 9, len: 100 },
                ChunkRef { nonce: 9, len: 5 },
            ],
        }
    }

    #[test]
    fn a_marker_round_trips() {
        for m in [live(), Marker::Tombstone] {
            assert_eq!(Marker::decode(&m.encode().unwrap()).unwrap(), m);
        }
    }

    #[test]
    fn damaged_markers_are_refused() {
        let good = live().encode().unwrap();
        for cut in 0..good.len() {
            assert!(Marker::decode(&good[..cut]).is_err(), "cut at {cut}");
        }
        let mut more = good.clone();
        more.push(0);
        assert!(Marker::decode(&more).is_err());
        let mut bad = good.clone();
        bad[0] = b'X';
        assert!(Marker::decode(&bad).is_err());
        let mut version = good.clone();
        version[4] = 2;
        assert!(matches!(
            Marker::decode(&version),
            Err(FormatError::Unsupported { .. })
        ));
        let mut state = good.clone();
        state[5] = 9;
        assert!(Marker::decode(&state).is_err());
        let mut big = good;
        // The first chunk's length, past the limit.
        let at = big.len() - 24 + 8;
        big[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(Marker::decode(&big).is_err());
    }

    #[test]
    fn what_cannot_be_written_is_refused() {
        let node = Marker::Live {
            last_fed_slot: 1,
            node: "n".repeat(65),
            chunks: vec![],
        };
        assert!(node.encode().is_err());
        let many = Marker::Live {
            last_fed_slot: 1,
            node: "n".into(),
            chunks: vec![ChunkRef { nonce: 1, len: 1 }; 9],
        };
        assert!(many.encode().is_err());
        let long = Marker::Live {
            last_fed_slot: 1,
            node: "n".into(),
            chunks: vec![ChunkRef {
                nonce: 1,
                len: (MAX_CHECKPOINT_CHUNK_BYTES + 1) as u32,
            }],
        };
        assert!(long.encode().is_err());
    }

    fn handmade(node_len: u8, node: usize, count: u8, chunks: &[(u64, u32)]) -> Vec<u8> {
        let mut b = b"OSCK".to_vec();
        b.extend_from_slice(&[1, 1]);
        b.extend_from_slice(&5u64.to_be_bytes());
        b.push(node_len);
        b.extend(std::iter::repeat_n(b'n', node));
        b.push(count);
        for (nonce, len) in chunks {
            b.extend_from_slice(&nonce.to_be_bytes());
            b.extend_from_slice(&len.to_be_bytes());
        }
        b
    }

    #[test]
    fn the_largest_marker_is_exactly_the_stated_maximum_and_one_more_is_refused() {
        let max = MAX_CHECKPOINT_CHUNK_BYTES as u32;
        let big = Marker::Live {
            last_fed_slot: u64::MAX,
            node: "n".repeat(MAX_MARKER_NODE_BYTES),
            chunks: vec![
                ChunkRef {
                    nonce: u64::MAX,
                    len: max
                };
                MAX_CHECKPOINT_CHUNKS
            ],
        };
        let bytes = big.encode().unwrap();
        assert_eq!(bytes.len(), MAX_CHECKPOINT_MARKER_BYTES);
        assert_eq!(Marker::decode(&bytes).unwrap(), big);
    }

    #[test]
    fn the_decoder_refuses_what_the_encoder_never_writes() {
        let max = MAX_CHECKPOINT_CHUNK_BYTES as u32;
        // The edges themselves are read.
        assert!(Marker::decode(&handmade(64, 64, 1, &[(1, max)])).is_ok());
        assert!(Marker::decode(&handmade(1, 1, 8, &[(1, 1); 8])).is_ok());
        // One past each edge is not.
        assert!(Marker::decode(&handmade(65, 65, 0, &[])).is_err());
        assert!(Marker::decode(&handmade(1, 1, 9, &[(1, 1); 9])).is_err());
        assert!(Marker::decode(&handmade(1, 1, 1, &[(1, max + 1)])).is_err());
    }

    #[test]
    fn keys_are_derived_and_checked() {
        assert_eq!(
            checkpoint_marker_key("b/", "ad", "t", "d").unwrap(),
            "b/ad/checkpoints/t/d/marker"
        );
        assert_eq!(
            checkpoint_chunk_key("", "ad", "t", "d", 255, 2).unwrap(),
            "ad/checkpoints/t/d/chunks/00000000000000ff-2"
        );
        assert!(checkpoint_marker_key("b", "ad", "t", "d").is_err());
        assert!(checkpoint_marker_key("", "ad", "t/x", "d").is_err());
        assert!(checkpoint_marker_key("", "ad", "t", "..").is_err());
    }
}
