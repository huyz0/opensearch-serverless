# A write to a shard whose owner just died waits for the new owner

## Serves

The goal that a node loss costs a write latency, not an error. Today a write forwarded to an owner that is gone fails at once with 503 (`unavailable_shards_exception` or `owner_gone_exception`, `crates/node/src/cluster_owner.rs`); only 429 carries `Retry-After`. Stock OpenSearch's coordinating node holds the request and retries against the new primary for up to a minute. Detection of a dead host takes up to about 80 s today ([lease TTL](../lease-ttl-default/SPEC.md)) and about 10 to 20 s after a process crash ([ADR 0016](../../adr/0016-native-transport-and-early-revoke.md)), so a client sees errors for that whole window unless it retries.

## Change

- A write group whose forward reached no one is held on the node that received it and placed again, with a pause of 250 ms doubling to 2 s, until it lands or the hold window ends. "Reached no one" is exactly two failures: the owner's lease is gone (`owner_gone_exception`), or the owner refused the connection while its lease still stands (the failure ends with `[serverless:refused]`). A timeout, a reset, `Busy` and a remote error are never sent again: the owner may have applied them, and a repeat of a create or an auto-id index would conflict or duplicate. A dead host therefore still waits for detection and then fails once; the heartbeat work shortens that, this does not.
- Each placement reads the lease view the node already holds, so a pause costs no store request. When the view names this node as owner, the group is applied through the same take as a refused open (one head read and the take, as today).
- Cluster setting `serverless.write.hold_millis`, node scope, dynamic, default `10000`, 0 to 60,000; `0` is the old behaviour (fail at once). The thread that follows the cluster register puts it in force.
- A held group's bytes were reserved by the request that owns it; the wait allocates nothing more and holds one request thread, which the edge's admission already bounds.

## Acceptance criteria

- AC-1: with no window a group that reached no one fails at once with 503 and is sent once. `with_no_window_a_group_that_reached_no_one_fails_at_once`.
- AC-2: with a window the group is placed again, pausing between, and lands once the new owner is named, the client seeing a success. `with_a_window_a_group_that_reached_no_one_waits_for_the_new_owner`.
- AC-3: a window that ends fails the group with 503, the wait counted from the first send; a send in flight at the end may run past it by its own timeout. `a_window_that_ends_fails_the_group_within_the_window_and_one_pause`.
- AC-4: a connect refused with the lease standing is marked as delivering nothing and a timeout is not. `a_refused_connect_with_the_lease_standing_says_nothing_was_delivered`.
- AC-5: a failure that may have been applied is never sent again, whatever the window. `a_failure_that_may_have_been_applied_is_never_sent_again`.
- AC-7: fault run, by hand: three nodes, the owner of shards killed, one client writing a document at a time through a survivor for 30 s. Hold off: failures during the takeover; hold on: none. `a_killed_owner_with_the_hold_off_and_on` (ignored by default).
- AC-8: a node holds at most `serverless.write.hold_max_groups` groups (default 32, dynamic, 0 holds none); a group past it fails at once with 503. `a_node_holds_no_more_groups_than_its_cap_and_fails_the_rest_at_once`.
- AC-6: the window is a dynamic cluster setting: the register's value is put in force, its removal returns the default, and a value out of bounds keeps the one in force. unit tests in `crates/node/src/writer/hold.rs`.

## S3 request budget

None added. A pause reads no store. The one place a placement reads the store is the take when this node becomes the owner, which a refused write does today. A take refused because the head still names the owner that refused is made again at each later pause (AC-17): a full open, about 2 to 4 GETs (the descriptor, the head, the holder's lease, the last memoised for 1 s), at most seven pauses in the default 10 s window (250 ms doubling to 2 s), for each held group up to `serverless.write.hold_max_groups`, and only during a takeover.

## Switch

`serverless.write.hold_millis`, default 10,000, and `serverless.write.hold_max_groups`, default 32. The fault run (`a_killed_owner_with_the_hold_off_and_on`) saw 6 failed writes over 1.7 s with the hold off, none with it on, and no extra store requests. Two independent reviews of the default (2026-12-09) both said the hold may ship on only once the groups held at once are capped, because each pins a request thread; the cap is that, and the window is 10 s, under a typical client timeout, until the two items under Open land. 0 restores the old behaviour. The tests for the old behaviour pin it with an explicit 0 or a role no setting reached.

- AC-9: shutdown. `WriteHold::stop` (called first in `Node::drop`) ends every sleep within 50 ms and refuses new places; a held group gives its last answer at once. Unit tests `a_stopped_hold_takes_no_place_and_ends_a_sleep_at_once`.
- AC-10: one window per bulk. `Target::dispatch` counts the window from the start of the bulk (`forward_from`), so groups sent in a later fan-out wave share it instead of each starting a new one. Not tested end to end with more groups than threads; the unit tests cover the sleep only.

- AC-11: healthy shards unaffected (`writes_to_healthy_shards_are_not_slowed_by_a_held_dead_owner`, `#[ignore]`, emulator, provisional): 4 clients writing to single-shard indices a survivor owns, beside a client whose shard owner was killed, hold 30 s. Healthy writes: 0 failures in both runs, p99 122 ms off and 126 ms on (744 and 732 writes). One run each.
- AC-12: a held group stops waiting once the client of the bulk has closed its connection (`oss_rest::peer`: the connection loop notes its stream on the serving thread, one duplicated descriptor a connection; the bulk takes it before fanning out and a held group peeks it, no store request, before each pause). Test `a_held_group_stops_waiting_once_the_client_has_gone` (window 10 s, ends under 500 ms, asked once). Behind the HTTP/2 edge the upstream loopback connection decides: a client abort shows only if the edge closes it.
- AC-13: one bulk holds at most half the node's `serverless.write.hold_max_groups` places (at least one), so a wide bulk to a dead owner cannot fail every other bulk at once (`BulkHold`, unit test `one_bulk_holds_at_most_half_the_places_and_gives_them_back`).
- AC-14: a group placed again inside the window waits for its answer no longer than what is left of the window (at least 250 ms): `forward::capped` cuts the wait of every forwarded bulk made on the thread. Test `a_cap_cuts_the_wait_inside_its_scope_only`. The first send keeps the full forward timeout.
- AC-15: production timing (`WRITE_HOLD_TTL_MS=60000`, `#[ignore]`, emulator, provisional, one run each). Kill of the owner, one client: hold off and hold 30 s both 0 failures in 188 writes, slowest 0.98 s and 0.88 s, 378 and 347 store requests. Healthy-shard clients beside a held dead owner, hold 10 s: 0 failures, p99 124.8 ms off and 123.8 ms on (738 and 736 writes). A kill is a refused connection, so the early revoke ends the stall at once at any lease time; the 20 s and 30 s freeze case is the heartbeat-off stall in `docs/specs/lease-heartbeat` and is not a hold case (a timeout is never resent). The default stays 10 s.
- AC-16: the window and the cap are put in force at every read of the cluster register, the first at start included, so a cluster whose register was never written holds writes for the defaults, not for none (until 2026-12-20 the hold was applied only on a read that found a newer register, and stayed 0 there). A refused value is warned of once, at the read that brought it. Test `follow_settings::a_node_on_a_register_never_written_holds_writes_for_the_default_window`.
- AC-17: placement names this node while the shard head still names the owner that refused (its lease has not run out where the head is read, as after a zone is lost under load). The take this node makes is refused for that owner: that is no answer yet, so the group waits on and the head is read again at the next pause, until the take is won, the head names another live node, or the window ends. Any other refused open answers at once, as before. Test `a_take_refused_for_the_owner_that_refused_waits_out_the_window`; seen in `ebs_zone_loss_boot::a_lost_writer_zone_resumes_writes_on_a_degraded_epoch` on CI (2026-12-29), where the take answered the forward's `Refused` 503 at once.

## Where an acknowledgement's time goes (2026-12-10, in-process nodes, emulator, provisional)

`ack_breakdown.rs` (ignored, by hand): single-document bulks, one shard, three nodes, log window 100 ms. Sent to the owner: p50 116.6 ms, p99 125.6 ms. Sent to another node that forwards: p50 117.4 ms, p99 127.1 ms. The forward hop is under 1 ms on loopback; the rest is the window wait plus the log PUT. A real network adds the hop's round trip (about 1 ms in a zone, more across zones), so an owner-free ack could save at most that.

## Open

- The fault run: error window and recovery time after a killed node, before and after.
- Whether `Busy` (no socket came free: nothing was sent) belongs in the set too.
