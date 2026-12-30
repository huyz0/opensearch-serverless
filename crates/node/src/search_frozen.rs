//! A search of a point in time: the commit a view froze, opened like an
//! index and kept in the open-indexes pool under the view's id.

use std::io::Write;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_format::{PointInTime, looks_like_an_id, split_view_tag};
use oss_meta::{PitClock, PointInTimeStore};
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{Failure, SearchError, ShardFailure};
use oss_reader::response::write_response_with;
use oss_reader::search::{hits_bytes, search_with};
use oss_reader::{ReaderError, ShardFiles};
use oss_rest::{JSON, Length, Request, Response, RestError};

use super::{Answer, SearchService};
use crate::open_indexes::{Found, Lead};
use crate::time_value::{MAX_KEEP_ALIVE_MILLIS, time_millis};

fn search_error(e: SearchError) -> Answer {
    // ALLOC: error path; one box.
    Answer::Search(Box::new(e))
}

/// Where a search finds its view.
pub(super) struct PitAccess {
    store: PointInTimeStore,
    clock: PitClock,
    buffer_bytes: usize,
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Installs where a search of a point in time reads its view: `store`,
    /// telling the time by `clock`, with one buffer of `buffer_bytes` a
    /// search charged to the request-body pool. False when one is installed
    /// already.
    pub fn set_point_in_time(
        &self,
        store: PointInTimeStore,
        clock: PitClock,
        buffer_bytes: usize,
    ) -> bool {
        self.pits
            .set(PitAccess {
                store,
                clock,
                buffer_bytes,
            })
            .is_ok()
    }

    /// Closes the shards of view `id` this node holds open, so a released
    /// view frees its `open_indexes` charge now rather than when it is the
    /// least recently searched. A search still running on one finishes on it.
    /// Returns how many shards were closed.
    pub fn close_view(&self, id: &str) -> usize {
        // ALLOC: one prefix a release of a view.
        let prefix = format!("pit:{id}#");
        let closed = self.lock().release_prefix(&prefix);
        let count = closed.len();
        // Dropped with the set's lock released.
        drop(closed);
        count
    }

    /// Handles a `_search` that names no index: it names a view.
    pub(super) fn handle_pit(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        source: &SearchSource,
        started: Instant,
    ) -> Result<(), Answer> {
        let Some(pit) = source.pit.as_ref() else {
            return Err(Answer::Rest(RestError::illegal_argument(
                "a search without an index must name a point in time",
            )));
        };
        // The view holds its shards, so there is nothing to route or prefer.
        for name in ["routing", "preference"] {
            if req.param(name).is_some() {
                return Err(Answer::Rest(RestError::illegal_argument(format!(
                    "[{name}] cannot be used with point in time"
                ))));
            }
        }
        let keep_alive = match pit.keep_alive.as_deref() {
            Some(v) => {
                let millis = time_millis("keep_alive", v).map_err(Answer::Rest)?;
                if millis > MAX_KEEP_ALIVE_MILLIS {
                    return Err(Answer::Rest(RestError::illegal_argument(
                        "keep_alive may be at most 1h",
                    )));
                }
                Some(millis)
            }
            None => None,
        };
        // The store knows the id without the tag naming its cluster; the
        // search was placed by the tag before its body was read.
        let (own, tag) = split_view_tag(&pit.id);
        if req.continued(tag).map_err(Answer::Rest)? != oss_rest::Continued::Here {
            return Err(Answer::Rest(placed_since()));
        }
        if !looks_like_an_id(own) {
            return Err(missing(&pit.id));
        }
        // A search that may be refused for its shards reads the view before
        // moving its deadline, so a refusal changes nothing.
        let first_keep = if source.dfs { None } else { keep_alive };
        let mut view = self.read_view(req, own, first_keep, false)?;
        if source.dfs_over(view.shards.len()) {
            return Err(Answer::Rest(RestError::illegal_argument(
                oss_reader::dsl::url_params::DFS_OVER_SHARDS,
            )));
        }
        if source.dfs && keep_alive.is_some() {
            view = self.read_view(req, own, keep_alive, false)?;
        }
        let [frozen] = view.shards.as_slice() else {
            #[cfg(feature = "coordinator")]
            return match self.handle_view(resp, &view, (own, &pit.id), source, started) {
                Ok(()) => Ok(()),
                Err(e) => Err(Answer::Rest(e)),
            };
            #[cfg(not(feature = "coordinator"))]
            return Err(Answer::Rest(RestError::illegal_argument(format!(
                "searching a point in time of [{}] shards needs the coordinator role",
                view.shards.len()
            ))));
        };
        let held = self.open_frozen(&view, frozen.shard, own)?;
        req.body()
            .reserve(hits_bytes(source, &held.shard))
            .map_err(Answer::Rest)?;
        let analyzer = lucene_analysis::Analyzer::standard(None);
        let mut hits = match search_with(
            &held.shard,
            &view.index,
            source,
            &analyzer,
            held.pinned.as_deref(),
        ) {
            Ok(hits) => hits,
            Err(e) => {
                let failure = ShardFailure {
                    // ALLOC: error path; the index name.
                    index: view.index.clone(),
                    shard: frozen.shard,
                    // ALLOC: error path; the node id.
                    node: self.node_id.clone(),
                };
                return Err(search_error(SearchError::on_shard(
                    e.status, e.failure, failure,
                )));
            }
        };
        if let Some(cap) = source.response_size_cap {
            hits.truncate(cap);
        }
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let io = |e: std::io::Error| Answer::Rest(RestError::from(e));
        let mut body = resp
            .start(200, Some(JSON), Length::Chunked, &[])
            .map_err(Answer::Rest)?;
        let pool = req.body();
        let mut reserve = |n| {
            pool.reserve(n)
                // ALLOC: error path; one box.
                .map_err(|_| std::io::Error::other("the request-body pool is full"))
        };
        let mut write = |out: &mut dyn std::io::Write| {
            write_response_with(
                out,
                &held.shard,
                &view.index,
                &self.node_id,
                &hits,
                took,
                Some(("pit_id", &pit.id)),
                &mut reserve,
            )
        };
        if source.profile {
            let mut closing = super::profile::Closing::new(&mut body);
            write(&mut closing).map_err(io)?;
            closing.finish().map_err(io)?;
        } else {
            write(&mut body).map_err(io)?;
        }
        body.flush().map_err(io)?;
        body.finish().map_err(Answer::Rest)
    }

    /// The live, unexpired view `id`, its deadline moved to now plus
    /// `keep_alive` when given; `lazily`, only when less than half of
    /// `keep_alive` is left, so a scroll read faster than its keep-alive
    /// writes nothing. The buffer is charged before it is made.
    pub(super) fn read_view(
        &self,
        req: &mut Request<'_>,
        id: &str,
        keep_alive: Option<u64>,
        lazily: bool,
    ) -> Result<PointInTime, Answer> {
        let Some(access) = self.pits.get() else {
            return Err(Answer::Rest(RestError::illegal_argument(
                "points in time are not supported by this node",
            )));
        };
        req.body()
            .reserve(access.buffer_bytes)
            .map_err(Answer::Rest)?;
        // ALLOC: one buffer a search of a view, buffer_bytes, reserved above.
        let mut buf = vec![0u8; access.buffer_bytes];
        let now = (access.clock)();
        let failed = |e: oss_meta::MetaError| {
            // ALLOC: error path; the failure's words.
            Answer::Rest(RestError::exception(
                500,
                oss_rest::Exception::new("point_in_time_failure", e.to_string()),
            ))
        };
        let view = access
            .store
            .read(id, &mut buf)
            .map_err(failed)?
            .filter(|view| !view.expired_at(now))
            .ok_or_else(|| missing(id))?;
        if let Some(millis) = keep_alive
            && !(lazily && view.expires_at_millis.saturating_sub(now) >= millis / 2)
            && !access
                .store
                .extend(id, now.saturating_add(millis), None, &mut buf)
                .map_err(failed)?
        {
            return Err(missing(id));
        }
        Ok(view)
    }

    /// The open shard `shard` of `view`, opened now if it is not yet.
    pub(super) fn open_frozen(
        &self,
        view: &PointInTime,
        shard: u32,
        id: &str,
    ) -> Result<std::sync::Arc<super::Held<S>>, Answer> {
        // An index name holds no ':', so this key is no index's.
        // ALLOC: one key a search of a view.
        let key = format!("pit:{id}#{shard}");
        loop {
            // The lock is released before waiting.
            let found = self.lock().find(&key);
            match found {
                Found::Open(held) => return Ok(held),
                Found::Wait(opening) => opening.wait(),
                Found::Lead => break,
            }
        }
        let lead = Lead::new(&self.open, &key);
        let (files, meta) =
            ShardFiles::open_frozen(&self.store, &self.base, &view.index, view, shard).map_err(
                |e| match e {
                    ReaderError::NotHeld | ReaderError::NotFrozen(_) => missing(id),
                    e => super::open_shard::open_failure(&view.index, e),
                },
            )?;
        let held = self.open_held(&view.index, shard, files, meta, false, false)?;
        Ok(lead.opened(held))
    }
}

/// What a search answers when the view it names was placed elsewhere since
/// the search was placed: nothing was read, so it is retried.
pub(super) fn placed_since() -> RestError {
    RestError::exception(
        503,
        oss_rest::Exception::new(
            "serverless_slot_unavailable_exception",
            "the slot map changed while the search was read; retry",
        ),
    )
}

/// `SearchContextMissingException`: the view does not exist, was released
/// or expired.
pub(super) fn missing(id: &str) -> Answer {
    // ALLOC: error path; one box and one message.
    Answer::Search(Box::new(SearchError::request(
        404,
        Failure::opensearch(
            "search_context_missing_exception",
            format!("No search context found for id [{id}]"),
        ),
    )))
}
