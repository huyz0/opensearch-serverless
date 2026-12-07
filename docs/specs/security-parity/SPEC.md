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

### Slice 8 ([ADR 0170](../../adr/0170-stored-security-config-and-persisted-security-settings.md))

- AC-2: with nothing stored, every authentication domain the node has stays on and `GET securityconfig` answers what it did before. Test: `nothing_stored_leaves_every_domain_on` (crates/coordinator/tests/stored_config.rs).
- AC-3: `PUT securityconfig/config` and `PATCH securityconfig` answer stock's 403 and read nothing while `plugins.security.restapi.allow_securityconfig_modification` is not `true`; with it on a valid body is stored in `security/settings/` and answered `'config' updated.`. Tests: `a_write_is_refused_until_the_cluster_setting_allows_it`, `a_stored_authc_turns_on_only_the_kinds_it_lists_enabled`, `skip_users_are_never_authenticated_by_the_domain`.
- AC-4: a body the plugin would refuse (not JSON, an unknown key, a bad type, an authenticator type this server does not provide, an `order` out of range) is a 400 and stores nothing. Tests: `what_the_plugin_would_refuse_is_refused`, `a_body_the_plugin_would_refuse_stores_nothing`.
- AC-5: the static administrator signs in whatever is stored, including when the stored configuration switches the basic domain off for every other user. Test: `the_static_administrator_signs_in_whatever_is_stored`.
- AC-6: `GET securityconfig` answers what is enforced (the stored switches over the node's own domains, a domain the document omits listed switched off), and `PATCH` edits that answer. Tests: `the_answer_is_what_is_enforced`, `the_answer_is_what_is_enforced_and_a_patch_edits_it`.
- AC-7: a stored document that does not check is ignored on read: the node serves the defaults and the other five sets still load. Tests: `a_stored_document_that_does_not_check_serves_the_defaults`, `a_stored_document_that_does_not_check_leaves_the_node_serving_the_defaults`.
- AC-8: `plugins.security.restapi.roles_enabled`, `endpoints_disabled.<role>.<ENDPOINT>`, `password.validation_regex` and `password.validation_error_message` are read from the cluster register (lists included) and take effect without a restart; the static administrator is never refused by them and the `securityconfig` endpoints can never be disabled. Tests: `the_settings_are_read_from_the_register`, `a_rule_that_is_not_a_regex_is_not_put_in_force`, `roles_enabled_opens_the_management_api_to_the_roles_it_lists`, `the_password_rule_and_its_message_apply_to_internal_users`, `a_disabled_endpoint_refuses_the_role_but_never_the_static_administrator`.
- AC-9: reading the stored configuration costs one marker GET an interval on a serving node (six in all with the other five sets) and nothing between refreshes or idle. Test: `reading_the_stored_configuration_costs_one_marker_an_interval_and_none_between`.
- AC-40: `GET/PUT/PATCH _plugins/_security/api/audit` read and store the plugin's `audit` document (stock's recorded shape, 13 keys) in `security/settings/`; categories, ignored users and requests, and the layer switches change what is logged without a restart. A body the plugin would refuse is a 400 and stores nothing. Tests: `a_stored_configuration_switches_categories_and_users_without_a_restart`, `a_body_the_plugin_would_refuse_changes_nothing_and_a_patch_edits`, `what_the_plugin_would_refuse_is_refused`.
- AC-41: a change of the audit configuration is always recorded (`AUDIT_CONFIG_CHANGED`), even when it switches auditing off; an `Authorization` header the server cannot read is `BAD_HEADERS`. Tests: `a_change_is_on_record_even_when_it_switches_auditing_off`, `an_authorization_header_the_server_cannot_read_is_a_bad_header`.
- AC-42: the `internal_opensearch` sink is off by default; when on it writes one batch a window (default 60 s) to the day's `security-auditlog-YYYY.MM.DD` index through the doc sink, so requests scale with windows and not events. Tests: `the_index_sink_is_off_by_default_and_writes_one_batch_a_window_when_on`, `a_window_goes_to_the_days_index_as_one_call`, `the_day_is_the_utc_calendar_day`.
- AC-43: a window holds at most 1000 events and at most 50 of FAILED_LOGIN and BAD_HEADERS, so a login flood cannot crowd out other events; what is dropped is summarised and counted, and a refused write or missing sink is counted, not silent. Tests: `a_failed_login_flood_is_capped_and_cannot_crowd_out_other_events`, `the_window_never_holds_more_than_its_cap`, `a_refused_write_and_a_missing_sink_are_counted_not_silent`.
- AC-44: the webhook sink posts one array a window to a URL from the cluster setting, https by default, without redirects, with a bounded queue, and never connects to a private, loopback or link-local address unless asked. Tests: `the_webhook_posts_one_array_a_window_and_never_reaches_a_private_address_unasked`, `only_public_addresses_are_public`, `an_address_is_https_without_credentials_and_bounded`.

Not in slice 8, moved on: the `allowlist` gate and enforcing `do_not_fail_on_forbidden` and `filtered_alias_mode` (the authorization slice), `auth_failure_listeners` enforcement, several domains of one kind.

### Slice 14 ([ADR 0172](../../adr/0172-on-behalf-of-and-api-tokens.md))

- AC-45: `POST generateonbehalfoftoken` by a signed-in user answers a token that acts as that user with the backend roles it was minted with; the lifetime defaults to 300 s and is 1 to 600 s. Tests: `an_on_behalf_of_token_acts_as_the_user_with_the_roles_it_was_minted_with`, `the_lifetime_is_bounded_and_defaults_to_five_minutes`.
- AC-46: a token signed with another key, or altered, is refused; the previous key still verifies while it is named; a key under 64 bytes or not base64 stops the node at start. Tests: `a_token_signed_with_another_key_or_altered_is_refused_and_a_previous_key_still_works`, `a_key_that_is_too_short_or_not_base64_is_refused_at_start`.
- AC-47: a token cannot mint a token, and the static administrator, who has no backend roles, is told so. Test: `a_token_cannot_mint_a_token_and_the_static_administrator_has_nothing_to_delegate`.
- AC-48: `plugins.security.authcz.on_behalf_of.enabled=false` stops minting and accepting at the next register read, without a restart; with no key the endpoint answers 400. Tests: `the_cluster_setting_switches_on_behalf_of_tokens_off_live`, `without_a_key_the_endpoint_is_not_enabled`.
- AC-49: `POST apitokens` answers the token once; it acts with its roles on every node; the store holds only the hash; the list shows no secret or hash; a wrong secret, an unknown id and an expired token are refused. Tests: `an_api_token_is_shown_once_and_acts_with_its_roles_on_every_request`, `a_wrong_secret_an_unknown_id_and_an_expired_token_are_refused`.
- AC-50: `DELETE apitokens/{id}` revokes at once on the node that served it and within one refresh interval elsewhere; only administrators manage tokens; a token cannot hold administrator access. Tests: `revoking_a_token_ends_it_and_a_second_revoke_finds_nothing`, `only_an_administrator_manages_tokens_and_a_token_cannot_carry_administrator_access`.
- AC-51: stock's permission lists are refused rather than ignored; failed API-token attempts are throttled by the token's id and never lock out another token's holder. Tests: `what_stock_sends_that_this_server_would_ignore_is_refused`, `bad_tokens_throttle_by_their_id_and_never_lock_out_another_tokens_holder`.
- AC-52: presenting a token makes no store request, and thirty stored tokens add no marker to a refresh (six GETs, as before). Test: `tokens_cost_no_request_to_present_and_no_more_than_one_marker_to_refresh`.

Not in slice 14: stock's permission-list tokens (needs an authorizer change, a follow-up for the authorization thread), `last_used`, `typ`-based separation (the issuer and audience separate the two token kinds).

## Test plan

Slice 8: each test fails before the change, because `security/settings/` and the settings do not exist. Slice 1: the test fails on main because the proxy forwards every non-hop header and the client's `X-Forwarded-For` as sent.

## S3 request budget

Slice 1: unchanged (the proxy makes no store request). Slice 8: one more marker GET an interval on a node serving requests (five to six), none idle, a document GET only when the marker moved; `plugins.security.*` ride the register read that already runs (no request). Each later slice states its own.

## Switch

Slice 8: the stored configuration is read unless `OSS_SECURITY_IGNORE_STORED_CONFIG` is set (recovery); a node built without it reads five sets, which the existing tests pin; writing it is off until `allow_securityconfig_modification` is true. Slice 1: none. Forwarding a forgeable identity or address has no upside, so there is nothing to switch.

## Risks

- A Java node that lists these nodes in `xff.internalProxies` used to read the client's `X-Forwarded-For` through them, and so did any proxy authentication behind them. Both stop: such a node now sees every proxied client as this node's address. An `ip` auth-failure listener there would block every client behind one node after one client's failures, a `hosts` role mapping matching node addresses would grant its role to every proxied client, and its audit loses the client address. The deployment rule above (never list these nodes as internal proxies) avoids all three; slice 3 brings a verified address back.
- Stock lets operators rename the remote-IP and proxy headers. The proxy identity is safe whatever its name, because stock trusts it only once the remote-IP header from a listed proxy is present, and the common names of that header are dropped. A renamed remote-IP header outside the dropped list would reopen it, which is why the deployment rule is the real control and the list is defence in depth.
