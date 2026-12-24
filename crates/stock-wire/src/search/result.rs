//! What a shard answers the query and fetch phases with:
//! `QuerySearchResult`, `FetchSearchResult` and, for a search of one shard,
//! `QueryFetchSearchResult`.
//!
//! Ported from 3.10.0's `server/src/main/java/org/opensearch/search/query/QuerySearchResult.java`,
//! `.../search/fetch/FetchSearchResult.java` and
//! `.../search/fetch/QueryFetchSearchResult.java`: the stream constructors
//! and `writeTo`. A suggest or a profile result is refused by name.

use oss_transport::stream::{Input, Output};

use super::context::{ContextId, RescoreDocIds};
use super::hit::SearchHits;
use super::request::ShardSearchRequest;
use super::top_docs::TopDocs;
use super::wire::{preallocated, read_optional_bool, write_optional_bool};
use crate::{DocValueFormat, Error};

/// A query phase result that is not null.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    /// The reader context the fetch phase names.
    pub context: ContextId,
    /// `from`.
    pub from: i32,
    /// `size`.
    pub size: i32,
    /// The formats of the sort values, none for a search by score.
    pub sort_value_formats: Option<Vec<DocValueFormat>>,
    /// The shard's best hits.
    pub top_docs: TopDocs,
    /// The shard's `InternalAggregations`, as the length-prefixed bytes
    /// stock's `DelayableWriteable` writes; the aggregation codecs read
    /// them.
    pub aggregations: Option<Vec<u8>>,
    /// Whether the search timed out.
    pub timed_out: bool,
    /// Whether it stopped early, when that was tracked.
    pub terminated_early: Option<bool>,
    /// The node's search service time average, in nanoseconds.
    pub service_time_ewma: i64,
    /// The node's search queue size.
    pub node_queue_size: i32,
    /// The request, sent back to the coordinator.
    pub request: Option<ShardSearchRequest>,
    /// The doc ids each rescorer rescored.
    pub rescore_doc_ids: RescoreDocIds,
}

impl QueryResult {
    /// A result with stock's defaults: `from` and `size` 0, no sort
    /// formats, aggregations or rescore, not timed out, early termination
    /// not tracked, and the node's service time and queue size unknown
    /// (-1).
    pub fn new(context: ContextId, top_docs: TopDocs) -> Self {
        Self {
            context,
            from: 0,
            size: 0,
            sort_value_formats: None,
            top_docs,
            aggregations: None,
            timed_out: false,
            terminated_early: None,
            service_time_ewma: -1,
            node_queue_size: -1,
            request: None,
            rescore_doc_ids: RescoreDocIds::default(),
        }
    }

    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let context = ContextId::read(input)?;
        let from = input.vint("from")?;
        let size = input.vint("size")?;
        let formats_plus_one = input.count(0, "sort value formats")?;
        let sort_value_formats = if formats_plus_one == 0 {
            None
        } else {
            let count = formats_plus_one.saturating_sub(1);
            if count > input.remaining() {
                return Err(Error::malformed(
                    "sort value formats",
                    "more than the bytes left",
                ));
            }
            // ALLOC: up to `PREALLOC` items up front, then only as items decode.
            let mut formats = preallocated(count);
            for _ in 0..count {
                formats.push(DocValueFormat::read(input)?);
            }
            Some(formats)
        };
        let top_docs = TopDocs::read(input)?;
        let aggregations = if input.bool("aggregations")? {
            // ALLOC: the aggregations' bytes, already present in the input.
            Some(input.bytes_reference("aggregations")?.to_vec())
        } else {
            None
        };
        if input.bool("a suggest")? {
            return Err(Error::unsupported("a query result part", "suggest"));
        }
        let timed_out = input.bool("timed out")?;
        let terminated_early = read_optional_bool(input, "terminated early")?;
        if input.bool("profile results")? {
            return Err(Error::unsupported("a query result part", "profile"));
        }
        let service_time_ewma = input.zlong("a service time")?;
        let node_queue_size = input.int("a node queue size")?;
        let request = ShardSearchRequest::read_optional(input)?;
        let rescore_doc_ids = RescoreDocIds::read(input)?;
        Ok(Self {
            context,
            from,
            size,
            sort_value_formats,
            top_docs,
            aggregations,
            timed_out,
            terminated_early,
            service_time_ewma,
            node_queue_size,
            request,
            rescore_doc_ids,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.context.write(out)?;
        out.vint(self.from)?;
        out.vint(self.size)?;
        match &self.sort_value_formats {
            None => out.vint(0)?,
            Some(formats) => {
                out.count(formats.len().saturating_add(1))?;
                for format in formats {
                    format.write(out)?;
                }
            }
        }
        self.top_docs.write(out)?;
        match &self.aggregations {
            Some(bytes) => {
                out.bool(true)?;
                out.bytes_reference(bytes)?;
            }
            None => out.bool(false)?,
        }
        out.bool(false)?; // suggest
        out.bool(self.timed_out)?;
        write_optional_bool(out, self.terminated_early)?;
        out.bool(false)?; // profile results
        out.zlong(self.service_time_ewma)?;
        out.int(self.node_queue_size)?;
        ShardSearchRequest::write_optional(self.request.as_ref(), out)?;
        self.rescore_doc_ids.write(out)
    }
}

/// `QuerySearchResult`: a query phase result, or the null result a shard
/// that cannot match answers with.
#[derive(Debug, Clone, PartialEq)]
pub enum QuerySearchResult {
    /// `QuerySearchResult.nullInstance()`.
    Null,
    /// A result.
    Result(Box<QueryResult>),
}

impl QuerySearchResult {
    /// `QuerySearchResult(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a suggest, a profile result or another
    /// value this crate does not read.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        if input.bool("a null query result")? {
            return Ok(Self::Null);
        }
        QueryResult::read(input).map(|r| Self::Result(Box::new(r)))
    }

    /// `QuerySearchResult.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match self {
            Self::Null => {
                out.bool(true)?;
                Ok(())
            }
            Self::Result(result) => {
                out.bool(false)?;
                result.write(out)
            }
        }
    }
}

/// `FetchSearchResult`: the hits a fetch phase loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchSearchResult {
    /// The reader context fetched from.
    pub context: ContextId,
    /// The hits.
    pub hits: SearchHits,
}

impl FetchSearchResult {
    /// `FetchSearchResult(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a profile result or a value this crate
    /// does not read.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let context = ContextId::read(input)?;
        let hits = SearchHits::read(input)?;
        if input.bool("profile results")? {
            return Err(Error::unsupported("a fetch result part", "profile"));
        }
        Ok(Self { context, hits })
    }

    /// `FetchSearchResult.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.context.write(out)?;
        self.hits.write(out)?;
        out.bool(false)?; // profile results
        Ok(())
    }
}

/// `QueryFetchSearchResult`: the query phase's answer for a search of one
/// shard, with the hits already fetched.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryFetchSearchResult {
    /// The query result.
    pub query: QuerySearchResult,
    /// The fetch result.
    pub fetch: FetchSearchResult,
}

impl QueryFetchSearchResult {
    /// `QueryFetchSearchResult(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`QuerySearchResult::read`] and [`FetchSearchResult::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let query = QuerySearchResult::read(input)?;
        let fetch = FetchSearchResult::read(input)?;
        Ok(Self { query, fetch })
    }

    /// `QueryFetchSearchResult.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.query.write(out)?;
        self.fetch.write(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::top_docs::{TopHits, TotalHits};

    #[test]
    fn a_new_result_has_stock_defaults_and_round_trips() {
        let top_docs = TopDocs {
            total: TotalHits {
                value: 0,
                lower_bound: false,
            },
            max_score: f32::NAN,
            hits: TopHits::Scores(Vec::new()),
        };
        let context = ContextId {
            session: "s".into(),
            id: 1,
        };
        let result = QueryResult::new(context, top_docs);
        assert_eq!((result.service_time_ewma, result.node_queue_size), (-1, -1));
        let mut buf = Vec::new();
        QuerySearchResult::Result(Box::new(result.clone()))
            .write(&mut Output::new(&mut buf, 1 << 10))
            .unwrap();
        let QuerySearchResult::Result(read) =
            QuerySearchResult::read(&mut Input::new(&buf)).unwrap()
        else {
            panic!("null");
        };
        assert_eq!(read.context, result.context);
        assert_eq!(read.request, None);
        assert_eq!(read.sort_value_formats, None);
    }
}
