# 0904: The state role speaks over the transport: opaque actions, a driver thread, a deadline-bound client

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0900 slice 4, [ADR 0902](0902-the-state-role-is-a-raft-group-of-registers.md) S8 step 3), 2026-12-10, after two independent design reviews. One was asked to decide five questions, the other to find what was wrong with the obvious plan. They agreed on every point below; there was no tie-break. This ADR covers the whole slice; the codec, the file disk and the disk-backed host are built, the node service and the client follow.

## Context

The group (ADR 0902) and its persistence (ADR 0903) run inside a simulation. To be the catalog's store it must run on nodes: replicas exchange messages, clients call it through the `StateStore` seam, and each replica owns a data directory.

## Decision

### T1. Two actions with opaque payloads; one codec

`internal:serverless/state/replica` carries one replica message and `internal:serverless/state/call` one client request. The payload is `version u8 | group u64 | oss_state::wire bytes`; the transport (layer 1) never learns Raft, and `wire` is the only codec, fuzzed (`tests/wire.rs`) and used by every simulated message, so the protocol that runs in the simulation is the one on the network. A per-action frame cap near 2 MiB is set at bind, and boot asserts that the batch bytes, the snapshot piece and the largest entry fit it (a message over the cap would otherwise be dropped forever); a `TooLarge` send is a counted error.

### T2. A replica message is fire-and-forget

The handler decodes, `try_send`s into the driver's mailbox and answers an empty acknowledgement at once. Replies are new calls from the driver's own outbound path (one bounded sender per peer, drop on a full queue). A Raft reply never rides the response of a call, so a slow fsync on a follower cannot hold a leader's worker, and two nodes calling each other cannot fill each other's pools. Raft already assumes loss, duplication and reordering and the simulation injects all three.

### T3. `from` is the signed peer, not a payload field

The sender id comes from the authenticated transport identity mapped to a voter id in the group's member list; a message from anyone else is dropped. Replica messages and client calls are separate actions on separate lanes, so a reader node can call the client action and never the replica one. The nonce cache of the signed transport must hold a group's heartbeat rate (checked in the boot test).

### T4. One driver thread per group; two lanes

The thread owns the `Host`. It drains its mailbox in a batch (`Host::batch`: step every input, one fsync for all their writes, then the core is told, so a group of writes costs one fsync). Ticks come from a monotonic clock: after any stall the missed ticks collapse to one, never a catch-up that would start an election. Peer messages and ticks go ahead of client calls; the queues are separate and bounded, a full client queue answers `Busy` at once, and a client call parks one worker of the dedicated `state/client` lane until the driver answers (the transport's handler API is synchronous; the lane is bounded and answers 429 when full, so no other action loses a worker; a call that outlives its deadline is answered `Ambiguous` for a write and `Busy` for a query). Outbound replica messages go through a per-peer small lane (at most 16 KiB) and a big lane with a thread each, so a 16 MiB entry never delays a heartbeat; a full lane drops its oldest message. Lanes `state/replica` (about twice the peers in workers, a queue longer than a heartbeat burst) and `state/client` share nothing with `copy_confirm`, `blob_read` or the default pool. After a `HostError` the thread stops, the node reports the role unready and restarts the group from its disk; a dead host is never served from. `election_ticks` times the tick must be about ten times the p99 fsync, measured on the volume; the settings below refuse `election_ticks <= 2 * heartbeat_ticks`.

### T5. The client keeps ADR 0007's contract

`StateStore` over the transport takes a member list, caches the leader, follows `NotLeader` hints to members of the list only, and retries a definite `NotLeader` or `Busy` with a bounded jittered backoff and a hop cap. Every call has one overall deadline and a short per-attempt timeout. A timeout, a lost connection after the send, or `Ambiguous` for a write is `Err` and **never retried**; a hedged request is for reads only. `Create` and `Delete` are the exposed calls (a retry after an unseen apply reads as `Conflict`), which is why no write is retried after an ambiguous attempt and why no request-id dedupe is added (ADR 0902 S4 stands). Reads are ReadIndex through the leader: one heartbeat round and one hop each; no cache until measured. `list` honours `max_keys` and `read` is `InvalidArgument` when the value does not fit `buf`. The conformance kit runs against this client over the real transport.

### T6. The voter set is fixed on the disk, not read from a register

A replica's id and sorted voter list are written to an `identity` file when its directory is first used; a directory that disagrees, holds a log without the file, or holds the file without a log makes the host refuse to start; the first start makes the log's first segment before the identity, and a half-written identity in an empty directory is finished; `FsDisk` holds an exclusive lock on the directory so a second replica cannot interleave appends (built). A directory wiped completely looks like a first start, which is why the marker below exists. The first member list comes from the node's bootstrap configuration, not from a cluster setting stored in the state store this slice bootstraps. Changing members waits for membership change (ADR 0902 S8 step 5); until then it is a manual operation. **A voter whose directory was wiped must not rejoin under its old id** (it forgets its vote): the node keeps a marker outside the data directory (cluster id and node id) and refuses to start a configured voter whose directory is empty while the marker exists, unless an operator clears the marker to make it a new member. Persisted cluster settings read at start: tick milliseconds, `election_ticks`, `heartbeat_ticks`, `snapshot_every`, snapshot piece bytes, mailbox sizes, whether the role runs (off by default). The seed of each replica is derived from its node id and the group, never a constant.

### T7. Cost

No object-store request: the role replaces the register traffic it is used for (ADR 0902). A request-budget row asserts zero S3 requests for a state call. Per write one fsync shared by the batch; per read one heartbeat round.

## Build order

1. (built) `wire`, `FsDisk`, `Host` with group commit and the identity file.
2. The node service: actions, lanes, driver thread, wall-clock ticks, settings, role switch, unready on host failure.
3. The client and the conformance kit over a 3-node test on the real transport: leader kill, restart from disk, a lagging node caught up by snapshot, a 16 MiB entry through the frame cap, the wiped-directory refusal.

## Consequences

- **Easier:** replies cannot deadlock the pools; a stalled disk costs elections no more often than it must; the simulation and the network speak one codec.
- **Harder:** a second pair of lanes and a driver thread per group to size and observe (mailbox depth, fsync time and election count metrics before the first deployment); the wiped-directory rule is a manual operator step until membership change.
- **Left out:** follower reads and leases, ranges, a second group, replacing `BlobState` in the roles.
