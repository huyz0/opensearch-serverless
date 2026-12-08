# oss-xmldsig

A strict XML parser, exclusive XML canonicalisation and enveloped XML-DSig verification, for the one narrow profile SAML responses use ([ADR 0146](../../docs/adr/0146-saml-assertions-are-exchanged-for-a-token.md)). Sans-IO: bytes and keys in, a verified element out. It depends on no other crate of this repository, so it can move to its own.

## Owns

- Parsing untrusted XML into a bounded tree (`Document::parse` under `Limits`), refusing DTDs, comments, processing instructions, unknown entities, undeclared prefixes, duplicate attributes and non-UTF-8 input; line ends and attribute values normalised as XML 1.0 requires.
- Exclusive canonicalisation 1.0 without comments of a subtree, with `InclusiveNamespaces` and one excluded descendant (`exclusive`).
- Verifying an enveloped signature (`verify_enveloped`): the `Signature` is a direct child of the element it signs, one `Reference` to that element's `ID`, exactly the enveloped and exclusive transforms, SHA-256/512 digests, RSA-SHA256/512 or ECDSA-SHA256/384 (raw `r||s`), checked against the caller's keys only; `KeyInfo` is ignored and every `ID` must be unique.

## Depends on

Nothing in the workspace. `ring` (signatures, digests), `x509-parser` (a certificate's public key), `base64`, each pinned.

## Entry points

`Document::parse(bytes, Limits)`; `Document::{is, attr, text, child_elements, elements, within, namespace_of}`; `exclusive(doc, apex, exclude, inclusive, out)`; `PublicKey::from_certificate(der)`; `verify_enveloped(doc, signature, keys) -> signed element`; `unique_ids(doc)`.

## Behaviour

- **The JDK is the oracle** (`tests/jdk.rs`): each case under `fixtures/cases/` canonicalises to the bytes `javax.xml.crypto.dsig` recorded, and SAML responses the JDK signed (assertion, response, both; RSA and EC) verify, with SignedInfo's canonical bytes equal to the JDK's. Recipe: `fixtures/README.md`.
- **Planted attacks** (`tests/attacks.rs`): a changed value, a comment in a NameID, a changed signature, a duplicate ID, a Reference to another element, a moved signature, HMAC/SHA-1/with-comments methods, an extra Reference or transform, an entity declaration, and a swapped `KeyInfo` certificate.
- **What the caller still owns:** which element it reads. A verified element is returned by node; reading claims anywhere else in the document is the caller's mistake to avoid (the SAML layer reads only inside the returned node).
