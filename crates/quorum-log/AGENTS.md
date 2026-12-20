# oss-quorum-log: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- No answer reports state that is not yet fsynced: every answer waits for the group covering everything staged before its decision.
- A writer's floor, highest epoch and forgotten epoch are never forgotten, by trim, forgetting, segment deletion or compaction; a segment snapshot is authoritative for each writer's epoch set (an epoch it does not list is dropped on replay).
- A journal whose incarnation cannot be proved (missing id, headers that disagree, a bad frame before good ones) refuses to open; it never answers under its old id.
