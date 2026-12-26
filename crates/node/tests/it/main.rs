//! `_search` on a reader node over the compat indexes the Java shell wrote.

// ARITH: test sizes and counts are small constants; an overflow panics
// the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

#[path = "../support/mod.rs"]
mod support;

mod ad_window_search;
mod aggs_budgets;
mod analyze;
mod budgets;
mod built;
mod cat_plugins;
mod collapse;
#[cfg(feature = "coordinator")]
mod coordinate;
mod count;
mod default_pipeline_budget;
#[cfg(feature = "coordinator")]
mod fanout_measure;
mod fanout_setting;
mod field_caps;
mod frozen_search;
mod function_score_random;
mod function_score_script;
mod hybrid;
mod hybrid_budget;
mod hybrid_page;
mod insights_route;
mod ltr_log;
mod ltr_rescore;
mod msearch;
mod msearch_template;
mod msearch_url_params;
mod multi_match_prefix;
mod multi_terms_reserve;
mod never_written;
mod open_prefetch;
mod open_prefetch_layout;
mod phrase_suggest;
mod plugin_builtin;
mod plugin_conformance;
mod plugin_events;
mod plugin_grpc;
mod plugin_host;
mod plugin_hostile;
mod plugin_native;
mod plugin_route_ceilings;
mod plugin_routes;
mod plugin_state;
mod plugin_topics;
mod plugin_wasm;
#[cfg(feature = "coordinator")]
mod prune;
mod prune_geo;
mod prune_kept;
mod query_string_dashboards;
mod rank_eval;
mod read_block_recheck;
mod rescore;
mod script_fields;
mod script_sort;
mod scroll;
mod search;
mod search_alias;
mod search_auto_date;
mod search_body_keys;
mod search_boosting;
mod search_case_insensitive;
mod search_dfs;
mod search_fields;
mod search_hits;
#[cfg(feature = "coordinator")]
mod search_limits;
mod search_match_all_filters;
mod search_match_bool_prefix;
mod search_match_fuzziness;
mod search_match_phrase_prefix;
mod search_named_queries;
mod search_now;
mod search_pipeline;
mod search_pipelines;
mod search_profile_paths;
mod search_range_zone;
mod search_regexp_flags;
mod search_routing;
mod search_several;
mod search_several_budget;
mod search_significant;
mod search_sort_options;
mod search_stored_fields;
mod search_template;
mod search_template_stored;
mod search_terms_lookup;
mod search_url_params;
mod search_wrapper_terms_set;
mod segment_slices_setting;
mod shard_mode_fanout;
mod shards;
#[cfg(feature = "writer")]
mod sql_budgets;
mod sql_dedup;
mod sql_where;
mod term_suggest;
mod uri_query;
mod validate_query;
mod wildcard_budget;
mod wildcard_write_cost;
