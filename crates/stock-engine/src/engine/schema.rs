//! What a stock index's settings make its shards write: the mapping, the
//! segment format (`index.codec`, `index.knn`) and the analyzers
//! `index.analysis` defines. Java fixes all but the mapping when the index
//! is created or while it is closed, so a copy reads them as it opens.

use std::sync::Arc;

use lucene_index::index_writer::IndexWriter;
use lucene_store::Directory;
use oss_doc::lucene::custom::Registry;
use oss_doc::mapping::Mapping;
use oss_shard_engine::knn::{WriterFormat, open_writer_with_format};
use oss_shard_engine::{MergeGate, MergeSource, Shard};

use super::EngineError;
use super::open::Clock;

/// The settings a shard writes by, beside its mapping.
#[derive(Clone, Default)]
pub struct Schema {
    /// The fields and how each is indexed.
    pub mapping: Arc<Mapping>,
    /// The stored-field codec, and whether vector fields build a graph.
    pub format: WriterFormat,
    /// The analyzers and normalizers the index defines, which its fields
    /// may name.
    pub analysis: Option<Arc<Registry>>,
    /// How the shard merges its small segments, and the gate it asks
    /// first ([`Shard::with_merging_from`]). `None` never merges.
    pub merging: Option<(MergeSource, Arc<dyn MergeGate>)>,
    /// Whether the caller takes each merge a refresh makes due
    /// ([`super::LocalShard::take_merge`]) and runs it without the shard;
    /// otherwise the refresh merges in place.
    pub takes_merges: bool,
}

impl std::fmt::Debug for Schema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schema")
            .field("format", &self.format)
            .field(
                "analysis",
                &self
                    .analysis
                    .iter()
                    .flat_map(|r| r.names())
                    .collect::<Vec<_>>(),
            )
            .field("merging", &self.merging.is_some())
            .field("takes_merges", &self.takes_merges)
            .finish_non_exhaustive()
    }
}

impl Schema {
    /// `mapping` with the default codec, vector graphs and the built-in
    /// analyzers only: an index that sets none of `index.codec`,
    /// `index.knn: false` or `index.analysis`. A stock index's copy reads
    /// its own from the index's settings.
    #[must_use]
    pub fn new(mapping: Arc<Mapping>) -> Self {
        Self {
            mapping,
            ..Self::default()
        }
    }

    /// This schema with `mapping` in place of its own.
    #[must_use]
    pub fn with_mapping(&self, mapping: Arc<Mapping>) -> Self {
        Self {
            mapping,
            ..self.clone()
        }
    }

    /// An index writer over `dir` in this schema's format.
    pub(crate) fn writer<'d>(
        &self,
        dir: &'d dyn Directory,
    ) -> Result<IndexWriter<'d>, EngineError> {
        open_writer_with_format(dir, &self.mapping, self.format)
            .map(|(writer, _)| writer)
            .map_err(EngineError::Engine)
    }

    /// The shard engine over `writer`, indexing as this schema says.
    pub(crate) fn shard<'d>(
        &self,
        dir: &'d dyn Directory,
        writer: IndexWriter<'d>,
        primary_term: i64,
        clock: Clock<'d>,
    ) -> Result<Shard<'d>, EngineError> {
        let mut shard = Shard::new(dir, writer, Arc::clone(&self.mapping), primary_term, clock)
            .map_err(EngineError::Engine)?;
        if !self.format.index_knn {
            shard = shard.with_exact_knn();
        }
        if let Some(analysis) = &self.analysis {
            shard = shard.with_analysis(Arc::clone(analysis));
        }
        if let Some((source, gate)) = &self.merging {
            shard = shard.with_merging_from(Arc::clone(source), Arc::clone(gate));
            if self.takes_merges {
                shard = shard.taking_merges();
            }
        }
        Ok(shard)
    }
}
