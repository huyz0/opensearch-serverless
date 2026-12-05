# Pinned Dashboards capabilities: evidence

- AC-1: `both_information_methods_report_the_exact_pinned_shape_and_real_capabilities` failed before implementation at POST 405. It checks both methods, both caller classes, the fifteen fields and 401. `information_preserves_token_identity_without_advertising_redirects` checks JWT identity; `identity_and_password_pattern_are_encoded_as_json_strings` checks escaping privately. An initial fixture incorrectly tried a forbidden quote in a stored username and was corrected without changing name validation.
- AC-2: `tenancy_and_information_reads_cannot_accept_policy_changes` initially failed at four keys versus five; the first implemented run passed the five-key/admin/body/write-refusal checks. Existing `the_tenancy_answers_agree_with_the_security_config` still covers the original tenancy constants.
- AC-3: `password_capabilities_match_the_servers_unicode_minimum` passed ASCII, astral and newline boundaries through the supported internal-users API. The actual response from the escaping unit passed a twenty-case ECMAScript no-flags RegExp corpus, including surrogate pairs, lone-surrogate rejection, CR/LF, U+2028/U+2029, combining characters and a 10,000-character string. Node remains a separate manual check, not a Rust-test dependency.
- AC-4: `metadata_reads_and_refusals_cost_no_warm_requests_on_two_nodes` initially failed at missing POST 405, then passed exact zero warm requests and unchanged read/written bytes on two HTTP nodes sharing an emulator. The first empty-policy read costs five markers, with no LIST; advancing both clocks 100 intervals without traffic adds no requests. No shared-state mechanism changes.

## Baselines and source verification

Security 3.10.0.0 commit `45ba0787d56b0958c6ab39c984ed83f8ec064c8a`:
[DashboardsInfoAction](https://github.com/opensearch-project/security/blob/45ba0787d56b0958c6ab39c984ed83f8ec064c8a/src/main/java/org/opensearch/security/rest/DashboardsInfoAction.java)
and [MultiTenancyConfigApiAction](https://github.com/opensearch-project/security/blob/45ba0787d56b0958c6ab39c984ed83f8ec064c8a/src/main/java/org/opensearch/security/dlic/rest/api/MultiTenancyConfigApiAction.java)
were fetched and checked. Matching SecurityDashboards plugin 3.10.0.0 commit
`1fc47a4af335a57d5ac847296deed992ca371972` declares Dashboards 3.10.0 in package.json;
its SecurityClient authenticates through authinfo and calls dashboardsinfo.
These are source-verified shapes, not new stock HTTP differential recordings.

## Historical slice validation

`cargo llvm-cov nextest --no-report --test-threads 4 -p oss-node --all-features --test server -E 'test(security_)'` passed all 153 security tests. The private escaping/rendering unit also passed. The additional full-node POST authorization smoke passed for a user with no index/admin grants, with missing credentials 401 and tenancy-config 403. `scripts/gate.sh --no-coverage` passed both clippy configurations, all seven role builds, tree checks and rustdoc. That historical slice run did not measure full-workspace coverage. Two independent security/quality reviews accepted the ADR amendment; their fixture finding was corrected without changing production name validation.

## Official-image startup result

The later bounded pass successfully pulled the official
`opensearchproject/opensearch-dashboards:3.10.0` image, registry digest
`sha256:90e839fc7fb3ac80fbe87b0a08fe378ed9b7cb52fcbafa08840915f2b152bcf1`.
Its package metadata confirmed Dashboards 3.10.0 and Security Dashboards
3.10.0.0. The earlier archive HEAD 403 did not establish that official
artifacts were unavailable.

The real runtime started with Security enabled and multi-tenancy off against
the unchanged combined tree e5feafe0 over an isolated temporary filesystem
store. It reached saved-object migration, then failed creating `.kibana_1` with
HTTP 400 `mapper_parsing_exception: root option [_meta]` and exited 1 before
login became available. Actual browser login and the end-to-end UI S3 budget
remain unverified. No migration/version check, Security control or mapping
response was changed to turn this failure into a login claim.

The delivery evidence retains `final-verification-pass.md`,
`logs/final-dashboards-startup.log` and `logs/final-dashboards-state.json` under
`/workspace/security-delivery`. The isolated container/backend were cleaned up.
The earlier scoped two-node metadata budget is zero warm requests/read bytes/
written bytes; it is not a UI budget. The same historical combined tree passed
181 Security API tests; this is distinct from qualifying a new publication head.

## Publication qualification

Historical combined tree e5feafe0, with exact paging prerequisite
5dc934d94f234fe2ab8359fa8c9d22a7b494febd, passed the complete local gate:
9,719 tests, 88 existing skips and 95.14% overall line coverage against the
unchanged 95% floor. All six paging-cost cases passed. The prerequisite then
landed on main as 6bb10af2; this result qualified that disposable combined tree.

The later clean combined tree e67e48df passed all 191 Security API regressions
without retry, including plugin refusals, read-context and tenant revalidation,
revocation, capabilities and their scoped request/byte budgets. This was a
focused API run rather than a new full-workspace coverage measurement. The
plugin and read-context follow-ups have since been independently qualified and
merged. The delivery PR records this rebased slice's exact-head full local gate,
hosted CI and automatic review after execution. No assertion, cost budget,
coverage floor, hook or migration check is bypassed. The actual UI login and
end-to-end UI budget remain unverified for the startup failure recorded above.


Follow-up 2026-12-05: [security-multi-get evidence](../security-multi-get/VERIFIED.md) records the official image reaching Home as a nonadministrator, actual bootstrap reads and complete measured cost windows. The optional API errors and unverified broader workflows remain explicit there.
