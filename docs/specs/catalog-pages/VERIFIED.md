# Catalog page verification

- AC-1: `catalog_pages_walk_named_projections` compares named and paged responses. `catalog_pages_cap_raw_work_and_recheck_scope` meters one LIST and sixteen GETs with a seventeenth index waiting.
- AC-2: `catalog_pages_walk_published_snapshots` checks repository selection, captured state and request counts. `catalog_pages_advance_across_empty_and_legacy_markers` traverses both key formats.
- AC-3: `catalog_pages_refuse_invalid_before_storage`, `catalog_pages_require_all_access` and `catalog_pages_cap_raw_work_and_recheck_scope` check rejection, tenant isolation and continuation.
- AC-4: `snapshot_status_supports_empty_running_lists_and_validates_selectors` covers the existing running filter. `catalog_pages_walk_published_snapshots` checks the storage meter across pages.

The new HTTP walks failed before route registration. Run the focused checks with
`cargo test -p oss-node --features reader,writer,coordinator --lib --test server -- catalog_pages snapshot_status index_route::mapping_get security_authz`.
Request counts use the local metered store. They do not measure production latency.
