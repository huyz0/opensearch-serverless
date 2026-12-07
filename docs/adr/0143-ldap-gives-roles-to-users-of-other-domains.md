# 0143: LDAP gives backend roles to users that other domains authenticated

**Status:** Proposed

## Context

Stock's `authz` block with an `ldap` authorization backend (`LDAPAuthorizationBackend`) adds directory groups as backend roles to every authenticated user, whichever domain authenticated it: a JWT or OIDC subject, a trusted proxy's user, a client certificate. Here only a basic login against the directory ([ADR 0094](0094-ldap-authentication-is-a-bounded-native-bind-and-search.md), [ADR 0142](0142-ldap-starttls-failover-nested-groups-and-attribute-roles.md)) gets directory roles. Operators whose tokens carry no roles claim, or whose proxy sends no roles, map nothing.

Unlike ADR 0094's call, which only a basic login that misses its cache makes, this lookup would run for users of domains that otherwise make no outbound call. The request guard is synchronous: it runs on the connection's worker thread.

Constraints: no store request; requests scale with nodes and distinct users, never with requests; bounded memory, time, threads and directory slots; off by default; a directory outage must not lock out users the other domains authenticated.

## Decision

1. **`OSS_SECURITY_LDAP_AUTHZ_DOMAINS`**: a list of domain kinds (`jwt`, `openid`, `proxy`, `cert`), empty by default (off). Basic logins against the directory already carry directory roles; stored users, the administrator, the anonymous user and plugin identities are never looked up. Requires the LDAP domain and a service account (`OSS_SECURITY_LDAP_BIND_DN`).
2. **The lookup** binds as the service account and finds the name with `OSS_SECURITY_LDAP_USER_SEARCH` (`{0}` the name, escaped), exactly one entry, with no user bind; when the name is itself a DN (a certificate named by its whole DN), that entry is read directly with a base-scope search, as stock does. The roles are read as for a login (role search, role attribute, nesting; ADR 0142) and added to the roles the identity carries, duplicates dropped, at most 100 in all. The certificate identity looks up its name without the `cert:` prefix.
3. **A cache per node**, keyed by domain kind and name: a found result is kept 60 s (`OSS_SECURITY_LDAP_AUTHZ_TTL_SECONDS`, 10 to 3,600), a name the directory does not know 60 s too, a failure (timeout, unreachable, garbled) 10 s, so an outage costs each name one wait per 10 s, not one per request. At most 4,096 names, evicting the oldest one at a time (never a clear-all, which would send every user back to the directory at once). A security cache flush (`DELETE api/cache`, the per-user flush) drops the entries it names, as for the login cache.
4. **Never waits long.** At most one lookup per name runs at a time; another request for the same name does not wait for it but proceeds with its own roles (and is not cached). Lookups have a pool of their own of 4 slots, apart from ADR 0094's login pool, so token users cannot push basic logins into `429`; when it is full the request proceeds with its own roles. So a request waits on the directory only when it is the one that runs the lookup, bounded by the 5 s login deadline.
5. **Fail open on roles only.** A lookup that fails, is skipped or finds nothing adds no role; authentication is unaffected. Missing roles only narrow access. Each lookup's outcome is counted (`oss_security_ldap_authz_total{outcome}`: found, unknown, failed, busy) and a failed one is logged once per name per failure window, so an operator sees an outage without one line per request.
6. **`OSS_SECURITY_LDAP_SKIP_USERS`**: names and `*`/`?` wildcards (whole name, case-sensitive, matched iteratively, no regex), comma-separated, at most 64. A skipped name is never looked up and never sent to the directory as a basic login (`401` at once, since no other domain could take it: stored users never reach the directory).

## Alternatives rejected

- **Waiters share the in-flight lookup:** each waiter holds a worker up to 5 s; at a few busy subjects against a slow directory that pins the pool. Proceeding with the identity's own roles costs one request a narrower view.
- **Share the login pool:** a wave of new token subjects would refuse basic logins.
- **Clear the cache when full** (the login cache's rule): one node seeing more than 4,096 names in a minute would send every user to the directory together.
- **Fail closed:** a directory outage would lock out every token, proxy and certificate user, whom the directory did not authenticate.
- **Regex in `skip_users`:** surface for little use; wildcards cover stock's common entries.

## Consequences

- No store request. Directory load is at most one exchange per distinct name per TTL per node (nodes × distinct names ÷ TTL in all), plus one per 10 s per name while the directory fails; none when idle; none for stored users.
- A user's directory roles may lag by the TTL, and differ for one request under load (busy pool, a lookup already in flight); access only ever narrows in those cases, and each is counted.
- Off by default; a node without the setting behaves as before.
