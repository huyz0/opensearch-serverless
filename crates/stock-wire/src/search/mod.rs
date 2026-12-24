//! The search shard phases: `ShardSearchRequest`, `QuerySearchResult`,
//! `FetchSearchResult`, can-match and free-context.
//!
//! This module also owns what both search and aggregation results carry:
//! `SearchHits`, `TopDocs` and sort values (`Lucene.readTopDocs`,
//! `readSortValue`). The aggregation codecs import them from here, and the
//! stream primitives `oss_transport` lacks (floats, doubles, optional
//! booleans, `Text`) from `wire`.

pub mod context;
pub mod hit;
pub mod hit_parts;
pub mod phase;
pub mod request;
pub mod result;
pub mod sort;
pub mod source;
pub mod top_docs;
pub(crate) mod wire;

pub use context::{
    ContextId, IndicesOptions, OriginalIndices, RescoreDocIds, SortValuesAndFormats,
};
pub use hit::{HitSortValues, SearchHit, SearchHits};
pub use hit_parts::{
    Explanation, ExplanationValue, HighlightField, MAX_DEPTH, NestedIdentity, ShardTarget,
};
pub use phase::{
    CanMatchResponse, FreeContextRequest, FreeContextResponse, LastEmittedDoc, ShardFetchRequest,
    ShardFetchSearchRequest,
};
pub use request::{SearchType, ShardSearchRequest};
pub use result::{FetchSearchResult, QueryFetchSearchResult, QueryResult, QuerySearchResult};
pub use sort::{MissingValue, SortField, SortValue};
pub use source::{AliasFilter, FilterQuery, SearchSource};
pub use top_docs::{FieldDoc, ScoreDoc, TopDocs, TopHits, TotalHits};

/// The action names of the search shard phases, as
/// `SearchTransportService` registers them at 3.10.0.
pub mod actions {
    /// The query phase: a `ShardSearchRequest`, answered with a
    /// `QuerySearchResult`, or a `QueryFetchSearchResult` when the search
    /// reaches one shard.
    pub const QUERY: &str = "indices:data/read/search[phase/query]";
    /// The fetch phase: a `ShardFetchSearchRequest`, answered with a
    /// `FetchSearchResult`.
    pub const FETCH_ID: &str = "indices:data/read/search[phase/fetch/id]";
    /// A scroll's fetch phase: a `ShardFetchRequest`, answered with a
    /// `FetchSearchResult`.
    pub const FETCH_ID_SCROLL: &str = "indices:data/read/search[phase/fetch/id/scroll]";
    /// Can-match: a `ShardSearchRequest`, answered with a `CanMatchResponse`.
    pub const CAN_MATCH: &str = "indices:data/read/search[can_match]";
    /// Free a search's reader context: a `SearchFreeContextRequest`,
    /// answered with a `SearchFreeContextResponse`.
    pub const FREE_CONTEXT: &str = "indices:data/read/search[free_context]";
    /// Free a scroll's reader context: a `ScrollFreeContextRequest`,
    /// answered with a `SearchFreeContextResponse`.
    pub const FREE_CONTEXT_SCROLL: &str = "indices:data/read/search[free_context/scroll]";
}
