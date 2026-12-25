# oss-stock-tls

Transport TLS for a stock member joining a cluster that runs the security plugin ([spec](../../docs/specs/stock-transport-tls/SPEC.md)): every channel is TLS with a client certificate both ways, a peer is a node only when its certificate's principal matches `plugins.security.nodes_dn` or carries the node OID, and every request this member sends names its cluster as the plugin's own nodes do.

## Owns
The `ChannelSecurity` the member gives its transport server and client: the rustls session over one socket read and written from two threads at once, the handshake within the transport's deadline, the plugin's node check and its refusals, and the settings it reads from PEM files.

## Depends on
`oss-transport` (the channel seam), `oss-x500` (the plugin's principal), `oss-obs` (logs); `rustls` with `ring`, `x509-parser`, `regex`.

## Entry points
`TlsSettings` (what the member read from its settings), `StockTls::new(settings)` (refuses a bad certificate, key or pattern), then `StockTls::security()` for `ServerConfig::security` and `ClientConfig::security`. `NodeNames` is the plugin's `nodes_dn` matcher.
