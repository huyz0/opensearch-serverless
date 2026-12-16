# 0143: LDAP gives backend roles to users that other domains authenticated

**Status:** Accepted after two independent reviews, 2026-12-07 (both "accept with changes"; folded in below, record at the end)

## Context

Stock's `authz` block with an `ldap` authorization backend (`LDAPAuthorizationBackend`) adds directory groups as backend roles to every authenticated user, whichever domain authenticated it: a JWT or OIDC subject, a trusted proxy's user, a client certificate. Here only a basic login against the directory ([ADR 0094](0094-ldap-authentication-is-a-bounded-native-bind-and-search.md), [ADR 0142](0142-ldap-starttls-failover-nested-groups-and-attribute-roles.md)) gets directory roles. Operators whose tokens carry no roles claim, or whose proxy sends no roles, map nothing.

Unlike ADR 0094's call, which only a basic login that misses its cache makes, this lookup would run for users of domains that otherwise make no outbound call. The request guard is synchronous: it runs on the connection's worker thread.

Constraints: no store request; requests scale with nodes and distinct users, never with requests; bounded memory, time, threads and directory slots; off by default; a directory outage must not lock out users the other domains authenticated.

## Decision

1. **`OSS_SECURITY_LDAP_AUTHZ_DOMAINS`**: a list of domain kinds (`jwt`, `openid`, `proxy`, `cert`), empty by default (off). Basic logins against the directory already carry directory roles; stored users, the administrator, the anonymous user and plugin identities are never looked up (stock also looks up internal users; here their roles are stored). Requires the LDAP domain and a service account (`OSS_SECURITY_LDAP_BIND_DN`). These are environment variables until the stored `config` document (security-parity slice 8) carries stock's `authz` block, which then supersedes them.
2. **The lookup** binds as the service account and finds the name with `OSS_SECURITY_LDAP_USER_SEARCH` (`{0}` the name, escaped), exactly one entry, with no user bind, then reads its roles as a login does (role search, role attribute, nesting; ADR 0142). A name is never read as a DN: a subject that looks like one is still searched for. The certificate identity looks up its name without the `cert:` prefix. The identity's own roles come first, the directory's are added after, duplicates dropped, at most 100 in all.
3. **A cache per node**, keyed by domain kind and name, holding role sets shared by `Arc`: a found or unknown name is fresh for `OSS_SECURITY_LDAP_AUTHZ_TTL_SECONDS` (default 3,600, stock's cache time; 60 to 86,400). At most 4,096 names and 4 MiB of role bytes, evicting the least recently used one at a time, never a clear-all. Flushes are stamped as the login cache stamps them: the node takes `state.flushes(name)` before a lookup and trusts a cached result only while the count is unchanged, so `DELETE api/cache` and the per-user flush (of the looked-up name) take effect at once, even for a lookup in flight.
4. **Stale while revalidating.** A result past its TTL is still served, up to twice the TTL, while one refresh runs. A request runs a lookup only when no fresh result exists; any other request for that name at the same time does not wait but takes the last result (stale or none). Lookups have a pool of their own of 4 slots, apart from ADR 0094's login pool, and run outside every lock, after any login slot is released; the in-flight mark is dropped by a guard, so a panic cannot leave a name marked. When the pool is full, the request takes the last result.
5. **A node-wide breaker.** A lookup the directory does not answer (unreachable, out of time, a failed bind or a garbled answer) opens the breaker for 10 s: every lookup on the node is skipped in that time and requests take their last result. So a directory outage stalls at most one request a node per 10 s for up to 5 s, not one per name.
6. **Roles are not monotonic here, so a missing lookup is not "only narrower".** `index_scope` refuses a read when the granting roles disagree on hidden or masked fields, and a document-level template may use `${user.roles}` negatively; so adding a directory role can refuse a read the token's roles alone would allow, and missing it can allow one. Stale-while-revalidate and the breaker keep a known user on its last roles through refreshes, load and outages, so only a name never looked up on this node can be served without its directory roles; that is counted per outcome on the node (found, unknown, stale, failed, busy, skipped) and a failure is logged once per breaker window. Operators who depend on directory roles to restrict access should not rely on this backend for those restrictions, and the docs say so.
7. **`OSS_SECURITY_LDAP_AUTHZ_SKIP_USERS`**: names and `*`/`?` wildcards (whole name, case-sensitive, matched iteratively), comma-separated, at most 64; a skipped name is never looked up and keeps its own roles. It does not affect basic logins, as stock's `authz` `skip_users` does not.
8. **The subject is a key into the directory.** A token, proxy or certificate name becomes the directory name whose groups the user gets. The issuer must not let users choose that name (an immutable `sub`, not a self-chosen `preferred_username`); `docs/compatibility.md` says so. Stock has the same property.

## Alternatives rejected

- **Waiters share the in-flight lookup:** each waiter holds a worker up to 5 s; at a few busy subjects against a slow directory that pins the pool. Proceeding with the identity's own roles costs one request a narrower view.
- **Share the login pool:** a wave of new token subjects would refuse basic logins.
- **Clear the cache when full** (the login cache's rule): one node seeing more than 4,096 names would send every user to the directory together.
- **Read a DN-shaped name directly** (stock's base lookup): any entry under any base could be read by a subject the issuer lets look like a DN; the user search keeps lookups under `USER_BASE`.
- **A short TTL** (60 s): with no connection reuse, nodes × distinct names ÷ TTL exchanges; 300 nodes × 50,000 subjects ÷ 60 s is about 4,000 TLS exchanges a second against the directory, ÷ 3,600 s about 70.
- **Fail closed:** a directory outage would lock out every token, proxy and certificate user, whom the directory did not authenticate.
- **Regex in `skip_users`:** surface for little use; wildcards cover stock's common entries.
- **`skip_users` refusing basic logins:** stock's `authz` list only skips the role lookup; configurations copied from stock must not change logins.

## Consequences

- No store request. Directory load is at most one exchange per distinct name per TTL per node (300 nodes × 50,000 names ÷ 3,600 s ≈ 70 exchanges a second fleet-wide, each a TLS connect, a bind and two or more searches), plus at most one stalled request a node per 10 s during an outage; none when idle; none for stored users.
- Memory: at most 4 MiB of role bytes plus 4,096 keys a node.
- A user's directory roles lag the directory by up to the TTL (twice it while refreshes fail); `DELETE api/cache` makes them current. A name never looked up on a node can be served once without its directory roles under load or outage, which can widen or narrow access (decision 6); it is counted.
- Off by default; a node without the setting behaves as before.

## Review record

Two independent reviews (2026-12-07), given ADRs 0094 and 0142, the LDAP client, the authenticator and its caches, the guard and stock's `authz` block: both "accept with changes". Both found the "missing roles only narrow access" claim false here (field-rule conflicts in `index_scope`, negated `${user.roles}` templates), asked for stale-while-revalidate, a node-wide breaker, a byte bound, flush stamping, a longer default TTL with the load stated, and `skip_users` limited to the lookup. One asked to drop the DN base lookup (names reach the node as CN values; a DN-shaped subject could read any entry), the other to keep it only under `USER_BASE`: dropped. One asked to read the setting from the stored `authz` block: deferred to slice 8, which owns that document. Both noted the subject-takeover property (decision 8). The reviewers read a checkout without the trusted-proxy domain (ADR 0140) and ADR 0142, which are on the same branch stack as this work.
