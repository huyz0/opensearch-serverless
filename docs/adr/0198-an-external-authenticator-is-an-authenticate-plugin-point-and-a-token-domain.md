# 0198: An external authenticator is an `authenticate` plugin point served as a token domain

**Status:** Proposed, 2026-12-08. Awaiting two independent reviews (ADR 0197 sent this question here: "authenticators are providers in the security argument and need their own ADR before any becomes a point").

## Context

Authentication in the node is a chain of **domains** read from the stored security configuration ([ADR 0043](0043-security-configuration-as-document-sets.md)): each has a name, a `kind` (`Basic`, `Ldap`, `Jwt`, `Openid`, `Saml`, `Kerberos`, `crates/coordinator/src/security/stored_config.rs`), an `order`, an `http_enabled` flag and a skip list. `security_auth::Authenticator` walks the chain for one request; the guard (`security_guard.rs`) puts it in front of every route and audits each admission and refusal. A trusted-proxy and an anonymous domain sit in front of the others; on-behalf-of and API tokens ride the bearer path.

Two things follow from that shape and decide this ADR.

- **The chain is selected by stored configuration at request time, not by a setting read at start.** The registry of [ADR 0197](0197-infrastructure-seams-are-in-process-providers-and-the-plugin-system-is-for-external-code.md) (`Seam`) selects one provider by a start-time setting, so the built-in domains do not become seams. They are already providers in ADR 0197's sense (in-process, in the security argument) and stay as they are. The same finding moved snapshot repository types off the registry.
- **A token domain already has the containment an outside identity needs.** A bearer token domain yields `Identity::token(subject, backend_roles)`. Permissions come only from the stored role mappings applied to the subject and the backend roles, never from the token. `admissible` (`coordinator/src/security/jwt.rs`) refuses a subject that names a stored user or the static administrator, so an issuer cannot speak as an internal account. Failed tokens share one throttle bucket, so forged subjects grow nothing.

What stock OpenSearch has and we lack: its Security plugin takes an `HTTPAuthenticator` and an `AuthenticationBackend` as plugin classes, so a site with its own token or API-key service can add a domain. Here that needs a change to this repository. Nobody has asked for one yet. This ADR decides whether the plugin system should serve the case, and how, so that the answer exists before the request.

## Decision

### 1. A built-in domain is not rebuilt; an external one is a new kind

The existing domains are unchanged. A new `DomainKind::Plugin` names a loaded plugin that serves a new point, `authenticate` (version 1, tiers `native`, `wasm` and `grpc`). The stored domain says `{ kind: plugin, plugin: "<id>", headers: [..], http_enabled, order, skip_users }`. An `authenticate` plugin is an *identity source for a token-shaped credential*; it is not an authorizer. Roles come from the stored mappings exactly as for a JWT.

A general request filter (a plugin that may rewrite, annotate or reject any request before routing) is **not** part of this ADR and is rejected below.

### 2. The call

Input, one message, bounded by `max_in` = 16 KiB: the scheme and credential bytes of the `Authorization` header, the values of at most 4 further header names the domain lists (each at most 4 KiB, never `Cookie` or `Proxy-Authorization` unless named), the remote address and nothing else. No path, method, body, query, tenant or index name: the plugin cannot learn what the request is for.

Output, `max_out` = 16 KiB, one of:

- **not mine** (the credential is not of its kind): the chain goes on to the next domain;
- **admit** with a subject (at most 256 bytes, no control characters, never empty), at most 64 backend roles (each at most 256 bytes), at most 16 attributes (key and value at most 256 bytes each) and a `ttl_ms`;
- **refuse** (the credential is of its kind and wrong).

Anything else (a decode failure, a bound exceeded, a plugin error, trap, timeout, an open breaker) is an **error**. An error **ends the chain with 503** for that request: it never falls through to the next domain and never reaches the anonymous domain, so a plugin that is down or confused cannot downgrade a request to a weaker identity. The cost of that rule is that an unhealthy plugin makes every request that reaches its position in the chain fail; an operator who does not want that puts it after the local domains in `order`, so only requests no earlier domain admitted reach it.

### 3. Containment

- **Identity is a token identity.** The same `admissible` check runs on the plugin's subject, so it cannot name a stored user or the administrator, and the permissions are the mappings of its subject and backend roles. A plugin cannot grant a permission; it can only say who the caller is and which backend roles to look up.
- **Capabilities.** An `authenticate` plugin may hold `identity`, `log` and `egress:<host>` (to introspect a token at its issuer, bounded by the plugin egress policy, `oss_ext::egress`, as for any plugin). It may not hold `search`, `index.write`, `state.*`, `job`, `schedule` or `meta.topics`: the registry refuses the manifest at load, naming the capability. It reads no index, writes no document, and reaches no other tenant's data.
- **Admin only.** The domain lives in the security configuration, which only an administrator writes; `PUT` of a domain naming a plugin that is not loaded is refused 400 naming the id (the check the membership setting uses), and a plugin that later fails to load leaves the domain disabled with an audit line, never open.
- **Output bounds** are enforced by the decoder before any allocation of the over-sized part, as every codec of `oss-ext`.

### 4. Cost

- **No store requests.** An authentication makes no blob request; a plugin may use `egress` only as its manifest and the egress policy allow, and that traffic is metered as plugin egress already is.
- **Bounded concurrency.** At most 8 calls to authenticate plugins run at once across the node (`serverless.security.authn.plugin.concurrency`); the ninth is answered throttled (429), not queued. A plugin's own bulkhead, breaker, deadline (default 2 s, `deadline_ms` in the policy entry) and panic fence apply as for every point.
- **A bounded result cache.** An admitted result is remembered by the SHA-256 of (domain name, credential) for `min(ttl_ms, serverless.security.authn.plugin.cache_ttl_millis)` (default 300,000 ms), at most `serverless.security.authn.plugin.cache_entries` entries (default 4,096, oldest dropped), and is dropped when the security configuration changes (the same flush count the stored-user cache uses). A refusal is remembered for 5 s under the same hash. Nothing is cached for an error.
- **Failure throttle.** Refusals share the token domains' one failure bucket.
- **Memory.** A call reserves its input and `max_out` from the Extensions pool like any call; a pool of 0 means no plugin loads.

Cost of an authentication with a warm cache: one hash of the credential and one map lookup. With a cold cache: one plugin call, the same as any other point, measured by the benchmark of ADR 0197 section 3.

### 5. Settings

Persisted cluster settings, read at start except the two marked dynamic, admin-only like the other `serverless.security.*` keys (ADR 0191): `serverless.security.authn.plugin.concurrency` (1 to 64, default 8), `.cache_entries` (0 to 65,536, default 4,096; 0 turns the cache off), `.cache_ttl_millis` (0 to 3,600,000, default 300,000, dynamic), `.refusal_ttl_millis` (0 to 60,000, default 5,000, dynamic). The domain itself is stored security configuration, not an environment variable. No new `OSS_*` variable.

### 6. Audit

Each admission, refusal and error is audited under the existing authentication categories with the domain name and `source: plugin:<id>`; the plugin's own detail text goes to the node log, never into the response (a plugin cannot put text into a 401 or 503 body).

### 7. Order of work

1. The catalogue row, the codec (`oss_ext::authenticate`), the capability refusal and the `DomainKind::Plugin` parse and validation, with a spec (`docs/specs/plugin-authenticate`). The point is `reserved` until slice 2.
2. The chain integration in `security_auth`: the domain walk, the cache, the bulkhead, the error rule, the audit, the three settings. The point goes `registry`.
3. Conformance across the three tiers (an echo authenticator in each) and a hostile soak (a panic, a hang, a 1 MiB answer, 10,000 roles, a subject naming the administrator, a flood of distinct credentials), then the how-to row and the contract section.

## Consequences

- A site with its own token service adds an authenticator without changing this repository, with no more authority than a JWT issuer has.
- The built-in domains are not refactored. Nothing about their behaviour or tests changes.
- A new way to refuse every request exists (a failing authenticator placed first). It is the operator's configured order, visible in the status route's breaker, and the 503 is audited.
- The point carries a foreign credential check into the security argument. The containment above is what makes that acceptable; it is the part of this ADR a reviewer should attack.

## Alternatives rejected

- **Defer until a consumer asks.** The honest alternative: nothing in this repository uses it, ADR 0197 deferred `ingest` for that reason, and a point adds a decoder, a state machine and a soak. It is rejected only on the argument that the safe shape (token identity, `admissible`, error ends the chain) is cheap now and expensive to retrofit once a site has its own variant, and that the question was put to this ADR explicitly. If both reviewers prefer deferral, slice 1 is the ADR plus no code.
- **A general request-filter point.** A plugin on every request path that can reject, rewrite headers or add attributes. It makes foreign code the owner of every route's latency and availability and can change what authorization sees. Rejected: the identity question is answered by `authenticate` with a bounded input and output; a filter's other uses (rate limiting, header normalisation) have in-process answers and no consumer.
- **Let the plugin return permissions.** It would make the plugin an authorizer and the mappings advisory. Rejected: permissions stay one table, in the stored configuration.
- **Fall through on error.** It matches stock's behaviour of trying the next authenticator. Rejected for the reason in section 2: it lets a failing plugin downgrade a request to anonymous.
- **Make the built-in domains `Seam`s.** They are selected per request by stored configuration, not once by a setting; the registry does not fit.
- **WASM excluded like membership.** Not excluded: a credential check is pure and fuel-bounded, and a WASM module can verify a signature with no I/O. A WASM authenticator that needs to introspect has no `egress`; it cannot, which the manifest check enforces.
