# 0142: LDAP logins gain StartTLS, several hosts, nested groups and attribute roles

**Status:** Accepted after two independent reviews, 2026-12-07 (both "accept with changes"; the changes are folded in below, and the review record closes the file)

## Context

[ADR 0094](0094-ldap-authentication-is-a-bounded-native-bind-and-search.md) built one LDAP authentication domain: `ldaps://` (or `ldap://` to loopback), one host, groups found by one search with the user's DN, no nested groups. Stock's `ldap` backend (`LDAPAuthenticationBackend`, `LDAPAuthorizationBackend`) also offers `enable_start_tls`, `hosts` as a list tried in order, `resolve_nested_roles` with `max_nested_depth`, and `userrolename` (an attribute of the user entry whose values are roles, commonly `memberOf`).

This ADR covers only those four, which change the basic login and stay inside ADR 0094's bounds. The `ldap` authorization backend for identities from other domains (with `skip_users`) and a certificate naming its user by its whole DN are separate decisions, since the first adds an outbound call ADR 0094 does not cover and the second is edge work.

Constraints: the directory is called only for a basic login that misses the cache (ADR 0094); no store request; bounded memory, time and slots; switches off unless measured with no downside; node-local secrets stay environment variables.

## Decision

1. **StartTLS.** `OSS_SECURITY_LDAP_STARTTLS=true` with an `ldap://` URL sends the StartTLS extended request (OID `1.3.6.1.4.1.1466.20037`) as the first message. The node reads exactly one message back: it must carry the request's message id, be an extended response with result `success`, and name the OID if it names any. Any other answer is a failed login, never a fall-back to plain text. The handshake starts only after that one message, read by exact length, so no plaintext byte buffered before it can reach the TLS layer; a server that sends anything else first fails the login. TLS then verifies the URL's host as `ldaps://` does (public roots plus `OSS_SECURITY_LDAP_CA_FILE`). With StartTLS a non-loopback `ldap://` host is allowed; without it the loopback rule stays. Refused with `ldaps://`. The exchange counts against the login's deadline and answer budget.
2. **Several hosts.** `OSS_SECURITY_LDAP_URL` takes a comma-separated list of up to 4 URLs of one scheme. A login tries them in order and moves to the next only until the user bind is sent, never after: when the host cannot be resolved or connected to, its TLS or StartTLS fails, its service bind gives no answer within the host's share, or answers busy, unavailable or unwilling to perform (51 to 53). Any other answer is final (a refused service bind is a configuration answer; a wrong password or an unknown user is the user's). Each host's connect, TLS and service bind get at most the remaining deadline divided by the hosts left, so a host that drops packets cannot spend the whole 5 s; the login as a whole keeps ADR 0094's 5 s and 64 KiB. No host health is kept between logins (ADR 0094 refused that state), so a dead first host costs each cache-missing login its share; operators list the healthy host first.
3. **Nested groups.** `OSS_SECURITY_LDAP_NESTED_DEPTH` (default `0`, off, as stock's `resolve_nested_roles: false`; at most 8). Above 0, each round searches the role base for groups whose member is one of the last round's group DNs, each DN escaped (RFC 4515), packed into OR filters split by encoded size so none passes the 2,048-byte filter bound, at most 16 searches a login in all. A DN already seen is not searched again, so a cycle ends. Each search asks for at most the roles still missing to `MAX_ROLES` (100). A failed or oversized search in any round fails the login, as ADR 0094 fails closed; there are no partial roles.
4. **Attribute roles.** `OSS_SECURITY_LDAP_USER_ROLE_ATTRIBUTE` (stock `userrolename`, unset by default) names an attribute read by the user search, with no extra round trip, its first 100 values taken. A value that parses as a DN under RFC 4514 (escaped characters, multi-valued RDNs, case-insensitive types) gives the value of its first RDN when that RDN has the single type `OSS_SECURITY_LDAP_ROLE_NAME`; `OSS_SECURITY_LDAP_ROLE_NAME=dn` keeps the whole DN, as stock's `rolename: dn`; any other value is the role as written. Each role passes ADR 0094's name check. Roles from the attribute and the role search are merged, duplicates dropped, at most `MAX_ROLES`; with a role attribute a role base is optional; with nesting on, the attribute's DN values seed the first round. Stock looks up each role DN's entry and reads its role name; the first-RDN rule saves that search per role and differs from stock when the RDN is not the role name, which `docs/compatibility.md` lists.

## Alternatives rejected

- **Remember dead hosts** across logins: state to keep fresh across restarts and failovers; a dead first host costs only its share on a cache miss.
- **Fail over on any failure:** a wrong password would be tried on every host, multiplying lockout counts on the directory side.
- **One search per DN for nested groups:** depth times breadth round trips; packed OR filters keep it to a few searches a round.
- **Look up a role DN's entry for its name, as stock does:** one search per role on every cache-missing login; the first-RDN rule covers the usual `cn=<role>,...` shape and `dn` keeps the whole name mappable.
- **Partial roles when a nested round fails:** a login whose roles depend on the directory's mood is harder to reason about than a refused one; ADR 0094 fails closed.

## Consequences

- No store request. A cache-missing login costs one connection per host tried and at most 16 role searches with nesting on, inside the 5 s deadline, 64 KiB answer budget and 4-slot pool of ADR 0094.
- Every switch is off by default and one `ldaps://` URL behaves as before; existing LDAP tests pin that, new tests cover each switch against the fake directory.
- A user with very many groups can pass the 64 KiB answer budget and fail the login; the bound is the contract.
- Gaps kept: `nested_role_filter`, `rolesearch_enabled` and the `{1}`/`{2}` placeholders of `rolesearch`, and Active Directory's ranged `memberOf;range=` values.

## Review record

Two independent reviews (2026-12-07), given ADR 0094, the LDAP client and stock's backends: both "accept with changes". Folded in: match the StartTLS response by message id and refuse any byte before the handshake; give each host a fixed share of the deadline and fail over until the user bind only, including busy and unavailable service-bind answers; escape DNs and split nested OR filters by encoded bytes with a cap on searches, failing the login on a failed round; a real RFC 4514 parser and `rolename: dn` for attribute roles, with the difference from stock documented. One review asked to split the draft into three decisions: the authorization backend (an outbound call for token, proxy and certificate users, needing its own pool, failure caching, single eviction and a DN base lookup), `skip_users` (which matters almost only for it) and the certificate DN name (RFC 2253 order as Java's `X500Principal.getName()`, longer preface and edge limits). Both reviews' findings on those parts are kept for their own ADRs.
