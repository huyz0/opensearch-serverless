# A writer hands a busy shard to the node placement now names

## Serves

Scale-out of writes. Placement is rendezvous over the live writers ([cluster routing](../node-cluster-routing/SPEC.md)), but a shard head, once won, stays with its holder ([writer holder forward](../writer-holder-forward/SPEC.md)). A node that joins a loaded fleet therefore takes none of the shards already being written: every write placement now gives it is forwarded on to the old holder, one more hop, for as long as that holder lives. That spec names the missing hand-off ("its own change"); this is it, for shards being written. [Hand-off](../writer-hand-off/SPEC.md) moves idle shards by fullness and stays as it is. Decision: [ADR 0107](../../adr/0107-a-writer-hands-busy-shards-to-their-placement-owner.md).

## Change

`oss-node` (feature `writer`), `writer/hand_back.rs`:

- `WriterRole::hand_back(members, lease_now, settle_millis, local)`, run by the node after each lease refresh beside `hand_off`. Over the routes' own view of the members (unrevoked, `ingest`), it hands back, at most `PER_PASS` (8) a pass, the held shards written in the last `ACTIVE_MILLIS` (60 s), not pinned, whose placement owner is another writer that has been a member for `settle_millis` (the lease lifetime), is unexpired and has room under its cap. A target's room is shared among the writers holding shards placement gives it: each sends at most its share, and when the share rounds to nothing the lowest-id sender sends one. A pass stops after `max(settle / 12, 50 ms)`; a failed move waits `settle × 2^failures` (at most 64 settle periods) before it is tried again.
- A move: publish what the shard owes, quiesce it, give its head back (a conditional release at its term) while holding the shard's lock, mark the slot moved to the new owner, and drop the slot. If the release's answer is lost, the shard is slept instead, as a hand-off does, so its next write reads the head. A group that waited on the quiesce finds the slot moved and, having applied nothing, is forwarded whole to the new owner. For `HANDED_KEEP_MILLIS` (30 s) a group for that shard that reaches this node is refused with the not-owner mark instead of being opened here again, so a sender that remembered this node as holder takes the shard or asks its owner ([writer holder forward](../writer-holder-forward/SPEC.md)'s `take_after_refusal`). The entry is dropped early once placement names this node again.
- A write on the depth-1 path steps aside for a caller that wants the shard quiet (a move, a sleep, a refresh); before, it held the slot lock across every write and a busy shard never let the move in.
- The forwarded-bulk handler refuses a group answered wholly not-owner with the transport's not-owner mark, which the sender already reads.
- Placement of every held shard written within the active window is worked out after a membership change (a digest of the writers' ids) and, for shards opened since, every `RECHECK` (10) settle periods, at most once a settle period. Each shard's owner and its rendezvous weight are kept, so a shard whose owner is still a writer is placed again over the writers that joined since alone (rendezvous moves a key only to a joiner): 1,000 shards over 1,024 writers take 45.5 ms hashed over all, 0.04 ms over one joiner (release build). A shard whose owner left, or with no kept owner, is hashed over every writer. A quiet fleet hashes nothing and asks nothing.
- `serverless.placement.hand_back.enabled` (`OSS_HAND_BACK`), default **false**.

Not changed: the head, its terms and fencing (the release is the existing conditional give-back), placement, takeover winners, hand-off, hibernation, the transport wire, the lease format. Graceful leave and takeover after a death are other threads' and unchanged.

## Acceptance criteria

- AC-1: with the setting on, a shard written lately whose placement owner is a settled member is handed back: no longer held, its head names no owner, counted.
- AC-2: the new owner's next write takes the shard with its documents.
- AC-3: with the setting off nothing moves and no request is made.
- AC-4: a shard placement keeps on this node stays, and the pass makes no request.
- AC-5: a member first seen less than the settle period ago is not given a shard; once settled it is.
- AC-6: a member at its cap is not given a shard.
- AC-7: a shard not written within the active window stays.
- AC-8: a node whose own lease is missing from the members moves nothing.
- AC-9: a revoked member is no placement owner: the shard goes to the owner over the unrevoked writers.
- AC-10: one pass moves at most `PER_PASS` shards; the next pass moves the rest.
- AC-11: a pass over an unchanged fleet with nothing left to move makes no request.
- AC-12: a write reaching the old holder for a handed-back shard is refused as not its owner, naming the new owner, and the shard is not taken back.
- AC-13: the holder's side, the taker's first write and LISTs cost what the request budget table says.
- AC-14: a fleet of three under write and search load gains a fourth node: with the setting on, the joiner holds its placement share of the busy shards within two settle periods, no request fails, no LIST is added; reported against the setting off (by hand, `--ignored`).
- AC-15: writes racing a move, at pipeline depths 1 and 8, all succeed exactly once: the move lands while they run, those after it are forwarded to the new owner, and the new owner's sequence numbers start past every one the old holder acknowledged.
- AC-16: a joiner one shard below its cap is sent one shard by the lowest-id of its two senders, and none by the other.
- AC-17: a pass out of its time budget moves nothing more, and the next pass moves the rest. The budget's 50 ms floor (`PASS_FLOOR_MILLIS`) can be set, so tests that settle in 0 ms do not depend on the runner's speed.
- AC-18: a shard placed here among two writers goes to a third that joins later, and one still placed here stays; placing again over joiners alone answers what placing over the whole fleet answers.
- AC-19: a shard whose kept owner left is placed again over every writer, and goes to its new owner.

## Test plan

`crates/node/tests/it/writer_hand_back.rs` over the emulator with the real head store and `writer_hand_back_race.rs` (AC-1 to AC-13, AC-15, AC-16), each seen failing under a planted bug: the settle check, the room check, the active window, the pass cap, the revoked filter, the own-lease check, the handed-back refusal, the switch, and (AC-15) the depth-1 path not stepping aside. AC-14: `crates/node/tests/scale_out_evidence.rs`, real nodes behind the S3 front end with the Java test kit's latency.

## S3 request budget

Idle: none. A pass with nothing to move: none. A move: rows `placement.hand_back.*` in [request-budgets](../../request-budgets.md), 5 on the holder and 15 for the taker's first write (which a forwarded write would have cost about 2 of anyway), 0 LIST. A join moves about `busy shards / (writers + 1)` shards, once; nothing scales with documents, indexes or time.

## Switch

`serverless.placement.hand_back.enabled`, default off: the move's one-time requests and its write pause are a measured downside (VERIFIED.md). It flips on the owner's decision, or when a move's write p99 stays within 5% (for example if the new owner opens the shard before the holder lets go).

## Risks

- A move pauses that shard's writes for the release and the new owner's take, about 0.3 to 0.5 s on the Java latency profile; queued writes wait, none fail.
- A joiner that dies right after taking shards hands them to takeover; the settle period limits flapping to members that held a lease for a whole lifetime.
- A node retiring gracefully stays a placement owner until its lease goes, so it can be handed a shard it then gives back: churn, not loss.
- A shard taken after a death by a proactive reaper that is not its placement owner moves a second time.
- Hashing every held shard over every writer once a settle period after a change costs CPU in proportion to held shards times writers.
