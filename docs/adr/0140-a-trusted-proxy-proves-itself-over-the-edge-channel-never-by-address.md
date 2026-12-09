# 0140: a trusted proxy proves itself over the edge channel, never by its address

**Status:** Accepted after two independent reviews, 2026-12-07. Both said "accept with changes"; their blocking findings are folded in below, and the record is at the end.

## Context

Stock security 3.10.0 has three features this node lacks. All three depend on knowing the client's address:

- **Proxy authentication** (`proxy`, `extended-proxy`). A reverse proxy authenticates the user and sends the name in `x-proxy-user` and the roles in `x-proxy-roles`. For `extended-proxy` it also sends attributes in headers under a prefix. Stock believes these headers only when the request's remote address is a listed internal proxy. It works that address out from `X-Forwarded-For` using `xff.internalProxies` (a regex over IPs) and `xff.remoteIpHeader`.
- **The client address.** Audit records it (`audit_request_remote_address`), `authinfo` answers it (`remote_address`), and role mappings (`hosts`) and auth-failure listeners (`ip`) use it.
- **Anonymous authentication** (`anonymous_auth_enabled`). A request without credentials acts as `opendistro_security_anonymous`, holding the backend role `opendistro_security_anonymous_backendrole`.

The server here never sees a peer address:

- The edge terminates TLS and bridges to the server over loopback (ADR 0058).
- ADR 0058 forbids treating a loopback peer as privileged.
- A client can write `X-Forwarded-For` to say anything.

So stock's IP trust cannot be ported.

ADR 0099 already carries one fact the edge verified, a certificate subject, in two headers vouched for by a per-process secret. It does not reach every listener, though:

- A TLS client that does not offer `h2` gets passthrough (`serve.rs::passthrough`). Its HTTP/1.1 bytes are copied to the server unread, with no subject and no secret. nginx's `proxy_pass` and the Dashboards Node client both speak HTTP/1.1.
- gRPC builds its own head (`grpc/call.rs`).

## Decision

### The edge preface replaces the edge headers

Every upstream connection the edge opens starts with one preface, before any HTTP byte. That covers h2 streams, h3 streams, gRPC calls and TLS passthrough. The preface is a PROXY protocol v2 header. It holds the 12-byte signature, which cannot begin an HTTP request, then the client's address and port, then type-length-value fields in the range PROXY v2 leaves for applications:

| Field | Value |
|---|---|
| `0xE0` | the per-process secret (ADR 0099), 32 bytes |
| `0xE1` | the verified certificate name, when there is one, under ADR 0099's rules for what is sent |
| `0xE2` | the transport, one byte: HTTP/1.1 passthrough, h2, h3 or gRPC |

The whole preface is at most 512 bytes.

When the server is configured with the secret, it reads at most 16 bytes on each new connection, under the head's read timeout:

- **No signature:** the connection has no edge facts, and its bytes are served as HTTP, as they are today.
- **Signature present:** the server reads the rest of the preface within its bound. It keeps the facts only if the secret field appears once and matches, compared in constant time over equal-length values, and every field parses. Any other preface closes the connection.

The facts belong to the connection. They are parsed once, not per request, and every request on that connection uses them, parked and replayed ones too. Without a configured secret, the server never looks for a preface.

ADR 0099's `x-oss-client-dn` and `x-oss-client-secret` are no longer written. The edge still drops both when a client sends them, and so does the server (`take_trusted` stays, as a strip). The secret leaves the HTTP layer entirely, so no handler, log line or plugin proxy can ever hold it.

**The loopback rule applies whenever the secret is set,** not only with `client_ca`: the edge refuses to start when its upstream is not a loopback address.

### The client address

The connection's address is the preface's address: the TCP or QUIC peer of the client's connection to the edge. If a load balancer sits in front of the edge, that peer is the balancer. Reading PROXY protocol from such a balancer on the edge's listeners is a later, opt-in change and is listed among the gaps.

A request with no edge facts has no address. The client's `X-Forwarded-For` is never read, except from a verified proxy (below).

The address joins `Admission` and the request as `remote_address()`:

- Audit writes it as `audit_request_remote_address`.
- `authinfo` answers it as `remote_address`, or `null`.
- Slice 8's `hosts` mappings and `ip` listeners read the same value. A request with no address does not match a `hosts` rule, so it fails closed.

### The trusted proxy

A proxy proves itself without its address, in one of two ways.

1. **A client certificate.** The proxy's verified certificate name is listed in `OSS_SECURITY_PROXY_SUBJECTS`, a comma list of exact names. A request from a listed name is a proxy request and does not also become the identity `cert:<name>`. This is the recommended form: nginx sends a certificate with `proxy_ssl_certificate`, and passthrough now carries the name.
2. **A shared proxy secret,** for a proxy that can add a header but cannot present a certificate.
   - It is set in `OSS_SECURITY_PROXY_SECRET` and must be at least 32 bytes.
   - It arrives in exactly one `x-oss-proxy-secret` header and is compared in constant time over SHA-256 digests.
   - It is accepted only on a connection the edge vouched for, so the client side was TLS.
   - The node refuses to start with it set and `serverless.security.allow_plain_http` on. This node has no such setting; the built rule is the same in intent: the node refuses to start with the secret unless the edge runs with TLS on every listener (no `h2c`, gRPC only with a certificate).
   - Wrong values are counted in one shared failure bucket, as `jwt` failures are (ADR 0091): after 5 in 10 s, wrong values are answered `429`. Each wrong value is audited as a failed login. As built (after review), the value is compared first and the right one is always admitted, so a flood of wrong values cannot lock the real proxy out; a value on a connection the edge did not vouch for is `401` and counts nothing.
   - It is weaker than a certificate, being a bearer key to every proxy identity, and the docs say so.

The proxy headers are named by settings, with stock's usual names as defaults:

| Setting | Default | Notes |
|---|---|---|
| `OSS_SECURITY_PROXY_USER_HEADER` | `x-proxy-user` | |
| `OSS_SECURITY_PROXY_ROLES_HEADER` | `x-proxy-roles` | |
| `OSS_SECURITY_PROXY_ROLES_SEPARATOR` | `,` | A literal string. Stock reads it as a regex, so the node refuses to start when the value holds a regex metacharacter. |
| `OSS_SECURITY_PROXY_ATTR_PREFIX` | unset | Setting it turns on `extended-proxy`. |

`xff.remoteIpHeader` cannot be renamed. A header setting may not name a header the node needs (credentials, framing, `host`, `securitytenant`, `x-forwarded-for`, the proxy secret), and the attribute prefix may not take one of those or the user or roles header, since the server strips them.

**Stripping.** When a proxy domain is configured, the server removes these headers from every request's head before the guard, the router or `plan()`:

- the user header;
- the roles header;
- every header whose name starts with the attribute prefix;
- `x-oss-proxy-secret`.

The strip happens in the same place as `take_trusted`, so a parked request is stripped again on replay. It happens whether or not the request is a proxy request, so no handler and no plugin proxy ever sees these headers. On a proxy request, they become claims. The stripping code lives in `oss-rest` beside `trusted.rs` and returns one struct (address, subject, transport, claim ranges), so `conn.rs` gains only a call.

**Claims to identity.** The claims become `Identity::token(user, roles)`, the same identity a JWT makes (ADR 0091):

- Roles come only from the role mappings that name the backend roles. A mapping's `users` list does not apply.
- A user that names a stored user or the static administrator is refused with `401`, checked against the snapshot on every request. Stock lets a proxy assert any user. This rule is stricter, as ADR 0091 is for tokens.
- A user with a reserved prefix (`cert:`, and stock's `plugin:` and `token:`) is refused, and the refusal stops the domain chain, as on stock.

The claims have these limits:

- **User:** one header, at most 256 bytes, UTF-8, not empty, no control character.
- **Roles:** one header, at most 64 entries of at most 256 bytes after splitting and trimming. Empty entries are dropped.
- **Attributes:** at most 32 headers under the prefix, each value at most 1 KiB. They become `attr.proxy.<name>`, and `attr.proxy.username` is set to the user, as on stock. They are kept on the identity for slice 7's substitution.

A repeated user, roles or attribute header, or anything past these limits, gets `401` with the one body every `401` has.

A proxy request without a user header falls through to the request's other credentials, as stock's chain does. On a proxy request, the proxy domain comes before basic and JWT.

**The address of a proxy request.** The `X-Forwarded-For` lines are joined in order with commas, and the rightmost entry is taken. That entry is the address the trusted proxy appended, which matches stock with one listed internal proxy.

- An entry may be `ip`, `ip:port` or `[v6]:port`.
- If the entry does not parse, the request has no address; it does not fall back to the proxy's own.
- If there is no `X-Forwarded-For` header, the address is the connection's.

Only one proxy hop is trusted. A setting for trusted hops inside a verified proxy's chain (a load balancer, then nginx) is a later option.

### Anonymous authentication

`OSS_SECURITY_ANONYMOUS_AUTH` turns it on; it is off by default, as on stock. When it is on, a request asks for anonymous login if it carries `auth_type=anonymous`, or, without that parameter, if it has no `Authorization` header. This is stock's `isRequestForAnonymousLogin`.

Such a request acts as `Identity::token("opendistro_security_anonymous", ["opendistro_security_anonymous_backendrole"])` when no domain gave credentials: no verified non-proxy subject and no proxy claims. The rules:

- Bad credentials are still `401`. Anonymous is never a fallback after a failed check, and a refused proxy claim stops the chain. As built, a request that sends `Authorization` is always checked, even with `auth_type=anonymous`.
- The requested tenant applies, as for any identity.
- A request whose preface marks it as gRPC is refused with `400` (`Anonymous auth not supported over gRPC`), as on stock. gRPC reaches the server only through the edge, so the preface always marks it.
- A stored user cannot take the anonymous name.

### Identity to Java nodes: deferred

The plugin proxy keeps slice 1's behaviour. It forwards the client's `Authorization` and no proxy or address header, and Java nodes must not list these nodes in `xff.internalProxies`.

Carrying an identity this node verified to Java nodes moves to slice 14. There, the node mints a short-lived on-behalf-of JWT per identity, signed with the cluster key and holding the backend roles, and stock's JWT domain on the Java side verifies it. The cost is one HMAC per request, or one cached signature per identity. There is no address trust, no store read and no outbound call.

## Alternatives rejected

- **Trusting a loopback or private peer.** ADR 0058 forbids it, and a local process could forge it.
- **Trusting a client's `X-Forwarded-For`.** Any client could pick its address and, behind a proxy domain, its identity.
- **Keeping the per-request headers and adding an address header.** Passthrough and gRPC would still carry nothing, and the secret would cross on every request inside the HTTP layer. A preface costs one write per connection, which the edge already opens per stream, and no client header can be mistaken for it.
- **The edge parsing HTTP/1.1 itself to use `write_head`.** That adds a second HTTP/1.1 parser in the edge and per-request work, to get what one preface gives.
- **Forwarding identity to Java nodes by `xff.internalProxies`.** Any process that can send from a node's address could claim any user: a webhook sink, a reindex from a remote, a sidecar, a pod on the host network. Stock's Java-side `users` mappings would also undo the token rule here.
- **Certificates only.** A proxy that can add a header but not present a certificate would have no proxy domain. The secret is kept, under the edge-only, no-plain-HTTP and throttling conditions.
- **Signing the claims with an HMAC over user and roles.** Stock proxies do not do it. A secret or certificate over TLS gives the same guarantee using the headers stock proxies already send.

## Consequences

**Cost:**

- No store request and no outbound call.
- Per connection: one preface write and parse, under 512 bytes.
- Per request: name compares over headers the parser has already split, at most one SHA-256 for the proxy secret, and a lookup in a small set of names.
- Memory is bounded by the limits above, and an idle node does nothing.

**ADR 0099's transport changes.** Its subject now rides in the preface. Its rules stand: what the edge extracts, the `cert:` identity, and a certificate winning over `Authorization`. They now cover passthrough too.

**Switches.** Each feature is off until configured:

- proxy: a listed subject or the proxy secret;
- anonymous: `OSS_SECURITY_ANONYMOUS_AUTH`.

The preface and the address follow from the secret being set, which means an edge exists. They have no downside, so they have no switch.

**Settings.** All of the above are per-node environment, like the other domains, until slice 8 stores `config`. The proxy secret stays environment after that, since secrets stay environment.

**Compatibility gaps,** recorded in `docs/compatibility.md`:

- A proxy user cannot be a stored user or the administrator.
- `users` mappings do not apply to proxy identities. Map backend roles instead; that is the migration for setups that map proxy users by name.
- Only one trusted hop.
- No `remoteIpHeader` rename.
- No identity forwarded to Java nodes until slice 14.
- Behind a load balancer, the address is the balancer's until the edge reads PROXY protocol.

**Tests:**

- **Preface:**
  - These are refused: a forged preface without the secret, a repeated or oversize field, and a direct client sending the signature.
  - A connection without a preface has no address.
  - Passthrough, h2, h3 and gRPC each carry the address.
  - The edge refuses a non-loopback upstream when the secret is set.
- **Stripping:**
  - A lone forged `x-oss-client-addr`, subject or secret header is stripped.
  - Proxy claims from a non-proxy are stripped before every handler and the plugin proxy, including prefix-matched attributes and again on a parked replay.
- **Claims:**
  - A user naming a stored user, the administrator or a reserved prefix is refused.
  - Repeated and oversize claims are refused.
  - Wrong proxy secrets are throttled, and the secret is refused on a connection without edge facts.
- **Anonymous:**
  - It answers only without credentials or with `auth_type=anonymous`.
  - Bad credentials stay `401`.
  - gRPC gets `400`.

## Review record

Both reviewers were briefed with the code and the stock sources, not the proposal's conclusion, and both returned "accept with changes". They agreed on these blocking findings, all folded in above:

- TLS passthrough and gRPC carried nothing, hence the per-connection preface.
- Forwarding identity to Java nodes by address trust contradicted the spec, so it is deferred to a signed token in slice 14.
- The loopback rule must hold whenever the secret is set.
- The proxy secret needed the edge-only, no-plain-HTTP and throttling conditions. One reviewer would drop the secret and the other would keep it; these conditions answer both.

Non-blocking findings adopted:

- strip attribute headers by prefix;
- `401` for repeated claim headers;
- the `X-Forwarded-For` joining and parsing rules;
- `attr.proxy.username`;
- the roles-separator check;
- `hosts` rules failing closed;
- the module split.

On `users` mappings for proxy identities, one reviewer suggested allowing them, since collisions are refused. The other said to keep the stricter rule and record the gap. This ADR keeps ADR 0091's rule and records the gap; it can be loosened later without a security cost.
