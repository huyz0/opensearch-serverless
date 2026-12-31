# oss-stock-leader: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock 3.10.0 defines the behaviour: ported from `org.opensearch.cluster.service` and the leader half of `org.opensearch.cluster.coordination`; each source file has a row in `port-map.tsv`.
- Sans-IO: no clock, no socket, no thread, no file. Time comes in as milliseconds from the host.
- Routing changes belong to `oss-stock-allocation`; this crate reaches it through the host's `Allocator` and never keeps a routing model of its own ([ADR 0227](../../docs/adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md)).
- Every queue is bounded and every refusal names the bound.
- Depends only on core crates and other stock crates.
