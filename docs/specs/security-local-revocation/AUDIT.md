# Security compatibility audit, 2026-12-04

Baseline: `389a17011e50c0216e537c0d0ab271bbf74aa70e` (`origin/main`).
Target: OpenSearch 3.10.0, build `b9f09249b4a9922f0d0bc5bb8f62f90cf95e5eea`;
Security plugin 3.10.0.0, upstream tag commit
`45ba0787d56b0958c6ab39c984ed83f8ec064c8a`. See
[recording provenance](../../../fixtures/stock-plugins/README.md#security).
This is an implementation audit, not a claim of exhaustive stock parity or a
record that every pre-existing test has been rerun.

## Existing behavior

| Area | Implemented contract and evidence to inspect |
|---|---|
| Identity | Guard before routing; basic, namespaced JWT/backend-role identities, OIDC, LDAP and trusted certificate headers. Bounded verification/throttling and credential caches; roles are read from the current snapshot. `security-authn`, `security-complete`, node `security_authn`, `security_jwt`, `security_oidc`, `security_ldap`, `boot_security_cert` tests. |
| Actions and indices | Deny by default; explicit route/action table; missing rows require all_access. Wildcard-language coverage, bounded comma lists, built-in/stored action groups. Most body-carried-index workflows require broad permissions or check items in their handlers. `security-authz` and route enumeration tests. k-NN has a separate action table (`security_authz_knn.rs`) that this slice does not change. |
| Document and field restrictions | Search/count carry DLS; exclude-list FLS and plain masked names are supported. Incompatible scopes refuse rather than union away restrictions; routes unable to carry a restriction refuse. Node `boot_security_dls` and `boot_security_fls`, coordinator `security_dls`/`security_fls` tests. Action-specific document reads need the follow-up below. |
| Administration | Five bounded document sets; CRUD, lists, single/bulk PATCH, reserved built-ins, own-account password change, authinfo/permissionsinfo and cache flush. Stock recordings in `fixtures/compat/security` and `security-api`. Bulk PATCH validates first but is not atomic across documents. |
| Cache and restart | Lazy five-marker refresh, changed immutable bodies reused, local generation invalidation, one-second error backoff, no idle task. Snapshot age uses a monotonic clock; no snapshot on restart. This slice closes reuse of known-old local generations after failure. |
| Audit | Bounded local queue/sink with dropped-event counter, no S3 sink; denial logging and opt-in success events. `boot_security_audit` tests and ADR 0098. |

## Deliberate differences

- No per-request or per-index/tenant S3 polling. Normal remote propagation is one
  refresh interval; outage grace ends strictly before three intervals of snapshot
  age. Immediate stock cluster-cache invalidation is not promised.
- Policy sets are bounded operator configuration (1,000 documents per kind), not
  one record per tenant. JWT/backend-role mapping serves larger populations.
- Request names are authorized as written. Data wildcard expansion is refused;
  aliases do not cause a fresh target authorization lookup in the guard. This is
  not concrete-index resolution parity.
- Include-list FLS, unsupported mask syntax and unsafe/unrepresentable scopes
  grant nothing. Plain masked values use this project's salted BLAKE2b digest;
  references to hidden/masked fields are refused. No byte-identical stock masking
  claim is made.
- Authentication keys, provider settings, audit sink and static administrator are
  node configuration, not mutable stock securityconfig. Java Security's system
  index and these S3 policy sets are separate authorities; a mixed fleet needs
  explicit configuration management. Older binaries retain older fallback
  behavior until upgraded.

## Missing or broken behavior requiring independent slices

1. **Fixed here:** local failed reload can reuse revoked credentials/roles;
   uncertain/partial writes do not always invalidate. Tests and request budgets
   are in this spec's VERIFIED.md.
2. **Action-specific scopes:** explain/tv/mtv authorize one action but choose the
   read scope with search permissions. Different restrictions on those actions
   can be ignored. Carry the same action into scope selection, with negative API
   tests; this needs no new store read.
3. **Tenant isolation:** tenant headers check membership/read-only flags, but
   saved objects are not placed in isolated tenant namespaces. Reject unsupported
   named/private tenant selection explicitly until isolation exists. Do not
   describe the membership check as isolation. PR #1640 owns Dashboards login and
   tenancy-configuration routes; coordinate with it rather than overwrite it.
4. **Uncertain document PUT recovery:** `DocSet::put_counted` can delete fresh
   content after a marker swap returned an uncertain error, even if that marker
   committed. This slice refuses unreadable policy; it does not repair that
   pre-existing shared-store defect or claim automatic lost-PUT recovery.
5. **Further stock workflows:** broader body-carried-index grants, concrete alias
   resolution, additional authentication backends and stock audit sinks need
   explicit cost/scaling designs and fixtures before being called supported.
6. **Dashboards follow-up verified from pinned source:**
   [`DashboardsInfoAction`](https://github.com/opensearch-project/security/blob/45ba0787d56b0958c6ab39c984ed83f8ec064c8a/src/main/java/org/opensearch/security/rest/DashboardsInfoAction.java)
   declares GET and POST and returns `preferred_tenants` plus password-validation,
   resource-sharing and API-token capability fields. Main currently serves GET
   and omits those fields. The pinned
   [`MultiTenancyConfigApiAction`](https://github.com/opensearch-project/security/blob/45ba0787d56b0958c6ab39c984ed83f8ec064c8a/src/main/java/org/opensearch/security/dlic/rest/api/MultiTenancyConfigApiAction.java)
   also includes `preferred_tenants`. These are source-verified gaps, not new
   HTTP recordings or end-to-end Dashboards login evidence. Capability values
   must describe the node's actual policy, especially its weaker password
   policy and disabled multi-tenancy, rather than copy unsupported stock flags.

Open PRs checked at the initial baseline: #1640 (security Dashboards routes),
#1642 (request compression), #1643 (owner cache). #1640 then merged as
`3ef6a686d1500238af09eece0563ab601c1ff3aa`; this branch was rebased on it and
preserves those routes. Its stock response shapes and end-to-end Dashboards login
remain unverified. No open k-NN PR was returned; existing k-NN authorization
and the related model/training implementation are retained. Tests use only local
fixtures and the in-process emulator. No deployed endpoint or live policy was
read or changed.

Delivery baseline update: rebased onto main `28af1251` after the compression,
owner-cache, nested-pipeline and fan-out changes merged. No open PR was returned
by the delivery check. The independently reviewed `fix/security-action-scopes`
and `fix/security-tenant-refusals` branches address findings 2 and 3, including
explicit refusals for unfiltered corpus statistics and unisolated tenant names.
They do not repair the shared uncertain-PUT cleanup defect or claim a real
Dashboards login. Those are remaining work.
