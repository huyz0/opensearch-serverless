# 0141: The JWT domain reads stock's header and URL parameter, holds several keys, and may accept a token without `exp`

**Status:** Accepted after two independent reviews, 2026-12-07 (both "accept with changes"; the changes are folded in below)

## Context

[ADR 0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md) built one JWT domain. It reads the token from `Authorization: Bearer` only, checks it with one key (an HMAC secret or one public key, exclusive), and requires `exp`. Stock's `jwt` authenticator (`HTTPJwtAuthenticator`) reads the token from `jwt_header` (default `Authorization`, with an optional `Bearer ` prefix) or, when no header carries one, from the query parameter `jwt_url_parameter`. Stock clients configured for a custom header (`X-Auth-Token`, say) or a URL parameter (embedded dashboards, links handed to browsers) get `401` here. Stock accepts a token without `exp` as one that never expires. Operators rotate signing keys by running two domains, or by publishing two keys, for the overlap.

ADR 0091 refused the URL parameter: a token in a URL reaches access logs, browser history, `Referer` headers and proxies. That reason still holds; the question is whether an off-by-default switch for stock parity is worth that risk for the operators who turn it on.

Constraints: no store request and no outbound call on the request path; bounded memory; switches off unless measured with no downside; node-local secrets stay environment variables.

## Decision

1. **`OSS_SECURITY_JWT_HEADER`** (default `authorization`). The token is the header's value with an optional case-insensitive `Bearer ` prefix removed, as stock reads it. A header other than `Authorization` must be a header name the node does not need: not `cookie`, `host`, framing headers, `securitytenant`, `x-forwarded-for` or the proxy headers (the deny-list of ADR 0140's header rule). Basic credentials stay in `Authorization`; with a custom header, `Authorization` is read as basic only, as on stock. Precedence is strict: a custom header that is present decides the request, so a `Basic` or empty value in it, a repeated header, or a bad token beside valid basic credentials is `401`, never a fall-back to another source. The custom header is treated as `Authorization` is: handlers can read it, nothing logs it.
2. **`OSS_SECURITY_JWT_URL_PARAMETER`** (unset, so off). A request with no credential header takes its token from that query parameter (name and value percent-decoded, the last occurrence wins). The parameter is taken out of the query before routing, so no handler, parameter check, error body or log sees it, and only the guard gets it. A parameter name that a route, or every route (`pretty`, `filter_path`, ...), takes would be hidden from it, so the node refuses to start with one. A prefix route accepts every parameter, so a node forwarding a plugin prefix to a Java node (plugin proxy) cannot also take a URL token; it refuses to start rather than hide the plugin's parameters. An error body names the target without the parameter, and a value that does not decode still counts as a sent token (`401`). A sent token that fails is `401`, never anonymous. It cannot be set with `exp` optional (a leaked URL token that never expires). ADR 0091's refusal is narrowed to "not on by default".
3. **Several keys.** `OSS_SECURITY_JWT_KEY` takes comma-separated secrets and `OSS_SECURITY_JWT_PUBLIC_KEY` several PEM blocks, split on each `-----BEGIN `; any block that is not a public key fails the start. Both may be set: at most 8 keys in all. A token is checked against the keys whose algorithm family its `alg` names, in order, and the first that verifies wins, so a public key is never taken for an HMAC secret. A token's `kid` stays ignored. The bounded cost is at most 8 signature checks for one token, and the shared failure bucket of ADR 0091 still answers `429` before any check once 5 tokens failed in 10 s.
4. **`OSS_SECURITY_JWT_REQUIRE_EXP`** (default `true`), for the configured-key domain only (an OIDC provider's tokens keep `exp` required, and setting it with `OSS_SECURITY_OIDC_URL` is refused). Set to `false`, a token without `exp` is accepted as stock accepts it; `exp`, `nbf`, `iss`, `aud` and `sub` are still checked when present or required. `MAX_LIFETIME_SECONDS` and the URL parameter cannot be set with it off.
5. **The header and the parameter apply to whichever token domain is configured**, JWT or OIDC; either one with no token domain stops the start.
6. **`sign_in_options` stays `["BASIC"]`.** Stock reads it from `config.dynamic.kibana.sign_in_options` (default `BASIC`), not from the configured domains, and offering `OPENID` without a browser redirect flow would send Dashboards into a flow this node does not serve. It changes with the browser sign-in flow (security-parity slice 13).

## Alternatives rejected

- **No URL parameter at all** (ADR 0091 as written): leaves stock clients that use it with `401`. An off-by-default switch keeps the default safe.
- **Several JWT domains, each with its own rules:** stock allows it, but its common use is key rotation, which a key list covers without multiplying the settings; different rules per domain stay a gap.
- **Selecting a key by `kid`:** a static key list has no `kid`s to match, and trying at most 8 keys is cheap.
- **Deriving `sign_in_options` from the configured domains** (this ADR's first draft): both reviews rejected it, since stock does not, and Dashboards would offer a sign-in it cannot complete.
- **Making `exp` optional by default:** a token that never expires cannot be revoked here (no revocation list), so the stricter default stays and stock's behaviour is a switch.

## Consequences

- Each switch is off or at today's behaviour by default; existing tests pin the defaults, new tests cover each switch.
- No store request, no outbound call; at most 8 signature checks for a token, bounded by the failure bucket.
- A token in a URL can leak outside the node when the parameter is on; the docs say so.

## Review record

Two independent reviews (2026-12-07), each given the stock authenticator's behaviour, ADR 0091 and the draft: both "accept with changes". Changes asked for and made: the exact header deny-list; the custom header treated as `Authorization`; strict precedence (no fall-back from a custom header, `Basic` refused in it); the parameter stripped before routing from every sink, and a start-time refusal of a parameter a route takes; a real PEM split failing on any bad block; the URL parameter refused with `exp` optional; `REQUIRE_EXP` scoped to the configured-key domain; tests of `exp` off together with `nbf`, `iss` and `aud`; ADR 0091 and `docs/compatibility.md` amended; the header and parameter applying to OIDC too. Both rejected deriving `sign_in_options` from the domains, so it is dropped (decision 6).
