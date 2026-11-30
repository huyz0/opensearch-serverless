# oss-plugin-sdk: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- This crate is what a plugin author links; the node never links it ([ADR 0080](../../docs/adr/0080-one-plugin-system-three-tiers.md), section 1a). It depends on `oss-ext` and nothing else.
- Every export is wrapped in `catch_unwind`: a panic answers the module-failure status and never unwinds into the host.
- Every `unsafe` block has a local allow, a `// SAFETY:` comment and one operation.
- A plugin answers into the buffer the host lent it and never hands the host memory it allocated.
