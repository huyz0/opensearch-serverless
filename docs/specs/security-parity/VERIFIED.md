# Security plugin parity: evidence

- AC-1: `a_request_reaches_the_upstream_whole_and_its_answer_comes_back`
- AC-15.1: `a_tenants_objects_are_its_own`, `bulk_and_mget_bodies_read_the_same_namespace` (crates/node/tests/server/security_tenant_isolation.rs); `_msearch` header mapping is in the same code path but has no test of its own yet.
- AC-15.2: `another_tenants_index_and_unlisted_routes_are_refused` (same file).
- AC-15.3: `two_tenants_whose_names_collide_never_share_an_index` (same file; "x-_y" and "x.@y" share a Java hash and a sanitised suffix; the test first failed on a cache keyed by index only).
- AC-15.4: `a_warm_tenant_request_makes_the_requests_of_its_physical_twin` (same file, S3 emulator meter, one node). The two-node variant is not written; the tenant check is node-local and reads no shared state beyond the descriptor.
- AC-15.5: `the_capability_answers_follow_the_cluster_setting`; the PUT is not built.
- AC-15.6: the authorizer is unchanged and authorizes the original name; covered by the existing tenant refusal tests and `a_tenants_objects_are_its_own` (a read-only tenant's write is 403).
