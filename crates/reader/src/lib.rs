//! The search role: serves queries from immutable published segment blobs.
//!
//! A reader holds no durable state. It finds a shard's latest commit with
//! two GETs and no LIST ([`ShardFiles`]), and opens it with lucene-rust,
//! whose page cache reads each file by ranged GETs of the shell blob that
//! holds it ([`EngineStore`]). It never writes to the object store. Tail
//! records pushed by the writer and the search endpoint come next
//! (docs/roadmap.md).

#[cfg(test)]
mod bucket_rounds_tests;
pub mod commit_push;
mod empty_commit;
pub mod engine_store;
pub mod error;
mod frozen;
mod index_layout;
#[cfg(test)]
mod kind_tests;
pub mod open_cost;
pub mod overlay;
pub mod pin_settings;
pub mod prefetch;
pub mod prune_judge;
mod prune_judge_geo;
#[cfg(test)]
mod settings_tests;
pub mod shard_files;
#[cfg(test)]
mod test_shard;

use std::sync::Arc;

use lucene_search::directory_reader::DirectoryReader;
use lucene_store::CachedBlobDirectory;
use lucene_store::page_cache::PageCache;
use oss_blob::{BlobStore, PooledStore};

pub use engine_store::EngineStore;
pub use error::ReaderError;
// The search code, at the paths it had when it lived in this crate.
pub use oss_search::*;
pub use prefetch::OpenPrefetch;
pub use shard_files::{
    Committed, FileRange, IndexMeta, MAX_REGISTER_BYTES, ReadAhead, RegisterAhead, ShardFiles,
    committed, read_commit_register, read_descriptor, read_shard_head, register_key,
};

/// One shard's latest published commit, open for search.
pub type OpenShard<S> = SearchShard<Bucket<S>>;

/// The kind of shard a reader opens: its files are read from the object
/// store, through the page cache, and its index's metadata is read from the
/// descriptor register.
pub struct Bucket<S>(std::marker::PhantomData<S>);

impl<S: BlobStore + 'static> ShardKind for Bucket<S> {
    type Directory = CachedBlobDirectory<EngineStore<S>>;
    type Meta = IndexMeta;

    fn stages_disk_hnsw(directory: &Self::Directory) -> bool {
        prefetch::stages_disk_hnsw(directory.cache())
    }
}

/// Opens shard `shard` of `index` under `base`: two GETs to find the
/// commit, then the engine's ranged reads through `cache`.
pub fn open_shard<S: BlobStore + 'static>(
    store: Arc<PooledStore<S>>,
    cache: Arc<PageCache>,
    base: &str,
    index: &str,
    shard: u32,
) -> Result<OpenShard<S>, ReaderError> {
    let (files, meta) = ShardFiles::open_with_meta(&store, base, index, shard)?;
    open_located(store, cache, base, index, shard, files, meta)
}

/// [`open_shard`] for a commit the shard's writer pushed: `pushed` is the
/// commit register's value, so one GET (the descriptor) finds the commit.
pub fn open_shard_pushed<S: BlobStore + 'static>(
    store: Arc<PooledStore<S>>,
    cache: Arc<PageCache>,
    base: &str,
    index: &str,
    shard: u32,
    pushed: &[u8],
) -> Result<OpenShard<S>, ReaderError> {
    let (files, meta) = ShardFiles::open_pushed_with_meta(&store, base, index, shard, pushed)?;
    open_located(store, cache, base, index, shard, files, meta)
}

/// [`open_shard`] for the commit `view` froze of shard `shard`: one GET (the
/// descriptor), and the commit register is never read.
pub fn open_frozen_shard<S: BlobStore + 'static>(
    store: Arc<PooledStore<S>>,
    cache: Arc<PageCache>,
    base: &str,
    index: &str,
    view: &oss_format::PointInTime,
    shard: u32,
) -> Result<OpenShard<S>, ReaderError> {
    let (files, meta) = ShardFiles::open_frozen(&store, base, index, view, shard)?;
    open_located(store, cache, base, index, shard, files, meta)
}

/// The numeric doc values field holding 1 on a replaced or deleted document.
const SOFT_DELETES_FIELD: &str = "__soft_deletes";

/// Opens the commit [`ShardFiles::open_with_meta`] found for shard `shard`
/// of `index` under `base`, with the engine's ranged reads through `cache`.
/// What it keeps in the heap is at most [`open_cost::open_bytes`] of the
/// same files.
pub fn open_located<S: BlobStore + 'static>(
    store: Arc<PooledStore<S>>,
    cache: Arc<PageCache>,
    base: &str,
    index: &str,
    shard: u32,
    files: ShardFiles,
    meta: IndexMeta,
) -> Result<OpenShard<S>, ReaderError> {
    open_located_with(
        store,
        cache,
        base,
        index,
        shard,
        files,
        meta,
        &OpenPrefetch::default(),
    )
}

/// [`open_located`] with `prefetch` deciding how the files the open reads
/// whole are fetched ([`prefetch`]).
#[allow(clippy::too_many_arguments)]
pub fn open_located_with<S: BlobStore + 'static>(
    store: Arc<PooledStore<S>>,
    cache: Arc<PageCache>,
    base: &str,
    index: &str,
    shard: u32,
    files: ShardFiles,
    meta: IndexMeta,
    prefetch: &OpenPrefetch,
) -> Result<OpenShard<S>, ReaderError> {
    // ALLOC: one namespace per open shard.
    let namespace = format!("{base}/{index}/{shard}/t={}", files.term);
    let fetch_store = Arc::clone(&store);
    let engine = EngineStore::new(store, files);
    let stage_disk_hnsw = prefetch::stages_disk_hnsw(&cache);
    let directory = CachedBlobDirectory::new(engine, cache, &namespace);
    let directory = Arc::new(if stage_disk_hnsw {
        directory.with_deferred_local_inputs()
    } else {
        directory
    });
    if prefetch.enabled {
        // A file the disk tier holds is read from it, not fetched again.
        let resident =
            |n: &str| prefetch.skip_resident && directory.is_resident(n).unwrap_or(false);
        let ranges = prefetch::plan_for_cache(
            directory.store().files(),
            directory.cache(),
            &resident,
            prefetch,
        );
        directory
            .store()
            .prime(prefetch::Primed::fetch(&fetch_store, &ranges));
    }
    // What the writer replaced or deleted stays in the segment as a soft
    // delete; searches and counts do not see it.
    let opened = DirectoryReader::open(directory.as_ref())
        .and_then(|r| r.soft_deletes_wrapper(SOFT_DELETES_FIELD));
    directory.store().release();
    let reader = opened?;
    kind::apply_query_cache(&reader, &meta);
    Ok(OpenShard {
        directory,
        reader,
        meta,
        shard,
    })
}
