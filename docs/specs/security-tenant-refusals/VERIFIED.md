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
new refusal is dependable; no live policy, service, deployment or merge was used.

Rebased unchanged onto main `28af1251` through the hook and action-scope
prerequisites; the reviewed diff was preserved.
