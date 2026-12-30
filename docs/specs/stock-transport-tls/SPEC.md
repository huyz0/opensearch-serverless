# Stock member over the security plugin's transport TLS

## Serves

The last part of milestone M1 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): the stock member joins a 3.10.0 cluster that runs the security plugin, whose transport is TLS only, before M2 puts indices on Rust nodes. Today the member refuses a TLS peer by name (stock-member AC-15).

## What the security plugin requires of a node (3.10.0.0)

- **TLS on every transport channel, both ways, with a client certificate.** `SecuritySSLRequestHandler` refuses a request that arrived without an SSL session ("No ssl handler found (SG 11)") or without an X.509 peer certificate ("SG 12"), unless the cluster runs dual mode.
- **A node certificate.** The peer certificate's principal (`DefaultPrincipalExtractor`: `X500Principal.toString()` re-joined from its RDNs; also tried without spaces) must match `plugins.security.nodes_dn` (wildcards, case ignored), or carry the OID `plugins.security.cert.oid` in a SAN (`DefaultInterClusterRequestEvaluator`). Otherwise a request is refused (`clusterWrongNodeCertConfigException`, for any action).
- **The cluster-name header.** A request is a local cluster node's only when its thread-context header `_opendistro_security_remotecn` equals the cluster name (`SecurityRequestHandler.addAdditionalContextValues`); Java's `SecurityInterceptor` puts it on every request it sends.
- Other `_opendistro_security_*` headers Java sends (user, origin, remote address) are Java-serialized objects: the member ignores them, and sends none.
- The transport certificate files are PEM (`plugins.security.ssl.transport.pemcert_filepath`, `pemkey_filepath`, `pemtrustedcas_filepath`); keystores (JKS, PKCS#12) are the other form.

## Change

Shape decided by two independent design reviews, which agreed: a hook in `oss-transport`, TLS in a stock-family crate.

- **A channel seam in `oss-transport`.** A `ChannelSecurity` trait with `accept(TcpStream)` and `connect(TcpStream, peer, deadline)`, each giving a channel: a read half, a shared write half (write, timeouts, shutdown), and a per-channel `authorize(action, headers)` run in the existing request precheck. The default is plain TCP with today's `try_clone`, no extra copy and no per-byte dispatch, so a serverless build compiles no TLS code and behaves as today. Headers the transport sends on every request come from the same seam.
- **A new crate `oss-stock-tls`** (`crates/stock-tls/`, layer 2, stock family), depended on only through oss-node's `stock` feature, implements it with rustls 0.23 (ring, the version oss-edge pins): TLS 1.2 or 1.3, the peer's chain verified against the trusted CAs, a client certificate required inbound and presented outbound.
- **Full duplex on one TLS session.** A write takes the channel's write lock, seals the frame into records under the session lock (16 MiB frames in a loop), and writes them while still holding the write lock, so records stay in order; the session lock is never held during socket I/O. A read takes the session lock only to process bytes already read; records it produces (TLS 1.3 key updates, alerts) are flushed through the write lock. A wait for readability counts plaintext rustls already holds. rustls buffers are bounded: plaintext waiting to be sealed by `set_buffer_limit` (64 KiB), raw reads by an 18 KiB buffer (`// ALLOC:`). A reader flushes the records it produced only when the write lock is free, so a reader never waits behind a writer. The TLS handshake runs on the channel's own thread, within the handshake timeout inbound and the connect deadline outbound; a peer that stalls in it is given up as unreached.
- **The node certificate check inbound.** The peer's principal is computed once per channel as the plugin's `DefaultPrincipalExtractor` computes it: `X500Principal.toString()` re-parsed by `LdapName` and joined from `Rdn.toString()` with `,` (not `getName()`; they differ on EMAILADDRESS, SERIALNUMBER, unknown OIDs and multi-valued RDNs). A peer is a node when the principal, or the principal without spaces, matches `plugins.security.nodes_dn` (wildcards and `/regex/`, case ignored), or a SAN carries the OID `plugins.security.cert.oid` (default `1.2.3.4.5.5`). Refusals run in the plugin's order: a header that, trimmed and lowercased, starts with `_opendistro_security_ssl_` is refused first; then, from a peer that is not a node, an `internal:*` or shard (`[`) action other than the transport handshake is refused as an `OpenSearchSecurityException`, and any other action with `clusterWrongNodeCertConfigException`'s reason. A principal that cannot be printed (an undecodable value) is no node, whatever OIDs the certificate carries. The DER walk and both printers (the edge crate's `getName()` one and this one) move into a core crate at layer 1 or below, so oss-edge and oss-stock-tls share them.
- **The header outbound.** With TLS on, every request the member sends carries `_opendistro_security_remotecn: <cluster name>` (without it a Java node takes a node-certificate request as a trusted remote cluster's, so only a frame test can show it is sent). It also carries `_opendistro_security_origin_header: LOCAL`, as Java's `TransportIdentityContext.propagateOrigin` adds to a request that has no origin yet: every request the member sends begins on the member, with no user, and the plugin's `SecurityFilter` lets such a request through from a local cluster node only with that origin (else `No user found for <action>`, first seen on a hybrid shard's `indices:admin/mapping/auto_put`). The member sends no other `_opendistro_security_*` header.
- **Settings**, node-local bootstrap values read like the other stock keys: `plugins.security.ssl.transport.enabled`, `pemcert_filepath`, `pemkey_filepath`, `pemtrustedcas_filepath`, `plugins.security.nodes_dn`, `plugins.security.cert.oid`; hostname verification from core's `transport.ssl.enforce_hostname_verification` first, then the plugin's deprecated `plugins.security.ssl.transport.enforce_hostname_verification`, default true, matched against the peer's IP SAN (the member connects by address, so `resolve_hostname` either way checks the IP and fails closed on a DNS-only certificate); the core and plugin forms of one key both set is refused. Refused by name at start: `pemkey_password` (an encrypted key), any keystore setting, `extended_key_usage_enabled`, `enabled_protocols`, `enabled_ciphers`, dual mode (`plugins.security_config.ssl_dual_mode_enabled`), `principal_extractor_class`, `nodes_dn_dynamic_config_enabled`, core `transport.ssl.dual_mode.enabled`, `plugins.security.ssl_only`. `plugins.security.disabled: true` means no TLS. With TLS off or no certificate path, a TLS peer is refused as today.
- **Rig.** `rig.py up --dist bundle --security` starts the bundle with transport TLS on: a CA and node certificates generated per run (IP SANs, serverAuth and clientAuth), `nodes_dn` naming the Java nodes and the member, hostname verification on.

Not changed: a serverless node's transport, handshake, action table and requests; the TLS-record refusal of a member without TLS configured. Out of scope: dual mode, `nodes_dn` set through the security API, keystores.

## Acceptance criteria

- AC-1: over loopback, an `oss-transport` client and server with `oss-stock-tls` exchange requests both ways on one channel while a read waits, at frame sizes up to 16 MiB; with a small socket send buffer both ends write 16 MiB frames at once from several threads, and a peer-forced key update mid-stream, all complete within a time bound.
- AC-2: the server refuses a TLS peer that presents no client certificate, or one not signed by a trusted CA, at the handshake; the client refuses a server certificate not signed by a trusted CA, and with hostname verification on, one whose SANs do not name the address; a peer that stalls mid-handshake is given up within the timeout.
- AC-3: the principal printer equals Java's `DefaultPrincipalExtractor` on recorded rows (new fixture rows from Java, covering EMAILADDRESS, SERIALNUMBER, an unknown OID and a multi-valued RDN); a peer matching no node DN and carrying no node OID gets the plugin's refusal for any action; a `_opendistro_security_ssl_` header is refused.
- AC-4: with TLS on, every request the member sends carries `_opendistro_security_remotecn` set to the cluster name and `_opendistro_security_origin_header: LOCAL`, and no other `_opendistro_security_*` header (a frame test).
- AC-5: in the rig with the security plugin's transport TLS on and hostname verification on, `scripts/stock-rig/member.py` passes as it does without TLS, and stock-member AC-9/AC-10 hold (`_cat/nodes`, `_nodes/stats`, `_stats`, a pipeline put).
- AC-6: a member whose certificate is not in the Java nodes' `nodes_dn` does not join, and its log names the refusal the manager sent.
- AC-7: a serverless node's transport is unchanged: the transport suite and `crates/node/tests/it/serverless_no_stock_actions.rs` pass with no assertion edited, the no-stock test run passes, `cargo tree -p oss-node --features reader,writer,coordinator` reaches no `oss-stock-tls`, and a serverless node given `plugins.security.ssl.*` keys starts as before.
- AC-8: each setting refused by name above is refused at start naming it, as is a missing certificate file.
- AC-9: a member answers the security plugin's reload broadcast `cluster:admin/opendistro_security/config/update[n]` (sent to every node after each change to the plugin's configuration index) at once, as reloaded, naming the types it was sent, and logs them; it holds no security configuration to reload. Without it a change through `_plugins/_security/api` or `securityadmin` is written but answers 500 "Failed node [<member>]" while a member is joined (seen on the rig before the fix).

## Test plan

- AC-1, AC-2, AC-4: loopback tests in `oss-stock-tls` with certificates generated in the test.
- AC-3: recorded Java rows plus a loopback test with a certificate outside the node DNs.
- AC-5, AC-6: the rig, run in the slice's evidence.
- AC-7: the existing suites and a `cargo tree` check.
- AC-8: config unit tests.
- AC-9: the wire's round trips (ported from the plugin's 3.10.0.0 classes, read from the bundle's jar with `javap`), a handler test, and `rig_security_reload.py` on the security rig, seen failing (500) with a member built before the handler.

## S3 request budget

None: transport only. Stock member: zero requests.

## Switch

TLS is on when the security plugin's transport settings are given, as a Java node's is.
