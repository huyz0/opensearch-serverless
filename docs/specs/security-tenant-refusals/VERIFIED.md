# Tenant refusals: evidence

- AC-1: Before the production change, `two_nodes_refuse_nonisolated_tenants_without_warm_store_requests` failed at named selection 200 versus expected 501. Its final contract checks typed unsupported errors on security, data and unrouted paths, including administrators. `a_read_only_global_tenant_refuses_an_alias_to_saved_objects` additionally tries named/private saved-object PUTs, with an administrator GET verifying no document was written.
- AC-2: The two-node test covers ungranted 403, duplicate 400, missing/wrong credentials 401, and all four granted global spellings. `a_username_equal_to_global_does_not_grant_or_upgrade_the_shared_tenant` uses a full booted node: no explicit shared grant is 403; a read-only role permits selection but refuses a write, and private aliases are 501. The node unit test also checks static admin behavior for the collision. No-header and authinfo tests retain the supported subset.
- AC-3: Before the change, the alias-write test failed at 201 versus expected 403. The final test checks the refusal and absence of the underlying document. `a_read_only_global_tenant_refuses_index_writes` covers direct paths, wildcard/comma expressions, bulk, delete-by-query and ordinary indices, while retaining POST search/count, metadata/mapping GET and POST analysis/validation.
- AC-4: `two_nodes_refuse_nonisolated_tenants_without_warm_store_requests` checks `security.tenant_refusal.warm.requests`, an exact-zero budget over two HTTP nodes sharing one emulator. The same test asserts unchanged read/written bytes and no LIST. No new store operation, timer, cache or shared-state format exists.

## Validation

`cargo test -p oss-node --features writer,coordinator --test server security_`
passed 162 tests, 0 failed, including the merged Dashboards routes, all 16
action-scope regressions, the tenant refusals and the new audit regression.
`an_unsupported_tenant_is_audited_without_credentials` verifies category,
identity, status 501 and absence of credentials.
`cargo test -p oss-node --features writer,coordinator --lib security_tenant`
passed all four unit tests. The normal pre-commit hook passed formatting and
all tree checks. Final combined-stack gate evidence is reported in the delivery
report, without skipping tests or lowering coverage.
The initial command omitted writer support and failed to compile the server
harness; it is not counted as security validation. No stock differential
recording or end-to-end Dashboards login is claimed for this deliberate refusal.

Two independent security/quality reviews accepted the ADR 0100 amendment. Their
findings led to the explicit shared-global accessor, full-node collision/write
regressions and metadata-read exemptions. The older tenant spec and public
compatibility contract are updated. All serving nodes must upgrade before the
new refusal is dependable; no live policy, service or deployment was used for the fixtures.

Rebased unchanged onto main `28af1251` through the hook and action-scope
prerequisites; the reviewed diff was preserved.

## Admission and authorization snapshot changes

- AC-5: The two HTTP regressions in `crates/node/tests/server/security_tenant_recheck.rs` remove only the selected
global tenant grant through the supported management API after real guard
admission and before the real route authorizer runs. The independent index-write
grant remains. On the original tenant slice plus the tests alone, both fail:
the index write returns 201 and the Open information route returns 200, each
instead of 403. A clean-rebuilt fixed run passes both, never runs the handler,
and pins zero additional warm requests, read bytes and written bytes during
revalidation. No-tenant requests retain their independent permission.

The same focused run passes all 17 tenant/audit HTTP tests, including the
existing two-node warm-budget and unsupported-tenant audit regressions. This is
not a full gate or a new stock recording. Two independent reviews accepted the
revalidation and shared refusal rendering without findings. The final rebased
slice's full gate and hosted review evidence are recorded in its delivery PR.

## Publication qualification

The reviewed combined Security tree `e5feafe0`, with exact paging prerequisite
`5dc934d94f234fe2ab8359fa8c9d22a7b494febd`, passed the complete local gate:
9,719 tests passed, 88 existing skips, and 95.14% overall line coverage against
the unchanged 95% floor. All six paging-cost cases passed. That result qualified
the disposable combined tree; it was not a separate gate of each original
branch. PR #1646 subsequently landed on main as `6bb10af2`. The delivery PR
records this slice's rebased exact-head local gate, hosted CI and review results.
No test, cost budget, threshold or hook is bypassed.
