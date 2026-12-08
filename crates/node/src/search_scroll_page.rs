//! Read and render the next page of a frozen scroll.

use std::io::Write;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_format::PointInTime;
use oss_reader::dsl::SearchSource;
use oss_reader::dsl::search_after::AfterValue;
use oss_reader::response::write_response_with;
use oss_reader::search::{SortValue, hits_bytes_at_effort, search_at_effort};
use oss_rest::{JSON, Length, Request, Response, RestError};

use super::{Answer, ScrollState, SearchService, frozen};

impl<S: BlobStore + 'static> SearchService<S> {
    /// The page after `state`: the next hits of the shard it is on, or of
    /// the first shard after it with any; none once every shard is read.
    pub(super) fn page(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        pit: &PointInTime,
        source: &SearchSource,
        mut state: ScrollState,
        started: Instant,
    ) -> Result<(), Answer> {
        let shards = pit.shards.len();
        let Some(last) = shards.checked_sub(1) else {
            return Err(frozen::missing(&state.view));
        };
        let analyzer = lucene_analysis::Analyzer::standard(None);
        let mut reserved = 0usize;
        loop {
            let ordinal = usize::try_from(state.ordinal).unwrap_or(usize::MAX);
            let done = ordinal > last;
            let Some(frozen) = pit.shards.get(ordinal.min(last)) else {
                return Err(frozen::missing(&state.view));
            };
            let held = self.open_frozen(pit, frozen.shard, &state.view)?;
            let mut page = source.clone();
            if done {
                page.size = 0;
            } else if let Some(after) = state.after {
                page.search_after = vec![AfterValue::Long(after)];
            }
            // What the largest shard searched needs is held, not the first's.
            let effort = state.effort_for_page();
            let need = hits_bytes_at_effort(&page, &held.shard, effort);
            if need > reserved {
                req.body()
                    .reserve(need.saturating_sub(reserved))
                    .map_err(Answer::Rest)?;
                reserved = need;
            }
            let mut hits = search_at_effort(
                &held.shard,
                &pit.index,
                &page,
                &analyzer,
                held.pinned.as_deref(),
                effort,
            )
            .map_err(|e| self.shard_failed(pit, frozen.shard, e))?;
            let newest = hits.hits.last().and_then(|hit| match hit.sort.first() {
                Some(SortValue::Long(seq_no)) => Some(*seq_no),
                _ => None,
            });
            if newest.is_none() && !hits.hits.is_empty() {
                return Err(Answer::Rest(RestError::exception(
                    500,
                    oss_rest::Exception::new(
                        "exception",
                        "a document without a [_seq_no] cannot be scrolled",
                    ),
                )));
            }
            if newest.is_none() && !done {
                state.ordinal = state.ordinal.saturating_add(1);
                state.after = None;
                continue;
            }
            if hits.hits.len() < page.size {
                // A short page read the shard to its end: the next starts on
                // the shard after, without an empty read of this one.
                state.ordinal = state.ordinal.saturating_add(1);
                state.after = None;
            } else {
                state.after = newest;
            }
            hits.tracked = true;
            hits.exact = true;
            hits.total = state.total;
            hits.total_as_int = state.as_int;
            let id = state.encode();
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
            write_response_with(
                &mut body,
                &held.shard,
                &pit.index,
                &self.node_id,
                &hits,
                took,
                Some(("_scroll_id", &id)),
                &mut reserve,
            )
            .map_err(io)?;
            body.flush().map_err(io)?;
            return body.finish().map_err(Answer::Rest);
        }
    }
}
