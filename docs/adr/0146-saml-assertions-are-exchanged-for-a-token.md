# 0146: SAML assertions are exchanged for a token, checked by a strict in-tree verifier

**Status:** Accepted after two independent reviews, 2026-12-07 (both chose option A, "accept with changes"; the changes are folded in below and summarised in the review record)

## Context

Stock's `saml` authentication domain (`HTTPSamlAuthenticator`, `AuthTokenProcessorHandler`, `Saml2SettingsProvider`, security@2d8200d0) serves OpenSearch Dashboards' SAML login:

1. An unauthenticated request is answered `401` with `WWW-Authenticate: X-Security-IdP realm="OpenSearch Security" location="<IdP SSO URL with a deflated, base64 SAMLRequest>" requestId="<id>"`. Dashboards redirects the browser there.
2. The IdP posts a `SAMLResponse` to Dashboards, which calls `POST _plugins/_security/api/authtoken` with `{"SAMLResponse": <base64>, "RequestId": <id>, "acsEndpoint": ...}`.
3. Stock validates the response with OneLogin java-saml (signature against the IdP's metadata certificate, `Destination`, `Audience`, `NotBefore`/`NotOnOrAfter` with skew, `InResponseTo` when a request id is given) and answers `{"authorization": "bearer <JWT>"}`: a JWT signed HS512 with the domain's `exchange_key`, carrying `sub` (NameID or `subject_key` attribute), `roles` (`roles_key` attribute, split on `roles_separator`), `saml_nif`, `saml_si` and `exp` (`jwt.expiry`, default 60 minutes).
4. Later requests carry that bearer token, checked like any JWT. `authinfo` offers `sso_logout_url`, a redirect-binding `LogoutRequest`.

IdP metadata (`idp.metadata_url` or `idp.metadata_file`, `idp.entity_id`) gives the SSO and SLO URLs and the signing certificates. Stock refreshes URL metadata in the background.

This server already verifies HS/RS/ES JWTs ([ADR 0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md), [ADR 0141](0141-jwt-header-url-parameter-several-keys-and-optional-exp.md)) and fetches OIDC keys in the background, never on the request path ([ADR 0093](0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md)). What it lacks is a SAML response verifier. XML signatures are the risky part: canonicalisation and signature wrapping have broken many SAML libraries.

## Options for the verifier

- **A. A strict in-tree verifier.** Parse with `quick-xml` (already a dependency) into a bounded tree, with no DTD, no entities and no processing instructions. Accept one profile only: one `Response`, at most one `Assertion`, no `EncryptedAssertion` in this slice. Signatures are enveloped, one `Reference` whose URI is `#` plus the `ID` of the very element consumed. Transforms are exactly enveloped-signature plus exclusive C14N (with `InclusiveNamespaces PrefixList`). Digests are SHA-256 or SHA-512 (SHA-1 behind a setting, off). Signatures are RSA-SHA256/512 or ECDSA-SHA256/384, checked with `ring` against the metadata certificates only (`KeyInfo` is ignored). `ID` values must be unique in the document. The consumed assertion is the signed node itself, never found again by a second lookup. Exclusive C14N is ported from the W3C spec, about 400 lines. It is checked differentially against the JDK's own `javax.xml.crypto.dsig` (OpenJDK 21 is in the sandbox), with recorded fixtures for every transform, namespace and attribute ordering case. There are planted wrapping attacks: a moved signature, a duplicate ID, an assertion beside a signed one, comments inside the NameID, and a signed `Response` wrapping an unsigned `Assertion` that is then read. There is no C dependency.
- **B. The `xml-sec` crate** (pure Rust, 0.1.x). Its README says the API is unstable and it should not yet be used in production.
- **C. `samael` with `libxmlsec1`, `libxml2` and `libxslt`**, in-process. This is a large C stack that parses attacker-controlled XML inside the node.
- **D. `samael` in a native-tier plugin** ([ADR 0080](0080-one-plugin-system-three-tiers.md)). The same C stack, behind the plugin ABI. It is isolated from the node's code, but still in its address space.

Chosen: **A**. B is not for production by its own account; C and D run a C stack with a long CVE history on unauthenticated XML, and a native plugin shares the node's address space, so D isolates nothing. The profile is what OneLogin accepts in practice from the IdPs Dashboards users configure: Okta, Azure AD/Entra, Keycloak, ADFS, Auth0 and Google all sign the Response or the Assertion with exclusive C14N and RSA-SHA256. Narrow and checked beats general and audited by nobody here.

## Decision

### Parsing and signature rules (each a tested rule)

- **One parse, one tree.** The verifier and the claim reader use the same tree; the assertion read is the verified node itself, found by position, never by a second ID lookup.
- **Refused anywhere:** a DOCTYPE, a processing instruction, a comment, an entity other than the five predefined and character references, a non-UTF-8 encoding, depth over 64, more than 4,096 nodes. Refusing comments removes the comment-in-NameID attack; text is read through one accessor that joins text and CDATA.
- **Normalisation as XML 1.0 does** before canonicalising: CRLF to LF, attribute-value whitespace to spaces (character references kept), each pinned by a JDK fixture.
- **Signatures.** At most two: each a direct child of `Response` or `Assertion`, and each present must verify. `SignedInfo` `CanonicalizationMethod` is exclusive C14N without comments; one `Reference`, its URI `#` plus the `ID` attribute (only `ID`, not `Id` or `xml:id`) of the Signature's parent; transforms exactly enveloped-signature (removing only that Signature) and exclusive C14N with an optional `InclusiveNamespaces PrefixList`. `ID` values are unique in the document.
- **Exactly one `Assertion`** anywhere (counted by namespace and name at every depth, `Extensions`, `Advice` and `Object` included), and it is either signed itself or the child of the signed `Response` (how ADFS and Entra sign "response only"). An assertion outside the signed subtree is refused. `EncryptedAssertion` and `EncryptedAttribute` are refused in this slice.
- **Algorithms.** Digests SHA-256 or SHA-512 (SHA-1 refused); signatures RSA-SHA256/512 (RSA keys of at least 2048 bits, as `ring` requires) or ECDSA-SHA256/384 as raw `r||s` (`ring`'s fixed forms). HMAC methods are refused, and the method must match the certificate's key type. Digests are compared in constant time.
- **Keys** come only from the metadata's `KeyDescriptor`s whose `use` is `signing` or absent; each is tried, as stock's multi-certificate setting does, for rollover. `KeyInfo` in the response is ignored.
- **Oracles.** C14N bytes are compared with the JDK's `javax.xml.crypto.dsig`; the accept or refuse decision of every fixture (including planted wrapping attacks: a moved signature, a duplicate ID, a second assertion, a comment-split NameID, an assertion beside the signed one) was to be recorded from stock's own java-saml `SamlResponse.isValid` where it can be run, else taken from the rules above. In this slice no java-saml run is recorded: the decisions come from the rules, and the only independent oracle is the JDK (C14N bytes and a JDK-signed response, `crates/xmldsig/tests/jdk.rs`). Recording java-saml's decisions for the attack fixtures is a follow-up.

### Checks, as stock's strict java-saml runs them

- Status `Success`; `Issuer` equals `idp.entity_id` on the Assertion and on the Response when present.
- `Destination`, when present, equals the ACS URL; `AudienceRestriction`, when present, includes `sp.entity_id` (stock accepts both absent).
- At least one `bearer` `SubjectConfirmation` whose `Recipient` equals the ACS URL and whose `NotOnOrAfter` has not passed; `NotBefore`/`NotOnOrAfter` and `AuthnStatement` `SessionNotOnOrAfter` with java-saml's 180 s clock drift.
- `InResponseTo` equals `RequestId` when one is given; a response carrying `InResponseTo` without a `RequestId` is refused (stock rejects unsolicited responses with `InResponseTo`). An IdP-initiated response (no `InResponseTo`, Dashboards' `/acs/idpinitiated`) is accepted, as stock accepts it. `RequestId` comes from the caller and nothing is stored, so `InResponseTo` binds nothing on the server, as in stock.
- The ACS URL is `acsEndpoint` resolved against the Dashboards URL as stock's `getAbsoluteAcsEndpoint` does, else the Dashboards URL plus `/_opendistro/_security/saml/acs`. Stricter than stock: an absolute `acsEndpoint` must share the Dashboards URL's normalised scheme, host and port and end in `/saml/acs` or `/saml/acs/idpinitiated` (a documented difference).
- A missing subject or a duplicate attribute name is refused at the exchange.
- **Replay:** each node keeps the IDs of assertions it accepted until their `NotOnOrAfter`, at most 4,096 (oldest dropped first); only validly signed assertions enter it. A replay to another node is not caught, a documented limit: a cluster-wide cache would cost a store request per login.

### Configuration

Node settings, as the JWT and OIDC domains are configured today ([ADR 0093](0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md)): `OSS_SECURITY_SAML_METADATA_URL`, `_METADATA_FILE` or `_METADATA_CONTENT`, `_IDP_ENTITY_ID`, `_SP_ENTITY_ID`, `_DASHBOARDS_URL` (stock's `kibana_url`), `_EXCHANGE_KEY`, `_ROLES_KEY`, `_ROLES_SEPARATOR`, `_SUBJECT_KEY`, `_JWT_EXPIRY`, `_FORCE_AUTHN`. Setting a metadata source turns the domain on; a partial domain is a start error. Every node must hold the same exchange key. Reading stock's `config.yml` `saml` domain from the stored configuration is left to the slice that moves every authentication domain there.

### Metadata

Only from a background fetch (`https`, or loopback `http`): 1 MiB, 10 s, no redirect, every 10 minutes, the last good copy kept; a file or inline content is read at start. Parsed with the same strict parser under its own bounds; the `IDPSSODescriptor` is chosen by `idp.entity_id`, the SSO and SLO URLs by the HTTP-Redirect binding. Differences from stock: a copy is dropped after 24 hours of failed refreshes, and an aggregate over 1 MiB is refused. Before the first success SAML logins are `401` and other domains keep working. The request path makes no outbound call.

### The exchange and the token

- `POST api/authtoken` is open to an unauthenticated caller. Body at most 256 KiB, response decoded at most 512 KiB. Cheap checks (size, parse, structure, Issuer, times) run before the signature check. It has a bound on concurrent verifications (8, then `429`) and no failure count: the parse is linear in the input, so a junk post costs little, while a count on an open route lets any caller lock every SAML login out of the node (all calls come from the Dashboards server, so a per-address key would not help). Nothing touches the JWT bucket of [ADR 0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md). A refusal is `401` with the challenge, as in stock.
- Success is `{"authorization":"bearer <JWT>"}`: HS512, with the key derived as stock's `createJwkFromSettings` does (base64url-decoded, read as UTF-8, `padSecret`), so tokens from stock and from this server are interchangeable; claims `nbf`, `exp`, `sub`, `saml_nif` (short name), `saml_ni` (when `subject_key` is set), `saml_si` and the roles under the JWT roles key (`roles` by default). `jwt.expiry` follows stock's grammar; `AUTO` (the default) uses `SessionNotOnOrAfter` when present, else 60 minutes. Pinned by Java-recorded fixtures.
- **Bearer routing.** A token signed with the exchange key is checked only by the SAML domain, its identity mapped by the SAML keys; JWT and OIDC keep their own keys. A bearer token is tried against SAML's key first when its `alg` is HS512, else against the JWT or OIDC domain. As for every token domain here ([ADR 0091](0091-jwt-authentication-carries-an-identity-with-backend-roles.md)), a subject naming a stored internal user is refused, which stock does not do (documented).

### Challenge and logout

- An unauthenticated request with no credentials is `401` with `WWW-Authenticate: X-Security-IdP realm="OpenSearch Security" location="..." requestId="..."` (values escaped as stock's `escapeJava`), alongside the Basic challenge when Basic is on. The `AuthnRequest` is deflated and base64 for the HTTP-Redirect binding, asks for the HTTP-POST ACS binding, sends `NameIDPolicy AllowCreate`, an ID of at least 128 random bits that does not start with a digit, and `ForceAuthn=true` when the metadata has no SLO endpoint unless `_FORCE_AUTHN` says otherwise. Unsigned; signed requests come later. Nothing is stored.
- `authinfo` gains `sso_logout_url` for a SAML-token user, an unsigned redirect `LogoutRequest` built from the `saml_ni`/`sub`, `saml_nif` and `saml_si` claims. `sign_in_options` gains `SAML` when the domain is on.

### Cost

No store request. One metadata GET a node every 10 minutes while the domain is configured, none otherwise. Per login: one bounded parse and one RSA or EC verify. Memory: the replay set (4,096 entries) and the metadata copy (1 MiB at most) a node.

## Not in this slice

`EncryptedAssertion` and `EncryptedAttribute` (`sp.decryption_key`), signed `AuthnRequest` and `LogoutRequest`, HTTP-POST logout, the stored `config.yml` domain.

## Review record

Two independent reviews (2026-12-07), each given this ADR, ADRs 0091 and 0093, the JWT and OIDC code and stock's three SAML classes: both "accept with changes", both choosing A. Folded in: exact wrapping rules (one assertion by position, Signature placement, SignedInfo method pinned, `ID` only, unique IDs), refusing comments, DOCTYPE and processing instructions, XML 1.0 normalisation with fixtures, key selection by `use` with rollover, raw ECDSA, no HMAC methods, stock's strict checks (both Issuers, bearer confirmation and Recipient, `SessionNotOnOrAfter`, unsolicited `InResponseTo`, 180 s drift, optional Destination and Audience as stock), relative `acsEndpoint` resolution, stock's exchange-key derivation and claims (`nbf`, `saml_ni`, AUTO expiry), bearer routing, a separate throttle with cheap checks first, `ForceAuthn`, `AllowCreate`, `escapeJava` quoting, inline metadata, a per-node replay set, and a stock end-to-end oracle beside the C14N one. Disagreement: one review would require `Destination` and `Audience`; the other noted stock accepts them absent. Compatibility wins: checked when present.

Code review (2026-12-07), two independent reviews of the built slice, both "ship with fixes". Fixed: the parser decoded the whole remaining input for each character, quadratic on an open route (now one character at a time, with a timing-ratio test); the failure count is gone (a junk flood locked out every login, now only the in-flight bound); an exchange key under 32 bytes or not UTF-8 is refused at start; a named request id must be answered by the response, as java-saml checks; a stored `securityconfig` can switch the `saml` domain off or skip users; a fetch is retried every 30 s while nothing is held; the request path is tested to make no fetch. Kept: the replay set is per node (documented).
