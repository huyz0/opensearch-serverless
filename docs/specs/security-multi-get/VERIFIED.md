# Multi-get security evidence

Focused fixture results below are edit feedback, not full-gate qualification.
Exact-head full-gate/hosted qualification is recorded in the PR and delivery
report; focused observations here do not replace it. The rebased server run
passed 11/11, including both slow real-alias tests, on 2026-12-05. Its first cost
measurement caught background publisher bytes; this isolated fixture now holds
the publisher interval at one hour, so the exact-zero sample measures reads.
Production settings and budget thresholds are unchanged.

- AC-1: `a_limited_multi_get_reader_keeps_order_missing_documents_and_source_selection` passed in `mget-expanded-v2` (10/10 focused server tests).
- AC-2: `a_denied_body_override_refuses_every_item_without_store_traffic` passed with exact zero warm requests and read/written bytes. `warm_direct_and_alias_batches_add_no_store_requests_or_bytes` passed using injected in-memory alias resolution (not the real descriptor alias GET) for one and 100 documents with all per-kind counters unchanged.
- AC-3: `a_multi_get_alias_and_its_target_need_permission_together` and `an_unverifiable_alias_cannot_disclose_members_or_release_a_partial_batch` passed (single and mixed batches, both orders, refresh enabled). The latter failed before the generic refusal. `complementary_alias_and_target_grants_from_two_snapshots_never_combine` and `a_resolved_alias_cannot_redirect_a_later_fetch_to_an_unchecked_target` passed in the request-stage fixture.
- AC-4: `another_actions_unrestricted_grant_cannot_remove_mget_restrictions`, `every_document_or_field_restriction_is_an_explicit_multi_get_refusal` and `all_access_does_not_erase_a_conflicting_field_scope` passed. DLS, FLS and masking refused without requests or bytes, including `_source:false`.
- AC-5: `the_resolution_fallback_refuses_identity_without_policy_and_keeps_security_off` directly checks the defensive resolution fallback with authenticated and Security-off HTTP requests. `a_local_permission_removal_refuses_a_previously_warm_multi_get`, `a_selected_tenant_removed_during_resolution_cannot_reach_a_document`, `an_unavailable_locally_revoked_snapshot_is_not_an_unfiltered_fallback`, `a_read_only_global_selection_allows_multi_get`, `a_missing_body_authorizer_refuses_an_identity_but_security_off_http_still_works` and `token_backend_roles_reach_multi_get_authorization` passed in focused runs.
- AC-6: `a_body_refusal_is_audited_without_credentials_query_or_body` checks parsed 403/501 event fields. `policy_unavailability_is_not_a_missing_privileges_audit_event` uses a FIFO sentinel to prove a body-policy 503 adds no missing-privileges event. Both passed in the 22-test follow-up run.

- AC-7: `the_maximum_batch_reserves_scratch_before_allocation_and_releases_it` failed before the reservation (200 instead of 429), then passed with the reservation in the nine-test `mget-memory-v3-green` run on 2026-12-05. A maximum batch returns 429 under pool pressure and 200 after pressure is released, with no retained reservation after either response.


## Real Dashboards workflow (2026-12-05)

Isolated fs-store fixture; no deployed service was probed. OpenSearch 3.10.0 and
Security 3.10.0.0 remain the pinned contract. Official Dashboards 3.10.0 image:
`opensearchproject/opensearch-dashboards@sha256:90e839fc7fb3ac80fbe87b0a08fe378ed9b7cb52fcbafa08840915f2b152bcf1`.
The ordinary all-features node binary SHA256 was
`6edc21da174e47dc78f72b80f6eca404f4fa7fda19ec94f43ac98485bc002c89`.
It contains product code reviewed at `b4a0730d`; clean fixture head
`e2f484d3` changes only tests and evidence. Later evidence-only commits do not
change that product source. The former `_meta` startup blocker was already
fixed by PR #1667 and is not reimplemented here.

Chromium/Playwright entered credentials as `ui_user`, mapped only to built-in
`kibana_user`, dismissed the standard onboarding dialog and reached
`/app/home#/` with “Welcome to OpenSearch Dashboards”. Three subsequent Home
reloads succeeded. The real client issued four bootstrap `POST /_mget`
requests, all HTTP 200; baseline main returned 403. No separate UI settings
request was observed, and no saved-object editing or complete UI parity is
claimed. An over-specific harness assertion expecting a separate settings
request failed after capturing the workflow; validation of the actual recorded
Home/bootstrap outcomes passed and retains the original capture and failure.

**Remaining limits:** optional UI `/api/v1/restapiinfo` and
`/api/dataconnections` probes return 400, corresponding to refused permissions
metadata/root information and an unimplemented query data-source route. The
browser records `Bad Request` for those probes; pre-login `Unauthorized` is
also retained. No permissions were broadened to suppress them. Stock OpenSearch
HTTP differential authorization recordings, saved-object CRUD and broader
Dashboards workflows remain unverified. Tenancy remains off in both node
capabilities and the Dashboards fixture.

## Measured cost windows

Provisional fs-store counts are metered through BlobStore, including node
housekeeping and authenticated metric scrapes. These are complete observed
windows, not attribution of every request to login or authorization.

| Window | GET | Range GET | PUT | LIST | DELETE | Read bytes | Written bytes |
|---|---:|---:|---:|---:|---:|---:|---:|
| Cold Dashboards startup/migration | 37 | 6 | 10 | 0 | 0 | 45,756 | 23,690 |
| First user login/onboarding | 46 | 5 | 11 | 0 | 0 | 62,770 | 31,708 |
| Home reload 1, initialization still settling | 21 | 4 | 2 | 4 | 1 | 24,961 | 645 |
| Home reload 2 | 14 | 0 | 0 | 0 | 0 | 663 | 0 |
| Home reload 3 | 21 | 0 | 0 | 0 | 0 | 832 | 0 |
| 10-second idle window | 9 | 2 | 2 | 0 | 0 | 821 | 645 |

HEAD and COPY were zero throughout these windows. Each warm reload made 13
GETs/663 read bytes attributed to `.kibana`, reflecting existing alias/metadata
reads in the complete UI flow. There is no claim of zero total UI traffic.
Both `.kibana` and `.kibana_1` made exactly zero requests and moved zero bytes
in the idle window; all idle traffic above was attributed to `_node`.

The separate deterministic authorization budget stays exactly zero warm
requests and bytes: `warm_multi_get_batches_add_no_policy_requests_or_bytes`
checks one versus 100 cached documents. The alias-specific zero measurement
uses injected in-memory resolution, not the real descriptor alias GET. Real
alias outcomes are tested separately through the supported alias APIs.
No new shared state exists: policy update fan-out, cold recovery and the safe
staleness bound remain SecurityState's existing contract, covered by the
security revocation and two-node snapshot/tenant/capability budget tests.

Raw source/binary manifests, request trace, metrics, screenshot, browser
capture and validation are in the delivery evidence for run
`run-20261205-045209-89b6d8`. Fixture credentials and the owned container were
removed after capture. No stock differential recording is claimed.


Mutation follow-up: the first local changed-line sweep of `39c0aa51` found a
surviving change to the resolution fallback's identity guard after eight other
mutations were resolved. That partial run was stopped, preserved and treated
as failed qualification. Direct fallback and negative audit regressions were
added; 22 selected context/HTTP tests passed with the original implementation.
Final mutation and exact-head gate results are tracked in the PR/delivery
report. No mutation exemption, budget threshold or production behavior changed.
