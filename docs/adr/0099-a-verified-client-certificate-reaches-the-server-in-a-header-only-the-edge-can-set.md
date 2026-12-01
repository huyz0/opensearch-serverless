# 0099: a verified client certificate reaches the server in a header only the edge can set

**Status:** Proposed (needs an independent review before it is accepted)

## Context

The edge ([ADR 0058](0058-modern-protocols-front.md)) terminates TLS and bridges every stream to the HTTP/1.1 server over loopback, so the server never sees the client's certificate. Client-certificate authentication needs the verified subject to cross that bridge. The main listener is reachable by any client, and ADR 0058 forbids treating a loopback peer as privileged, so the subject cannot travel in a plain header (a client could send it) and the loopback address cannot vouch for it.

## Decision

The node generates a random 32-byte secret at start and gives it to the edge and to the server. The edge verifies the client certificate against `edge.tls.client_ca` (optional: a client without one connects), removes any `x-oss-client-dn` and `x-oss-client-secret` the client sent, and for a verified certificate adds the subject and the secret to the bridged request. The server reads `x-oss-client-dn` only when `x-oss-client-secret` matches by constant-time compare, and removes both headers from every request before any handler or guard sees headers. The guard's identity for a subject is a name (a subject attribute, `CN` by default) with no backend roles; the role mappings map it. A stored user's or the administrator's name is refused, as for JWT. Without the edge, no secret is configured and the server drops the headers always.

## Alternatives rejected

- Trust loopback peers: forbidden by ADR 0058, and a local process could forge it.
- A signed subject (an HMAC over it): not needed, because the channel is in-process and a shared secret per process is enough; signing would add a verifier and key handling for the same guarantee.
- Terminating mTLS in the server: the server has no TLS and ADR 0006 rules it out.
- A Unix-socket upstream: removes the secret but changes the edge's bridge for every request.

## Consequences

The secret lives in process memory only and changes at each start; the header values are never logged (the audit log holds the resolved name). A node started with a listener open to the same machine's processes is as safe as the secret's confidentiality: a process that can read this process's memory can already do anything. HTTP/3 does not carry certificates in this slice. A reload of the CA file is a restart, as for the certificate.
