# 0192: Kerberos (SPNEGO) by a native ticket acceptor, without GSSAPI

**Status:** Accepted after two independent reviews (2026-12-08), which agreed on the option and on the conditions below.

## Context

Stock's `kerberos` authentication domain (`HTTPSpnegoAuthenticator`) takes `Authorization: Negotiate <base64>`, accepts the GSS token with JGSS and the node's keytab, and makes the client principal the user (`alice/admin@EXAMPLE.COM`, the realm stripped by default to `alice/admin`). No KDC is contacted while accepting: the keytab key opens the ticket, the ticket's session key opens the authenticator. Without a token it answers 401 `WWW-Authenticate: Negotiate` with the body `{"error":{"header":{"WWW-Authenticate":"Negotiate"}}}`; it sends no answer token on success. Its node settings are `plugins.security.kerberos.krb5_filepath`, `.acceptor_keytab_filepath` and `.acceptor_principal`; the domain's are `krb_debug` and `strip_realm_from_principal` (default true). Until now a `kerberos` domain is refused at validation. Slice 12 of the security-parity spec named a native-tier plugin over GSSAPI.

## Options

- A. A native-tier plugin dlopening MIT krb5's GSSAPI (ADR 0080).
- B. A ticket acceptor in this code base, over the keytab.
- C. The `sspi` crate's Kerberos server.
- D. Keep refusing, point to the trusted-proxy domain.

## Decision

B, and D's refusal stays until B is served. Both reviews rejected A (memory-unsafe ASN.1 parsing of every client's input in process, MIT krb5 and a `krb5.conf` on every node image, a file replay cache on stateless nodes, untestable without the system library) and C (some forty dependencies with pinned pre-release crates; its server keeps only the first component of the client name, so `alice/admin` becomes `alice`, and its replay set is unbounded).

The acceptor, under the conditions both reviews set:

- **Tokens:** a SPNEGO `NegTokenInit` whose mechanism token is Kerberos (OID 1.2.840.113554.1.2.2 or the Microsoft variant 1.2.840.48018.1.2.2), or the raw Kerberos GSS token; an AP-REQ (`TOK_ID` 01 00). A header over 64 KiB is refused before decoding. DER is read by our own bounded reader (length bounds, depth bound, no indefinite lengths).
- **Encryption types:** aes256-cts-hmac-sha1-96 (18) and aes128-cts-hmac-sha1-96 (17) only. DES, 3DES and RC4 are refused before any key is used. RFC 8009 (19, 20) waits for a vetted implementation. The crypto is ours over RustCrypto `aes` (single blocks; CBC with ciphertext stealing and the RFC 3961 key derivation written here, held to RFC 3962's test vectors) and ring's HMAC-SHA1, whose verify is constant time.
- **Checks, each with a test that fails it:** the ticket's server name is one of the acceptor principals and its realm the keytab's; the keytab holds that principal's key of the ticket's kvno and enctype; the ticket decrypts (usage 2) and is not INVALID; now is within the ticket's start (or auth) time and end time, give or take the skew; the authenticator decrypts with the session key (usage 11); its `ctime` is within the skew; its client name and realm equal the ticket's; its GSS checksum (type 0x8003) is well formed; the authenticator has not been seen before on this node.
- **Name:** every component of the client principal, joined with `/`, then `@realm`; `strip_realm_from_principal` (default true) removes `@realm` only. The user holds the backend role `kerberos:<user>`, which role mappings name, since a mapping's `users` list never applies to an identity another system vouched for (ADR 0091); the `ldap` authorization backend can add roles (`kerberos` as a listed kind). A name a stored user or the static administrator holds is refused, as the directory refuses it.
- **Replay cache:** per node, as JGSS keeps it per JVM: the first 16 bytes of the SHA-256 of the authenticator's ciphertext, kept for twice the skew, at most 262,144 entries (about 10 MiB). When full of entries younger than that, a new login is refused 401 and counted, never let through unchecked. A replay sent to another node is accepted, as in stock.
- **Mutual authentication:** stock never sends an answer token on success, so neither does this; an AP-REQ asking for mutual authentication is accepted the same way. A raw Kerberos token without it is accepted too (stock's JGSS gives no output token for it and stock then refuses: a refusal of a valid login, not a check).
- **Settings (ADR 0191):** the keytab path is a node-local secret, so environment: `OSS_SECURITY_KERBEROS_KEYTAB` (read at start; a bad file stops the node; rotation is a restart). `plugins.security.kerberos.acceptor_principal` (a list, like stock's) and `plugins.security.kerberos.clock_skew` (default `5m`, stock reads it from `krb5.conf`) are persisted dynamic cluster settings. `krb5_filepath` is not read: nothing contacts a KDC. `strip_realm_from_principal`, `krb_debug` (accepted, no effect: this node keeps no debug log) and `challenge` are fields of the stored `kerberos` domain; any other `config` key is refused.
- **Cost:** no object-store request and nothing while idle. Per login, two CBC-CTS decryptions of a few hundred bytes, two HMACs and two key derivations: about 10 µs, below stock's per-request keytab login.

## Consequences

- A `kerberos` domain in the stored configuration is accepted when the keytab and an acceptor principal are set, and refused 400 otherwise.
- Interop is pinned by tokens JGSS made against an Apache Kerby KDC (`fixtures/kerberos/`), accepted by stock's JGSS acceptor when recorded.
- The acceptor is a parser of attacker input: its DER reader gets a fuzz-style property test (any byte string is refused or accepted without panicking, within its bounds).
