# oss-stock-coordination: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock 3.10.0 (`WireVersion::SHELL`) defines this wire. Codecs are tested against bytes Java's own classes wrote (`tests/fixtures/`); a byte change needs a new recording, never an edited expectation.
- Sans-IO: no clock, no socket, no thread. Time is milliseconds the host passes in; the follower times its own calls out in `tick`, so a simulation replays exactly.
- The follower never decodes a cluster state: it reads the few fields it needs through `Applier`. The state model is another stock crate's.
- Rejection messages keep the Java's wording: operators and Java logs match on them.
- Only the follower's side is ported. Leader-only parts (elections, pre-vote rounds, quorums, the followers checker's sending side) belong to `oss-stock-manager` and must not leak in here. Answering a pre-vote and storing a voter's term through the `Applier` are a follower's, as every Java node does both.
- Depends only on core crates (`oss-transport`) and other stock crates.
