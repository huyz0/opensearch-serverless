# Security plugin, complete and native

## Serves

The "Security (config, authn, authz)" row of [java-dependencies](../../java-dependencies.md): every part of the stock security plugin the serverless scope needs, native, with no Java in the runtime path (Java stays a test oracle and a comparison rig). Builds on [security-config](../security-config/SPEC.md), [security-authn](../security-authn/SPEC.md), [security-authz](../security-authz/SPEC.md) and [ADR 0043](../../adr/0043-security-configuration-as-document-sets.md). Where a part is a separate backend (JWT, OIDC, LDAP), it is a native-tier plugin under [ADR 0080](../../adr/0080-one-plugin-system-three-tiers.md) only if it needs a library the node should not link; otherwise it is a module of the node.

## Slices

Each slice is one PR with its own acceptance criteria below (added when the slice starts), and each security-sensitive one waits for the owner's go before merge.

| Slice | Content | State |
|---|---|---|
| 1 | Management API completeness: list form (`GET` with no name) and `PATCH` (one document, and the bulk form) for the five kinds | this change |
| 2 | Built-in documents: the stock static roles, action groups and `global_tenant` and the reserved roles of the default configuration, shipped as data (`builtin.json`, the recorded lists), listed and read with their flags, changes refused with the recorded 403 | this change |
| 3 | `securityconfig` (the effective configuration, read only), the routes stock keeps closed (`allowlist`, `ssl/certs`, changing `securityconfig`), `permissionsinfo`, the cache flush | this change |
| 4 | The `account` API (`GET`/`PUT /_plugins/_security/api/account`); `whoami`, `health` and `nodesdn` have no handler on stock 3.10.0 and none here | this change |
| 5 | JWT authentication with a static key (HS, RS and ES), subject and roles keys, the `Authorization` header; `jwks_uri` is slice 6's fetcher ([ADR 0091](../../adr/0091-jwt-authentication-carries-an-identity-with-backend-roles.md)) | this change |
| 6 | OIDC (discovery document and JWKS fetched by the node, cached, bounded) ([ADR 0093](../../adr/0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md)) | this change |
| 7 | LDAP and client-certificate authentication (the LDAP client is the native-tier question) | |
| 8 | Document-level and field-level security, field masking | |
| 9 | Audit log (categories, sinks, bounded queue, no request on the request path) | |
| 10 | Dashboards multi-tenancy (tenant selection, `securitytenant` header) | |

SAML is not planned: it needs a browser redirect flow only Dashboards drives. Raise it if wanted.

## Slice 1: list form and PATCH (sections below)

## Slice 2: built-in documents

The recording (`fixtures/compat/security-api/security-api.json`) lists, beside stored documents, 57 roles, 26 action groups and `global_tenant` that the stock node ships: the plugin builds in ten roles, the action groups and `global_tenant` (`static: true`), and its default configuration adds 47 more roles (`reserved: true`). All are shipped here as `builtin.json` in `oss-coordinator`, taken from that list, listed and read with their flags, refused on `PUT`, `PATCH` and `DELETE` (`403`, `Resource 'x' is static.` or `is reserved.`), and the reserved roles also feed authorization (so a mapping to `alerting_full_access` grants what the plugin grants). A bulk patch naming one is refused whole.

Not shipped on purpose: the default configuration's demo users (`admin`, `kibanaserver`, ...), their role mappings and `admin_tenant`: they carry well-known credentials and are installer demo data, not part of the plugin. `hidden` stays `false` (no shipped document is hidden). The list answer is in name order, not the plugin's hash order. A stored document that shares a shipped name is not shown (the shipped one wins, as in authorization).

## Slice 3: configuration and information routes

`GET /_plugins/_security/api/securityconfig` answers the configuration this node enforces in the recorded shape: HTTP basic against the internal users is the one authentication domain, nothing authorizes beyond roles, tenancy is off. Slices that add an authentication backend (JWT, OIDC, LDAP) add their domain to it; the configuration is code, not a stored document, so there is nothing to keep in step across nodes. `PUT /securityconfig/config`, `PATCH /securityconfig`, `GET` and `PUT /allowlist` and `GET /ssl/certs` answer the recorded `403 Access denied` that stock answers by default (`restapi.allow_securityconfig_modification` off). `GET /permissionsinfo` names the caller as recorded. `DELETE /cache` answers `Cache flushed successfully.` and makes the next request read the document sets again. All are administrator-only, and none makes a store request of its own. `GET /audit` and its changes belong to the audit slice; `whoami`, `health` and `nodesdn` have no handler on stock 3.10.0 and none here.

## Slice 4: the account API

`GET /_plugins/_security/api/account` answers the caller as recorded: `user_name`, `is_reserved` (true for the static administrator only), `is_hidden`, `is_internal_user`, `user_requested_tenant`, `backend_roles`, `custom_attribute_names` (`attr.internal.<name>`), `tenants` and `roles`. `PUT` with `{"current_password","password"}` changes the caller's own password: a current password that does not verify is `400 Could not validate your current password.`, a weak new one is the recorded weak-password `400`, success is `'<name>' updated.` and the next request reads the new hash. The static administrator's password is not stored, so its change is `403 Resource '<name>' is reserved.`. A body that is not an object with both strings is `400` (not recorded; the plugin's wording is not captured). Open to every authenticated user and only about the caller, so it needs no administrator role. A change costs what a replacing `PUT` of a user costs, and a read costs nothing beyond the snapshot. `authinfo` is unchanged: its `remote_address` and verbose size fields are not reproduced (the sizes are Java object sizes).

## Slice 5: JWT authentication

A request with a valid signed token is authenticated as the token's subject, with the token's roles claim as its backend roles, which the role mappings turn into roles ([ADR 0091](../../adr/0091-jwt-authentication-carries-an-identity-with-backend-roles.md)). The domain is configured by node settings: `OSS_SECURITY_JWT_KEY` (an HMAC secret, base64, or a PEM public key), `OSS_SECURITY_JWT_PUBLIC_KEY` (a PEM), the `Authorization: Bearer` header only, `OSS_SECURITY_JWT_SUBJECT_KEY` (`sub`), `OSS_SECURITY_JWT_ROLES_KEY` (none), `OSS_SECURITY_JWT_ISSUER`, `OSS_SECURITY_JWT_AUDIENCE`, `OSS_SECURITY_JWT_SKEW_SECONDS` (30) and `OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS`. With no key set there is no JWT domain and nothing changes. The key fixes the algorithm; a token whose header names another, or `none`, is refused.

`securityconfig` lists a `jwt_auth_domain` (`http_authenticator` type `jwt`, with its signing key redacted as the plugin redacts it) beside the basic domain when one is configured. A refused token is `401 Unauthorized`, one answer for every cause, throttled with wrong passwords. `authinfo` and `account` answer a token identity (its name, backend roles and mapped roles; `account` `PUT` is `403`, there is no password to change). A token whose subject names a stored user or the static administrator is refused.

Cost: no store request and no outbound call on the request path; a token over 8 KiB is refused unread. The recorded answers for a token request are not in `security-api.json` (the recording used basic only); the shapes are the ones already recorded for a basic user, and the 401 text is the recorded one.

## Slice 1 change

- `GET /_plugins/_security/api/{kind}` answers `{ "<name>": <document as a read renders it>, ... }` for every stored document of the kind, in name order, `{}` for none. Each document is rendered exactly as the by-name read renders it (a user's `hash` is `""`).
- `PATCH /_plugins/_security/api/{kind}/{name}` applies an RFC 6902 array (`add`, `remove`, `replace`; the plugin supports no more) to the stored document, validates the result as a `PUT` body is validated, and stores it. A name that is not stored is `404`. The answer is the update acknowledgement of a `PUT` that replaced.
- `PATCH /_plugins/_security/api/{kind}` applies an array of operations whose `path` starts with a document name (`/name` as a whole document, `/name/key` inside it): `add` creates (or replaces) a document from its value, `remove` deletes it (a name that is not there changes nothing), `replace` replaces one that exists. Every operation is validated before any is written; the answer is `{"status":"OK","message":"Resource updated."}`, or `"No updates required"` when nothing changed.
- Not in this change: `hidden` and `reserved` (slice 2), `move`, `copy` and `test` operations (`400 Unsupported patch operation`, as recorded), atomicity across documents of one bulk patch (each document is one marker swap; see Risks).

The answers follow the recording of stock 3.10.0 in `fixtures/compat/security-api/security-api.json` (huyz0/opensearch-serverless#996): the update acknowledgements, `Unsupported patch operation: <op>. Supported are: add,remove,replace`, `Missing field "<name>"`, `Array index <n> is out of bounds`, `Wrong request body`, `Resource updated.` and `No updates required`. The recorded lists also hold the plugin's built-in documents, which slice 2 adds.

## Slice 6: OIDC authentication

Bearer tokens from an OpenID Connect provider authenticate as slice 5's do, but the keys come from the provider: `OSS_SECURITY_OIDC_URL` names its discovery document, which gives the issuer and `jwks_uri`; `OSS_SECURITY_OIDC_AUDIENCE` is required (or `OSS_SECURITY_OIDC_AUDIENCE_ANY=true`); a background task fetches both at start and every `OSS_SECURITY_OIDC_REFRESH_SECONDS` ([ADR 0093](../../adr/0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md)). Setting the URL turns the domain on. The browser redirect flow Dashboards drives is not here (as for SAML); this is the bearer-token half stock calls `openid` with `openid_connect_url`.

`securityconfig` lists `openid_auth_domain` (`http_authenticator` type `openid`, `openid_connect_url`, `subject_key`, `roles_key`) in place of `jwt_auth_domain`. The request path makes no outbound call: an unknown `kid` is `401` and asks the task to fetch again, at most once a minute. Before the first fetch succeeds every token is `401` and basic works.

Cost: no store request; per node, one discovery and one key-set GET each refresh (default 600 s), bounded to 256 KiB each.

## Acceptance criteria

- AC-1: A list of an empty kind is `200 {}`; a list of stored documents has each document's by-name rendering under its name, in name order, and no hash. Tests: `a_list_holds_every_document_as_a_read_renders_it`, `an_empty_kind_lists_as_an_empty_object`.
- AC-2: A list makes 1 marker GET plus 1 GET a document, no LIST, no PUT, and holds one document at a time. Test: `a_list_costs_a_marker_and_a_get_a_document`.
- AC-3: A list whose answer would pass 4 MiB is refused with a typed error and nothing is truncated. Test: `a_list_over_the_bound_is_refused_whole`.
- AC-4: `PATCH` of one document applies `add`, `replace` and `remove`, stores the validated result, and refuses an unknown operation, a missing path, a failed `test` and a result that no `PUT` would accept (`400`, document unchanged). Tests: `patch_applies_each_operation`, `a_patch_that_makes_an_invalid_document_changes_nothing`, `a_patch_of_the_wrong_shape_is_400`.
- AC-5: `PATCH` of an absent name is `404` and writes nothing; a patch to a user that sets `password` stores only a hash. Tests: `a_patch_of_an_absent_document_is_404`, `a_patched_password_is_stored_as_a_hash`.
- AC-6: The bulk form creates, replaces, removes and edits inside documents, validates every operation before the first write (an invalid one writes nothing), refuses more than 100 documents, and refuses a mapping for an absent role. Tests: `a_bulk_patch_changes_several_documents`, `an_invalid_operation_in_a_bulk_patch_writes_nothing`, `a_bulk_patch_over_100_documents_is_refused`.
- AC-7: A single patch is what a replacing `PUT` is: 3 GETs (marker and document, then the marker again to swap), 2 PUTs (bytes and marker), no LIST. Test: `a_patch_costs_what_a_replacing_put_costs`.
- AC-8: Both forms are administrator-only like the rest of the API, and every registered method of the new routes has a row in the action table. Tests: `a_user_without_admin_access_is_refused_list_and_patch`, `every_registered_route_has_an_action_row`.
- AC-9: With the switch off the new routes are not registered. Test: the existing `security_is_off_by_default_and_set_by_its_variable` plus `with_security_off_no_guard_is_installed`.
- AC-10: A list and a read by name hold the shipped documents with `reserved` and `static` as recorded, beside stored ones in name order, and a read of a shipped name makes no store request. Tests: `the_built_in_set_is_the_recorded_one`, `a_list_holds_the_built_in_documents_with_their_flags`, `a_built_in_is_read_by_name_without_a_store_request`.
- AC-11: `PUT`, `PATCH` and `DELETE` of a shipped name are `403` with the recorded message and write nothing; a bulk patch naming one writes nothing. Tests: `a_change_to_a_shipped_document_is_refused_as_the_plugin_refuses_it`, `a_built_in_cannot_be_written_patched_or_deleted`, `a_bulk_patch_naming_a_built_in_writes_nothing`.
- AC-12: A mapping for a shipped role is accepted, and a reserved role grants what the plugin grants. Tests: `a_mapping_for_a_built_in_role_is_accepted`, `a_reserved_role_grants_what_the_plugin_grants`.
- AC-13: No user, mapping or demo tenant is shipped. Tests: `no_user_or_mapping_is_shipped`, `no_demo_user_is_shipped`.
- AC-14: `securityconfig` answers the recorded keys with `basic_internal_auth_domain` the only domain and tenancy off. Test: `securityconfig_answers_the_effective_configuration`.
- AC-15: The closed routes answer the recorded `403 Access denied` and make no store request. Test: `the_configuration_that_stock_keeps_closed_is_403_and_makes_no_request`.
- AC-16: `permissionsinfo` answers the recorded shape for the caller. Test: `permissionsinfo_names_the_caller`.
- AC-17: A flush makes the next request read the sets, and a non-administrator is refused every route of this slice. Tests: `flushing_the_cache_makes_the_next_request_read_the_sets`, `a_user_without_admin_access_is_refused_every_one_of_these_routes`.
- AC-18: `GET account` answers the recorded shape for the caller (a stored user with attributes and a mapped role, and the administrator as reserved). Tests: `account_answers_the_recorded_shape`, `the_account_of_the_administrator_is_reserved`.
- AC-19: `PUT account` with the right current password stores a new hash, the old password stops working and the new one works; a wrong current password, a weak new one and a malformed body change nothing; the administrator's change is `403`. Tests: `a_user_changes_its_own_password`, `a_wrong_current_password_changes_nothing`, `a_malformed_password_change_is_400`, `the_administrator_cannot_change_a_stored_password`.
- AC-20: Both methods are open to a user without the administrator role, and the action table has a row for them. Tests: `a_user_without_admin_access_reads_its_own_account`, `every_registered_route_has_an_action_row`.
- AC-21: A valid HS256, RS256 and ES256 token authenticates as its subject; a bad signature, an expired or not-yet-valid token (beyond the skew), a wrong issuer or audience, an `alg` other than the key's, `alg: none` and a token over 8 KiB are each `401 Unauthorized` and change nothing. Tests: `each_key_type_authenticates_its_tokens`, `a_token_that_is_not_valid_is_401`, `the_key_decides_the_algorithm`.
- AC-22: The roles claim becomes backend roles that the mappings turn into roles; two tokens for one subject with different claims act with their own roles at the same time. Tests: `a_token_acts_with_the_roles_its_claim_maps_to`, `concurrent_tokens_for_one_subject_do_not_share_roles`.
- AC-23: A token subject that names a stored user or the administrator is refused; a token never reaches the password check. Tests: `a_token_cannot_claim_a_stored_users_name`, `a_token_does_not_run_bcrypt`.
- AC-24: `authinfo` and `account` answer a token identity, `account` `PUT` is `403`, and `securityconfig` lists the JWT domain with its key redacted. Tests: `authinfo_and_account_answer_a_token_identity`, `securityconfig_lists_the_jwt_domain_without_its_key`.
- AC-25: With no key set, a `Bearer` token is `401` as before and the router's guard is unchanged for basic. Tests: `without_a_key_a_token_is_401`, the existing authn suite.
- AC-26: With a key set fetched from a discovery document, a token whose `kid` names an RS256 or ES256 key authenticates as its subject with its roles (`authinfo`), and so does a token with no `kid`; the issuer is the discovery document's, the audience the setting's. Tests: `a_token_signed_by_a_discovered_key_authenticates`, `a_token_without_a_kid_is_tried_against_the_keys`, `the_issuer_is_the_discovery_documents`.
- AC-27: Before the first fetch succeeds every token is `401` and basic works; a failed refresh keeps the last good set; a set not refreshed for 24 hours is dropped. Tests: `before_the_first_fetch_tokens_are_401_and_basic_works`, `a_failed_refresh_keeps_the_last_good_keys`, `keys_older_than_a_day_without_a_refresh_are_dropped`.
- AC-28: An unknown `kid` is `401`, makes no outbound call itself and asks for a refresh at most once a minute; after the refresh a rotated key's token authenticates. Tests: `an_unknown_kid_is_refused_and_asks_for_one_refresh_a_minute`, `a_rotated_key_works_after_the_refresh`.
- AC-29: Only signing keys count: an `oct` key, a `use: enc` key and an RSA key under 2048 bits never verify a token; a token naming another key's `kid` is refused. Tests: `a_shared_secret_in_the_key_set_verifies_nothing`, `keys_that_cannot_sign_are_skipped`, `a_token_claiming_another_keys_kid_is_refused`.
- AC-30: The fetch refuses plain `http` unless the host is loopback, a redirect, an answer over 256 KiB, a discovery document with no `jwks_uri`, and a key set of more than 32 keys keeps the first 32. Tests: `the_fetch_is_https_or_loopback_only`, `an_answer_over_the_bound_is_refused`, `a_discovery_document_without_a_jwks_uri_is_refused`, `a_key_set_is_cut_at_32_keys`.
- AC-31: `securityconfig` lists `openid_auth_domain`; OIDC and the static JWT key together are a start error; with neither set nothing changes. Tests: `securityconfig_lists_the_openid_domain`, `oidc_and_a_static_key_are_exclusive`, the existing authn suite.

## Test plan

Each test is written first and seen to fail (501 for the list, 404 `no handler found` for `PATCH`). AC-3 would catch a list that grows with the set. AC-6 would catch a bulk patch that writes the first document and then fails on the second.

## S3 request budget

| Operation | PUT-class | GET-class | LIST | Depth |
|---|---|---|---|---|
| list of n documents | 0 | 1 + n | 0 | 1 + n, sequential, bounded by the 1,000 cap |
| patch of one document | 2 | 3 | 0 | 4 |
| bulk patch of k documents | 2k | 1 + 2k (one role read per mapping) | 0 | bounded by k |

Idle: none. A list is an administrator's read of operator configuration (at most 1,000 documents a kind), not a data path.

## Switch

None new: the routes exist whenever `serverless.security.enabled` does, which is on whenever an administrator is configured (owner rule: no enable flag for plugins). No downside to measure on the request path, so no switch of its own.

## Risks

A bulk patch is not atomic across documents: a crash after the first write leaves the earlier documents changed. The plugin applies one configuration index write. Each document is still a single compare-and-swap, and every operation is validated first, so only a store failure can leave a partial result. The list's 4 MiB bound is ours; the plugin has none.
