# oss-quorum-log: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- No answer reports state that is not yet fsynced: every answer waits for the group covering everything staged before its decision.
- A writer's floor and highest epoch are never forgotten, by trim, segment deletion or compaction.
- A journal whose incarnation cannot be proved (missing id, headers that disagree, a bad frame before good ones) refuses to open; it never answers under its old id.
