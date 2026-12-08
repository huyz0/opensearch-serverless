# 0144: A client certificate can name its user by the whole subject DN

**Status:** Accepted after two independent reviews and a tie-break, 2026-12-07 (both "accept with changes"; the tie-break chose the separate prefix; record at the end)

## Context

Stock's `clientcert_auth_domain` (`HTTPClientCertAuthenticator`) names the user by the value of `username_attribute` when one is set, and otherwise by the whole subject DN, as Java's `X500Principal.getName()` prints it (RFC 2253). Role mappings then list that DN under `users`. Here ([ADR 0099](0099-a-verified-client-certificate-reaches-the-server-in-a-header-only-the-edge-can-set.md), [ADR 0140](0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md)) the edge reads exactly one attribute (`OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE`, default `CN`), at most 128 bytes, and sends it in the per-connection PROXY v2 preface (at most 512 bytes); the server makes the identity `cert:<name>` with backend role `cert:<name>`.

The name is read once per connection on the edge; nothing touches the store. The change is in how the name is printed, how long it may be, how the server tells a DN from an attribute value, and in the settings that list certificate names (`OSS_SECURITY_PROXY_SUBJECTS`, ADR 0140; `OSS_SECURITY_LDAP_AUTHZ_DOMAINS=cert`, [ADR 0143](0143-ldap-gives-roles-to-users-of-other-domains.md)).

## Decision

1. **`OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE=DN`** (exactly, as the other values) names the user by the whole subject DN. The default stays `CN`, so certificate users already mapped as `cert:<cn>` keep their mappings. Stock's default is the DN; the docs say so.
2. **The DN is printed exactly as `X500Principal.getName()` prints it**, and recorded Java output defines the format (`fixtures/x500-names/names.tsv`, 45 names from OpenJDK 21, each printed byte for byte by the edge or refused): RDNs from last encoded to first, `,` between RDNs, `+` between the values of one RDN in encoded order; `CN`, `C`, `L`, `ST`, `STREET`, `O`, `OU`, `DC`, `UID` by keyword and every other type by its dotted OID; values of UTF8String, PrintableString, IA5String, GeneralString, TeletexString (Latin-1) and BMPString as text, every other value (other string types, non-strings, constructed or non-universal encodings, and every type without a keyword) as `#` and the lowercase hex of its DER encoding; `\` before every `,` `=` `+` `<` `>` `#` `;` `"` `\` wherever it appears, before each space or carriage return of a leading or trailing run, and NUL as `\00`.
3. **Refused** (no identity sent, the client may still send credentials): an empty subject; a value not valid in its string type (non-ASCII bytes in PrintableString, IA5String or GeneralString, which Java prints as Latin-1 mojibake; malformed UTF-8 or UTF-16); a printed DN holding a control character (Java prints them raw, into logs and audit records) or U+2028/U+2029; a printed DN over 512 bytes, checked as it is built.
4. **Its own preface field.** A DN travels in TLV type `0xE3`, never in the attribute field `0xE1`; both in one preface is a bad preface. The edge's preface bound rises from 512 to 1,024 bytes (the largest it writes: 16 + 36 for IPv6 + 3 + the secret + 3 + 512 + 4); the server reads at most 128 bytes in `0xE1` and 512 in `0xE3`. Edge and server are one binary, so both bounds move together; a server without this change ignores `0xE3` and the client is unauthenticated, never someone else.
5. **Its own namespace: `certdn:<DN>`**, with backend role `certdn:<DN>`, added to the names a proxy may never claim. Under `cert:`, a certificate whose CN is literally `CN=admin,O=acme` would be the DN user `CN=admin,O=acme` on any node in attribute mode (a rollback, a mode switch, a mixed configuration), and many CAs let requesters choose the CN. Neither prefix matches stock's bare DN under `users`, so a mapping copied from stock is rewritten either way: `users: ["CN=alice,O=acme"]` becomes `backend_roles: ["certdn:CN=alice,O=acme"]`.
6. **`OSS_SECURITY_PROXY_SUBJECTS` in DN mode** is split on unescaped `;` (a printed DN always writes `;` as `\;`), and each entry must be a DN exactly as the edge prints it, or the node does not start (`CN=nginx, O=acme` with a space, `cn=` or a comma list left from attribute mode are refused). In attribute mode an entry holding `=` is refused. A listed DN matches only a DN the edge vouched for, a listed value only an attribute value.
7. **LDAP authorization** (`cert` in `OSS_SECURITY_LDAP_AUTHZ_DOMAINS`) covers both kinds, cached apart. A DN is searched with the user search filter as `{0}` (escaped), never read as a base (ADR 0143 decision 2); an operator matching certificate DNs to entries writes a filter such as `(distinguishedName={0})`, which works only when the CA issues certificates with the directory DN, and OID-typed parts (`1.2.840.113549.1.9.1=#…`) will not match a directory's own form. An attribute value holding `=` is never looked up, so it cannot stand for a DN under a DN-matching filter. The cache bound (ADR 0143) now counts name bytes with role bytes: 4 MiB in all.

## Alternatives rejected

- **Default to the DN, as stock:** every existing `cert:<cn>` mapping would map nothing after an upgrade, silently.
- **Keep `cert:` for DNs:** the CN-as-DN collision of decision 5.
- **Refuse `=` in attribute values instead of a new prefix:** changes today's behaviour, must cover every attribute, and an older binary (a rollback) lacks the refusal.
- **Hex-escape control characters:** a name no stock mapping writes, for certificates that almost never carry them.
- **A comma list in DN mode, or one DN only:** commas are inside DNs; several proxies are common.

## Consequences

- No store request and no new outbound call; one subject print per TLS connection on the edge, bounded by 512 bytes of output.
- The preface grows by at most 512 bytes per upstream connection, and the server's preface buffer from 512 to 1,024 bytes of stack per connection read.
- Off by default (`CN` stays the default); a node without the setting behaves as before, except that `certdn:` is now reserved from proxies and an attribute-mode proxy list may not hold `=`.

## Review record

Two independent reviews, both "accept with changes". Both: keep `CN` as the default; the first draft's escaping rules were wrong (Java escapes `=` and `#` anywhere, NUL as `\00`); pin the format with recorded Java output; validate the proxy list at start; restate the cache bound; warn that a certificate DN is rarely the directory DN. One review required a separate `certdn:` namespace (the CN-as-DN collision); the other preferred keeping `cert:` for its reserved-namespace property. A tie-break review chose `certdn:` (it holds on a rolled-back binary and costs one sentence of docs) and added that the LDAP lookup must keep the kinds apart. The recorded fixtures settled the Java details: string types and their decoding, lowercase hex, leading and trailing runs escaped.
