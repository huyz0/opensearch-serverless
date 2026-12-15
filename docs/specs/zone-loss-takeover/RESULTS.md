# zone-loss-takeover: results

## Z4: a booted zone that stops answering (2026-12-15, provisional)

`crates/node/tests/zone_loss_frozen.rs`, `measure_a_stopped_zone_by_heartbeat_mode` (ignored; run with `--include-ignored`). There are nine nodes in zones a, b and c. Zone c is three `oss-node` processes stopped with SIGSTOP: their sockets stay open and every call to them waits out its timeout. The six survivors run in-process. The store is the S3 emulator with latency (divisor 4), and the lease lifetime is the default 60 s, renewed every 20 s. One hybrid shard is owned by p1 in zone c. Before the stop the test waits until every lease advertises the heartbeat, then one refresh period and two ping rounds. A write goes through survivor a1 every 200 ms after each answer. Times are milliseconds after the stop. One run each, on the sandbox: provisional.

| heartbeat | zone verdict | owner would have stopped (expiry less margin) | lease read revoked | first write acknowledged | writes refused | zone slot |
|---|---|---|---|---|---|---|
| off | off | 44,596 | 48,313 (reaped after expiry) | 60,618 | 2 | no |
| verdict | off | 45,608 | 64,365 | 90,825 | 3 | no |
| verdict | on | 45,605 | 37,319 | 60,772 | 2 | yes |

Findings:

- With the zone verdict on, the lease is revoked about 8 s before it would run out. Survivors suspect the zone about 15 s after the stop and judge it one verdict round later. The zone's slot is taken (`zone#c` in the verdict register).
- Writes gain nothing from it. Each write a survivor forwards to the stopped owner waits out the 30 s forward timeout (`FORWARD_TIMEOUT`) before its 503: the connection is open, so nothing is refused and nothing is marked not sent. A write sent at about 0 s answers at 30 s and the next at 60 s, and by then the takeover is possible in all three modes. The first acknowledged write lands on 30 s steps.
- `verdict` alone was slower than `off` in this run (lease revoked at 64 s, writes at 91 s). Its watchers stand down, so no verdict is taken, and the lease went only after it ran out. Why it went 16 s later than with the heartbeat off is not explained by one run.
- Arming: a node advertises the heartbeat at its first renewal after it reads the mode, and the others see that at their next lease refresh (a third of the lifetime). After the heartbeat is turned on, a lost zone is judged only after about one lease period.
- Fleet size: a verdict needs two silent watchers and three silent probes from outside the suspect's ring of three. With two nodes lost, a fleet of six can never take a verdict, and eight is the smallest that can. A zone is judged as lost (one slot for the zone) only when two of its other nodes are among the sampled peers outside the ring. Otherwise each node takes a per-node slot, at most two a minute in a small fleet (the third stopped node here waited for the next minute).

## Z5: the same runs with forwards that give up (2026-12-15, provisional)

`serverless.write.forward_give_up_on_lease_loss` on (its default). Same rig and test, one run each.

| heartbeat | zone verdict | owner would have stopped (expiry less margin) | lease read revoked | first write acknowledged (Z4) | writes refused | zone slot |
|---|---|---|---|---|---|---|
| off | off | 44,603 | 48,092 (reaped) | 48,263 (60,618) | 2 | no |
| verdict | off | 45,641 | 49,807 | 50,013 (90,825) | 2 | no |
| verdict | on | 45,639 | 37,423 | 44,263 (60,772) | 2 | yes |

- **Heartbeat off.** The forward waiting at the stop gave up once the survivor's view showed the lease revoked. The reaper revoked it at about 48.1 s, a little after its raw expiry at about 46.5 s and before the expiry plus the margin at about 48.3 s, past which the survivor gives up on its own clock. The next write was not sent to the owner, and the hold's head read took the shard over.
- **Zone verdict on.** The revoke at 37 s reaches the survivor's view at its next refresh. The forward waiting then gives up and the next write takes over, before the lease would have run out. What remains is the view's refresh lag. Since then, a node that records a verdict holds the revoke in its own view at once (no request), so its own forwards to that owner give up and its next write goes to the takeover. In this rig the survivor taking writes was not a judge, so these numbers do not show it.
- **`verdict` alone.** Its watchers stand down, as before, so the lease is taken once it runs out.
