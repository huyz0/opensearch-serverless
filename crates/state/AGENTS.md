# oss-state: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- The core stays sans-IO: no clock, thread, file, socket or ambient random number in `src/raft` or `src/kv.rs`. The host supplies time, messages, disk completions and the `rand` of a create.
- Nothing that reveals state a restart could forget leaves before the persist that records it is synced; a leader counts its own log only up to what is synced.
- Applying an entry is a pure function of the registers and the entry. A new `Op` field must travel in the entry.
- A new safety rule gets a planted `Bug` and a simulation test that finds it, in the same change.
- The crate names no object-store type.
