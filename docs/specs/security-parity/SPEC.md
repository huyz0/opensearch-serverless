# Security plugin parity

## Serves

The owner's ask (2026-12-07): close every gap between this node's security and the stock security plugin 3.10.0, as far as that does not conflict with the scalability and S3 request-cost rules. Follows [security-complete](../security-complete/SPEC.md); [ADR 0043](../../adr/0043-security-configuration-as-document-sets.md), [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md) and [ADR 0099](../../adr/0099-a-verified-client-certificate-reaches-the-server-in-a-header-only-the-edge-can-set.md) still hold unless a slice's own ADR changes them.

## Change

This file is the plan. Each slice below is one PR (or a few), with its own acceptance criteria added here when it starts, and an ADR where it makes a design choice (accepted after two independent reviews, a third on disagreement). The gaps come from a read of main on 2026-12-07 against stock's `config.yml`, REST handlers and the recordings in `fixtures/compat/security-api/`.

Every slice must hold these rules, and its section says how:

- **No request-path store read.** Security decisions use the in-memory snapshot ADR 0043 already reads. A slice that needs new stored data puts it where the existing refresh already reads, or states its share of the owner's state, metadata and settings budget (just under 1% of requests and CPU for all of them together, [meta-hint-relay](../meta-hint-relay/SPEC.md)), which must be zero on an idle node.
- **No request-path outbound call.** Directory, key and metadata fetches are background or bounded and cached, as ADR 0093 and ADR 0094 already do.
- **Requests scale with nodes and bytes.** Nothing grows with tenants, users, roles or documents per request. Wildcard index patterns stay refused (owner's decision, 2026-12-02); grants that need them resolve through aliases.
- **Bounded memory and CPU.** Every new cache, queue and parse has a limit, and its CPU cost per request is stated.

## Slices

| # | Content | Cost verdict |
|---|---|---|
| 1 | The plugin proxy stops forwarding a client's address headers (`X-Forwarded-For`, `Forwarded`, `X-Real-IP` and the common client-IP names; its own `X-Forwarded-Host` and `-Proto` replace the client's) and the documented proxy-identity headers (`x-proxy-*`), so a Java node cannot be handed a forged identity or address through this node. Deployment rule: a Java node must not list these nodes in `xff.internalProxies`, since they vouch for nothing until slice 3. | none |
| 2 | Missing management routes: `POST authinfo`, the `/_opendistro/_security` prefix for every security route, the deprecated singular routes (`api/user`, `api/actiongroup`), `PUT` of a whole collection, `DELETE api/cache/user/{name}`, `tenantinfo`, `api/certificates` (the edge's own certificates, read from its files), `api/permissions`. | none: same handlers, same snapshot |
| 3 | Trusted-proxy authentication (`proxy` and `extended-proxy`: `x-proxy-user`, `x-proxy-roles`, attribute headers) and the client address (`xff`). The node cannot see peer IPs, so stock's IP trust becomes the ADR 0099 channel: the edge (or an mTLS-verified proxy) proves itself, and the main listener strips the headers from anyone else. The plugin proxy then carries an identity this node verified to Java nodes over that same kind of channel, never by IP trust, and slice 1's blanket address drop becomes "forward the verified address". Anonymous authentication (`anonymous_auth_enabled`, the `opendistro_security_anonymous` user and backend role). | none; one header scan a request |
| 4 | Authorization breadth: per-item checks for `_bulk`, `_msearch`, `_mget`; plugin routes by their stock action names in place of `all_access`; aliases resolved for authorization through the alias read the route already makes (routing cache), never a second read; `do_not_fail_on_forbidden` dropping forbidden names from comma lists and aliases; system-index protection for plugin indices. | none for checks; an alias read only where the route already reads it |
| 5 | Field-level security: include lists, `*` and `?` patterns, `/regex/` entries, mixed lists as stock reads them, and union across roles in place of the "must be identical" refusal. | CPU only, bounded by source bytes |
| 6 | Masking: `::algorithm` (the stock list) and `::/regex/::replacement` entries, wildcard field names; whether a masked field may be queried (stock queries the real value) decided by the slice's ADR. | CPU only |
| 7 | Document-level security on every read route: `_msearch`, `_search` without an index (per resolved index), scroll and PIT (the filter carried in the id or view, MAC-signed so a client cannot edit it, its size bounded), suggest, knn, `terms` lookups (the lookup itself filtered), `_delete_by_query`; `${user.attrs.*}` and `${attr.*}` substitution from attributes the identity keeps. | none: filters travel in the request or its id |
| 8 | `config` as stored, editable configuration: ordered authentication domains with `order`, `challenge`, `skip_users`, several of one type; `do_not_fail_on_forbidden`, `multi_rolespan_enabled`, `filtered_alias_mode`; `PUT`/`PATCH securityconfig` when `plugins.security.restapi.allow_securityconfig_modification` is on; `GET securityconfig` answering what is enforced. `plugins.security.*` node settings that matter become persisted cluster settings (owner's settings rule, 2026-12-02): `restapi.roles_enabled`, `restapi.endpoints_disabled`, password regex and message, `allowlist`. Secrets stay environment. `auth_failure_listeners` configurable. | ADR must show zero added marker reads (one combined marker), or the bound inside the metadata budget |
| 9 | Audit parity: `PUT`/`PATCH audit` stored with slice 8's configuration; the stock categories and fields; the `internal_opensearch` sink through the doc sink (batched per node per window, nothing written in a window with no events, a per-window event cap that drops and counts beyond it so a failed-login flood cannot drive writes, and the ADR names how reader and coordinator nodes hand events to a writer and the segment rate this adds); `webhook` (background, bounded queue); compliance read/write history off by default as stock. | at most one batch per node per window, zero when idle |
| 10 | JWT: `jwt_header`, `jwt_url_parameter`, several key domains, `exp` optional when stock allows it; OIDC `sign_in_options` in `dashboardsinfo`. | none |
| 11 | LDAP: StartTLS, several hosts with failover, nested groups (bounded depth), `userrolename`/`memberOf`, `skip_users`, and the `ldap` authorization backend for identities from other domains (one cached directory search a login). Client certificates: the full DN as user name when no attribute is set, and certificate identities carried to Java nodes as in slice 3. | no store request; directory calls per cache-missing login |
| 12 | Kerberos (SPNEGO) as a native-tier plugin ([ADR 0080](../../adr/0080-one-plugin-system-three-tiers.md)), since it needs GSSAPI. | none |
| 13 | SAML: `POST api/authtoken` exchanging a signed assertion for a token, IdP metadata fetched in the background as OIDC keys are. | none on the request path |
| 14 | On-behalf-of tokens (`generateonbehalfoftoken`, stateless, cluster key) and API tokens (stored with the security documents, revocation by the snapshot, so it reaches every node within one refresh interval). | none added if stored in an existing set; else as slice 8 |
| 15 | Multitenancy isolation: `.kibana` rewritten to the tenant's index (`.kibana_<hash>_<tenant>`) per request, tenant indices made on first write (an idle tenant costs nothing; a tenant index not made yet is remembered, so a second Dashboards request for it makes no store read), `tenancy/config` `PUT`, private tenant on. | none per request after the first; one index per active tenant, and per active user with private tenants on, each costing nothing while idle |
| 16 | Remaining: `_upgrade_check`/`_upgrade_perform` (nothing to migrate), `api/ssl/{http,transport}/reloadcerts` (edge reload), `authinfo` `remote_address` from slice 3. | none |

Not planned, with reason: `transport_enabled`, `disable_intertransport_auth`, `nodesdn` and node DNs (no Java transport authentication here), the `.opendistro_security` index and `securityadmin.sh` (configuration lives in the object store, ADR 0043).

## Acceptance criteria

### Slice 1

- AC-1: a request under a proxied plugin prefix carrying `X-Proxy-User`, `X-Proxy-Roles`, `X-Proxy-Ext-Dept`, `X-Forwarded-For`, `Forwarded` and `X-Real-IP` reaches the upstream with none of them, and with exactly one `X-Forwarded-Host` and `X-Forwarded-Proto`, this node's, while `Authorization` and other headers still pass unchanged. Test: `a_request_reaches_the_upstream_whole_and_its_answer_comes_back` (crates/node/tests/plugin_proxy.rs, which now sends those headers).

### Slice 6 (masking)

- AC-2: a role whose `masked_fields` holds a wildcard field name, `field::SHA-224|256|384|512`, or `field::/regex/::replacement` with a regex that compiles within the limits grants the read and carries every entry; an empty field, an unknown algorithm (MD5), a malformed regex form or a regex that does not compile grants nothing. Test: `algorithm_regex_and_wildcard_masked_entries_grant_and_are_carried_whole` and `include_lists_mixed_lists_and_masked_fields_grant_nothing` (crates/coordinator/tests/it/security_fls.rs).
- AC-3: a request that names a masked field by its field part, a parent or child path of it, or a name a wildcard field could match is refused; the algorithm text is not a field. Test: `a_masked_entry_is_read_by_its_field_part` and `a_wildcard_masked_field_names_what_it_could_match` (crates/node/src/search_scope.rs).
- AC-4: a hit's value under a masked path is the hex of the named SHA-2 digest over the salt then the text, or the regex replacement of its text (numbers and booleans by their text, arrays element by element), and a wildcard field masks every path it matches. Test: `an_algorithm_a_regex_and_a_wildcard_mask_as_stock_entries_say` (crates/node/tests/server/boot_security_fls.rs) and `a_named_algorithm_hashes_the_salt_then_the_value`, `a_regex_entry_replaces_matches_in_the_text_and_leaves_the_rest`, `a_wildcard_field_name_masks_every_path_it_matches`, `an_entry_that_cannot_be_compiled_masks_by_the_default_digest_never_raw`, `the_first_entry_for_a_path_wins` (crates/reader/src/fetch/source_mask_tests.rs).
- AC-6: entries covering one path apply in order up to the first digest (a regex that finds nothing never exposes a value a later digest masks), a permission with more than 100 entries grants nothing, and a wildcard in the middle of a masked field (`a.*.c`) still makes its parents (`a`, `a.b`) refused as references. Test: `a_regex_that_finds_nothing_never_exposes_a_value_a_later_digest_masks` (source_mask_tests.rs), `more_masked_entries_than_the_bound_grant_nothing` (crates/coordinator/tests/it/security_fls.rs), `a_wildcard_in_the_middle_of_a_masked_field_still_names_its_parents` (search_scope.rs).
- AC-5: the entry grammar parses `field`, `field::ALGORITHM` (case and `-` ignored) and `field::/re/::text`, and refuses an empty field, an unknown algorithm, a missing closing marker and a pattern or replacement over 256 bytes. Test: the `mask` tests in crates/types/src/mask.rs.

Cost of slice 6 ([ADR 0136](../../adr/0136-masking-algorithms-and-regex-rules-compile-once-and-never-show-the-value.md)): CPU only (one regex compile per entry per request, then linear time in the source bytes); no store request; no switch.

## Test plan

Slice 1: the test fails on main because the proxy forwards every non-hop header and the client's `X-Forwarded-For` as sent.

## S3 request budget

Slice 1: unchanged (the proxy makes no store request). Each later slice states its own.

## Switch

Slice 1: none. Forwarding a forgeable identity or address has no upside, so there is nothing to switch.

## Risks

- A Java node that lists these nodes in `xff.internalProxies` used to read the client's `X-Forwarded-For` through them, and so did any proxy authentication behind them. Both stop: such a node now sees every proxied client as this node's address. An `ip` auth-failure listener there would block every client behind one node after one client's failures, a `hosts` role mapping matching node addresses would grant its role to every proxied client, and its audit loses the client address. The deployment rule above (never list these nodes as internal proxies) avoids all three; slice 3 brings a verified address back.
- Stock lets operators rename the remote-IP and proxy headers. The proxy identity is safe whatever its name, because stock trusts it only once the remote-IP header from a listed proxy is present, and the common names of that header are dropped. A renamed remote-IP header outside the dropped list would reopen it, which is why the deployment rule is the real control and the list is defence in depth.
