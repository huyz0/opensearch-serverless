//! The two file kinds of the persisted state and their framing.
//!
//! Every file is a 4-byte magic, the wire version of its body (4 bytes),
//! a body in the stock stream encoding at that version, and a CRC-32 of
//! all of it, big-endian. The manifest holds the node id, the term and the
//! last accepted state without its indices, which it names; each index's
//! metadata is a file of its own, named by its UUID, the accepted state's
//! term and its metadata version, written once. Routing and nodes are not
//! kept, as the Java keeps neither.

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::{Metadata, StateError, WireCtx};
use oss_transport::WireError;
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use crate::persisted::{PersistError, UNKNOWN_CLUSTER_UUID};

/// The bytes a file holds beyond its body: magic, version and checksum.
pub const FRAME_BYTES: usize = 12;

const MANIFEST_MAGIC: [u8; 4] = *b"OSM1";
const INDEX_MAGIC: [u8; 4] = *b"OSI1";

/// The manifest's file name.
pub const MANIFEST: &str = "manifest.st";
/// Every index file's name starts so.
pub const INDEX_PREFIX: &str = "index-";

/// An index the manifest names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRef {
    /// The index name.
    pub name: String,
    /// The file holding its metadata.
    pub file: String,
}

/// The manifest's content.
#[derive(Debug, Clone)]
pub struct Manifest {
    /// This node's id, kept across restarts.
    pub node_id: String,
    /// The current term.
    pub term: i64,
    /// Its version.
    pub version: i64,
    /// Its state UUID.
    pub state_uuid: String,
    /// Its metadata, without indices.
    pub global: Metadata,
    /// Its indices.
    pub indices: Vec<IndexRef>,
}

/// The file name of an index's metadata, accepted in `term`, at its
/// version: its UUID (or name, before one is set) hex-encoded, so any name
/// is a safe file name. The term is in the name because a new term's
/// cluster manager may publish other metadata at a version an earlier
/// term already used, as the Java's full write on a term change allows.
pub fn index_file(index: &IndexMetadata, term: i64) -> String {
    let key = match index.settings.get("index.uuid") {
        Some(uuid) if uuid != UNKNOWN_CLUSTER_UUID => uuid,
        _ => index.name.as_str(),
    };
    let hex: String = key.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{INDEX_PREFIX}{hex}-{term}-{}.st", index.version)
}

fn persist_error(what: &str, error: impl std::fmt::Display) -> PersistError {
    PersistError {
        message: format!("{what}: {error}"),
    }
}

fn framed(
    magic: [u8; 4],
    limit: usize,
    body: impl FnOnce(&mut Output<'_>) -> Result<(), StateError>,
) -> Result<Vec<u8>, PersistError> {
    // ALLOC: one file, bounded by `limit` through the writer.
    let mut buf = magic.to_vec();
    buf.extend_from_slice(&WireVersion::SHELL.id().to_be_bytes());
    body(&mut Output::new(&mut buf, limit)).map_err(|e| persist_error("encoding", e))?;
    let crc = crc32fast::hash(&buf);
    buf.extend_from_slice(&crc.to_be_bytes());
    Ok(buf)
}

fn unframed<'a>(magic: [u8; 4], name: &str, bytes: &'a [u8]) -> Result<&'a [u8], PersistError> {
    let damaged = || PersistError {
        message: format!("{name} is damaged: magic or checksum does not match"),
    };
    let body_end = bytes.len().checked_sub(4).ok_or_else(damaged)?;
    let (data, crc) = bytes.split_at(body_end);
    if data.get(..4) != Some(&magic[..]) || crc32fast::hash(data).to_be_bytes() != crc {
        return Err(damaged());
    }
    let version = data
        .get(4..8)
        .and_then(|v| <[u8; 4]>::try_from(v).ok())
        .map(u32::from_be_bytes)
        .ok_or_else(damaged)?;
    if version != WireVersion::SHELL.id() {
        return Err(PersistError {
            message: format!(
                "{name} was written at wire {}, and this node reads {}",
                WireVersion::from_id(version),
                WireVersion::SHELL
            ),
        });
    }
    Ok(data.get(8..).unwrap_or_default())
}

/// The manifest's bytes.
///
/// # Errors
///
/// Past `limit`, or a custom the registry cannot write.
pub fn write_manifest(
    manifest: &Manifest,
    ctx: &WireCtx<'_>,
    limit: usize,
) -> Result<Vec<u8>, PersistError> {
    framed(MANIFEST_MAGIC, limit, |out| {
        out.string(&manifest.node_id)?;
        out.long(manifest.term)?;
        out.long(manifest.version)?;
        out.string(&manifest.state_uuid)?;
        manifest.global.write(out, ctx)?;
        out.count(manifest.indices.len())?;
        for index in &manifest.indices {
            out.string(&index.name)?;
            out.string(&index.file)?;
        }
        Ok(())
    })
}

/// Reads a manifest.
///
/// # Errors
///
/// Damaged bytes, or a body that does not decode.
pub fn read_manifest(bytes: &[u8], ctx: &WireCtx<'_>) -> Result<Manifest, PersistError> {
    const WHAT: &str = "the manifest";
    let body = unframed(MANIFEST_MAGIC, MANIFEST, bytes)?;
    let mut input = Input::new(body);
    let read = |input: &mut Input<'_>| -> Result<Manifest, StateError> {
        let node_id = input.string(WHAT)?;
        let term = input.long(WHAT)?;
        let version = input.long(WHAT)?;
        let state_uuid = input.string(WHAT)?;
        let global = Metadata::read(input, ctx)?;
        let count = input.count(2, WHAT)?;
        // ALLOC: one entry per index, bounded by the bytes read.
        let mut indices = Vec::with_capacity(count);
        for _ in 0..count {
            indices.push(IndexRef {
                name: input.string(WHAT)?,
                file: input.string(WHAT)?,
            });
        }
        input.finish(WHAT)?;
        Ok(Manifest {
            node_id,
            term,
            version,
            state_uuid,
            global,
            indices,
        })
    };
    read(&mut input).map_err(|e| persist_error("reading the manifest", e))
}

/// An index file's bytes.
///
/// # Errors
///
/// Past `limit`.
pub fn write_index(index: &IndexMetadata, limit: usize) -> Result<Vec<u8>, PersistError> {
    framed(INDEX_MAGIC, limit, |out| index.write(out))
}

/// Reads an index file.
///
/// # Errors
///
/// Damaged bytes, or a body that does not decode.
pub fn read_index(name: &str, bytes: &[u8]) -> Result<IndexMetadata, PersistError> {
    let body = unframed(INDEX_MAGIC, name, bytes)?;
    let mut input = Input::new(body);
    let index = IndexMetadata::read(&mut input).map_err(|e| persist_error(name, e))?;
    input
        .finish("an index file")
        .map_err(|e: WireError| persist_error(name, e))?;
    Ok(index)
}
