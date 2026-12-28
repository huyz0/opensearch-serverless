//! The shard a search runs over, whatever stores its files.
//!
//! The search code reads an open shard's Lucene reader, the index metadata
//! it opened with and its number; it never reads the store behind the
//! files. A [`ShardKind`] names what a kind of shard keeps: the directory
//! its files are read through and the metadata of its index. The search
//! code is generic over the kind, so each kind's searches compile to the
//! same code as a search written for that kind alone.

use std::sync::Arc;

use lucene_search::directory_reader::DirectoryReader;
use oss_types::settings::Source;

use crate::custom_analysis::Defined;
use crate::shared_mapping::SharedMapping;

/// What a search reads of the index a shard belongs to.
pub trait IndexInfo: Clone + Send + Sync + 'static {
    /// The index's uuid, which shard failures name.
    fn uuid(&self) -> &str;

    /// The index's fields; empty when the index has no mapping.
    fn mapping(&self) -> &Arc<SharedMapping>;

    /// The analyzers the index defines in `index.analysis`.
    fn analysis(&self) -> &Defined;

    /// The index's settings, flat by dotted key. A list reads as unset.
    fn settings(&self) -> &dyn Source;
}

/// A kind of shard: where its files are read from and what its index's
/// metadata is.
pub trait ShardKind: 'static {
    /// The directory the shard's files are read through.
    type Directory: ?Sized + Send + Sync + 'static;

    /// The metadata of the shard's index.
    type Meta: IndexInfo;

    /// Whether `directory` stages disk HNSW graphs on local disk, which a
    /// disk HNSW search needs.
    fn stages_disk_hnsw(directory: &Self::Directory) -> bool;
}

/// An open shard of kind `K`: its directory, its reader over one commit,
/// and the metadata of its index.
pub struct SearchShard<K: ShardKind> {
    /// The directory its files are read through; it outlives the reader.
    pub directory: Arc<K::Directory>,
    /// The reader over the commit's segments.
    pub reader: DirectoryReader,
    /// The index's metadata.
    pub meta: K::Meta,
    /// The shard's number.
    pub shard: u32,
}

// Named `OpenShard` whatever the kind, as the bucket shard always printed.
impl<K: ShardKind> std::fmt::Debug for SearchShard<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenShard")
            .field("max_doc", &self.reader.max_doc())
            .field("num_docs", &self.reader.num_docs())
            .finish()
    }
}

/// Disables the segment cores' query caching when the index sets
/// `index.queries.cache.enabled` to `false`.
pub fn apply_query_cache(reader: &DirectoryReader, meta: &impl IndexInfo) {
    if meta.settings().value("index.queries.cache.enabled") == Some("false") {
        reader.disable_query_caching();
    }
}
