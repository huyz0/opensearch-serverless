# 0094: LDAP authentication is a bounded native bind and search

**Status:** Accepted after independent review, 2026-11-30 (its findings are folded into the text: the whole-login deadline, a pool of its own, the CA file, and the notes below)

## Context

The stock security plugin authenticates basic credentials against an LDAP directory and maps the user's groups to roles. No LDAP client is in the build and the Java one is not an option ([java-dependencies](../java-dependencies.md): no Java in the runtime path). Unlike a token, a password cannot be checked without asking the directory, so this domain does put an outbound call on the request path. The slot, time and size bounds therefore have to be as hard as the bcrypt ones ([ADR 0043](0043-security-configuration-as-document-sets.md)).

## Decision

- **A native LDAP v3 client of four operations** in `oss-node` (`security_ldap`): bind (simple), search, and the unbind of dropping the connection. The wire is BER, written by hand for these messages only (about 500 lines), because the only crates that carry one pull in a large dependency tree for operations (referrals, controls, SASL, paged results) this node refuses. Anything else in an answer (a referral, a control, an unknown tag) is a refusal.
- **One exchange per login, no pooling:** connect, service bind (anonymous when no bind DN is set), search the user (exactly one entry), bind as that DN with the password, search the roles, drop. A directory outage or a slow server costs the login, never a held connection, and the node keeps no state about the directory.
- **Fail closed, one answer.** An empty password is refused before any call. Zero or several user entries, a failed bind, a timeout, a garbled or oversized answer, a referral and an unreachable host are the same `401` as a wrong password. Stored users and the static administrator are checked against the stored set only: their name never falls through to the directory, and a directory name never reaches bcrypt.
- **The filter is built from escaped values** (RFC 4515: `* ( ) \\` and NUL) for both the login name and the DN, so neither can change a filter.
- **Transport:** `ldaps://` verified against the public web roots the node already links (`webpki-roots`) plus the operator's own certificate authorities from `OSS_SECURITY_LDAP_CA_FILE` (a PEM; a private CA is the usual directory), or `ldap://` to a loopback host only (the name is resolved off the request thread and every address connected to must be loopback); anything else is a start error. StartTLS is not offered. The operating system's trust store is not read.
- **Bounds:** one 5 s deadline for the whole login, enforced on every read and write (so a server that sends a byte at a time cannot outlast it) and on the lookup of the name; 64 KiB an answer across all four operations; 100 role entries (a user in more groups gets the first 100 the directory sends, which is the contract, not an error); and a pool of 4 directory logins at once of their own, apart from the bcrypt slots, past which a login is refused with `429`. A hung directory can therefore hold the directory pool and nothing else: stored users and tokens go on. The guard is synchronous, so a login holds its thread for up to the deadline. A failed login counts toward the per-name throttle, which is keyed by the login string: a `USER_SEARCH` that matches one account under several attributes gives each string its own budget, so the filter should match one attribute. A bind DN and its password go together (a DN with no password is an anonymous bind that reports success).
- **A pass is remembered 60 s** by name and a keyed hash of the password, the same as the bcrypt pass cache and with the same rule: a hit is only trusted for that exact password, and never stores it. Backend roles are refreshed when the pass expires; a user removed from a group loses the role within 60 s.
- **The identity** is slice 5's: a name and backend roles that `roles_of` maps ([ADR 0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md)).
- **Settings** `OSS_SECURITY_LDAP_URL` (setting it turns the domain on; no flag), `_BIND_DN`, `_BIND_PASSWORD`, `_USER_BASE`, `_USER_SEARCH` (`(uid={0})`), `_USERNAME_ATTRIBUTE` (`uid`), `_ROLE_BASE`, `_ROLE_SEARCH` (`(member={0})`), `_ROLE_NAME` (`cn`). Without a role base no roles are read.

## Alternatives rejected

- **A directory crate** (`ldap3`): about 100 transitive crates, an async runtime of its own, and the operations above we refuse anyway.
- **Pooled connections:** a pool is state to keep fresh across directory restarts and failovers, for a login that the 60 s cache already makes rare.
- **Fall through from a stored user to the directory** (what stock does when a domain refuses): a stored user's name would be claimable by a directory entry of the same name.

## Consequences

- An unknown user costs one directory round trip fewer than a wrong password, and a stored name takes the bcrypt path while another takes the directory path, so timing can tell which names are stored. Accepted: the names are the operator's own and the throttle bounds guessing.

- A login that misses the cache costs one directory connection and four operations, bounded by the slot limit. A directory that is down fails logins; basic users and tokens are unaffected.
- A private CA is trusted through `OSS_SECURITY_LDAP_CA_FILE`; the operating system's trust store is not consulted.
