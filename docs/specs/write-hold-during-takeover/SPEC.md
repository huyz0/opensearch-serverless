# A write to a shard whose owner just died waits for the new owner

## Serves

The goal that a node loss costs a write latency, not an error. Today a write forwarded to an owner that is gone fails at once with 503 (`unavailable_shards_exception` or `owner_gone_exception`, `crates/node/src/cluster_owner.rs`); only 429 carries `Retry-After`. Stock OpenSearch's coordinating node holds the request and retries against the new primary for up to a minute. Detection of a dead host takes up to about 80 s today ([lease TTL](../lease-ttl-default/SPEC.md)) and about 10 to 20 s after a process crash ([ADR 0016](../../adr/0016-native-transport-and-early-revoke.md)), so a client sees errors for that whole window unless it retries.

## Change

- A write group whose forward reached no one is held on the node that received it and placed again, with a pause of 250 ms doubling to 2 s, until it lands or the hold window ends. "Reached no one" is exactly two failures: the owner's lease is gone (`owner_gone_exception`), or the owner refused the connection while its lease still stands (the failure ends with `[serverless:refused]`). A timeout, a reset, `Busy` and a remote error are never sent again: the owner may have applied them, and a repeat of a create or an auto-id index would conflict or duplicate. A dead host therefore still waits for detection and then fails once; the heartbeat work shortens that, this does not.
- Each placement reads the lease view the node already holds, so a pause costs no store request. When the view names this node as owner, the group is applied through the same take as a refused open (one head read and the take, as today).
- Cluster setting `serverless.write.hold_millis`, node scope, dynamic, default `0` (today's behaviour), 0 to 60,000. The thread that follows the cluster register puts it in force.
- A held group's bytes were reserved by the request that owns it; the wait allocates nothing more and holds one request thread, which the edge's admission already bounds.

## Acceptance criteria

- AC-1: with no window a group that reached no one fails at once with 503 and is sent once. `with_no_window_a_group_that_reached_no_one_fails_at_once`.
- AC-2: with a window the group is placed again, pausing between, and lands once the new owner is named, the client seeing a success. `with_a_window_a_group_that_reached_no_one_waits_for_the_new_owner`.
- AC-3: a window that ends fails the group with 503, the wait counted from the first send; a send in flight at the end may run past it by its own timeout. `a_window_that_ends_fails_the_group_within_the_window_and_one_pause`.
- AC-4: a connect refused with the lease standing is marked as delivering nothing and a timeout is not. `a_refused_connect_with_the_lease_standing_says_nothing_was_delivered`.
- AC-5: a failure that may have been applied is never sent again, whatever the window. `a_failure_that_may_have_been_applied_is_never_sent_again`.
- AC-7: fault run, by hand: three nodes, the owner of shards killed, one client writing a document at a time through a survivor for 30 s. Hold off: failures during the takeover; hold on: none. `a_killed_owner_with_the_hold_off_and_on` (ignored by default).
- AC-6: the window is a dynamic cluster setting: the register's value is put in force, its removal returns 0, and a value out of bounds keeps the one in force. unit tests in `crates/node/src/writer/hold.rs`.

## S3 request budget

None added. A pause reads no store. The one place a placement reads the store is the take when this node becomes the owner, which a refused write does today.

## Switch

`serverless.write.hold_millis`, default 0 until a fault run on a killed owner shows client-visible errors during the takeover fall to none with no extra requests; then the default moves to 30,000 in its own change after two independent reviews.

## Open

- The fault run: error window and recovery time after a killed node, before and after.
- Whether `Busy` (no socket came free: nothing was sent) belongs in the set too.
