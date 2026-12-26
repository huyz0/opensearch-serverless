//! One shard's query for a coordinator in the same process, and the hits it
//! keeps from it.
//!
//! The query runs on the shard (with its overlay when one is ready) and the
//! result stays with the open shard, so the hits a merge keeps are written
//! from it afterwards as the shard's own response writes them.

use std::io;
use std::sync::Arc;

use lucene_analysis::Analyzer;
use oss_blob::BlobStore;
use oss_format::PointInTime;
use oss_mem::Pool;
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{Failure, SearchError, ShardFailure};
use oss_reader::response::render_selected_result_hits;
use oss_reader::search::{
    Hits, hits_bytes_at_effort, knn_effort_bytes_at_effort, search_at_effort,
};
use oss_reader::{IndexMeta, OpenShard};

use super::open_shard::into_error;
use super::{Held, SearchService};

/// A shard's answer to a query, and the shard it came from.
pub struct ShardQuery<S: BlobStore + 'static> {
    held: Arc<Held<S>>,
    view: Option<Arc<OpenShard<S>>>,
    index: String,
    /// What the shard found.
    pub hits: Hits,
}

enum ReadView<'a> {
    Live(Option<&'a IndexMeta>),
    Frozen,
}

impl<S: BlobStore + 'static> ShardQuery<S> {
    /// Every hit of [`Self::hits`] as the fields a forwarded search carries
    /// (see [`oss_reader::response::Row`]); `reserve` grants the buffers a
    /// hit's fields are read into.
    ///
    /// # Errors
    ///
    /// An error when a hit cannot be fetched or its buffers are refused.
    pub fn rows(
        &self,
        reserve: &mut dyn FnMut(usize) -> io::Result<()>,
    ) -> io::Result<Vec<oss_reader::response::Row>> {
        let shard = self.view.as_deref().unwrap_or(&self.held.shard);
        oss_reader::response::fetch_rows(shard, &self.hits, reserve)
    }

    /// How each key of `keys`, the sort this query ran, merges across
    /// shards, as a stock shard answers its coordinator; `None` for no sort.
    ///
    /// # Errors
    ///
    /// A key whose merge is not modelled, by name.
    pub fn sort_shapes(
        &self,
        keys: &[oss_reader::dsl::SortKey],
    ) -> Result<Option<Vec<oss_reader::search_sort_shape::KeyShape>>, Box<SearchError>> {
        let shard = self.view.as_deref().unwrap_or(&self.held.shard);
        oss_reader::search_sort_shape::shapes(keys, shard, &self.index)
            .map_err(|e| Box::new(SearchError::request(e.status, e.failure)))
    }

    /// Each hit at `positions` of [`Self::hits`] written as the shard's own
    /// response writes it, in the order given; `reserve` grants the buffers
    /// a hit's fields are read into.
    ///
    /// # Errors
    ///
    /// An error when no position is given, when one lies beyond the hits, or
    /// when a hit cannot be fetched or written.
    pub fn render(
        &self,
        node_id: &str,
        positions: &[usize],
        reserve: &mut dyn FnMut(usize) -> io::Result<()>,
    ) -> io::Result<Vec<Vec<u8>>> {
        let shard = self.view.as_deref().unwrap_or(&self.held.shard);
        oss_reader::hits_total::scoped(self.hits.total_as_int, || {
            render_selected_result_hits(shard, &self.index, node_id, &self.hits, positions, reserve)
        })
    }

    /// As [`Self::render`], for the hits of a `top_hits` `result` this
    /// shard produced.
    ///
    /// # Errors
    ///
    /// As [`Self::render`].
    pub fn render_top_hits(
        &self,
        node_id: &str,
        result: &oss_reader::aggs::metric::top_hits::TopHitsResult,
        positions: &[usize],
        reserve: &mut dyn FnMut(usize) -> io::Result<()>,
    ) -> io::Result<Vec<Vec<u8>>> {
        let shard = self.view.as_deref().unwrap_or(&self.held.shard);
        oss_reader::hits_total::scoped(self.hits.total_as_int, || {
            oss_reader::response::render_selected_hits(
                shard,
                &self.index,
                node_id,
                result,
                positions,
                reserve,
            )
        })
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Runs `source` on shard `shard` of `index`, opening it first if it is
    /// not open.
    ///
    /// # Errors
    ///
    /// The search error an open or the query answers, naming the shard.
    pub fn query_shard(
        &self,
        index: &str,
        shard: u32,
        source: &SearchSource,
    ) -> Result<ShardQuery<S>, Box<SearchError>> {
        let held = self
            .open_shard_ahead(index, shard, false, oss_reader::ReadAhead::default())
            .map_err(into_error)?;
        let run = |held| self.query_held(held, index, shard, source, None, ReadView::Live(None));
        match run(Arc::clone(&held)) {
            Err(error) => self.retry_older(&held, (index, shard), error, run),
            done => done,
        }
    }

    /// As [`Self::query_shard`], first asking `reserve` for the bytes this
    /// shard's hits take; a refusal fails the shard before it searches.
    ///
    /// # Errors
    ///
    /// The search error an open, the reservation or the query answers,
    /// naming the shard.
    pub fn query_shard_reserving(
        &self,
        index: &str,
        shard: u32,
        source: &SearchSource,
        reserve: &dyn Fn(usize) -> std::io::Result<()>,
    ) -> Result<ShardQuery<S>, Box<SearchError>> {
        self.query_shard_ahead(
            index,
            shard,
            source,
            reserve,
            oss_reader::ReadAhead::default(),
        )
    }

    /// [`Self::query_shard_reserving`], a cold open reading only what
    /// `ahead` lacks.
    ///
    /// # Errors
    ///
    /// As [`Self::query_shard_reserving`].
    pub fn query_shard_ahead(
        &self,
        index: &str,
        shard: u32,
        source: &SearchSource,
        reserve: &dyn Fn(usize) -> std::io::Result<()>,
        ahead: oss_reader::ReadAhead<'_>,
    ) -> Result<ShardQuery<S>, Box<SearchError>> {
        self.query_shard_planned(index, shard, source, reserve, ahead, None)
    }

    pub(crate) fn query_shard_planned(
        &self,
        index: &str,
        shard: u32,
        source: &SearchSource,
        reserve: &dyn Fn(usize) -> std::io::Result<()>,
        ahead: oss_reader::ReadAhead<'_>,
        meta: Option<&IndexMeta>,
    ) -> Result<ShardQuery<S>, Box<SearchError>> {
        let held = self
            .open_shard_ahead(index, shard, false, ahead)
            .map_err(into_error)?;
        let run = |held| {
            self.query_held(
                held,
                index,
                shard,
                source,
                Some(reserve),
                ReadView::Live(meta),
            )
        };
        match run(Arc::clone(&held)) {
            Err(error) => self.retry_older(&held, (index, shard), error, run),
            done => done,
        }
    }

    /// As [`Self::query_shard_reserving`], over shard `shard` of the view
    /// `id` froze, opened now if it is not yet. A frozen shard has no
    /// overlay: it is the commit the view named, and no later write.
    ///
    /// # Errors
    ///
    /// The search error an open, the reservation or the query answers,
    /// naming the shard.
    pub fn query_frozen_reserving(
        &self,
        view: &PointInTime,
        id: &str,
        shard: u32,
        source: &SearchSource,
        reserve: &dyn Fn(usize) -> std::io::Result<()>,
    ) -> Result<ShardQuery<S>, Box<SearchError>> {
        let held = self.open_frozen(view, shard, id).map_err(into_error)?;
        self.query_held(
            held,
            &view.index,
            shard,
            source,
            Some(reserve),
            ReadView::Frozen,
        )
    }

    fn query_held(
        &self,
        held: Arc<Held<S>>,
        index: &str,
        shard: u32,
        source: &SearchSource,
        reserve: Option<&dyn Fn(usize) -> std::io::Result<()>>,
        view: ReadView<'_>,
    ) -> Result<ShardQuery<S>, Box<SearchError>> {
        let live = matches!(view, ReadView::Live(_));
        let (held, overlay, planned) = match view {
            ReadView::Live(meta) => {
                let (held, overlay) = self.fresh_held(held, false).map_err(into_error)?;
                (held, overlay, meta)
            }
            ReadView::Frozen => (held, None, None),
        };
        let open = overlay.as_deref().unwrap_or(&held.shard);
        let memory_failure = |e: io::Error| {
            // ALLOC: error path; one box and the names.
            Box::new(SearchError::on_shard(
                429,
                Failure::plain("circuit_breaking_exception", e.to_string()),
                ShardFailure {
                    index: index.to_owned(),
                    shard,
                    node: self.node_id.clone(),
                },
            ))
        };
        let index_effort = self
            .index_effort(index, open, source, planned, live)
            .map_err(|e| memory_failure(io::Error::other(e)))?;
        let reserved = match reserve {
            Some(reserve) => {
                reserve(hits_bytes_at_effort(source, open, index_effort)).map(|()| None)
            }
            None => {
                let bytes = knn_effort_bytes_at_effort(source, open, index_effort)
                    .saturating_add(oss_reader::knn::native_ann_bytes(source, open));
                (bytes != 0)
                    .then(|| self.budget.try_reserve(Pool::RequestBodies, bytes))
                    .transpose()
                    .map_err(io::Error::other)
            }
        };
        let _scratch = reserved.map_err(memory_failure)?;
        let analyzer = Analyzer::standard(None);
        #[cfg(feature = "coordinator")]
        self.apply_segment_slices();
        // The request's cancel and time limits reach the shard's collecting loops.
        let limits = super::stop::current().and_then(|c| c.enter_shard(|| self.check_docs()));
        let searched = {
            search_at_effort(
                open,
                index,
                source,
                &analyzer,
                held.pinned.as_deref(),
                index_effort,
            )
        };
        drop(limits);
        // A search cancelled inside this shard fails here, whatever the shard answered.
        if super::stop::current().is_some_and(|c| c.is_cancelled()) {
            return Err(super::cancelled());
        }
        let hits = searched.map_err(|e| {
            // ALLOC: error path; the index name and the node id.
            Box::new(SearchError::on_shard(
                e.status,
                e.failure,
                ShardFailure {
                    index: index.to_owned(),
                    shard,
                    node: self.node_id.clone(),
                },
            ))
        })?;
        Ok(ShardQuery {
            held,
            view: overlay,
            // ALLOC: one name a query.
            index: index.to_owned(),
            hits,
        })
    }
}
