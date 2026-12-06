# Verification

- AC-1: `index_scoped_alias_head_checks_status_body_and_store_cost` verifies 200 for a live alias on the named index.
- AC-2: `index_scoped_alias_head_checks_status_body_and_store_cost` verifies bodyless success and 404 responses, including an alias whose live record belongs to another index despite a stale descriptor hint.
- AC-3: `index_scoped_alias_head_checks_status_body_and_store_cost` checks `local=true` and rejects an unknown parameter before any storage read.
- AC-4: `index_scoped_alias_head_checks_status_body_and_store_cost` checks every metered operation kind. A live or stale matching hint costs two GETs. A missing index or hint costs one GET.
