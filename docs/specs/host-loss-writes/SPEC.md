# Writes recover from a lost host, not only a crashed process

## Serves

The goal that a node loss costs write latency, not errors (see [write-hold-during-takeover](../write-hold-during-takeover/SPEC.md)). Ports the parts of the EBS branch's zone-loss work that apply to every index: the lease's stamped lifetime, the transport's unreached call, and the forward's give-up on a lost owner. The degraded quorum epochs, the owner-lost hold and the zone verdict stay on that branch.

## Change

A crashed process on a live host refuses connections, so early revoke and the write hold already recover within about 2 s. A lost host (an instance gone, a network cut, a frozen process) gives no refusal:

- A connect times out after 1 s as `CallError::Timeout`, which the hold must treat as "may have applied", so the write fails at once with a 503.
- A write already sent on an open socket waits `FORWARD_TIMEOUT` (30 s).
- A new socket's handshake to a frozen process that still accepts TCP waits the same 30 s.

This change:

- **Lifetime in the lease.** A lease renewal writes `lifetime_millis`, the lifetime it stamped, as the Rust node's own lease field. The Java skips it (`fixtures/node-leases/newer.txt`). `NodeLease::renewed_at_millis` reads the renewal time as the expiry less that lifetime, falling back to the reader's lease time. Early revoke uses it.
- **Unreached calls.** `oss_transport::client::CallError::Unreached` is a connect or handshake that timed out, or an unreachable host or network, before any request byte was sent. `Timeout` now means only a timeout after the request may have been sent. A pooled socket its peer already closed is not written to. A call taken from the pool checks the socket first: marked dead, or the peer's end next to read (a non-blocking `MSG_PEEK`, which takes nothing from the reader). Such a socket is marked dead and the call takes another socket once, opened afresh if none is left, so a live peer that closed an idle socket answers on a new one and a stopped one ends the call as refused or unreached. The same check runs again under the writer lock just before the write, ending the call `Unreached` with nothing written. Without it, a forward sent just after its owner's process stopped was taken by the kernel and then failed `Io(UnexpectedEof)` when the reader saw the end, a 503 the hold does not place again. The cost is two non-blocking `recv`s per call. Not caught: an end that arrives between the check and the write, and a peer that sent bytes before its end (an answer not yet read).
- **The hold covers unreached owners.** `cluster_owner::forward` answers an unreached owner with 503 `unavailable_shards_exception` ending `[serverless:unreached]`. The write hold places it again, as it does a refused one. Early revoke never acts on it, since a timeout is no refusal.
- **Give-up on a lost owner.** `Client::call_until` waits in slices of 250 ms (`GIVE_UP_EVERY`) and asks a give-up after each. This applies to the answer (ends as `Timeout`), to a new socket's handshake and to a wait for room (both end as `Unreached`). `BulkForwarder::bulk` gives up once this node's lease view has no unrevoked lease that is unlapsed by the skew margin for the owner's node and process (`forward_lapse::gone_from`). It sends nothing (`ForwardError::Lapsed`) to an owner whose lease ran out by its clock. `Lapsed` answers 503 `owner_gone_exception` without marking the process departed, so the hold places the group again on the next owner.
- **A timed-out socket is not reused.** A call that timed out after its request was sent (given up or at its deadline) takes its socket out of the client's pool. A lost host leaves the socket open and silent, so the next forward would otherwise go out on it and wait its own deadline. The next call opens a fresh socket, whose connect or handshake ends as `Unreached` if the host is gone, which the hold places again. Calls already on the old socket keep waiting for their answers, and closing a peer judged dead still ends them at once; the socket closes when the last ends, and counts against `connections_per_peer` until then, so a live but paused peer gets at most that many sockets however many calls time out. This applies to every transport call, not only forwards. No switch: the cost is one reconnect (TCP connect and two handshakes) after a timeout, bounded by that cap, and no store request.
- **Setting.** `serverless.write.forward_give_up_on_lease_loss` is a cluster setting, node scope, dynamic, default `true`, put in force by the settings poll.

Not changed: forwards whose request may have been sent are never re-sent. Early revoke still acts on refusals only. The lease lifetime and refresh are unchanged.

## Acceptance criteria

- AC-1: a timeout before the request was sent (connect or handshake) is `Unreached`, one after it was sent is `Timeout`.
- AC-2: a forward that was refused or unreached is marked as reaching no one and is placed again by the write hold; a timeout, a reset, `Busy` or a bad answer is not.
- AC-3: a call given up ends at the next 250 ms check, long before its deadline: the answer's wait as `Timeout`, a hung handshake and a wait for room as `Unreached`; a call never given up waits its deadline out.
- AC-4: a lapsed owner is answered 503 `owner_gone_exception` and its process is not marked departed; a lease no longer held is marked as before.
- AC-5: a forward waiting for its answer ends as a timeout within a second once its owner's lease is revoked, replaced or run out past the skew margin, sending once and making no store request; a live owner, and every owner with the setting off, is waited for; a bulk is not sent to an owner whose lease ran out past the margin.
- AC-6: a renewal writes the lifetime it stamped; a lease without it is written byte for byte as before; a value that is not a positive whole number reads as not said; the Java reads every such lease and keeps its expiry; early revoke judges a lease by its own stamp.
- AC-7: the setting is dynamic, on by default, and the register turns it off and on again.
- AC-8: a call that timed out after its request was sent, given up or at its deadline, leaves its socket out of the pool: the next call to that peer goes out on a fresh socket and is answered, calls already on the old socket still get their answers or are ended at once when the peer is closed as dead, and the old socket closes once its last call ends.
- AC-9: a group refused as gone by an owner whose lease ran out, while this node's view still places the shard on that owner, goes where placement names over the view with that owner left out: to the next owner, which takes the shard where its readers tell it (docs/specs/reader-held-shards AC-7), or taken here when placement names this node or that owner answers as gone too (a stopped zone). One placement over the leases held, no store request. Test `write_hold::a_group_whose_owner_lapsed_goes_where_placement_names_without_it`; booted, `held_readers_wired`.
- AC-10: a call on a pooled socket whose peer already closed it, or that is marked dead, writes no byte to it: it goes out on another socket, and a socket found closed at the write ends `Unreached`, which a forward answers as reaching no one; a byte the peer sent before its end is left for the reader.

## S3 request budget

None added while the fleet is healthy. The give-up reads only the lease view the node holds: one in-memory view scan every 250 ms for each forward still waiting after 250 ms. The lease field rides the renewal already written, about 26 bytes of the 2 KiB bound.

A forward that gives up as `Lapsed` is answered as an owner gone. While this node's view still places the shard on that owner, the group goes at once to the owner placement names with it left out (no store request); that node opens the shard as any forwarded group does, reading the head and taking the shard if the owner's lease is really gone, or forwarding to the holder the head names (which it then remembers). When placement names this node, or the next owner answers as gone too, this node reaches `take_after_refusal`, which reads the head the same way. For a dead owner that is the takeover's own read. For a live owner it happens only while this node's view is stale, or its clock is ahead by more than a 32nd of the lease lifetime. In that case the cost is one head read per held group per hold attempt, at most about 10 attempts in the 10 s window (250 ms pauses doubling to 2 s), across at most `serverless.write.hold_max_groups` (32) groups at once. It ends at the next view refresh. Before this change those writes were sent to the owner with no store request.

## Switch

`serverless.write.forward_give_up_on_lease_loss`, default on. Its only effect is an earlier 503 for a write whose owner is gone, which the forward timeout gives anyway. Measured on the EBS branch (`docs/specs/zone-loss-takeover/RESULTS.md` there, provisional, one run each): first write acknowledged after a zone of owners was stopped went from 60.6 s to 48.3 s with the heartbeat off. The unreached split carries no switch: a call that sent nothing can be retried safely.

## Risks

- A forward already sent whose owner the view then shows gone (a stale view, or a revoke of a live node) ends as a timeout. The owner may still apply and acknowledge it, so the client sees a 503 for a write that landed. The forward timeout has the same outcome later. The system never re-sends it, but a client retry of an auto-id document can duplicate it, as after any timeout.
- A node whose own view stops refreshing reads a live owner as lapsed. Its writes then go to the next owner placement names without it, whose head read finds the lease renewed and forwards them to the owner. The conditional writes keep this correct.
- A host that accepts TCP and stalls the handshake past the forward's deadline still costs that deadline on the first send. The hold's own resends are capped by its window.
