# 0093: OIDC signing keys come from a background fetch, never from the request path

**Status:** Accepted after independent review, 2026-11-30 (its findings are folded into the text above)

## Context

[ADR 0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md) verifies a bearer token against one configured key. An OpenID Connect provider publishes its keys instead: a discovery document names an `issuer` and a `jwks_uri`, and the key set at that address rotates. Stock reads the discovery document and the key set over HTTP and verifies the token against the key its `kid` names. Here the node is an HTTP client for the operator's provider, so the fetch has to be bounded in bytes, time and rate, and a token must never be able to make the node call out.

## Decision

- **The request path makes no outbound call.** A token is verified against the key set the node already holds. A `kid` the set does not hold is a `401` and, at most once a minute, a request to the refresh task to fetch again. A flood of unknown `kid`s costs one fetch a minute, not one a request.
- **A background task fetches**: at start, then every `OSS_SECURITY_OIDC_REFRESH_SECONDS` (600, at least 30). Before the first success the set is empty, so every token is `401` and basic authentication works as before: a provider that is down at boot does not stop the node. A failed refresh keeps the last good set; a set older than 24 hours of failures is dropped, so a revoked key does not stay trusted for ever.
- **The discovery document decides the issuer** (`issuer`), and a token must name it. `jwks_uri` comes from the document unless `OSS_SECURITY_OIDC_JWKS_URI` is set. **The audience is required**: `OSS_SECURITY_OIDC_AUDIENCE` (the client id), or `OSS_SECURITY_OIDC_AUDIENCE_ANY=true` to accept any. A provider's issuer is shared by every app it serves, so a token minted for another app would otherwise pass (a start error, not a default). A `jwks_uri` the document names must be `https` unless the operator's own discovery URL is loopback `http`, so a document cannot point the node at a local service.
- **The fetch is bounded**: `https` only, or `http` to a loopback host (for a local provider and for tests); no redirect; 10 seconds in all; at most 256 KiB read, past which the answer is refused; at most 32 keys kept, RSA moduli of 2048 to 8192 bits. The addresses are the operator's, so private ranges are allowed; the egress rules of [ADR 0081](0081-notifications-is-ported-natively.md) guard tenant-named URLs and do not apply.
- **Which keys count**: `use` absent or `sig`; RSA of at least 2048 bits and P-256 or P-384 EC. `oct` keys are never taken from a key set, so a token cannot be checked with a shared secret the provider published. A token's `kid` picks the key; a token without one is tried against each key of its algorithm's type. As for a configured key, the key's type decides the algorithms allowed and the header's `alg` is only compared with it.
- **One domain**: OIDC and the static JWT key are exclusive; setting both is a start error. Both are the one `Jwt` domain with a different source of keys.
- **Settings** `OSS_SECURITY_OIDC_URL` (the discovery URL; setting it turns the domain on, so no enable flag), `_JWKS_URI`, `_AUDIENCE`, `_SUBJECT_KEY` (`sub`), `_ROLES_KEY`, `_SKEW_SECONDS` (30), `_REFRESH_SECONDS` (600).

## Alternatives rejected

- **Fetch on a `kid` miss on the request path** (what a simple client does): one unauthenticated request with a random `kid` becomes an outbound call, and a slow provider holds every such request. Rejected for the rate-limited signal above.
- **Take `oct` keys from the set**: a published shared secret is not a public key; the provider and the node would trust anything it signed. Refused.
- **Reuse the notification egress guard**: its rules refuse private addresses, which is right for tenant URLs and wrong for the operator's own provider.

## Consequences

- A flood of bad bearer tokens fills the one failed-token bucket of [ADR 0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md) and makes legitimate bearer requests `429` until the window passes; basic authentication is unaffected. Unknown-`kid` probes count toward it. The discovery `issuer` is not compared with the discovery URL (the operator names the URL).
- Staleness and the ask spacing read the wall clock; a clock stepped back delays both.

- Rotation takes up to one refresh interval, or one minute after the first token that uses the new `kid`. Until then that token is `401`.
- Cost: no store request; one discovery and one key-set request per refresh, per node, regardless of traffic. Idle nodes make them too, as every node does for its other timers, and the interval is the operator's.
