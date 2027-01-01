//! The REST route tests that share the compat-index node in `support`, built as
//! one test binary so a rebuild links once. Each module keeps the features it
//! needed as its own test target.

#[cfg(feature = "reader")]
#[path = "../support/mod.rs"]
mod support;

#[cfg(all(feature = "reader", feature = "writer"))]
mod ad_entities;
mod ad_job;
mod ad_preview;
mod ad_results;
mod ad_routes;
mod ad_run;
mod ad_stats;
mod ad_stock;
mod ad_takeover;
mod ad_tasks;
mod ad_top;
#[cfg(all(feature = "reader", feature = "writer"))]
mod alerting_actions;
mod alerting_cluster_health;
mod alerting_comments_stock;
mod alerting_doc_triggers;
mod alerting_docs;
mod alerting_execute;
mod alerting_fake;
mod alerting_findings;
mod alerting_routes;
mod alerting_run;
#[cfg(all(feature = "reader", feature = "writer"))]
mod alerting_stock;
mod alerting_uri_input;
mod alerting_workflow_actions;
mod alerting_workflow_chain;
mod alerting_workflow_stock;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod alias_route;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod assemble;
#[cfg(all(feature = "reader", feature = "writer"))]
mod async_search_relay;
#[cfg(all(feature = "reader", feature = "writer"))]
mod async_search_routes;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot;
mod boot_alias_search;
mod boot_auto_create;
mod boot_binary_field;
mod boot_boolean_search;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_buckets;
mod boot_builtin_analyzers;
mod boot_cat_templates;
mod boot_composite_date;
mod boot_constant_keyword;
mod boot_custom_analyze;
mod boot_custom_analyzers;
mod boot_custom_explain;
mod boot_date_pattern_reader;
mod boot_delete_recreate;
mod boot_doc_alias;
mod boot_field_alias;
mod boot_follow_search;
mod boot_get_cold;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_give_back;
mod boot_grpc;
mod boot_grpc_cost;
mod boot_grpc_knn;
mod boot_h2_cost;
mod boot_h3_cost;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_heartbeat;
mod boot_highlight_query;
mod boot_ip_search;
mod boot_knn_binary_encoder;
mod boot_knn_byte_vectors;
mod boot_knn_default_method;
mod boot_knn_exact_only;
mod boot_knn_exact_types;
mod boot_knn_faiss_admission;
mod boot_knn_half_float;
mod boot_knn_model_fields;
mod boot_knn_model_radial;
mod boot_knn_modes;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_lease_load;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_limit;
#[cfg(feature = "writer")]
mod boot_log_window;
mod boot_mapping_limits;
mod boot_mapping_meta;
mod boot_match_only_text;
mod boot_ml_containers;
mod boot_ml_memory;
mod boot_native_ann_cost;
mod boot_normalized_reads;
mod boot_page_cache;
mod boot_peer_view;
mod boot_plugin_switches;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_ready_drain;
mod boot_retire;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_roles;
mod boot_rollover_count;
mod boot_search_queue;
mod boot_search_slots;
mod boot_search_tasks;
mod boot_security_audit;
mod boot_security_auto_create;
mod boot_security_cert;
mod boot_security_certs_api;
mod boot_security_compliance;
mod boot_security_dls;
mod boot_security_fls;
mod boot_security_fls_include;
mod boot_security_saml;
mod boot_security_tenants;
mod boot_security_token_lists;
mod boot_seeds;
mod boot_serverless_clusters;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_snapshots;
mod boot_stock_creates;
mod boot_templates_ingest;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_usage;
mod boot_warm_join;
mod boot_wildcard;
mod boot_wildcard_brute;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod boot_write_concurrency;
#[cfg(all(feature = "reader", feature = "writer"))]
mod bulk_route;
mod bulk_update;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod by_query_rig;
mod by_query_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod cluster_assemble;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod count_global;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod data_stream_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod doc_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod get_route;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod index_delete;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod index_delete_buffers;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod index_pins;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod index_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod ingest_run;
#[cfg(all(feature = "reader", feature = "writer"))]
mod ism_delete_action;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod ism_node_actions;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_aliases;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_arrive;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_async;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_carry;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_continue;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_forward;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_frozen;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_lists;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_monitors;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_move_names;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_moves;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_record;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_refs;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_restore;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_retire_carried;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_retire_job;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_seal;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod serverless_clusters_sql;
// Shared with `process_defaults`, whose ISM test uses the rest of it.
#[cfg(all(feature = "reader", feature = "writer"))]
mod ism_alias_targets;
mod ism_refresh;
#[allow(dead_code)]
mod ism_rig;
#[cfg(all(feature = "reader", feature = "writer"))]
mod ism_routes;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod ism_run_cost;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod ism_stock;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod ism_template;
#[cfg(all(feature = "reader", feature = "writer"))]
mod knn_api;
#[cfg(all(feature = "reader", feature = "writer"))]
mod knn_models;
mod knn_models_in_use;
mod knn_models_train;
mod ldap_fake;
#[cfg(all(feature = "reader", feature = "writer"))]
mod ltr_cache;
mod ltr_routes;
mod maintenance_route;
mod meta_repair;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod metadata_block;
#[cfg(all(feature = "reader", feature = "writer"))]
mod migrate_bridge;
#[cfg(all(feature = "reader", feature = "writer"))]
mod migrate_check;
#[cfg(all(feature = "reader", feature = "writer"))]
mod migrate_cost;
mod migrate_guard;
#[cfg(all(feature = "reader", feature = "writer"))]
mod migrate_lapse;
#[cfg(all(feature = "reader", feature = "writer"))]
mod migrate_run;
mod migrate_sink;
mod migration_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod ml_agent_chat;
mod ml_agent_mcp;
mod ml_agent_plan;
mod ml_agent_run;
mod ml_agents;
mod ml_algorithms;
mod ml_connectors;
mod ml_local;
mod ml_models;
mod ml_predict;
mod ml_routes;
mod ml_stats;
mod ml_tools;
mod ml_torch;
mod ml_url;
#[cfg(feature = "reader")]
mod newest_ask;
mod notifications_aws;
mod notifications_notifier;
mod notifications_routes;
mod notifications_send;
mod notifications_smtp;
#[cfg(all(feature = "reader", feature = "writer"))]
mod observability_replay;
mod observability_routes;
#[cfg(all(feature = "reader", feature = "writer"))]
mod painless_execute;
mod pinned_busy;
#[cfg(all(feature = "extensions", feature = "reader", feature = "writer"))]
mod pinned_cost;
mod pinned_frozen;
mod pinned_hostile;
#[cfg(all(feature = "extensions", feature = "reader", feature = "writer"))]
mod pinned_read;
mod pinned_shard;
#[cfg(all(feature = "reader", feature = "writer"))]
mod pipeline_assemble;
mod pipeline_geo;
#[cfg(all(unix, feature = "plugins-native"))]
mod plugin_preferences;
mod plugin_settings;
mod plugins_builtin;
mod plugins_idle;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod plugins_off_reads;
#[cfg(all(feature = "reader", feature = "writer"))]
mod ppl_routes;
#[cfg(feature = "reader")]
mod push_read;
#[cfg(all(feature = "reader", feature = "writer"))]
mod read_block;
#[cfg(all(feature = "reader", feature = "writer"))]
mod read_forward;
mod registers_held;
mod reindex_cancel;
mod reindex_slices;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_bucketed;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_cost;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_follow;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_leader_bucket;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_leader_gone;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_leader_poller;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_pause;
#[cfg(all(feature = "reader", feature = "writer"))]
mod replication_remotes;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
mod replication_stream;
mod reports_routes;
mod restore_flags;
mod restore_settings;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod rollover_names;
mod rollover_route;
mod rollover_shape;
mod rollover_size;
mod rustfs_rig;
mod script_route;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod search_default_pipeline_setting;
#[cfg(all(feature = "reader", feature = "writer"))]
mod search_pipeline_route;
mod security_account;
mod security_action_scopes;
mod security_alias_grants;
mod security_anonymous;
mod security_attr_dls;
#[cfg(all(feature = "reader", feature = "writer"))]
mod security_authn;
#[cfg(all(feature = "reader", feature = "writer"))]
mod security_authz;
mod security_builtin;
mod security_cert_dn;
#[cfg(all(feature = "reader", feature = "writer"))]
mod security_compat_routes;
mod security_compliance;
mod security_config_api;
mod security_dashboards;
mod security_dashboards_capabilities;
mod security_directory;
mod security_dnff_lists;
mod security_hardening;
mod security_ids_in_use;
mod security_jwt;
mod security_jwt_sources;
mod security_kerberos;
mod security_ldap;
mod security_ldap_authz;
mod security_ldap_hosts;
#[cfg(all(feature = "reader", feature = "writer"))]
mod security_limits;
mod security_mget;
mod security_mget_alias;
mod security_mirror;
mod security_notifications_actions;
mod security_oidc;
mod security_patch;
#[cfg(all(feature = "reader", feature = "writer"))]
mod security_plugin_tenant;
mod security_probes;
mod security_proxy;
mod security_proxy_rig;
mod security_read_scope_recheck;
#[cfg(all(feature = "reader", feature = "writer"))]
mod security_read_sql_recheck;
mod security_revocation;
mod security_route;
mod security_saml;
mod security_stored_audit;
mod security_stored_config;
mod security_system_indices;
mod security_tenant_cost;
mod security_tenant_isolation;
mod security_tenant_recheck;
mod security_tenant_refusals;
mod security_tokens;
#[cfg(all(feature = "coordinator", feature = "reader", feature = "writer"))]
mod settings_route;
mod slow_registers;
mod snapshot_delete;
mod snapshot_global_race;
mod snapshot_global_restore;
mod snapshot_global_take;
mod snapshot_partial_restore;
mod snapshot_partial_take;
mod snapshot_restore;
mod snapshot_restore_aliases;
mod snapshot_restore_background;
mod snapshot_restore_bounds;
mod snapshot_restore_compat;
mod snapshot_restore_search;
#[cfg(all(feature = "reader", feature = "writer"))]
mod snapshot_route;
mod snapshot_take;
#[cfg(feature = "writer")]
mod snapshot_take_ebs;
mod snapshot_take_size;
mod sql_cursor;
mod sql_formats;
mod sql_join;
mod sql_multi_index;
mod sql_names;
mod sql_parameters;
mod sql_settings;
mod sql_window;
mod stock_diff;
mod stock_export;
mod stock_export_budget;
#[cfg(feature = "writer")]
mod stock_export_ebs;
mod stock_export_refusals;
mod stock_export_restore;
mod stock_restore;
mod stock_restore_budget;
mod stock_restore_search;
mod stock_restore_settings;
mod stored_script_route;
mod stored_search_template;
mod tasks_cancel_selectors;
mod tasks_cancel_wait;
mod tasks_forward;
mod tasks_forward_search;
mod tasks_group_by;
mod tasks_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod template_legacy;
#[cfg(all(feature = "reader", feature = "writer"))]
mod template_route;
#[cfg(all(feature = "reader", feature = "writer"))]
mod templates_default_cost;
mod update_route;
mod wildcard_rustfs;

mod search_view_budget;
mod vector_refresh_publication;

/// A loopback address on a port below the ephemeral range, reserved for
/// this test process (`oss_testkit::ports::spare_port`), for a node's
/// listener: binding port 0 takes from the ephemeral range, which a loaded
/// machine's outgoing connections can run dry ("Resource temporarily
/// unavailable" on bind). Leaked so a config lookup can hand out `&str`;
/// one short string a node started.
pub(crate) fn spare_addr() -> &'static str {
    let addr = format!("127.0.0.1:{}", oss_testkit::ports::spare_port());
    Box::leak(addr.into_boxed_str())
}
