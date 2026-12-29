//! oss-node's integration tests, built as one test binary (ADR 0070): each file
//! is a module, and every test still runs as its own process under nextest. A
//! file that needs its own process (a global allocator, process-wide state, a
//! fleet of nodes) stays a test target of its own, listed in
//! scripts/test-binaries.txt.

// ARITH: test sizes and counts are small constants; an overflow panics
// the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]
// The shared rigs (hand_back_support, cluster_support, pit_support,
// suite_rig) each hold their own copy of support or proactive_support, as
// they did when every file was its own binary.
#![allow(clippy::duplicate_mod)]

#[path = "../support/mod.rs"]
mod support;

mod ack_breakdown;
mod ad_window_search;
mod aggs_budgets;
mod analyze;
mod budgets;
mod built;
mod bulk_fanout;
mod cat_count;
mod cat_docs;
mod cat_nodeattrs_pending;
#[cfg(feature = "writer")]
mod cat_pattern_cap;
mod cat_plugins;
#[cfg(feature = "writer")]
mod cat_routes;
mod cat_segments;
#[cfg(feature = "writer")]
mod cat_shards;
mod cluster_commit_switches;
mod cluster_routes;
#[cfg(all(feature = "writer", feature = "coordinator"))]
mod cluster_state;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod cluster_suite;
#[path = "../cluster_support/mod.rs"]
mod cluster_support;
mod collapse;
mod collapse_written;
mod commit_push_wired;
#[cfg(feature = "coordinator")]
mod coordinate;
mod count;
mod date_range_math;
#[cfg(feature = "writer")]
mod dead_log_pass;
#[cfg(feature = "writer")]
mod dead_logs;
#[path = "../dead_rig/mod.rs"]
mod dead_rig;
mod default_pipeline_budget;
mod dynamic_mapping;
mod ebs_metadata_on_group_nodes;
mod ebs_node_gc_budget;
mod ebs_scrub_budget;
mod explain_api;
mod extension_modules;
mod extension_pins;
mod extension_upload;
#[cfg(feature = "coordinator")]
mod fanout_measure;
mod fanout_setting;
mod field_caps;
mod first_search_packs;
mod freshness_meter;
mod frozen_node;
mod frozen_search;
mod function_score_random;
mod function_score_script;
mod geo_aggs;
mod geo_bounding_box;
mod geo_distance;
mod geo_fields;
mod geo_polygon;
mod geo_shape_query;
mod geo_sort;
mod geo_upload;
#[path = "../hand_back_support/mod.rs"]
mod hand_back_support;
#[cfg(feature = "writer")]
mod handlers;
mod health_ebs;
#[cfg(feature = "writer")]
mod health_store;
#[cfg(all(feature = "reader", feature = "writer"))]
mod heartbeat_ping;
mod held_readers_wired;
mod hybrid;
mod hybrid_budget;
mod hybrid_page;
mod id_lanes;
mod idle_hour;
mod index_segments;
mod index_stats;
#[cfg(feature = "writer")]
mod inherited_epochs;
mod insights_cluster;
mod insights_route;
mod ip2geo_datasource;
mod ip2geo_names;
mod ip2geo_reclaim;
mod ip2geo_refresh;
mod ip2geo_request;
mod ip2geo_route;
mod ip2geo_schedule;
mod ip2geo_source;
mod ip2geo_store;
mod ip2geo_table;
mod ip2geo_unpack;
mod ism_count_cost;
mod ism_count_wired;
mod ism_stock_run;
mod janitor_snapshot_pins;
mod join;
mod join_queries;
mod lease_announce;
mod lease_poll_meter;
mod ltr_log;
mod ltr_rescore;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod meta_live;
mod metrics_route;
mod mixed_fleet;
mod mixed_java_reads;
mod mixed_takeover;
mod msearch;
mod msearch_template;
mod msearch_url_params;
mod multi_match_prefix;
mod multi_terms_reserve;
mod nested;
mod nested_aggs;
mod nested_shards;
mod never_written;
#[cfg(feature = "writer")]
mod nodes_routes;
mod not_owner_refusal;
mod open_prefetch;
mod open_prefetch_layout;
mod overlay_dynamic;
mod overlay_fetch;
#[path = "../overlay_rig/mod.rs"]
mod overlay_rig;
mod overlay_scale;
mod overlay_search;
#[path = "../overlay_search_rig/mod.rs"]
mod overlay_search_rig;
mod overlay_takeover;
mod pack_collect_pass;
mod pack_holds;
mod page_cache_limits;
mod percolate;
mod percolate_budget;
mod percolate_highlight;
mod percolate_indexed;
mod percolate_slots;
mod percolator;
mod phrase_suggest;
#[cfg(feature = "writer")]
mod pit_route;
#[cfg(feature = "writer")]
mod pit_route_limits;
#[path = "../pit_support/mod.rs"]
mod pit_support;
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
mod proactive_faults;
mod proactive_second_reaper;
mod proactive_suite;
#[path = "../proactive_support/mod.rs"]
mod proactive_support;
mod proactive_takeover;
#[path = "../proc_rig/mod.rs"]
mod proc_rig;
#[cfg(feature = "coordinator")]
mod prune;
mod prune_geo;
mod prune_kept;
mod query_string_dashboards;
mod rank_eval;
mod rank_feature;
mod read_block_recheck;
mod recovery_shard_stores;
mod rescore;
#[cfg(all(feature = "reader", feature = "writer"))]
mod resolve_index;
mod script_fields;
mod script_pipelines;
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
mod search_preference;
mod search_profile_paths;
mod search_range_zone;
mod search_regexp_flags;
mod search_routing;
mod search_several;
mod search_several_budget;
mod search_shard_action;
mod search_shards;
mod search_significant;
mod search_slots;
mod search_slots_cold;
mod search_sort_options;
mod search_stored_fields;
mod search_template;
mod search_template_stored;
mod search_terms_lookup;
mod search_time_split;
mod search_url_params;
mod search_wrapper_terms_set;
mod segment_slices_setting;
mod serverless_no_stock_actions;
mod shard_mode_fanout;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod shard_modes;
mod shards;
mod sort_missing_first;
#[cfg(feature = "writer")]
mod sql_budgets;
mod sql_dedup;
mod sql_where;
mod string_range;
#[path = "../suite_rig/mod.rs"]
mod suite_rig;
mod tail_claim_floor;
mod tail_fetch;
mod tail_links;
mod tail_node;
#[path = "../tail_rig/mod.rs"]
mod tail_rig;
mod takeover_budgets;
mod takeover_logged;
mod takeover_packs;
mod takeover_scale;
mod tenants;
mod term_suggest;
mod terms_lookup;
mod termvectors_api;
mod uri_query;
mod usage_route;
mod usage_top;
mod validate_query;
mod wildcard_budget;
mod wildcard_write_cost;
mod write_hold;
mod write_hold_fault;
mod writer_adopt;
mod writer_budgets;
mod writer_close_shard;
mod writer_give_back;
mod writer_hand_back;
mod writer_hand_back_race;
mod writer_hand_off;
mod writer_hibernation;
mod writer_merge_budget;
mod writer_merge_index_policy;
mod writer_merge_push;
mod writer_merge_takeover;
mod writer_pipeline;
mod writer_pipeline_bounds;
mod writer_prepare;
mod writer_release_all;
mod writer_retire;
mod writer_shard_cap;
mod writer_standby;
mod writer_warm_move;
mod zone_loss_frozen;
