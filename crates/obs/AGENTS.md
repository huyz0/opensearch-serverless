# oss-obs: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- No dependency, no I/O except one write of a finished line to standard error, no `unsafe`.
- A log macro checks the level before it evaluates a field; keep it so.
- A context scope always restores the previous context on drop.
