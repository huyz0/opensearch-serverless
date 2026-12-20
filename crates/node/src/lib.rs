//! The node binary's composition root.
//!
//! Each role is compiled in only when its build switch (a Cargo feature) is
//! on, so a reader-only build carries no writer code. [`enabled_roles`] reports
//! what this binary was built with.
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ad_route;
pub mod ad_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
mod admin_assemble;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod alerting_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod alerting_run;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod alias_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod assemble;
#[cfg(all(feature = "reader", feature = "writer"))]
mod assemble_config;
#[cfg(all(feature = "reader", feature = "writer"))]
mod assemble_error;
#[cfg(all(feature = "reader", feature = "writer"))]
mod assemble_publishing;
#[cfg(all(feature = "reader", feature = "writer"))]
mod assemble_reader_store;
#[cfg(all(feature = "reader", feature = "writer"))]
mod assemble_running;
#[cfg(all(feature = "reader", feature = "writer"))]
mod assemble_writer;
#[cfg(feature = "reader")]
pub mod async_search;
pub mod async_search_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod boot;
#[cfg(feature = "writer")]
pub mod bulk_handler;
#[cfg(feature = "writer")]
pub mod bulk_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod bulk_sink;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod by_query;
#[cfg(feature = "reader")]
mod cat_help;
#[cfg(feature = "writer")]
pub mod cat_node_route;
#[cfg(feature = "writer")]
pub mod cat_route;
#[cfg(feature = "writer")]
mod cat_segments;
#[cfg(feature = "writer")]
mod cat_shards;
#[cfg(all(feature = "reader", feature = "writer"))]
mod clock;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod cluster_live;
#[cfg(feature = "writer")]
pub mod cluster_owner;
#[cfg(feature = "writer")]
mod cluster_plugin_defaults;
mod cluster_plugin_keys;
#[cfg(feature = "writer")]
pub mod cluster_route;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod cluster_state_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod commit_push;
// Drawn only by the health route, which is the writer's.
#[cfg(all(feature = "reader", feature = "writer"))]
mod copies_parts;
pub mod copies_setting;
#[cfg(feature = "reader")]
pub mod copy_confirm;
#[cfg(feature = "writer")]
pub mod copy_gate;
pub mod copy_tuning;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub(crate) mod core_settings;
#[cfg(all(feature = "reader", feature = "writer"))]
mod cost_header;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod cost_stats;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod cost_tap;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub(crate) mod create_settings;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod data_stream_route;
#[cfg(feature = "writer")]
pub mod departed;
#[cfg(feature = "writer")]
pub mod descriptor_routes;
#[cfg(any(feature = "reader", feature = "writer"))]
pub mod disk_class;
#[cfg(feature = "writer")]
pub mod doc_route;
#[cfg(feature = "writer")]
pub mod drain_gate;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod ebs_accept;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ebs_drain;
#[cfg(feature = "reader")]
pub mod ebs_repair;
#[cfg(feature = "extensions")]
pub mod extension_host;
#[cfg(all(feature = "extensions", feature = "writer"))]
pub mod extension_modules;
#[cfg(all(feature = "extensions", feature = "writer", feature = "coordinator"))]
pub mod extension_pins;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod extension_refusals;
#[cfg(all(feature = "extensions", feature = "writer"))]
pub mod extension_route;
#[cfg(feature = "extensions")]
pub mod extension_setting;
#[cfg(all(feature = "extensions", feature = "writer"))]
pub mod extension_store;
#[cfg(feature = "writer")]
pub mod forward;
#[cfg(feature = "writer")]
mod forward_call;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod geojson_upload;
pub mod geospatial_setting;
#[cfg(feature = "writer")]
pub mod get_route;
#[cfg(any(feature = "reader", feature = "writer", feature = "coordinator"))]
pub mod handlers;
#[cfg(feature = "writer")]
pub mod health_route;
pub mod heartbeat_counts;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod held_announce;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod held_elsewhere;
#[cfg(feature = "writer")]
pub mod held_handler;
#[cfg(feature = "writer")]
pub mod id_lanes;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod index_assemble;
#[cfg(feature = "writer")]
pub mod index_cache;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod index_delete;
#[cfg(feature = "writer")]
mod index_recovery;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod index_route;
#[cfg(feature = "writer")]
mod index_stats;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod index_templates;
#[cfg(feature = "writer")]
pub mod info_route;
#[cfg(feature = "writer")]
pub mod ingest_run;
pub mod ip2geo;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub mod ip2geo_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ism_counts;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ism_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ism_run;
pub mod ism_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ism_threshold;
#[cfg(feature = "writer")]
pub mod ism_watch;
pub mod job_loop;
#[cfg(feature = "reader")]
pub mod jobs;
pub mod jobs_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod knn_model_blob;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod knn_model_cache;
#[cfg(all(feature = "reader", feature = "writer"))]
pub(crate) mod knn_model_doc;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod knn_model_refs;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod knn_model_resident;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod knn_model_route;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod knn_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the train route calls the job in the next change")
)]
pub(crate) mod knn_train_job;
#[cfg(all(feature = "reader", feature = "writer"))]
pub(crate) mod knn_train_request;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod knn_train_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub(crate) mod knn_trainer;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod lease_age;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod lease_announce;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod lease_view;
#[cfg(feature = "writer")]
pub mod lifecycle;
pub mod lifecycle_bus;
#[cfg(feature = "reader")]
pub mod local_copy;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ltr_route;
pub mod ltr_setting;
#[cfg(feature = "writer")]
pub mod maintenance_route;
#[cfg(feature = "kubernetes")]
pub mod membership_k8s;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod meta_hint;
#[cfg(feature = "writer")]
pub mod meta_registers;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub(crate) mod metadata_block;
#[cfg(all(feature = "reader", feature = "writer"))]
mod mget_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ml_memory_store;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod ml_route;
pub mod ml_setting;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod nested_setting;
#[cfg(feature = "writer")]
pub mod newest;
#[cfg(feature = "reader")]
pub mod newest_ask;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod node_gc;
#[cfg(feature = "writer")]
pub mod nodes_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod notifications_assemble;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod notifications_route;
pub mod notifications_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod observability_route;
pub mod observability_setting;
#[cfg(feature = "reader")]
pub mod open_indexes;
#[cfg(feature = "reader")]
pub mod overlay_builder;
#[cfg(feature = "reader")]
mod overlay_parts;
#[cfg(feature = "writer")]
pub mod pack_holds;
#[cfg(feature = "writer")]
pub mod pack_pass;
#[cfg(all(feature = "reader", feature = "writer"))]
mod page_cache_disk;
pub mod page_cache_setting;
#[cfg(feature = "reader")]
pub mod painless_setting;
#[cfg(feature = "reader")]
pub mod peer_blob;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod peer_source;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod pin_policy;
#[cfg(feature = "writer")]
pub mod pipeline_route;
#[cfg(feature = "writer")]
pub mod pit_route;
pub mod platform_view;
pub mod plugin_gates;
#[cfg(feature = "writer")]
pub mod plugin_proxy;
#[cfg(feature = "reader")]
pub mod plugins;
pub mod plugins_grpc_setting;
pub mod plugins_native_setting;
#[cfg(feature = "writer")]
pub mod prepare_handler;
#[cfg(feature = "writer")]
pub(crate) mod proc_stats;
#[cfg(feature = "reader")]
pub mod push;
#[cfg(feature = "reader")]
pub mod push_blocks;
#[cfg(feature = "writer")]
pub mod push_link;
#[cfg(feature = "writer")]
mod push_open;
#[cfg(feature = "writer")]
pub(crate) mod push_retry;
#[cfg(feature = "writer")]
pub mod push_sender;
pub mod quorum_log_setting;
#[cfg(feature = "writer")]
pub mod quorum_peer;
#[cfg(feature = "reader")]
pub mod quorum_replica;
#[cfg(feature = "writer")]
pub mod read_forward;
pub mod reader_ramp_setting;
#[cfg(feature = "writer")]
pub mod refresh_route;
#[cfg(feature = "writer")]
pub mod remote_roots;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod reports_route;
pub mod reports_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod resolve_route;
#[cfg(feature = "writer")]
pub mod restore_background;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub(crate) mod restore_settings;
mod role;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod rollover_route;
#[cfg(any(feature = "writer", all(feature = "reader", feature = "coordinator")))]
pub(crate) mod route_util;
#[cfg(feature = "writer")]
pub mod script_route;
#[cfg(feature = "reader")]
pub mod search;
#[cfg(feature = "reader")]
pub mod search_modules;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod search_pipeline_route;
pub mod search_pipelines_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod search_queue;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod search_shard_action;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub mod search_shards_route;
#[cfg(feature = "reader")]
pub mod search_slots;
pub mod search_task;
#[cfg(feature = "writer")]
pub mod security_audit;
#[cfg(feature = "writer")]
pub mod security_auth;
#[cfg(feature = "writer")]
pub mod security_authz;
#[cfg(feature = "writer")]
pub(crate) mod security_authz_all_access;
#[cfg(feature = "writer")]
pub mod security_certs;
#[cfg(feature = "writer")]
pub(crate) mod security_directory;
#[cfg(feature = "writer")]
pub mod security_fetch;
#[cfg(feature = "writer")]
pub mod security_guard;
#[cfg(feature = "writer")]
pub mod security_jwks;
#[cfg(feature = "writer")]
pub mod security_jwt;
#[cfg(feature = "writer")]
pub mod security_kerberos;
#[cfg(feature = "writer")]
pub mod security_ldap;
#[cfg(feature = "writer")]
pub mod security_ldap_authz;
#[cfg(feature = "writer")]
pub mod security_oidc;
#[cfg(feature = "writer")]
pub mod security_proxy;
#[cfg(feature = "writer")]
pub mod security_route;
pub mod security_runtime;
#[cfg(feature = "writer")]
pub mod security_saml;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod security_scope;
pub mod security_setting;
#[cfg(feature = "writer")]
pub mod security_state;
#[cfg(feature = "writer")]
pub mod security_tenant;
#[cfg(feature = "writer")]
pub mod security_tokens;
#[cfg(feature = "writer")]
pub mod security_who;
pub mod settings;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod settings_route;
#[cfg(feature = "writer")]
pub mod shard_matches;
pub mod snapshot_ebs;
pub mod snapshot_ebs_setting;
#[cfg(feature = "writer")]
pub(crate) mod snapshot_global_capture;
#[cfg(all(feature = "writer", feature = "coordinator"))]
mod snapshot_restore_aliases;
#[cfg(all(feature = "writer", feature = "coordinator"))]
mod snapshot_restore_background;
#[cfg(all(feature = "writer", feature = "coordinator"))]
mod snapshot_restore_global;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod snapshot_restore_route;
#[cfg(feature = "writer")]
pub mod snapshot_route;
#[cfg(feature = "writer")]
pub mod snapshot_take_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod split_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod sql_route;
pub mod sql_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod state_admin_route;
#[cfg(feature = "reader")]
pub mod state_role;
#[cfg(feature = "writer")]
pub mod stock_export_route;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub mod stock_restore_route;
#[cfg(feature = "writer")]
pub mod stock_s3;
#[cfg(any(feature = "reader", feature = "writer"))]
pub mod stored_script_source;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod stored_template_source;
#[cfg(feature = "writer")]
pub mod tail_await;
#[cfg(feature = "writer")]
pub mod tail_facts;
#[cfg(feature = "reader")]
pub mod tail_fresh;
#[cfg(feature = "reader")]
pub mod tail_held;
#[cfg(feature = "writer")]
pub mod tail_keep;
#[cfg(feature = "writer")]
pub mod tail_link;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod tail_node;
#[cfg(feature = "reader")]
pub mod tail_overlay;
#[cfg(feature = "writer")]
pub mod tail_push;
#[cfg(feature = "reader")]
pub mod tail_reader_link;
#[cfg(feature = "writer")]
pub mod tail_serve;
#[cfg(feature = "writer")]
pub mod template_route;
#[cfg(feature = "writer")]
pub mod tenants;
#[cfg(any(feature = "reader", feature = "writer"))]
pub(crate) mod time_value;
#[cfg(feature = "writer")]
pub mod update_body;
#[cfg(feature = "writer")]
pub mod update_bulk;
#[cfg(feature = "writer")]
pub mod update_decide;
#[cfg(feature = "writer")]
pub mod update_route;
#[cfg(all(feature = "extensions", feature = "reader", feature = "writer"))]
mod usage_extensions;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod usage_metrics;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod usage_route;
pub mod vector_warm_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_boot;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_copy;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_expect;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_handlers;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_join;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_peer;
#[cfg(feature = "reader")]
pub mod warm_pressure;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_rate;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod warm_setting;
#[cfg(feature = "writer")]
pub(crate) mod write_log;
#[cfg(feature = "writer")]
pub mod writer;
pub use role::{Role, enabled_roles};

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;
