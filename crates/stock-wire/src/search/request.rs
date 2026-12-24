//! `ShardSearchRequest`: what a coordinator sends a shard for the query and
//! can-match phases, and what a query result carries back.
//!
//! Ported from 3.10.0's `server/src/main/java/org/opensearch/search/internal/ShardSearchRequest.java`
//! (the stream constructor and `writeTo` with `innerWriteTo(out, false)`),
//! with `TransportRequest`'s parent task, `Scroll` and `SearchType`'s ids.

use oss_transport::stream::{Input, Output, TaskId};

use super::context::{ContextId, OriginalIndices, SortValuesAndFormats, write_strings};
use super::source::{AliasFilter, SearchSource};
use super::wire::{read_float, read_optional_bool, write_float, write_optional_bool};
use crate::Error;
use crate::common::TimeValue;
use crate::shard::ShardId;

/// `SearchType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchType {
    /// Id 0: `dfs_query_then_fetch`.
    DfsQueryThenFetch,
    /// Id 1 (and 3, which stock still reads as it): `query_then_fetch`.
    QueryThenFetch,
}

impl SearchType {
    /// `SearchType.fromId`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming an id stock does not read.
    pub fn from_id(id: u8) -> Result<Self, Error> {
        match id {
            0 => Ok(Self::DfsQueryThenFetch),
            1 | 3 => Ok(Self::QueryThenFetch),
            other => Err(Error::unsupported("a search type", other.to_string())),
        }
    }

    /// The id stock writes.
    pub const fn id(self) -> u8 {
        match self {
            Self::DfsQueryThenFetch => 0,
            Self::QueryThenFetch => 1,
        }
    }
}

fn optional_time_value(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<TimeValue>, Error> {
    if input.bool(what)? {
        TimeValue::read(input).map(Some)
    } else {
        Ok(None)
    }
}

fn write_optional_time_value(out: &mut Output<'_>, value: Option<&TimeValue>) -> Result<(), Error> {
    match value {
        Some(value) => {
            out.bool(true)?;
            value.write(out)
        }
        None => {
            out.bool(false)?;
            Ok(())
        }
    }
}

/// One shard's part of a search.
#[derive(Debug, Clone, PartialEq)]
pub struct ShardSearchRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The shard.
    pub shard: ShardId,
    /// The search type.
    pub search_type: SearchType,
    /// How many shards the search reaches; 1 makes the query phase answer
    /// with the hits fetched (`QueryFetchSearchResult`).
    pub number_of_shards: i32,
    /// The scroll keep-alive, for a scroll search.
    pub scroll: Option<TimeValue>,
    /// The search source, none for match-all with defaults.
    pub source: Option<SearchSource>,
    /// The aliases and their filter.
    pub alias_filter: AliasFilter,
    /// The index's boost.
    pub index_boost: f32,
    /// What `now` means for the whole search, in epoch milliseconds.
    pub now_millis: i64,
    /// `request_cache`, when the search set it.
    pub request_cache: Option<bool>,
    /// When the request reached the coordinator, for profiling.
    pub inbound_network_time: i64,
    /// When the coordinator sent it, for profiling.
    pub outbound_network_time: i64,
    /// The remote cluster's alias, for a cross-cluster search.
    pub cluster_alias: Option<String>,
    /// Whether a partial result is accepted.
    pub allow_partial_search_results: bool,
    /// The routing values that chose the shard.
    pub index_routings: Vec<String>,
    /// `preference`.
    pub preference: Option<String>,
    /// Whether a shard that matches nothing may answer with an empty
    /// result.
    pub can_return_null_response_if_match_no_docs: bool,
    /// The coordinator's worst kept sort values, for skipping.
    pub bottom_sort_values: Option<SortValuesAndFormats>,
    /// The reader context to search, for a point in time.
    pub reader_id: Option<ContextId>,
    /// How long to keep that reader.
    pub keep_alive: Option<TimeValue>,
    /// The indices the search named.
    pub original_indices: OriginalIndices,
}

impl ShardSearchRequest {
    /// `ShardSearchRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming what the request holds that this crate
    /// does not read (a source field or query a Rust node does not run, a
    /// search type, a format); a wire error for bytes that break the
    /// encoding.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let shard = ShardId::read(input)?;
        let search_type = SearchType::from_id(input.byte("a search type")?)?;
        let number_of_shards = input.vint("a number of shards")?;
        let scroll = optional_time_value(input, "a scroll")?;
        let source = if input.bool("a search source")? {
            Some(SearchSource::read(input)?)
        } else {
            None
        };
        let alias_filter = AliasFilter::read(input)?;
        let index_boost = read_float(input, "an index boost")?;
        let now_millis = input.vlong("now")?;
        let request_cache = read_optional_bool(input, "request_cache")?;
        let inbound_network_time = input.vlong("an inbound network time")?;
        let outbound_network_time = input.vlong("an outbound network time")?;
        let cluster_alias = input.optional_string("a cluster alias")?;
        let allow_partial_search_results = input.bool("allow_partial_search_results")?;
        let index_routings = input.string_array("index routings")?;
        let preference = input.optional_string("preference")?;
        let can_return_null_response_if_match_no_docs = input.bool("can return null")?;
        let bottom_sort_values = if input.bool("bottom sort values")? {
            Some(SortValuesAndFormats::read(input)?)
        } else {
            None
        };
        let reader_id = if input.bool("a reader id")? {
            Some(ContextId::read(input)?)
        } else {
            None
        };
        let keep_alive = optional_time_value(input, "a keep alive")?;
        let original_indices = OriginalIndices::read(input)?;
        Ok(Self {
            parent,
            shard,
            search_type,
            number_of_shards,
            scroll,
            source,
            alias_filter,
            index_boost,
            now_millis,
            request_cache,
            inbound_network_time,
            outbound_network_time,
            cluster_alias,
            allow_partial_search_results,
            index_routings,
            preference,
            can_return_null_response_if_match_no_docs,
            bottom_sort_values,
            reader_id,
            keep_alive,
            original_indices,
        })
    }

    /// `ShardSearchRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.byte(self.search_type.id())?;
        out.vint(self.number_of_shards)?;
        write_optional_time_value(out, self.scroll.as_ref())?;
        match &self.source {
            Some(source) => {
                out.bool(true)?;
                source.write(out)?;
            }
            None => out.bool(false)?,
        }
        self.alias_filter.write(out)?;
        write_float(out, self.index_boost)?;
        out.vlong(self.now_millis)?;
        write_optional_bool(out, self.request_cache)?;
        out.vlong(self.inbound_network_time)?;
        out.vlong(self.outbound_network_time)?;
        out.optional_string(self.cluster_alias.as_deref())?;
        out.bool(self.allow_partial_search_results)?;
        write_strings(out, &self.index_routings)?;
        out.optional_string(self.preference.as_deref())?;
        out.bool(self.can_return_null_response_if_match_no_docs)?;
        match &self.bottom_sort_values {
            Some(values) => {
                out.bool(true)?;
                values.write(out)?;
            }
            None => out.bool(false)?,
        }
        match &self.reader_id {
            Some(id) => {
                out.bool(true)?;
                id.write(out)?;
            }
            None => out.bool(false)?,
        }
        write_optional_time_value(out, self.keep_alive.as_ref())?;
        self.original_indices.write(out)
    }

    /// The first part of the request whose follow-up phase is not ported,
    /// by name: a scroll (`[phase/query/scroll]`), a point in time
    /// (`[create_context]`, `[free_context/pit]`) or a DFS search
    /// (`[phase/dfs]`, `[phase/query/id]`). A handler refuses a request that
    /// names one rather than open a context nothing can continue.
    pub const fn unported_phase(&self) -> Option<&'static str> {
        if self.scroll.is_some() {
            Some("scroll")
        } else if self.reader_id.is_some() {
            Some("point in time")
        } else if matches!(self.search_type, SearchType::DfsQueryThenFetch) {
            Some("dfs_query_then_fetch")
        } else {
            None
        }
    }

    /// `readOptionalWriteable(ShardSearchRequest::new)`.
    pub(crate) fn read_optional(input: &mut Input<'_>) -> Result<Option<Self>, Error> {
        if input.bool("a shard search request")? {
            Self::read(input).map(Some)
        } else {
            Ok(None)
        }
    }

    /// `writeOptionalWriteable(request)`.
    pub(crate) fn write_optional(value: Option<&Self>, out: &mut Output<'_>) -> Result<(), Error> {
        match value {
            Some(request) => {
                out.bool(true)?;
                request.write(out)
            }
            None => {
                out.bool(false)?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scroll_a_point_in_time_or_dfs_is_named_as_unported() {
        let mut request = ShardSearchRequest {
            parent: TaskId::EMPTY,
            shard: ShardId {
                index: crate::shard::Index {
                    name: "i".into(),
                    uuid: "u".into(),
                },
                id: 0,
            },
            search_type: SearchType::QueryThenFetch,
            number_of_shards: 1,
            scroll: None,
            source: None,
            alias_filter: AliasFilter::default(),
            index_boost: 1.0,
            now_millis: 0,
            request_cache: None,
            inbound_network_time: 0,
            outbound_network_time: 0,
            cluster_alias: None,
            allow_partial_search_results: true,
            index_routings: Vec::new(),
            preference: None,
            can_return_null_response_if_match_no_docs: false,
            bottom_sort_values: None,
            reader_id: None,
            keep_alive: None,
            original_indices: OriginalIndices {
                indices: Vec::new(),
                options: crate::search::IndicesOptions::LENIENT_EXPAND_OPEN,
            },
        };
        assert_eq!(request.unported_phase(), None);
        request.search_type = SearchType::DfsQueryThenFetch;
        assert_eq!(request.unported_phase(), Some("dfs_query_then_fetch"));
        request.reader_id = Some(ContextId {
            session: "s".into(),
            id: 1,
        });
        assert_eq!(request.unported_phase(), Some("point in time"));
        request.scroll = Some(TimeValue::millis(5));
        assert_eq!(request.unported_phase(), Some("scroll"));
        let mut buf = Vec::new();
        request.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
        assert_eq!(
            ShardSearchRequest::read(&mut Input::new(&buf)).unwrap(),
            request
        );
    }

    #[test]
    fn search_types_follow_stock_ids() {
        assert_eq!(
            SearchType::from_id(0).unwrap(),
            SearchType::DfsQueryThenFetch
        );
        assert_eq!(SearchType::from_id(1).unwrap(), SearchType::QueryThenFetch);
        assert_eq!(SearchType::from_id(3).unwrap().id(), 1);
        assert_eq!(
            SearchType::from_id(2).unwrap_err(),
            Error::unsupported("a search type", "2")
        );
    }
}
