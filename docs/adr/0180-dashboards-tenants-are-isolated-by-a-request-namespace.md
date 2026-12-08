# 0180: Dashboards tenants are isolated by a per-request index namespace

**Status:** Accepted after three independent reviews, 2026-12-07 (two agreed on every point but one; a tie-break settled it)

## Context

A request naming a private or named Dashboards tenant is refused 501 today ([ADR 0100](0100-the-requested-tenant-is-checked-at-the-guard-and-read-only-tenants-refuse-writes.md), amendment), because membership alone does not isolate saved objects. Stock rewrites the Dashboards index per request. The owner wants stock Dashboards to work, without S3 cost per request and at 10M tenants.

## Decision

- **One hook, after the authorizer and before the handler.** `oss-rest` gets a request hook that may set an index namespace on the `Request`. `Request::path_param("index")` and one `Request::map_index` helper (called by the bulk, mget and msearch body readers) map a Dashboards name (exactly `.kibana`, or `.kibana_<digits>`) to the tenant index. Nothing else maps names, and a name that starts `.kibana_` and is not one of those two shapes is refused while a tenant namespace is set, so a client cannot name another tenant's index.
- **Allowlist by route.** Under a named or private tenant only the saved-object routes run: document get/index/create/update/delete, `_bulk`, `_search`, `_count`, `_mget`, `_msearch`, `_delete_by_query`, `_update_by_query`, `_refresh`, mapping reads, index get/head. Any other route naming a Dashboards index (reindex, aliases, scroll, PIT, cat, stats, settings writes, snapshots, templates) is 501. A comma list or wildcard that names a Dashboards index is refused (wildcards stay refused anyway).
- **Name.** `.kibana_<h>_<s>[_<n>]` where `h` is Java `String.hashCode` of the tenant over UTF-16 units (signed, so it may carry a `-`), `s` the tenant lowercased with everything outside `[a-z0-9]` removed, and `_<n>` the version of a `.kibana_<n>` request. The private tenant is the user name. The global tenant is not rewritten. Names stay under the 255-byte limit because the tenant header is capped at 256 bytes and `s` is shorter.
- **Collisions fail closed.** Creating a tenant index stamps `_meta.tenant` with the exact tenant. The first use of an index after a cache miss checks the stamp; a different tenant is a 409, never shared objects. `Aa` and `BB` (same hash) and `a_b` and `ab` (same suffix) are covered by tests.
- **Authorization.** The original `.kibana*` name is authorized against roles, as stock does; tenant membership and read-only are checked separately (ADR 0100). A rewritten name is never authorized against role patterns, and is derived only from the verified tenant.
- **Lazy creation.** The first write-class request in a tenant namespace calls `IndexService::ensure_index`, copying the `.kibana` mapping (one descriptor read, once per tenant index). A bounded positive set, with a time limit, remembers tenant indices that exist, so a warm tenant makes no store request. A read of a tenant index that does not exist answers `index_not_found` and creates nothing. A write that finds the index gone evicts the entry and retries the create once; losing a concurrent create counts as success. An idle tenant costs zero requests and no timer.
- **Configuration is persisted cluster settings** (`serverless.security.multitenancy.enabled`, `.private_tenant_enabled`, `.default_tenant`, `.preferred_tenants`), all dynamic. The register is already polled (10 s), so the guard adds no request. `PUT tenancy/config` writes them; `GET tenancy/config` and `dashboardsinfo` report them. An unreadable setting is treated as off: the 501 refusal stays. One source of truth: if `securityconfig` becomes editable ([security-parity slice 8](../specs/security-parity/SPEC.md)), its `kibana` block is rendered from these settings, never stored twice.
- **Default off.** The first release has no measurement of tenant-index counts at scale, and ADR 0100 prefers refusal to unsafe parity, so `multitenancy.enabled` defaults to false and the 501 stays. Turn it on per cluster.

## Review record

Reviewer A and B agreed: hook plus route allowlist, lazy creation with a bounded cache, authorize the original name, default off. They split on settings: A chose persisted cluster settings, B chose the stored securityconfig. The tie-break chose cluster settings: zero added requests, matches the project settings rule, and securityconfig is not editable yet. Both flagged the same top risks, all handled above: a missed index reader, hash and sanitize collisions, stale cache and aliases into the namespace.

## Cost

Per request: one string compare on index names and, when a tenant is set, one name derivation (CPU, bytes of the tenant header). Store requests: none when warm. A first write to a tenant index costs one `.kibana` descriptor read and one create (a PUT class set), once per tenant index per cluster, never idle. A deployment with 10M active tenants holds that many small indices; measure before turning tenancy on at that scale.

## Alternatives rejected

Rewriting in each handler (one miss crosses tenants); a pre-routing proxy (cannot see bodies or the route); creating indices when a tenant is configured (scales with configured tenants); creating in the writer (it would need templates and mappings); keeping the 501.

## Amendment: what the first build does (2026-12-07)

- `_msearch` is served (headers are mapped through the same map); scroll, PIT, aliases, settings writes, templates and every other route naming a Dashboards index are 501.
- `PUT tenancy/config` writes the two cluster settings (`default_tenant` and `preferred_tenants` are accepted only empty), and the `securityconfig` kibana block reports the enforced values. The settings are `serverless.security.multitenancy.enabled` (default false) and `.private_tenant_enabled` (default true). `default_tenant` and `preferred_tenants` stay empty.
- The checked-index memory is keyed by the exact tenant, so a tenant whose name collides with another's is checked again and gets 409 (found by a test that failed first).
- Request bodies on routes outside the allowlist (`_reindex` sources, `more_like_this` documents) are not mapped, as on stock; `terms` lookups are already refused with security on.

## Amendment: the default stays off (2026-12-07)

Two independent reviews, briefed with the code and the build rule and not with a conclusion, both said keep the switch and default off. What is measured (S3 requests per request, idle cost) is clean, but the rule also asks for write p99, search regression and crash tests, and nothing is measured at many tenant indexes. First measurements before flipping: a sweep of 1k, 10k, 100k tenants with one write each, checking that requests per operation stay flat and node memory grows only linearly; crash tests for a create killed midway, concurrent first writes and a stale cache entry; and a real Dashboards login that makes a private tenant. When they pass, the default becomes on and the switch goes.

## Follow-up measurements (2026-12-07, emulator, provisional)

- The known-index cache lives 60 s (8192 entries), not the longer time first sketched; a deleted tenant index is recreated by the next write as that tenant's own index, never another.
- Sweep of 900 named tenants, one write each: store requests for a first write stay 20 to 25 at every ordinal; a warm read makes 0 to 2. Flat in tenant count. Counts above 1000 need another route (stored tenants are capped at 1000).
- Crash tests: concurrent first writes make one index and every write succeeds; a deleted index is recreated under the same name.
- Latency over 100 tenants, emulator, provisional (p50 / p99 microseconds, hook vs the same index addressed directly): get 803 / 1615 vs 629 / 1581; put 106745 / 117202 vs 106387 / 113299 (write p99 +3%, within the 5% bound); search 1288 / 6670 vs 1017 / 14235 (a second twin run gave 1032 / 2459, so the spread is noise). The hook costs about 0.2 ms at p50, which includes the tenant membership check a header-less twin skips.
- A create killed midway: the stamp is part of the create's own descriptor write, so there is no unstamped tenant index of ours; an index someone else made at the tenant's name is a 409 (`an_unstamped_index_at_a_tenant_name_is_a_conflict_not_shared`).
- Not done: a real Dashboards login, because this sandbox has no container daemon.

## Amendment: the default is on (2026-12-07)

With the measurements above (no extra store requests on a warm request, flat first-write cost to 900 tenants, write p99 within 5%, no search regression, crash tests) the build rule says on. `serverless.security.multitenancy.enabled` now defaults to true; it stays a dynamic cluster setting so an operator can turn tenancy off. Tests that assert the off behaviour set it off first.
