# 0145: Certificate info, certificate reload and the configuration upgrade check

**Status:** Accepted after two independent reviews and a tie-break, 2026-12-07 (both "accept with changes"; they split on the fan-out, the tie-break chose it; record at the end)

## Context

Stock's security plugin serves four administrator APIs this server answers with `no handler found`:

- `GET _plugins/_security/api/certificates[/{nodeId}]` (`cert_type`, `timeout`): a nodes action fanned out to every node. The answer has the `_nodes` header, `cluster_name`, and `nodes.{id}` with `name` and `certificates.{type}`. Each certificate is an object with `format`, `alias`, `subject_dn`, `san`, `serial_number`, `issuer_dn`, `has_private_key`, `not_after` and `not_before`. CA certificates (`has_private_key: false`) come before the key material. Stock's `not_before` carries the `not_after` value, which is a bug.
- `GET _plugins/_security/api/ssl/certs` (deprecated): the local node's `http_certificates_list` and `transport_certificates_list`, key material only. Each entry has `issuer_dn`, `subject_dn`, `san`, `not_before` and `not_after`. A list is `null` when that transport has no key material.
- `PUT _plugins/_security/api/ssl/{certType}/reloadcerts`: re-reads the node's key material and trust material from its files, only on the node that receives it, and only when `plugins.security.ssl_cert_reload_enabled` is true (default false).
  - Stock refuses a chain that is not valid now.
  - By default it also refuses a chain whose subject DNs, issuer DNs or SANs differ from the loaded chain (`enforce_cert_reload_dn_verification`).
  - An unchanged chain is a no-op that still answers success.
  - Reloads are serialised.
- `GET _upgrade_check` and `POST _upgrade_perform`: compare the stored `roles` configuration with the plugin's bundled defaults and patch the differences.

Here TLS ends at each node's in-process edge (`OSS_EDGE_TLS_CERT`/`_KEY`, client CA `OSS_EDGE_TLS_CLIENT_CA`, loaded once at start). The TCP listener (h1 passthrough, h2, gRPC) and the HTTP/3 listener build separate rustls configurations. Node-to-node transport has no TLS. Reserved roles and defaults are code (ADR 0043). `GET /_tasks?nodes=_all` already fans out over the signed node transport to lease-listed peers (`by_query/tasks_all.rs`: 32 at a time, 3 s per node, 10 s overall, failures listed).

## Decision

1. **One in-memory view of each node's edge certificates,** set when the edge loads its material and replaced atomically with each reload. The view holds the parsed fields of the key-material chain and the client-CA certificates. No API reads a file or the store, except reload, which reads the files.
2. **`GET api/certificates[/{nodeId}]` fans out** to every lease-listed live node with a new transport action, following `tasks_all.rs` (32 at a time; 3 s per node; overall deadline from `timeout`, default 10 s, at most 30 s; one reply at most 16 KiB, every reply and the body built from them reserved from the request-body pool before any node is asked, a `429` when it does not fit). Only nodes whose lease has not expired are asked.
   - `_nodes.total`, `successful` and `failed` count the lease-listed nodes, as `_nodes` does.
   - A node that fails or times out is counted in `failed` and listed in `failures`.
   - `{nodeId}` takes `_local`, `_all`, or comma-separated node ids. An id that no lease lists is left out. `_local` or this node's own id sends no message.
   - `cert_type` takes `all` (the default), `http`, `transport` or `transport_client`, matched exactly as stock's registry matches its ids. Any other value is `500` `Cannot load SSL certificates info Validation Failed: 1: wrong certificate type ...`, as stock; stock ends the message with its registry object's default `toString`, which names a hash, so the list `[http, transport, transport_client]` stands in for it.
   - With one type, only that key appears, and with `all` the keys come in stock's order, `http`, `transport`, `transport_client`. The transport lists are always `[]` here.
   - `http` lists the client-CA certificates first, then the key material.
   - Values are printed as Java prints them: DNs as `X500Principal.getName()` ([ADR 0144](0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)'s printer); `san` as stock's `SanParser`, a sorted `[[type, value], ...]` string, or `""` when there is none; `serial_number` in decimal; dates as `Instant.toString()`; `format` `pem`; `alias` `null`.
   - `not_before` carries the real start date (a documented difference).
3. **`GET api/ssl/certs`** answers this node's `http_certificates_list` (key material) and `transport_certificates_list: null`. A node without edge TLS answers `200` with stock's bad-request body `keystore is not initialized`. The route answers with stock's deprecation `Warning` header.
4. **`PUT api/ssl/{certType}/reloadcerts`.**
   - **Setting off:** unless the persisted cluster setting `plugins.security.ssl_cert_reload_enabled` is true (off by default), every `certType` gets stock's `400` message, which names it.
   - **Unknown `certType`:** `403` with stock's `invalid uri path, please use ...`.
   - **`transport`:** `400` `SSL for transport is disabled`. This is a documented difference; stock answers success with nothing reloaded.
   - **`http` with no edge TLS:** `400` `SSL for HTTP is disabled`.
   - **`http`, steps in order:**
     1. Read the certificate, key and client-CA files, each at most 1 MiB.
     2. Check the chain against the key, and check that it is valid now.
     3. Unless the persisted cluster setting `plugins.security.ssl.http.enforce_cert_reload_dn_verification` is false, refuse a chain whose subject DNs, issuer DNs or SANs differ from the loaded one.
     4. Build the TCP and HTTP/3 configurations, with a new session cache and ticketer, so a resumption cannot carry the old material.
     5. Swap both configurations and the view together.
   - **Failure:** any failure keeps every old configuration and answers `500` `{"status":"INTERNAL_SERVER_ERROR","message":<reason>}`, a documented difference from stock's error envelope and its three separate name messages.
   - **No change:** an unchanged chain is a no-op that answers success.
   - **Success:** `{"message":"updated http certs"}`.
   - **Concurrency and scope:** reloads are serialised by a node-wide lock, so a second reload waits. Handshakes already started finish on the configuration they began with; open connections keep theirs. Only the receiving node reloads, so an operator calls each node directly. A load balancer reaches only whichever node answers.
   - **Audit:** each attempt that passes the setting and the type check is audited: who made it, the node, the old and new serial and `not_after`, and the outcome. The setting-off `400` and the unknown-type `403` change nothing and are not audited.
   - **Client CA only:** when only the client-CA file changed, the key material is not checked again for its dates or names, as stock checks only new key material.
5. **`_upgrade_check`** answers `{"status":"OK","upgradeAvailable":false}`. **`_upgrade_perform`** answers `400` `Unable to upgrade, no differences found in 'roles' config`. Both read `configs` as stock's `CType.fromStringValues` does: an unknown name is ignored (stock logs it; its `Found invalid configuration option` refusal can no longer be reached), a known config other than `roles` is `400` `Unsupported configurations for upgrade, [...]`, and names only stock ignores leave nothing to compare (`Unable to upgrade, no differences found` on a perform). `entities` only narrows which roles a perform patches, so with no difference it changes nothing. The reserved configuration is code, so a bundled difference never exists.
6. **Authorization.**
   - **SSL endpoints** (`certificates`, `ssl/certs`, `reloadcerts`): stock serves them only to its super admin (an admin client certificate), or, with `plugins.security.restapi.admin.enabled`, to a user whose roles grant `restapi:admin/ssl/certs/info` (or `restapi:admin/ssl/certs/reload` for reload). This server already answers `ssl/certs` with stock's `403` `Access denied` to every administrator and the management API's refusal to anyone else, as stock does by default. When the persisted cluster setting `plugins.security.restapi.admin.enabled` is true (off by default; a cluster setting, as [ADR 0170](0170-stored-security-config-and-persisted-security-settings.md) makes stock's `restapi.*` node settings), a caller whose roles grant the action through cluster permissions is served, `all_access` included. Anyone else keeps the refusal. An admin certificate DN (`admin_dn`) has no counterpart yet.
   - **Route rule:** the route authorizer lets these routes through to any authenticated caller (`Rule::Open`, as `api/account`), because a role, not only an administrator, may be granted them; the handler then answers every refusal above. The management routes' authorizer check, which admits administrators only, would refuse a granted role before the handler could see it.
   - **Upgrade:** `_upgrade_check` and `_upgrade_perform` are administrator-only, as the other configuration routes are.
   - **Legacy routes:** the router's `/_opendistro/_security` prefix serves the legacy spellings with stock's deprecation `Warning`. It also serves `certificates`, which has no legacy route on stock; this is harmless.
   - **`ssl/certs` deprecation:** stock's `_plugins` spelling of `ssl/certs` additionally warns that it is deprecated in favour of `certificates`.

## Delivery

Two pull requests: 16a (the view, `certificates`, `ssl/certs`, the upgrade check) and 16b (reload). In 16b an audited outcome is cut to the audit log's field bound (256 bytes) like every other field; the reload reads only the node's own files and makes no store request. Each switch named above is a persisted cluster setting read with the other `plugins.security.*` settings, never an environment variable.

## Alternatives rejected

- **`certificates` from the receiving node only.** During a rolling rotation, which reload makes per node, nodes differ, and only a fleet view can confirm a rotation. A one-node total would also contradict `_nodes`.
- **Copy stock's `not_before` bug.** No client can rely on it, and `ssl/certs` already has the real date.
- **Reload on a file watch** (stock's `ssl.certificates_hot_reload.enabled`, default off). It adds a timer per node for a rare event. Reload on request covers it.
- **Answer `transport` reload with success.** That would claim a reload that did not happen.

## Consequences

- No store request is added.
- `certificates` sends one transport message per lease-listed node per call. The call is administrator-only, and nothing is sent when idle.
- Reload reads at most 3 MiB of files on request.
- The view of the certificates takes a few KiB a node.
- Reload is off by default.

## Review record

Two independent reviews, both "accept with changes". Both required:
- stock's reload checks (validity, the DN and SAN check, no-op on no change, sessions dropped);
- an all-or-nothing swap across the TCP and HTTP/3 listeners, serialised;
- bounded file reads;
- exact stock messages and statuses (403 for an unknown `certType`, the `'roles'` message, the `configs` check, the `keystore is not initialized` body);
- the exact action names and the deprecated routes;
- `not_before` fixed and documented.

One review also required an audit of each reload. They split on fan-out versus local-only. A tie-break chose fan-out, because reload is per node, so nodes differ during a rotation, and `tasks_all.rs` already gives a bounded pattern.
