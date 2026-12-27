//! Building the two halves of a planned unit split from the unit's last
//! published commit, as the Java's `UnitSplitBuilder`.
//!
//! The unit is read from the object store into scratch, never through its
//! owner, so writes and searches on it carry on. Each half is a fresh index
//! filled by `add_indexes_filtered` over the unit's segments, each document
//! kept as `keep` decides: postings, doc values and stored fields are
//! copied, nothing is analysed again. The halves keep the unit's commit user
//! data, so a writer that opens one continues the unit's sequence numbers.
//!
//! This neither moves routing nor fences the unit, and it does not apply
//! writes the unit took after its last publish: the split mover does.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use lucene_index::index_file_deleter::files_of_infos;
use lucene_index::segment_infos;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::{Directory, PagedFsDirectory};
use oss_blob::BlobStore;
use oss_blob::state::StateStore;
use oss_cluster::routing::{Split, UnitLayout};
use oss_format::ShardRef;

use crate::index::knn::{StoredFieldsCodec, WriterFormat, open_writer_with_format};
use crate::index::{LOCAL_CHECKPOINT_KEY, MergeGate};
use crate::mapping::Mapping;
use crate::publish::{PublishError, ShardPublisher};
use crate::takeover::{RestoreError, Restored, restore};

mod keep;
mod tail;

pub use tail::{Half, TailError, read_shard_tail, read_tail};

/// The term the halves are first published at: the lowest a shard head
/// holds, so the first writer to take a half publishes over this commit.
pub const BUILD_TERM: u64 = 1;

/// The index a split belongs to.
#[derive(Clone, Copy, Debug)]
pub struct SplitIndex<'a> {
    /// Its name.
    pub name: &'a str,
    /// Its uuid, from its descriptor.
    pub uuid: &'a str,
}

/// One half a build published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltHalf {
    /// Its unit id.
    pub unit: u32,
    /// The documents it holds, nested children included.
    pub docs: u64,
    /// Its register's generation after the publish.
    pub generation: u64,
}

/// What a build produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Built {
    /// The split it built.
    pub split: Split,
    /// The unit's commit it built from.
    pub source: Restored,
    /// The lower half.
    pub left: BuiltHalf,
    /// The upper half.
    pub right: BuiltHalf,
    /// The local checkpoint of the unit's commit, which both halves carry:
    /// a record past it is in neither half yet. `-1` when it has none.
    pub checkpoint: i64,
}

/// Why a build did not complete.
#[derive(Debug)]
pub enum SplitError {
    /// The split's retired unit is not a unit of the layout.
    NotAUnit(u32),
    /// The unit has published nothing to split.
    NothingPublished(u32),
    /// The unit's commit did not restore.
    Restore(RestoreError),
    /// A half failed to publish.
    Publish(PublishError),
    /// The node did not grant the memory the build holds (the bytes asked).
    Refused(u64),
    /// The scratch directory or the engine failed: its message.
    Engine(String),
    /// The caller declined the split once it knew what each half keeps:
    /// its reason. Nothing was written.
    Declined(String),
}

impl fmt::Display for SplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAUnit(unit) => write!(f, "the split's unit {unit} is not a unit of the index"),
            Self::NothingPublished(unit) => {
                write!(f, "unit {unit} has published nothing to split")
            }
            Self::Restore(e) => write!(f, "restoring the unit: {e}"),
            Self::Publish(e) => write!(f, "publishing a half: {e}"),
            Self::Refused(bytes) => write!(f, "the node did not grant the split's {bytes} bytes"),
            Self::Engine(e) => write!(f, "building a half: {e}"),
            Self::Declined(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for SplitError {}

fn engine(e: &dyn fmt::Display) -> SplitError {
    // ALLOC: error path; one message.
    SplitError::Engine(e.to_string())
}

/// Builds and publishes both halves of `split`, planned from `layout`, of
/// `index`, whose documents are read against `mapping`. `scratch` is an
/// empty local directory the build may fill and the caller deletes
/// afterwards; `buf` is the restore's copy buffer; `gate` grants the memory
/// the build holds ([`reservation`]), refused rather than waited on;
/// `now_millis` names a blob whose plain name is taken; `admit` is told
/// how many documents the lower and the upper half keep before either is
/// written, and declines the split by answering an error.
///
/// The scratch directories read through the demand pager, so the parent's
/// files take no more memory than the pager's budget; on disk the build
/// holds the parent, a copy of it in each half while that half merges, and
/// the halves: at most about two and a half times the parent.
///
/// # Errors
///
/// A [`SplitError`]; nothing is written before the retired unit is checked,
/// its commit restored and the split admitted.
#[allow(clippy::too_many_arguments)]
pub fn build(
    store: &Arc<dyn BlobStore>,
    base: &str,
    index: SplitIndex<'_>,
    layout: &UnitLayout,
    split: Split,
    mapping: &Mapping,
    scratch: &Path,
    buf: &mut [u8],
    gate: &dyn MergeGate,
    now_millis: u64,
    admit: &mut dyn FnMut(u64, u64) -> Result<(), String>,
) -> Result<Built, SplitError> {
    build_with_codec(
        store,
        base,
        index,
        layout,
        split,
        (mapping, StoredFieldsCodec::Default),
        scratch,
        buf,
        gate,
        now_millis,
        admit,
    )
}

/// Builds a split using its index's stored-field compression.
///
/// # Errors
///
/// The same as [`build`].
#[allow(clippy::too_many_arguments)]
pub fn build_with_codec(
    store: &Arc<dyn BlobStore>,
    base: &str,
    index: SplitIndex<'_>,
    layout: &UnitLayout,
    split: Split,
    (mapping, codec): (&Mapping, StoredFieldsCodec),
    scratch: &Path,
    buf: &mut [u8],
    gate: &dyn MergeGate,
    now_millis: u64,
    admit: &mut dyn FnMut(u64, u64) -> Result<(), String>,
) -> Result<Built, SplitError> {
    // The object store's own registers.
    let registers = oss_blob::state::BlobState::new(Arc::clone(store));
    build_with_format(
        (store, &registers),
        base,
        index,
        layout,
        split,
        (
            mapping,
            WriterFormat {
                stored_fields: codec,
                ..WriterFormat::default()
            },
        ),
        scratch,
        buf,
        gate,
        now_millis,
        admit,
    )
}

/// Builds a split with the index's stored-field and vector settings,
/// restoring the source's commit from `registers`, the deployment's
/// register store.
///
/// # Errors
///
/// The same as [`build`].
#[allow(clippy::too_many_arguments)]
pub fn build_with_format(
    (store, registers): (&Arc<dyn BlobStore>, &dyn StateStore),
    base: &str,
    index: SplitIndex<'_>,
    layout: &UnitLayout,
    split: Split,
    (mapping, format): (&Mapping, WriterFormat),
    scratch: &Path,
    buf: &mut [u8],
    gate: &dyn MergeGate,
    now_millis: u64,
    admit: &mut dyn FnMut(u64, u64) -> Result<(), String>,
) -> Result<Built, SplitError> {
    let old = split.retired.id;
    if !layout.units().contains(&split.retired) {
        return Err(SplitError::NotAUnit(old));
    }
    let source_dir = directory(scratch, old)?;
    let shard = ShardRef {
        index: index.name,
        uuid: index.uuid,
        shard: old,
    };
    let source = restore(registers, store.as_ref(), base, &shard, &source_dir, buf)
        .map_err(SplitError::Restore)?
        .ok_or(SplitError::NothingPublished(old))?;
    let infos = segment_infos::read_latest(&source_dir).map_err(|e| engine(&e))?;
    let reader = DirectoryReader::open(&source_dir).map_err(|e| engine(&e))?;
    let bytes = reservation(reader.segment_readers().iter().map(|s| s.max_doc));
    let _granted = gate.try_start(bytes).ok_or(SplitError::Refused(bytes))?;
    // ALLOC: two bitsets a segment of the unit, one bit a document each.
    let mut left = Vec::with_capacity(infos.segments.len());
    // ALLOC: two bitsets a segment of the unit, one bit a document each.
    let mut right = Vec::with_capacity(infos.segments.len());
    for info in &infos.segments {
        // Matched by name, so a reader that skipped a segment cannot shift
        // the place `add_indexes_filtered` names a segment by.
        let (l, r) = match reader
            .segment_readers()
            .iter()
            .find(|s| s.segment_name == info.segment_name)
        {
            Some(segment) => keep::halves_of(segment, &split).map_err(SplitError::Engine)?,
            None => Default::default(),
        };
        left.push(l);
        right.push(r);
    }
    drop(reader);
    let kept = |bits: &[keep::Bits]| bits.iter().map(keep::Bits::count).sum::<u64>();
    admit(kept(&left), kept(&right)).map_err(SplitError::Declined)?;
    let checkpoint = infos
        .user_data
        .iter()
        .find(|(k, _)| k == LOCAL_CHECKPOINT_KEY)
        .and_then(|(_, v)| v.parse::<i64>().ok())
        .unwrap_or(-1);
    let half = |unit: u32, keep: &[keep::Bits]| {
        build_half(
            store,
            base,
            index,
            unit,
            &source_dir,
            keep,
            &infos.user_data,
            (mapping, format),
            scratch,
            now_millis,
        )
    };
    let left = half(split.left.id, &left)?;
    let right = half(split.right.id, &right)?;
    Ok(Built {
        split,
        source,
        left,
        right,
        checkpoint,
    })
}

/// The memory a build of a unit whose segments hold `max_docs` documents
/// holds beyond the pager: a bit a document for each half's keep set and
/// for a segment's soft deletes, and the engine's list of the documents a
/// half hides in one segment, four bytes each, for the largest segment.
#[must_use]
pub fn reservation(max_docs: impl Iterator<Item = i32>) -> u64 {
    let (total, largest) = max_docs.fold((0u64, 0u64), |(t, l), d| {
        let d = u64::try_from(d).unwrap_or(0);
        (t.saturating_add(d), l.max(d))
    });
    total
        .saturating_mul(3)
        .div_ceil(8)
        .saturating_add(largest.saturating_mul(4))
}

/// A fresh scratch directory for `unit`.
fn directory(scratch: &Path, unit: u32) -> Result<PagedFsDirectory, SplitError> {
    // ALLOC: one path a unit of a split.
    let path = scratch.join(format!("unit-{unit}"));
    std::fs::create_dir_all(&path).map_err(|e| engine(&e))?;
    Ok(PagedFsDirectory::open(path))
}

#[allow(clippy::too_many_arguments)]
fn build_half(
    store: &Arc<dyn BlobStore>,
    base: &str,
    index: SplitIndex<'_>,
    unit: u32,
    source: &dyn Directory,
    keep: &[keep::Bits],
    user_data: &[(String, String)],
    (mapping, format): (&Mapping, WriterFormat),
    scratch: &Path,
    now_millis: u64,
) -> Result<BuiltHalf, SplitError> {
    let dir = directory(scratch, unit)?;
    let docs = keep.iter().map(keep::Bits::count).sum();
    let files = {
        let (mut writer, _) =
            open_writer_with_format(&dir, mapping, format).map_err(SplitError::Engine)?;
        let kept = |_source: usize, segment: usize, doc: i32| {
            keep.get(segment).is_some_and(|bits| bits.get(doc))
        };
        oss_doc::substring_reserve::writing(|| writer.add_indexes_filtered(&[source], &kept))
            .map_err(|e| engine(&e))?;
        // ALLOC: the unit's commit user data, a few entries, once a half.
        writer.set_live_commit_data(user_data.to_vec());
        oss_doc::substring_reserve::writing(|| writer.commit()).map_err(|e| engine(&e))?;
        files_of_infos(&dir, writer.segment_infos(), true).map_err(|e| engine(&e))?
    };
    let shard = ShardRef {
        index: index.name,
        uuid: index.uuid,
        shard: unit,
    };
    let mut publisher =
        ShardPublisher::new(Arc::clone(store), base, &shard).map_err(SplitError::Publish)?;
    let published = publisher
        .publish_unowned(&dir, &files, BUILD_TERM, now_millis)
        .map_err(SplitError::Publish)?;
    Ok(BuiltHalf {
        unit,
        docs,
        generation: published.generation,
    })
}
