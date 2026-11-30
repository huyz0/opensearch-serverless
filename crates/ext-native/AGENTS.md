# oss-ext-native: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- This is the one crate that calls foreign code ([ADR 0080](../../docs/adr/0080-one-plugin-system-three-tiers.md), section 1a). Every `unsafe` block has a local allow, a `// SAFETY:` comment and one operation; nothing else in the workspace loads a library.
- No code of a library runs before its bytes are checked against the policy: trust is decided first, then the verified bytes are copied privately, re-verified, and only that copy is loaded.
- A library is never unloaded and never replaced; a changed hash takes effect at the next restart.
- Nothing allocates by a size a library reports; every length is checked against a ceiling first.
