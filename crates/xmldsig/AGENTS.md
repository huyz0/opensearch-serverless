# oss-xmldsig: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- **Extractable.** Depend on no crate of this workspace; pin every external dependency exactly.
- **Narrow on purpose.** Anything outside the profile in [ADR 0146](../../docs/adr/0146-saml-assertions-are-exchanged-for-a-token.md) is refused, never handled "leniently". A new accepted form needs a fixture recorded from the JDK and a planted attack beside it.
- **The JDK is the oracle.** Canonical bytes and signature results are compared with `javax.xml.crypto.dsig` recordings under `fixtures/`; regenerate them with the recipe in `fixtures/README.md`.
- **Bounded.** The parser refuses input past its `Limits`; nothing grows after that.
