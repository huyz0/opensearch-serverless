# Quorum write log: the writer side

Status: slice 2 of [ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md). Decided on 2026-12-08 after two design reviews; see Review. Both reviews accepted the shape with changes, and their blocking changes did not conflict, so they are folded in below and no tie-break was needed. The replica side is [ebs-quorum-log](../ebs-quorum-log/SPEC.md) (slice 1, done). Creating an `ebs` index still answers 501, so nothing here runs for a user's index until ADR 0900's other conditions are met.

## Problem

A writer node must log the records of its `ebs` shards to a quorum log. The log is held by the writer and by two peers in the two other AZs. A write is acknowledged once the writer's own copy and one peer's copy are synced. Hybrid shards keep the S3 log, unchanged byte for byte and cost for cost. The epochs and fragments of the quorum log live in an ensemble register over the `StateStore` plug, so a successor (slice 3) can find, seal and replay the log.

## What already exists

- `NodeLogCommitter` (`crates/writer/src/log/committer/`):
  - group commit across every shard of a node, one window per blob, one blob in flight;
  - a failed append ends the epoch;
  - epochs are recorded in the node lease (`EpochLease`) before they are used;
  - admission per (epoch, term), trim tracking (`on_published`), split pins, `enqueue`.
  - Some members only make sense for S3. `own_reader` and `held_runs` read the S3 log. The keeper turns `take_complete` and `positions` into lease entries and S3 deletes. `expire_pins` runs from the keeper. Hedging is S3 only.
- `oss_quorum_log::QuorumReplica` provides `append_run`, `recover_run`, `seal`, `read`, `read_live` (own copy only) and `incarnation`. `oss-node` serves it on a lane and opens it at boot, in the background, when `serverless.wal.node_log.quorum.replica.enabled` is set.
- `StateStore`: CAS registers; every `Err` is ambiguous.

## Decisions

### W1. The seam: a backend inside `NodeLogCommitter`, with a typed outcome

- The committer keeps its windows, admission, trim tracking and API.
- Opening an epoch and appending a window go through a private `Backend`:
  - `S3 { store, lease }`, today's calls;
  - `Quorum(QuorumLog)`.
- The append returns `Outcome`. The shared code in `write.rs` maps each outcome as follows:

| Outcome | `track` | `next` | Epoch | Window |
|---|---|---|---|---|
| `Landed` | yes | + 1 | kept | lands |
| `NotLanded` (S3 `Taken`) | no | unchanged | ends | `Fenced` |
| `Unknown { end: true }` | yes | unchanged | ends | `Store` |
| `Unknown { end: false }` (quorum only) | yes | + 1 | kept | fails, entry stays pending |

- The S3 arm maps its results exactly to today's behaviour. The existing committer suite passes unchanged (AC-7).
- A node has a second committer only when the quorum log is on. Each shard goes to exactly one committer. One function, `committer_for(shard)`, decides by the index's storage mode, which is final. `on_published` and every other position-carrying call go through that function, so a quorum position can never reach the S3 committer.
- Quorum-only rules:
  - **Positions.** `positions()` and `take_complete()` on the quorum instance return nothing. It is never given to `LeaseKeeper`, so its epoch numbers, which collide with S3 epochs, never reach the lease or an S3 delete.
  - **Reads and pins.** `own_reader`, `held_runs` and pins return `Unsupported`.
  - **No splits or takeovers.** Splits of `ebs` shards are refused in slice 2. Acquiring or opening an `ebs` shard whose head names writers is also refused (fail closed until slice 3 seals and replays).
  - **Hedging** is a no-op.

### W2. Quorum outcomes and refusals

- **Landed.** The writer's own copy and at least one peer hold the entry synced and contiguous. Once that holds, the entry is acked even if the other peer then answers `Fenced`.
- **Fenced.** A replica answers `Fenced` or `Mismatch` before a quorum formed.
  - The window may already be on the own copy and one peer, and so may fall inside a later seal's `L`. It is `Unknown { end: true }`: tracked, never reported as not written.
- **Refusals from a peer:**
  - transient (the peer is skipped for this window and resent later): `Full`, `Off`, `Starting`, `Broken`, a transport failure;
  - lost to this fragment (the peer stops counting for the rest of the epoch, and a stat counts it): `WrongIncarnation`, `BelowStart`, and `Gap { None }` on a peer that already acked entries.
- **Refusals from the own copy:**
  - `Invalid` and `TooLarge` end the epoch. They cannot happen for a correct writer: the frame length is checked after encoding, before any send, and fails `Encode` without using the ordinal.
  - Any refusal of the own copy ends the epoch.
- **Unknown.** No quorum within `ack_timeout`, and nothing above ended the epoch: `Unknown { end: false }`.
  - The entry stays pending.
  - Its bytes are read back from the own journal (`read_live`), never kept in memory.
  - It is resent with identical bytes ahead of later entries.
  - After `max_unknown` (default 8) unknown windows in a row the epoch ends.
- **An ended epoch makes the quorum committer terminal in slice 2.** Every later `ebs` window fails `Lease("quorum epoch ended")`, and a stat counts it. There is no reopen until slice 3 brings close-then-reopen (ADR 0901 Q6 opens e+1 only after e is closed). So a broken own replica cannot burn one register CAS and one epoch per window.

### W3. One append in flight

- The quorum backend runs with one append in flight, and at most one call in flight per replica.
- A quorum committer's window is the quorum log's own, `serverless.wal.node_log.quorum.window_micros` (dynamic, default 0: a window goes as soon as no append is in flight), never the S3 log's window or PUT pacing. It is read at each register poll.
- *Amended after 2f's measurement and reviews:* with one call in flight per replica, several windows in flight cannot shorten the wait for a peer's run already out, so pipelining in the committer was not built. Slice 2 is complete at one append in flight, with the bound measured (2f). Several ordered runs in flight per replica, which would remove that wait, is a design of its own (ADR 0901 Q5 note). The keys `max_window_millis` and `max_in_flight` named earlier are not registered, and the floor is named in microseconds (`window_micros`, not `window_millis`) so a sub-millisecond floor can be set.

### W4. The ensemble register

Key `<base>/cluster/log-ensembles/<node>`. The codec is `oss_format::log_ensemble`; the wrapper is `oss_cluster::log_ensemble::Ensembles`. The value:

```
log-ensemble 1
floor <epoch>
epoch <epoch> <opener> open
epoch <epoch> <opener> closed <L|->
frag <epoch> <first> <node>=<incarnation hex> <node>=<incarnation hex> <node>=<incarnation hex>
```

- **`opener`** is a random 16-byte nonce of the opening attempt, one per attempt.
  - It is how a process recognises its own epoch.
  - It tells whether an open whose call returned `Err` landed: the re-read shows this nonce.
  - A process never writes an epoch at a number an earlier attempt used.
- **`floor`** is the highest epoch that was opened or sealed. Every open takes `floor + 1` and raises the floor to it.
- **Bounds:** 64 epochs, 8 fragments per epoch, 3 replicas per fragment. The value stays under 64 KiB and under `max_value()`.
- **Operations:**
  - `read`;
  - `open(nonce, fragment)` uses `create` when the register is absent, else a swap on the generation just read;
  - `close(epoch, L)`.
- **Errors:**
  - A conflict is reported. The caller re-reads and computes a fresh open from the new value; it never re-applies the old one over the new value.
  - An `Err` re-reads too. The open landed only if the re-read shows its nonce. Otherwise it did not land yet, and a late landing is handled as below.
- **An `open` epoch whose nonce this process never wrote to.** That covers a late landing of its own failed attempt, or an epoch the previous process opened but never appended to.
  - If the nonce is one of this process's own failed attempts, it never sent a frame there. It CASes that epoch `closed -` and continues.
  - If it belongs to the previous process, its log may hold acked entries. Closing it is seal-and-recover, which is slice 3. Until then the quorum committer refuses to open (`Lease("previous quorum epoch not closed")`), a stat counts it, and the gap is documented.
- No read on the write path. The register is read once at the first epoch, then once after each CAS conflict or `Err`.

### W5. Opening an epoch

1. Refuse while the node's replica slot is not `Open`, since the own copy needs it. Back off from 1 s to 60 s.
2. Read the register and apply W4's rules.
3. Pick peers by rendezvous (`murmur3(["quorum-log", node, candidate])`) over live leases that advertise an open replica.
   - Leases gain a `quorum` flag, written only by nodes whose replica slot is `Open`. It is absent otherwise, so hybrid lease bytes are unchanged.
   - A candidate needs a zone other than the writer's.
   - The pick is the best candidate in each of the two best-scoring other zones.
   - The epoch does not open if the writer has no zone or fewer than two other zones exist.
4. Ask each peer for its `incarnation`.
   - A refusal or failure moves on to the next candidate in that zone, then the next zone, with at most 8 asks.
   - A refusing peer is passed over for `peer_refused_for` (5 s): a peer still starting answers seconds later.
   - When the nodes advertising an open replica span fewer than two other zones, live nodes of the zones missing are asked too, after them: a peer that just started has its replica open before other nodes' lease views say so (a full restart waited a lease view refresh, up to a minute). A node with no replica answers `Off` and is passed over.
   - An open refused for too few zones backs off at most `peer_refused_for`: it writes nothing (one register read, at most 8 asks).
   - A call that finds another process at the address a peer's lease names (the peer restarted; the lease digest keeps naming its old process until that lease runs out, up to a lease lifetime) reads that node's lease once, directly (`Membership::read`, one register read a refused call), and the next call names the live copy with the latest expiry, from the view or that read (`quorum_peer::Fresh`, at most 64 leases). A full restart's first write: 44 s in about 1 run in 12 under load (12 copies of `ebs_shards_on_group_boot` at once), none slow in 96 after.
   - A change of the `quorum` flag asks for the node's lease renewal at its next tick, a renewal it makes anyway, earlier.
5. CAS `open` with fragment `(first 0, [writer, p1, p2])`, with incarnations. Admission then runs as today.

Quorum epochs are the register's own counter, unrelated to S3 epochs. The lease's epoch list and the lease janitor never see them.

### W6. The append

- **The frame** is today's node-log window blob (`node_log_format::encode`), so replay decodes one format. The encoded length is checked against `MAX_FRAME` (W2).
- **The own copy:**
  - `append_run` in process, on the flushing thread, while peer sends run on their own threads.
  - Peers go through the `LogPeer` seam: `append_run(run) -> Result<RunAnswer, PeerError>` and `incarnation()`.
  - The wait on the own copy is bounded by `ack_timeout`. A stalled own fsync makes the window unknown, and later windows queue behind it.
- **Per replica**, the writer keeps `through`: the highest ordinal that replica answered synced. A peer's `Gap { last }` sets `through = last`, capped at the highest ordinal sent to it.
- **A run** goes from `through + 1` to the new entry, in sequential chunks within `MAX_RUN_ENTRIES` and `MAX_RUN_BYTES`, with at most one call outstanding per peer. A peer with a call still outstanding is skipped for the window.
  - Older entries are read with `read_live`.
  - A peer more than `lag_entries` (default 4096) behind gets catch-up chunks oldest first, without the new entry. It counts toward quorum again once it reaches the tip, so it rejoins without slice 4.
- **LAC** is the highest ordinal held synced by the own copy and by at least one peer, that is, min(own `through`, best peer `through`).
- **Each run carries:**
  - `lac = min(LAC, first − 1)` (absent when `first` is 0);
  - `trim = min(trim_point, lac + 1)`.
  - This keeps the replica's `Invalid` rule for catch-up runs.
- **The trim point** is the committer's own. `on_published` for an `ebs` shard is driven by the same publish as today: the register swap after copies. In slice 2 that is the hybrid publish, since S3 still holds the commit. The trim point never passes a pending entry: an unknown entry is tracked at its ordinal before `next` moves.
- **`ack_timeout_millis`** defaults to 2000. It is longer than the committer driver's 1 s patience. That is harmless: a waiter that times out drives the same window and waits on the flusher.

### W7. Wiring

- **Settings** (persisted):
  - `serverless.wal.node_log.quorum.enabled`, static, default false;
  - `ack_timeout_millis`, `max_unknown`, `lag_entries` and the W3 keys, dynamic.
- **When the second committer exists.** It is built at boot when the setting is on and the node is a writer with the replica enabled. Its own copy is the replica slot's `QuorumReplica`, once the slot is `Open`; until then opens refuse (W5.1). With the setting off: no register read, no `LogPeer`, no quorum thread, the lease unchanged, and S3 committer request counts identical (AC-9).
- **Dependencies.** `oss-writer` depends on `oss-quorum-log`. Peer choice gets a `Peers` seam (live candidates with zone and quorum flag), so the backend does not read leases itself.
- **Routing.** The node writer role routes by `committer_for(shard)` (W1). The quorum committer has its own renewal hook that only expires pins; it has none in slice 2.
- **Stats** under `serverless_quorum_log.writer`: epochs opened, opens refused (by reason), appends, entries, resent entries, unknown windows, ended epochs, terminal, peers lost, peers skipped, acks by peer.
- **Re-deferred from slice 1b: refusing appends from a sender that is not the writer, or from a draining node.** The replica's floor and incarnation checks already refuse a deposed writer. Refusing a node that is draining needs the drain wiring for `ebs` holders, which is the EBS-only repair slice.
- **The head's `writers` entry naming the log class** (ADR 0901 Q1) is deferred to slice 3, which is its first reader. Slice 2 refuses `ebs` takeovers (W1).

### W8. Sub-slices

- **2a register.** The codec and `Ensembles` (read, open with nonce, close, conflict and `Err` re-reads, bounds), on `MemState` with injected ambiguous errors and late landings.
- **2b seam.** `Outcome` and its one table (`committer/outcome.rs`), with the S3 append mapped onto it. The existing suite is unchanged, plus a test of the outcome table. The `Backend` enum comes with its second arm in 2d: a one-arm enum would add nothing.
- **2c quorum backend.** `oss_writer::log::quorum` (modules: `pick`, `open`, `send`, `plan`, `workers`, `stats`) over `LogPeer` and `Peers`, with three replicas on temporary directories and fault-injecting peers. This starts the deterministic simulation harness ADR 0901 asks for.
- **2d committer on the quorum backend.** The quorum arm, `committer_for`, the refusals of `Unsupported`, splits and takeovers. AC-3 to AC-5 are tested at committer level with in-process peers.
- **2e wiring.** Transport `LogPeer` in `oss-node`, the lease `quorum` flag, settings, boot, routing, stats, and the booted test (AC-8, AC-9).
- **2f pipelining.** Per-replica queues and the in-flight cap above 1, measured against 2e.

## Acceptance criteria

- AC-1: the register codec round-trips every field. It refuses unknown versions, bad numbers, more than 64 epochs, 8 fragments per epoch or 3 replicas per fragment, and a value past its bound.
- AC-2: `open` creates an absent register or swaps on the read generation. It raises the floor to `floor + 1` and adds the epoch `open` with its nonce and fragment. A conflict re-reads and computes afresh. An `Err` counts as landed only when the re-read shows the nonce. A late-landing own attempt is closed `-`. A previous process's open epoch refuses opens.
- AC-3: a quorum append acks only once the own copy and at least one peer hold the entry synced. With both peers down it fails as unknown within the ack timeout, the epoch stays open, and the entry is tracked.
- AC-4: after an unknown window, the next run resends the pending entry with identical bytes, read from the journal, at the same ordinal, before the new entry. That holds across a reopen of the own replica, and catch-up chunks also hold it. No ordinal is ever sent with two different byte strings.
- AC-5: a peer answering `Fenced` or `Mismatch` before quorum ends the epoch with the window tracked. The committer then turns terminal: later `ebs` windows fail without a register write. So does `max_unknown` unknown windows in a row. (Superseded by docs/specs/ebs-quorum-takeover AC-7: the next open closes the ended epoch and the log goes on.)
- AC-6: peers are one in each of two other zones, chosen among leases with the quorum flag. With no own zone, or fewer than three zones, the epoch does not open and nothing is appended.
- AC-7: the S3 committer is built and behaves as before: the existing committer and keeper suites pass unchanged.
- AC-8: booted, with three nodes in three zones and the quorum log on:
  - a bulk to a seeded `ebs` index is acked;
  - its frames are on the writer's replica and on at least one peer's;
  - the S3 log holds no blob for it;
  - with one peer stopped, writes still ack;
  - with both stopped, they fail;
  - no takeover of the `ebs` shard runs.
- AC-9: with the quorum log off, a node makes no register read and no incarnation call. It has no second committer and no quorum thread, its lease bytes are unchanged, and the metered request counts of a hybrid bulk are identical.
- AC-10: a catch-up run to a lagging peer carries `lac < first` and `trim <= lac + 1`, and is accepted. A peer further behind than `lag_entries` catches up and counts again.
- AC-11: the trim sent never exceeds the lowest unpublished or retained ordinal of the epoch.
- AC-12: a quorum committer's window is the quorum log's `window_micros` (0 to 100000, default 0), never the S3 log's window or PUT pacing; a change read at a register poll applies to the next window, and a value past the bound keeps the default.
- AC-13: after a full restart of three nodes in three zones, the first write to a shard whose writer wrote before the restart lands within 15 s (it took 34 to 64 s while writers picked peers only from lease views saying their replicas were open). A peer that refused is asked again after `peer_refused_for`, and an open refused for zones backs off no longer than that.

## Review

Two independent design reviews, each briefed with the draft and the code, not with a conclusion. Both accepted W1 (a), W3 and the core of W2. They agreed on these blocking changes, all adopted:

- the append returns a typed outcome, mapped by shared code;
- a quorum `Fenced` or `Mismatch` is tracked as possibly landed;
- an unknown window tracks its shards and advances `next`;
- `lac` and `trim` are clamped per run (the replica refused catch-up runs);
- runs are split into chunks, with a catch-up path for a lagging peer;
- an opener nonce on each epoch line, `create` on an absent register, and a fresh computation after a conflict (the draft wedged on a stale generation);
- the quorum committer never reaches `LeaseKeeper` or S3 deletes, and `own_reader`, pins and splits fail closed;
- epoch churn is bounded;
- the frame length is checked after encoding.

Raised by one review alone, also adopted:

- review A: an ended epoch makes the committer terminal until slice 3, which subsumes B's backoff of opens on a broken own replica;
- review A: candidates come only from leases advertising an open replica;
- review A: the ADR Q5 keys are named now, and 2c is split (here 2d and 2e);
- review B: the refusal table;
- review B: `ebs` acquire, reopen and takeover fail closed in slice 2;
- review B: the seam refactor is its own sub-slice before any quorum code;
- review B: the 1b deferral is answered;
- review B: the trim rule is stated;
- review B: the LAC formula is stated.

Not adopted: nothing. Both reviews asked for AC-9 to be measured with the request meter, and it is.

### Code reviews of 2a

Two code reviews, both "fix first"; every finding adopted:

- A conflict naming no generation (a store retry after a lost answer) is ambiguous like an `Err` and decided by the nonce.
- An unseen write from a register that has since moved is a conflict, not "may land": it can never land.
- `open` refuses a nonce already in the register. `close` names the epoch's opener as well as its number.
- A node named twice in a fragment is refused, since it would make a one-node quorum.
- Decoding is strict, so a value has one spelling: `\n` after every line, no leading zeros. The fragment bound is checked while reading.
- `check_log_ensemble` is exported, so the wrapper tells a bad value (`Corrupt`) from a value that is too long (`Full`).
- A stored value past the read buffer is `Corrupt`, not a transient store error.
- New tests cover the exhausted floor, failed and stale closes, and the decode byte bound.
- The register is documented as never deleted.

### Code reviews of 2b

Two code reviews, both "ship": the S3 path is unchanged line by line, including the lock release before counters and `fail_all`. Adopted notes:

- `next` is documented as the slot the next window takes.
- The outcome module says what keeps the trim below a pending slot after its shards publish: the shards' callers saw the window fail, and the quorum log caps the trim it sends at `lac + 1`.
- New tests: a starting `next` other than the slot, a pending slot followed by a landed window, and an epoch whose state is gone.

Obligations carried to 2d:

- The window's fate (`landed`, `Fenced`, `Store`) is still decided beside `settle`, from the append's result. The quorum arm must decide it from the same outcome, so that a pending window is never marked landed.
- A test must show that an unknown window, followed by `on_published(last_position)`, sends a trim no higher than the pending ordinal.

### Code reviews of 2c

Two code reviews, both "fix first"; neither found a way to lose an acked entry. Fixed:

- A window now keeps sending inside its deadline. A peer whose call failed, or whose journal read could not be done, is sent to again after 20 ms. A peer that frees up mid-window gets its run then. Before, a window gave up once every slot was idle, so a short blip or a busy peer gave flaky unknown appends.
- When the own copy is still writing at the deadline, the append answers `NotSent`. The ordinal stays unused and the epoch open. Before, it answered unknown and moved `next` without sending, and the next window then ended the epoch.
- `stats()` reads an atomic for `terminal`, so it never waits on an append.
- The own job is woken as soon as it is dispatched, before peer runs are read.
- `reset` keeps `busy` only for a run a thread has taken.
- After the log ends, every append answers the reason that ended it, whatever epoch it names.
- A peer whose journal no longer holds what it lacks (`Trimmed`, `BelowStart`) is lost to the fragment. Any other read failure is retried.
- Each append checks that the node's replica is still the epoch's own copy. If it was reopened, the epoch ends.
- Peers lost by an answer are counted.
- Documented: a `Gap` answer is read as a prefix, because epochs start at ordinal 0 with no holes. `LogPeer::append_run` must be bounded by the transport's timeout.

New tests, in crates/writer/tests/it/quorum_log/faults.rs:

- a slow peer alone with the other down;
- a failure shorter than the timeout;
- a replaced peer incarnation;
- a fence arriving after the quorum;
- the own copy refused or replaced;
- a run past the lag bound.

A third review, of the fixes, found no way to report `Landed` without a write quorum. It found one blocking bug. The window read a lagging peer's entries from the own journal on the append's thread. That read waits for every staged write on the journal to sync, including the own copy's write of the new entry, so a stalled own fsync hung the append past its timeout, against W6. It also found three smaller issues. Fixed:

- A peer's run is now read on that peer's worker thread (`plan.rs`). The append thread only dispatches runs and waits, so its wait is bounded by the timeout whatever the own disk does. The two peers' reads also run in parallel.
- Runs are dispatched and answers read under one hold of the slots lock, which only the wait releases, so no answer is missed between a send and the wait.
- Answers are read before anything is sent again, and a fenced peer is never sent to again. Before, a fresh dispatch could clear a `Mismatch` answer before it was read, and the peer was resent in a hot loop until the timeout. The suite caught this as a flaky failure.
- After the deadline, quorum is checked once more before the window gives up.
- The late-fence test now shows the fence being acted on in the next window.

Tests added for these: a stalled own disk with a lagging peer, which is also the `NotSent` test, and a peer behind the own trim being lost. The trim test now waits for both peers to take each entry before the next. A peer left behind the trim is a separate loss, and it made that test flaky.

A fourth review, of the worker-side reads, said "ship". It named two racy test checks, now fixed: the stall test reads any peer, and the lag test lets a run that is still out return before it counts runs. It also noted that the fenced skip in `send_peers` cannot be reached, so it is commented as defensive.

Not covered by a test: the `reset` change, the retry after a failed journal read, `sent` tracking (used only to cap a `Gap` answer), and the guard that skips fenced peers. Each was tried as a planted fault and stayed green: no test reaches those paths.

### Sub-slice 2d as built

- `NodeLogCommitter::quorum(store, log, admission, config)` builds a committer over `Backend::Quorum`. `store` only names the node in encoded entries; nothing writes it. `is_quorum()` and `quorum_stats()` report on the backend.
- `write.rs` decides the window's fate from the outcome alone:
  - `Landed` is the only outcome reported landed;
  - `Unknown` fails the window with `CommitError::Quorum`, tracked as its row says;
  - `TooLarge` and `NotSent` fail the window without settling anything, so the slot stays free for the next window.
- The S3 append moved unchanged into `append_s3`.
- On a quorum committer:
  - `positions()` is empty;
  - `take_complete()` forgets complete epochs and returns none;
  - `pin` is `None` and `held_runs` is `PinLapsed`, so no split can read it;
  - hedging is never used.
- An ended epoch makes the quorum log refuse every open, so every later window fails `CommitError::Lease` and no new epoch is written.

Deviations:

- **`committer_for` and the node-side refusals move to 2e.** No `ebs` index can exist before 2e: creating one is refused 501. So which committer a shard uses, the split refusal with its own message, and the takeover refusal all arrive with the wiring that first gives a node a quorum committer.
- **W2's too-large entry** fails `CommitError::Quorum`, not `Encode`. The entry is encoded before the bound is known, and the ordinal is still not used. A quorum committer also caps its windows at half a replica frame of records, so only a single record past that bound gets there.
- **W1's `Unsupported`** is `None` from `pin` and `PinLapsed` from `held_runs`, the answers callers already handle. `own_reader` still reads S3, but nothing reaches it, because a split needs `held_runs` first.
- **W2's `Lease("quorum epoch ended")`** carries the quorum log's own refusal, `Terminal(<reason that ended it>)`.
- **AC-4 "across a reopen of the own replica".** A reopen of the own replica ends the epoch instead. The epoch holds the journal open, so a reopen within the process means a new journal with another incarnation, which holds none of the epoch's entries. Resending after a restart belongs to slice 3, which seals and recovers.

### Code reviews of 2d

Two code reviews; neither found a way for a client to be told a write is durable when it is not. The S3 path is unchanged apart from the timing noted below. Fixed:

- The 2b obligation is now tested as written: `a_pending_slot_published_through_still_caps_the_trim_the_replicas_get`. An unknown window's shard publishes through its slot, and the next window still sends a trim no higher than that slot. It fails when the own copy is sent the committer's trim uncut. The earlier test held the trim only through tracking.
- `NotSent` is tested at the committer: the window fails and the next window takes the free slot.
- `LeaseKeeper::renew` refuses a quorum committer, so a misrouted one cannot write a lease that drops the S3 committer's open epochs.
- A write that panics on a quorum committer ends the quorum log's epoch, and with it the log, instead of reusing that epoch with a stale `next`. This is untested: the suite has no way to inject a panic mid-write.
- `put_nanos` on the S3 path times only the PUT again. A quorum append counts as a PUT only when something was sent.
- Windows are capped at half a replica frame (8 MiB, the default).

### Sub-slice 2e, in three parts

2e is split so that each part is reviewed and pushed on its own:

- **2e-i, the transport peer.** `oss_node::quorum_peer::TransportLogPeer` implements `LogPeer` over the existing quorum log actions. Each call is signed, sent to the process the peer's live lease names (`PeerProcess`, looked up by node id through a seam), and bounded by a deadline (W6 needs `append_run` bounded). Wire failures map back to replica refusals one for one. `Off` and `Starting` map to `PeerError`. A missing lease, an unparsable answer or a transport error maps to `PeerError::Failed`. A run is copied into one message before it is signed. The message is at most 16 MiB plus its fields, and its exact size is reserved from the transport pool first; a full pool fails the call, so the run is sent again later. Whether that copy costs too much is measured in 2f.

Other rules:

- A run past the wire's bounds is answered `Invalid` without sending: the same run would be refused by every peer and by the own copy.
- A node without the actions, an older or Java node, counts as `Off`.
- Answers are decoded in place, never copied.
- A call's timeout is capped at a minute.
- **2e-ii, peers and settings.** The lease `quorum` flag, `Peers` over the leases, and the persisted settings `serverless.wal.node_log.quorum.*`.
- **2e-iii, wiring.** Boot, `committer_for`, the split and takeover refusals, stats, and the booted AC-8 and AC-9 tests.

### Code reviews of 2e-i

Two code reviews. One said ship; the other said fix first, for tests and memory bounds. Both found the failure mapping exact and the signing sound. Fixed:

- Answers are decoded in place, where before they were copied out with no bound of their own.
- The run's message is reserved from the transport pool and allocated at its exact size.
- An unknown-action refusal maps to `Off`, as the wire module's doc says.
- A local encode failure answers `Invalid` instead of being retried.
- Added tests:
  - every wire failure, with its fields, maps to its refusal (unit);
  - `Off` and `Starting` map to peer errors;
  - `PeerProcess::of` handles a good address and a bad one;
  - a peer that accepts the connection and never answers fails the run within the timeout (booted).
- `LeaseOf` is documented as answering from memory, because the deadline starts after it.

Not tested: the unknown-action mapping, since the suite has no node without the actions.

### Sub-slice 2e-ii as built

- **Lease.** `NodeLease.quorum`: the node serves an open quorum log replica.
  - Written as `"quorum":true` only when set, after `disk` and before `copies_short`. A lease without it is byte-identical to before.
  - Read leniently, as the other Rust-only fields are: only `true` counts, and the Java skips the field as unknown.
  - Near `MAX_LEASE_BYTES` it is cut after `copies_short`: a lease too large with both is written without `copies_short`, then without the flag. A node whose flag is cut is simply not picked.
  - A lease written by the Java digest writer, or by an older node, carries no flag, so that node is never a peer. Opens then fail closed (`no peers`); they never pick a node that cannot answer.
  - `LoadReport::set_quorum` sets it for the next renewal. Which node calls it, when its replica slot is `Open`, is wired in 2e-iii.
- **Peers.** `oss_node::quorum_peer::LeasePeers` implements `Peers` from the leases in memory. Its own zone is this node's lease zone. Candidates are live, flagged, zoned leases other than this node's; an expired or revoked lease in the view counts as dead. `LeasePeers::process_of` gives the transport peer the live process of a node id.
- **Settings.** `serverless.wal.node_log.quorum.enabled` is static, default false; 2e-iii must add it to `persisted::at_start` when it reads it. `ack_timeout_millis` (2000, 200..60000), `max_unknown` (8, 2..1000) and `lag_entries` (4096, 1..2^20) are marked dynamic, so the register takes updates: `quorum_log_setting::writer_config` reads them, and an out-of-bounds value keeps the default. The floors keep a slow fsync or one lost answer from ending the epoch, which leaves the committer terminal until slice 3. The W3 pipelining keys come with 2f.

### Code reviews of 2e-ii

Two independent reviews. Both found the three writer settings not marked dynamic, so `Registry::check_update` would refuse an update (fixed, with a test of the flags). One found the flag could push a lease with `copies_short` past the size bound (fixed: cut after `copies_short`, with a test). Both asked for floors that cannot end an epoch on one slow answer (raised), a revoked lease in the peers test (added), and the digest gap written down (above).

### Sub-slice 2e-iii-a as built

2e-iii is built in two parts: 2e-iii-a routes and refuses inside the writer role; 2e-iii-b wires boot, the lease flag, stats and the booted tests.

- **The index's mode.** `IndexInfo.ebs` is true when `index.serverless.storage.mode` names anything but `hybrid`. Unreadable settings and unknown values count, so they fail closed. The opener decides again from the stored descriptor and opens the shard with that decision, so the cache and the store cannot disagree on a slot.
- **Two committers.** `WriterRole` holds `Committers`: the S3 one, and a quorum one set once by `WriterRole::with_quorum_log`, which refuses an S3 committer. Nothing reaches the S3 one implicitly: every call names `s3()` or goes through `committer_for(slot)`.
- **Routing.** A slot is marked `ebs` at open, before any write, and the mark is final. Staging, committing, `last_position` and `on_published` at a publish go to `committer_for(slot)`. A checkpoint of a staged commit finds its committer by index uuid (`committer_of_key`), from a set of `ebs` uuids noted at open: no slot lock, and the same answer after the slot is gone. On a node with no quorum committer it is always the S3 one, as before.
- **Commit records** (the S3 log's open-from-logged hints and checkpoints) are not written for `ebs` shards.
- **Refusals:**
  - An `ebs` shard on a node without a quorum committer (`... writes no quorum write log`), before any head is taken. A prepare for a hand-over is refused too when the index cache knows the index.
  - An `ebs` shard whose take would name an earlier writer (`... its head names earlier writers`). `ShardHeadStore::acquire_unnamed` answers `None` from the head read it already makes, with no lease revoked and no head written, when the head names writers, or an owner that is this node or whose node lease is not live. A live other owner is still `HeldByAnother`, even after its claim in the head lapsed: a lapsed claim costs one lease read, never a revoke. A head this node holds, or one handed over, that names writers is refused at open. So no takeover of an `ebs` shard runs, and a refused shard costs one head read a write.
  - A split of an `ebs` unit (`... its units do not split yet`), from the index and again from the slot. The split trigger starts nothing for an `ebs` index.
- **Waits.** `WriterRole::set_quorum_log_config` passes the dynamic settings to the quorum log (`NodeLogCommitter::set_quorum_config`). 2e-iii-b calls it at each register read.
- **Known:**
  - A node that lost its own head is named in it when it takes it back, so its `ebs` shard does not reopen until slice 3.
  - A prepare on an index-cache miss is not refused, and the open after the hand-over then is. Placement must not hand an `ebs` shard to a node without the quorum log (2e-iii-b).
  - Not observed by a test, checked by review: which committer a publish's trim reaches, the wake of a hibernated `ebs` shard (every open goes through the one place that marks the slot), and the split trigger's early return.
  - A bucket member's head is taken as before; buckets and `ebs` are not combined.

### Code reviews of 2e-iii-a

Two independent reviews. Both found the takeover refusal came after `acquire` had revoked the dead owner's lease and swapped the head. That stranded its records and cost a head swap on every refused write. Fixed with `acquire_unnamed`, and the test now asserts the head is left unchanged. Both found that the slot's mark and the opener's refusal read the mode from different places, which fails open on unparseable settings. Fixed: one rule (`storage_off_hybrid`), and the opener's decision is passed into the open. Both asked for the following, all done:
- trims found without the slot (the uuid set);
- the split trigger skipped for `ebs`, with the slot checked in the mover;
- the prepare refusal;
- a test of the waits setter;
- skipping commit-record checkpoints for `ebs`;
- README and comment fixes.

Wake and publish routing tests were not added (see Known). A third review, of the fixes, found that `acquire_unnamed` refused a live owner whose claim in the head had lapsed, so writes were refused instead of forwarded. Fixed with a lease read, and tested.

### Sub-slice 2e-iii-b as built

- **Boot.** `WriterParts::of` (boot/copy_confirm/quorum_writer.rs) keeps the writer's parts only when `serverless.wal.node_log.quorum.enabled` is on and the node has a local copy directory; otherwise nothing of the writer is built. `serverless.wal.node_log.quorum.enabled` joins the keys read once at start (`persisted::at_start`), and a node with it on and its replica off warns at start. Once the replica slot exists, `install` builds the transport peer (each call bounded at 10 s), `LeasePeers` over the node's leases, the own copy over the replica slot (refusing until it is `Open`), the `QuorumLog` over the register store with the settings read then, and `NodeLogCommitter::quorum`, and hands it to `WriterRole::with_quorum_log`.
- **Follow.** At each register read the node says in its lease whether its replica answers, open and its journal not broken (`LoadReport::set_quorum`), and passes the dynamic writer keys to the role (`set_quorum_log_config`).
- **Stats.** The `serverless_quorum_log` section gains `writer` with the writer's counters, beside the replica's members. (The writer is built only with the replica on, so `section` placing `writer` alone is not reached at boot.)
- **Own head, nothing logged.** A shard whose first write found no quorum (no peer yet) is let go with nothing logged. Its next open re-takes this process's own head without naming itself when the quorum committer has no position for the shard (`WriterRole::quorum_log_clean`, passed to `acquire_unnamed` as `own_clean`): only for the same node and process, and only while the head names no writers. A head that names writers, or one this node's earlier process held, is still refused until slice 3. This closes the first Known item of 2e-iii-a for the case the booted test met.
- **Known:**
  - Placement still hands an `ebs` shard to any writer; one without the quorum log refuses it with 503 (no forward to one that has it).
  - AC-9's "no register read" holds by construction (nothing of the writer is built), not by a meter on the register.
  - A shard let go with entries that landed or may have landed (an `Unknown` append) keeps them tracked; its pending publish is forgotten, so this process does not take it back (refused, tested) and its epoch's entries are not trimmed on the replicas until slice 3 replays them.
  - The node enrols before the writer is installed, so an `ebs` write forwarded in that moment gets 503.
  - The lease flag dropping for a broken journal is checked by review, not a test (a broken journal needs a failed write, which only the crate's own crash model makes).

### Code reviews of 2e-iii-b

Two independent reviews; both "ship after fixes" and neither found a data-loss path in the own-head re-take (positions compare by uuid and shard; landed and unknown windows are tracked; no window is in flight at an open). Both asked for a test that a shard with unpublished entries is not taken back: added, red with `quorum_log_clean` always true. Also done: the lease flag drops for a broken journal; the refusal names unpublished entries; the re-take's request count asserted; the writer's own replica asserted to hold entries; the AC-9 test now writes an `ebs` index with the writer off (503, no ensemble) instead of a vacuous register check; a dead assertion dropped. Not done: installing the writer before enrolment (noted under Known).


### Sub-slice 2f design: pipelined group commit (not built; see "Scope decision of 2f")

**Baseline** (one append in flight, `crates/writer/tests/it/quorum_log/measure.rs`, release build, sandbox disk, peers delayed in process; provisional). With a 2 ms peer round trip and 8 writers each committing one record at a time, the p50 ack is 5.1 ms and p99 5.7 ms: about 2.5 round trips, since a write arriving while a window is in flight waits for it and then for its own. With 1 writer it is 2.4 ms; with 64 writers 6.3 ms p50 and 8.1 ms p99. With no delay the log reaches about 6,400 windows a second, so the round trip, not CPU, sets these numbers.

**P1. Where the pipeline lives.** The committer lets up to `max_in_flight` windows be in flight at once for the quorum backend; the S3 backend stays at one (its ordinals are fenced by conditional create, and nothing here changes it). `Inner.flushing: bool` becomes a count of windows in flight and a `dispatching` flag:
- **Dispatch** (one driver at a time, ordinals in order): open the epoch, admit, encode at `state.next` with the trim point and index, hand the frame to the log, then advance `state.next`. A window refused before an ordinal is used (too large) fails its writers and uses no ordinal.
- **Wait** (any number, without the committer lock): each window's driver waits for its own ordinal's quorum, then settles its outcome and sets its latch. A later window may settle before an earlier one; replicas hold contiguous ordinals, so a later one landing implies every earlier one is held.

**P2. In-flight entries are not unpublished entries.** Each epoch keeps `in_flight: BTreeMap<ordinal, shards>` beside `unpublished`. The trim point and the index a frame carries count both, so the trim never passes an entry that may land (AC-11). `last_position` and `unpublished_runs` read `unpublished` only, so a publish never claims an entry whose writers have not been answered: settling moves the shards from `in_flight` to `unpublished` (landed or unknown) and removes them otherwise. Tracking at dispatch instead would let a refresh publish past an entry still in flight and trim it.

**P3. The log's API.** `QuorumLog::append` splits into `send(epoch, ordinal, trim, frame)` and `wait(epoch, ordinal, deadline) -> Appended`; `append` stays as the two in a row.
- `send` checks the bound, the epoch, the ordinal (`next`), and the own replica, then queues the frame for the own copy and returns. The own copy keeps at most one run in flight as now; frames queued while it is busy go out together as its next run (one sync), so `NotSent` no longer happens.
- `wait` dispatches peer runs as now (one call per replica in flight, catch-up read from the own journal up to the own copy's highest sent entry) and returns when the own copy and one peer hold the ordinal, on a fence or own-copy refusal (ends the epoch), or at the deadline (`Unknown`, pending at its ordinal, resent with identical bytes from the journal). The unknown streak counts `Unknown` answers in a row in the order they are given; a `Landed` resets it.
- The `live` lock is no longer held across the wait: `next` advances at `send`.

**P4. When a window is due.** It is full; or it is at least `window_millis` old and nothing is in flight; or it is at least `max_window_millis` old and fewer than `max_in_flight` windows are in flight. So with one in flight the rule is today's (a window closes when the previous append returns, after the floor), and `max_window_millis` equal to `window_millis` sends every window at the floor while the cap allows. Keys, dynamic, read at each register read into an atomic config in the committer: `serverless.wal.node_log.quorum.window_millis` (floor, 2), `.max_window_millis` (50), `.max_in_flight` (1 until measured, at most 16). The S3 committer keeps its `CommitterConfig.window` and ignores these keys.

**Measurement before defaults.** The measure test runs `max_in_flight` 1 and 4, `max_window_millis` 50 and equal to the floor, floors 0.5 and 2 ms, at 1, 8 and 64 writers and 0.5 and 2 ms round trips. A default changes only where p50 and p99 both improve or stay within 5% everywhere; windows a second (frames, own syncs) are reported beside them.

**Options considered.**
- *P1-b: pipelining only inside the log* (the committer keeps one window, `append` returns at once and a completion thread settles windows). Rejected: settling then runs off the window's thread, the latch and `on_landed` order change for S3 too, and the trim and index still need P2.
- *P4-b: a fixed timer with a cap* (every window at the floor). Kept as the `max_window_millis = window_millis` setting rather than the only rule, so a node at low load still sends one frame a round trip.

**Tests** (each seen red): with a slow peer and a cap of 2, a second window is sent before the first returns and both land in order; a publish while a window is in flight does not trim it and `last_position` does not name it (P2); an unknown window in the middle stays pending and later windows resend it with identical bytes; with a cap of 1 every existing committer and quorum test passes unchanged; a key changed at a register read applies to the next window.

### Design reviews of 2f

Two independent reviews, both "accept with changes", agreeing on P1 over P1-b and on the changes below; no tie-break. Adopted:
- **Settle in ordinal order.** A window's driver settles, sets its latch and runs `on_landed` only after every earlier in-flight window settled (a quorum on N+1 implies one on N, so this costs no wait). Out-of-order settling loses tracking (`with_ordinal` refuses an ordinal below a shard's last run, so S@N would go untracked and the trim pass it), and breaks `Staged::wait` and `enqueue`, which read an unset earlier latch as lost. It also keeps ADR 0901 Q5's in-order acks.
- **`next` moves only at dispatch** on the quorum arm, in the committer and in the log; `settle` never moves it there, and clears `current` only when it still names the settling epoch. The S3 arm keeps dispatch and wait as one step on one thread with `next` moving at settle: unchanged, and AC-7 stays its test.
- **In flight counts everywhere:** trim point, frame index, `EpochState::complete`, and `WriterRole::quorum_log_clean` (which must see in-flight entries). P2's "removes them otherwise" was wrong (every dispatched quorum window is tracked); P2 is kept so `last_position` never names an unsettled entry whatever the caller does.
- **Waits are bound to their epoch and fragment generation;** a change before a quorum answers `Unknown { end: true }`. The first fence or own-copy refusal of an epoch is recorded once (not a per-slot field a later dispatch clears), and an ended epoch wakes every waiter. No epoch opens while a window is in flight.
- **Frames in memory.** Entries in flight are kept as one shared buffer each until on a quorum (or unknown and held by the own copy); peer runs take them from there and read the own journal only below the own copy's synced entry. Today a peer run reads the own journal, which waits for the own sync of everything staged: peer sends start only after the own fsync, against Q5's parallel local fsync, and with pipelining an entry not yet staged gives a 20 ms `Later`. A peer run carries every dispatched entry it lacks, not only up to its waiter's. Own runs split at the run bounds.
- **Unknown streak per outage:** an unknown counts only if its window was dispatched after the previous unknown was decided, so one outage counts once whatever the cap; `NotSent` stays for an own copy that took nothing by the deadline.
- **Bounded memory:** a byte cap on frames in flight (dispatch waits at it), each allocation with its bound.
- **Panic:** `abandon` tracks the panicking window at its own ordinal; the in-flight count and the dispatch flag are restored on unwind; other in-flight windows settle through their own waits.
- **P4:** full windows also respect the cap; "old" is from a window's open time, computed at the check; `max_window_micros` and `window_micros` in microseconds (floor 2000, max 50000), `max_window >= window` checked; with the defaults a cap above 1 changes nothing unless an append stalls past 50 ms, which the text now says.
- **Expected win restated.** With one call in flight per replica, a frame sent while a peer's run is out still waits for it; pipelining alone moves encode, admission and the own fsync off that path, so a few tenths of a round trip, not 1.5. Taking peer runs from memory removes the own fsync from the peer path even at one in flight. Measurement adds `max_in_flight` 2, a slow own disk, one slow peer, one peer down, an outage at cap 4, peer calls and own syncs a second, and peak memory; all provisional.

**Order.** 2f-i: frames in memory for peer runs, at one window in flight, measured against the baseline with a slow own disk. 2f-ii: several windows in flight with the changes above, measured, defaults chosen by the measurement (W3 counts slice 2 complete once it is measured, whatever the gain).

### Scope decision of 2f

The design above was reviewed twice (both "accept with changes", above). The changes made one thing plain: with one call in flight per replica (W3), a window sent while both peers have a run out waits for those runs, then a round trip, which is the path one window in flight already takes. Pipelining in the committer would remove only the per-window overhead (about 0.16 ms, from 6,400 windows a second with no delay) and bring most of the safety risk the reviews listed. Two independent decision reviews were asked to choose between building it (A), closing slice 2 at one in flight with the bound stated (B), redesigning for several ordered runs per replica (C), or prototyping first (D). Both chose B: A buys under a tenth of a round trip for that risk, and C changes the replica's contract to save about half to one round trip at moderate load, a decision to make against a latency target, after takeover (slice 3). Peer runs taken from memory (2f-i) were dropped too: at one in flight a peer's run carries only the new frame (no journal read) except when catching up.

### Sub-slice 2f as built

- **Found while measuring:** the quorum committer took the S3 log's window (100 ms by default) and PUT pacing from the node's committer configuration, so an `ebs` write waited up to 100 ms before its append. Now `NodeLogCommitter::window_config` gives a quorum committer the quorum log's window, `QuorumConfig.window`, and no pacing.
- **Setting:** `serverless.wal.node_log.quorum.window_micros` (dynamic, 0, at most 100000), read into `QuorumConfig.window` at each register read.
- **Measured** (`crates/writer/tests/it/quorum_log/measure.rs`, release build, sandbox disk, peers delayed in process; provisional). One record a commit:

| arrivals | round trip | writers | window 0 µs p50 / p99 | 250 µs | 500 µs |
|---|---|---|---|---|---|
| closed loop (no pause) | 0.5 ms | 1 | 0.78 / 1.17 | 1.14 / 1.58 | 1.36 / 1.72 |
| closed loop | 0.5 ms | 8 | 2.06 / 3.28 | 1.27 / 1.74 | 1.46 / 1.93 |
| closed loop | 2 ms | 1 | 2.29 / 2.54 | 2.69 / 3.16 | 2.90 / 3.19 |
| closed loop | 2 ms | 8 | 5.02 / 5.87 | 2.78 / 3.09 | 3.02 / 3.46 |
| closed loop | 2 ms | 64 | 6.31 / 11.22 | 6.28 / 8.75 | 6.18 / 9.19 |
| random pause, mean 20 ms | 0.5 ms | 64 | 1.67 / 5.28 | 1.68 / 3.31 | 1.71 / 7.06 |
| random pause | 2 ms | 8 | 3.13 / 5.20 | 3.02 / 5.00 | 2.99 / 5.00 |
| random pause | 2 ms | 64 | 4.25 / 5.84 | 4.11 / 5.66 | 4.13 / 5.87 |

  The trade-off: a floor helps closed-loop clients (each sends again once acked, as bulk ingest does; without a floor they fall into two groups that wait for each other's window), by about half at 8 writers, and costs a lone writer about 0.4 ms. With a random pause between commits, the windows' p50 are within 5% of each other; the p99 cells swing both ways, but each cell is one 3-second run, so whether that is noise is not measured. Default 0 keeps the lone writer's latency and needs no floor to stay far under the 100 ms it had; a cluster of closed-loop writers can set a floor (250 µs measured best here). Not measured: closed loop at 0.5 ms with 64 writers in the window table, random pauses with one writer. Command: in the measure file's header. `flush_when_idle` brought a lone writer back to 0 µs latency but also removed the lined-up gain; it stays as it was.
- **Known:** the measurement delays peers in process, so it leaves out the transport copy and a real disk's fsync; a slow own disk and a lost peer were not measured here.
