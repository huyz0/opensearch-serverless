# oss-x500: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Every printing rule is pinned by output recorded from Java (`fixtures/x500-names/`); a rule changes only with a new recorded row, never to make a test pass.
- A subject is untrusted input: nothing here panics on any DER, and a name that cannot be printed safely is `None`, never a guess.
- Pure functions: no I/O, no logging, no state.
