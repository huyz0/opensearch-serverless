# oss-x500

Certificate subject names printed exactly as Java prints them, so a name the Rust nodes compare or send is the one a Java node would.

## Owns
Two printers of an X.500 name, each pinned by output recorded from OpenJDK 21 (`fixtures/x500-names/`):

- `rfc2253`: `X500Principal.getName()`, the RFC 2253 form the edge sends as a client certificate's user name ([ADR 0144](../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)).
- `principal`: the security plugin's `DefaultPrincipalExtractor`, `X500Principal.toString()` re-parsed by `LdapName` and joined from each `Rdn.toString()`, the form `plugins.security.nodes_dn` is matched against ([stock transport TLS](../../docs/specs/stock-transport-tls/SPEC.md)).

## Depends on
`x509-parser` only; nothing in the workspace.

## Entry points
`rfc2253::{dn_of, print, escape, MAX_DN_BYTES}` and `principal::{of_certificate, print}`.
