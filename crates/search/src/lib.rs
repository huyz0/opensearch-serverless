//! The search half of a shard: query DSL, mappings, aggregations, fetch
//! and response rendering over an open Lucene reader.
//!
//! Nothing here knows where a shard's files live. A shard is a
//! [`SearchShard`] of some [`ShardKind`], which names the directory that
//! holds its files and the index metadata it was opened with; the reader
//! opens shards from the object store, and other kinds open them from
//! memory or a local disk.

pub mod aggs;
pub mod alias_resolve;
mod boolean_query;
pub mod custom_analysis;
pub mod date;
mod date_bound;
pub mod date_math;
pub mod date_pattern;
pub mod date_zone;
pub mod dsl;
pub mod explain_api;
pub mod failure;
pub mod fetch;
pub mod field_guard;
pub mod fusion;
pub mod hits_total;
pub mod hybrid;
mod hybrid_explain;
mod ip_query;
pub mod kind;
pub mod knn;
pub mod ltr;
pub mod lucene_normalized;
pub mod lucene_query;
mod lucene_range;
mod lucene_text;
pub mod mapping;
mod mapping_alias;
mod mapping_dates;
mod mapping_error;
mod mapping_served;
mod mapping_types;
mod mapping_unescape;
pub mod numbers;
pub mod numbers_decimal;
pub mod overlay;
pub mod painless_cache;
pub mod painless_switch;
mod percolate;
pub mod percolate_analyze;
mod percolate_candidates;
mod percolate_given;
mod percolate_highlight;
pub mod percolate_slots;
pub mod pinned;
pub mod rank_eval;
pub mod response;
pub mod result_window;
mod script_failure;
pub mod search;
mod search_collapse;
mod search_collapse_inner;
mod search_error;
mod search_explain;
mod search_finish;
mod search_inner_hits;
#[cfg(test)]
mod search_inner_hits_tests;
mod search_join;
mod search_ltr;
pub mod search_ltr_log;
mod search_ltr_query;
mod search_named;
mod search_nested_bytes;
mod search_options;
pub mod search_pipeline;
mod search_pipeline_phase;
mod search_post_filter;
mod search_query_fields;
mod search_rescore;
mod search_sort;
mod search_sort_field;
mod search_sort_geo;
mod search_window;
pub mod stored_scripts;
pub mod subset_count;
pub mod suggest_phrase;
pub mod suggest_phrase_channel;
pub mod suggest_phrase_reduce;
pub mod suggest_phrase_score;
pub mod suggest_reduce;
pub mod suggest_term;
#[cfg(test)]
mod test_shard;
#[cfg(test)]
mod test_write;
pub use search_collapse_inner::GroupHits;
pub use search_inner_hits::{InnerResult, ParentInner};
pub mod published_get;
pub mod search_slices;
mod search_sort_missing;
mod search_sort_nested;
pub mod search_sort_shape;
mod search_sort_value;
mod search_terminate;
mod search_top;
pub mod shard_ref;
pub mod shared_mapping;
pub mod stop;
pub mod template;
pub mod termvectors_api;
pub mod unmapped;
pub mod vector_warm;

pub use kind::{IndexInfo, SearchShard, ShardKind};
pub use shared_mapping::SharedMapping;

#[cfg(test)]
#[path = "search_nested_bytes_tests.rs"]
mod search_nested_bytes_tests;
#[cfg(test)]
#[path = "search_nested_tests.rs"]
mod search_nested_tests;

#[cfg(test)]
#[path = "stop_shard_tests.rs"]
mod stop_shard_tests;
#[cfg(test)]
#[path = "stop_tests.rs"]
mod stop_tests;
