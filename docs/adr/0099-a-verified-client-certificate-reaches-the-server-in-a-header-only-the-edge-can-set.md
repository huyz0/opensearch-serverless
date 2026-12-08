# 0099: a verified client certificate reaches the server in a header only the edge can set

**Status:** Accepted after independent review, 2026-12-01 (the review's blocking findings are folded in above). Its transport (two headers) is replaced by the edge preface of [ADR 0140](0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md); its rules on the subject stand.

## Context

The edge ([ADR 0058](0058-modern-protocols-front.md)) terminates TLS and bridges every stream to the HTTP/1.1 server over loopback, so the server never sees the client's certificate. Client-certificate authentication needs the verified subject to cross that bridge. The main listener is reachable by any client, and ADR 0058 forbids treating a loopback peer as privileged, so the subject cannot travel in a plain header (a client could send it) and the loopback address cannot vouch for it.

## Decision

The node generates a random 32-byte secret at start and gives it to the edge and to the server in a type with no `Debug` or `Display`. The edge verifies the client certificate against `edge.tls.client_ca` (client-authentication usage required, optional: a client without one connects, no CRL or OCSP), reads the leaf's subject once a connection, extracts the one configured attribute's value (`CN`) from the parsed certificate, and sends only that value in `x-oss-client-dn` with the secret in `x-oss-client-secret`. It sends nothing when the attribute is missing, repeated or in a multi-valued RDN, is not UTF-8, is empty, has leading or trailing whitespace, holds a control character or passes 128 bytes. `translate::write_head`, which every listener (h2c, tls, h3, grpc) shares, first removes every value of both names the client sent, then inserts its own; the added bytes count against the head bound. With `client_ca` set the edge's upstream must be a loopback address.

The server, in `conn.rs::handle` after the head is parsed and before the guard, the router or `plan()`, takes both headers out of the head on every request (parked and replayed ones too): the subject is kept only when each header appears once and the secret matches by constant-time compare over equal-length hashes. The headers are never visible to a handler or the plugin proxy, and the secret never enters `Admission`, which derives `Debug`. With no secret configured (no edge) the headers are always dropped.

A subject becomes the identity `cert:<value>` holding the one backend role `cert:<value>` (token identities take roles only from their backend roles, ADR 0091); role mappings reference that backend role, and the name cannot collide with a stored, administrator or directory name by construction. A JWT whose roles claim names the same string gets the same role, which is the issuer's to grant. The byte-exact name is matched with no normalisation. A certificate wins over an `Authorization` header on the same request (it cannot be downgraded); the audit line names the source and carries the name escaped as every audit field is.

## Alternatives rejected

- Trust loopback peers: forbidden by ADR 0058, and a local process could forge it.
- A signed subject (an HMAC over it): the channel is in-process, so a per-process secret gives the same guarantee without a verifier.
- Terminating mTLS in the server: the server has no TLS and ADR 0006 rules it out.
- A Unix-socket upstream: removes the secret but changes the edge's bridge for every request.
- Naming the identity by the bare CN with a deny list of stored and administrator names: a directory user's name is not in the stored set, so a deny list misses it; a prefix cannot.

## Consequences

The secret lives in process memory and crosses loopback in clear on a verified request: a process in the same network namespace with packet capture could read it, which is why the upstream must be loopback and why the secret changes at each start. HTTP/3 and gRPC carry no subject in this slice (a TLS gRPC call is as unauthenticated as today). A compromised client certificate stays valid until it expires or the CA file changes and the node restarts. No normaliser may be put between the edge and the server, since the strip relies on both parsing a header name alike; the server already refuses obs-fold and a space before the colon.
