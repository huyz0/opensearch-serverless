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

## Z5 in the black-holed rig (2026-12-15, provisional)

`crates/node/tests/ebs_zone_verdict_boot.rs`: 12 nodes in one process, 60 s leases. The lost zone's transport ports stay bound and never answer, so a new socket's handshake hangs. Its first re-run on 64408cd8 still waited 30 s with the zone verdict on: the forward was hung in a new socket's handshake, which the give-up did not yet cover. With the handshake wait cut the same way, one run each:

| zone verdict | lease revoked | first write acknowledged (before Z5) |
|---|---|---|
| on | 32.5 s | 45.7 s (62.0 s) |
| off | 55.4 s (by the successor) | 55.3 s (61.4 s after the first fix, 92 s before it) |

## Z8: what the heartbeat costs an idle fleet (2026-12-15, provisional)

`crates/node/tests/heartbeat_cost_boot.rs`, `measure_what_the_heartbeat_costs_an_idle_fleet` (ignored; run with `--ignored --nocapture`). Twelve idle nodes in three zones in one process, 60 s leases. Each mode is counted over the same 60 s window: first the heartbeat off, then `verdict` with the zone verdict on, set through `_cluster/settings` and counted once every lease carried the heartbeat role and a refresh had passed. Bytes are the cost meter's wire frame bytes for the heartbeat, probe and dead actions, sent plus received, and do not count connection handshakes. One run.

| heartbeat | same-zone bytes a node an hour | cross-zone bytes a node an hour | ping and verdict threads, CPU a node a minute | process CPU, all 12 nodes |
|---|---|---|---|---|
| off | 0 | 0 | 0.9 ms | 6.68 s in 60 s |
| verdict + zone verdict | 128,460 | 531,299 | 11.2 ms | 6.54 s in 60 s |

- About 0.66 MB a node an hour, of which 0.53 MB crosses zones, against the lease-heartbeat spec's limit of 10 MB. The earlier estimate was 0.54 MB an hour each way, with a third of it crossing zones. Since Z1, two of a node's three watchers are in other zones, so about four fifths of the bytes cross.
- 0.53 MB a node an hour is about 0.39 GB a node a month. At an assumed $0.01 per GB in each direction between zones, that is under one cent a node a month.
- The ping and verdict threads use about 0.02% of a core a node. The answering side runs on the shared transport threads. The process difference between the two windows is within noise: the idle fleet's other loops use about 0.9% of a core a node either way.
- No suspect appeared in either window, so no probe or dead message was sent. A ping round makes no S3 request (`crates/node/tests/heartbeat_ping.rs`).
