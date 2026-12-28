# oss-stock-manager: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock 3.10.0 defines the rules and the wire. Rule tests port the Java's own cases (`CoordinationStateTests`, `PreVoteCollectorTests`) and keep its rejection wording; codecs are tested against bytes Java wrote (`tests/fixtures/`), never an edited expectation.
- Sans-IO: no clock, no socket, no thread, no file. Persistence is the `PersistedState` trait; a host implements it on disk.
- A persist happens before the answer that depends on it: the term before a `Join` leaves, the accepted state before a `PublishResponse`.
- Message codecs a follower also uses stay in `oss-stock-coordination`; this crate holds only what a cluster-manager-eligible node adds.
- Depends only on core crates and other stock crates.
