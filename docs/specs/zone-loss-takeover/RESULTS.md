# zone-loss-takeover: results

## Z4: a booted zone that stops answering (2026-12-15, provisional)

`crates/node/tests/it/zone_loss_frozen.rs`, `measure_a_stopped_zone_by_heartbeat_mode` (ignored; run with `--include-ignored`). There are nine nodes in zones a, b and c. Zone c is three `oss-node` processes stopped with SIGSTOP: their sockets stay open and every call to them waits out its timeout. The six survivors run in-process. The store is the S3 emulator with latency (divisor 4), and the lease lifetime is the default 60 s, renewed every 20 s. One hybrid shard is owned by p1 in zone c. Before the stop the test waits until every lease advertises the heartbeat, then one refresh period and two ping rounds. A write goes through survivor a1 every 200 ms after each answer. Times are milliseconds after the stop. One run each, on the sandbox: provisional.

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
- No suspect appeared in either window, so no probe or dead message was sent. A ping round makes no S3 request (`crates/node/tests/it/heartbeat_ping.rs`).

## Z10: repeated runs and one stopped host, with the lease witness (2026-12-15, provisional)

`crates/node/tests/it/zone_loss_frozen.rs`, `measure_a_stopped_zone_by_heartbeat_mode` (three rounds of the three modes) and `measure_one_stopped_host_by_heartbeat_mode` (three rounds, only the owner stopped, its two zone-mates running). Same rig as Z4: nine nodes, 60 s leases. Since Z9 every verdict outside `anchor` waits for the lease to miss two renewals, and the stand-down sample is salted. Milliseconds after the stop, each cell the three runs.

| stopped | heartbeat | zone verdict | owner would have stopped | lease read revoked | first write acknowledged |
|---|---|---|---|---|---|
| zone | off | off | 44,610 / 44,591 / 44,608 | 48,011 / 48,013 / 48,084 (reaped) | 48,272 / 48,277 / 48,268 |
| zone | verdict | off | 45,616 / 45,606 / 45,632 | 49,822 / 49,837 / 49,822 (reaped) | 50,027 / 50,023 / 50,020 |
| zone | verdict | on | 45,605 / 45,557 / 45,628 | 37,360 / 37,264 / 37,359 | 44,273 / 44,267 / 44,273 |
| one host | off | off | 44,566 / 44,601 / 44,622 | 48,038 / 48,054 / 48,026 (reaped) | 48,298 / 48,327 / 48,286 |
| one host | verdict | off | 45,524 / 45,495 / 45,642 | 33,939 / 33,957 / 34,142 | 44,068 / 44,022 / 44,272 |

- The runs repeat within about 0.2 s, so the single runs of Z4/Z5 stand.
- **`verdict` alone in a lost zone is not slower.** Its 1.7 s lag behind off is the owner's lease phase: in the `verdict` runs the owner last renewed about 1 s later before the stop (its expiry, less the margin, is 45.6 s against 44.6 s), because the heartbeat role is added at a renewal. Measured from the lease's run-out, the reaper revokes in 3.4 s with the heartbeat off and 4.2 s with it on. Its watchers stand down, as before.
- **One stopped host.** The lease witness holds the verdict until the lease missed two renewals: revoked at about 34 s, 11.5 s before the lease would run out, about 46.5 s after the owner's last renewal (the run-out at about 45.5 s puts that renewal about 12.6 s before the stop): the 41.9 s threshold plus up to one 5 s verdict round. Writes come back about 10 s after the revoke, at 44 s against 48.3 s with the heartbeat off: the survivor that takes writes is not one of the watchers, so it learns of the revoke at its next lease refresh. No zone slot is taken.

## Z11: write and search latency under load, heartbeat off and on (2026-12-15, provisional)

Measured on an earlier version of the test (commit 0dae1bc0: an fs store with no latency); the test now runs on the suite rig, so rerunning it does not give these numbers. Superseded by Z12.

`crates/node/tests/heartbeat_load_boot.rs`, `measure_write_and_search_latency_with_the_heartbeat_off_and_on` (ignored; run with `--ignored --nocapture`). Twelve nodes in three zones in one process, 60 s leases, a six-shard hybrid index. Four writers send 10-document bulks without a pause, and two searchers send a match query every 20 ms. The heartbeat is switched through `_cluster/settings` in eight 40 s turns, off-on-on-off-on-off-off-on, so a drift that grows with the index falls on both modes alike. Each turn is counted once every lease shows the switch, plus 25 s. One run.

| heartbeat | bulk writes | write p50 | write p99 | searches | search p50 | search p99 |
|---|---|---|---|---|---|---|
| off | 5,716 | 109.1 ms | 214.0 ms | 9,527 | 2.73 ms | 159.8 ms |
| verdict + zone verdict | 5,695 | 109.1 ms | 216.5 ms | 9,129 | 2.71 ms | 187.0 ms |

- Writes: p99 +1.2%, within the 5% rule; p50 the same.
- Searches: p50 the same. p99 is not settled by this run: it swings from 52 to 497 ms between turns of the same mode (off turns 71, 497, 52 and 59 ms; on turns 298, 252, 52 and 76 ms), far more than the gap between the modes.
- An earlier run alternated off and on, so every on turn came after an off turn while the index grew. It read search p50 49 ms off against 62 ms on, but it was not balanced against that growth, and its absolute numbers differ from this run's by an order of magnitude. That is why the turn order was changed. It is not counted here.
- Every write and search was answered in both modes.

## Z12: loaded runs on the emulator with latency, with read counts (2026-12-15, provisional)

`crates/node/tests/heartbeat_load_boot.rs`, now on the multi-node suite rig: the S3 emulator over HTTP with injected latency (divisor 4), twelve nodes in three zones in one process, 60 s leases, a six-shard index, four bulk writers and two searchers. Requests are the emulator's read counts (GET, ranged GET, HEAD: it does not count PUTs by key), all keys and those under `cluster/members/` (leases, the members index and digest, verdict slots). No verdict was taken in any run.

**Switching every turn** (`measure_write_and_search_latency_with_the_heartbeat_off_and_on`: three fresh fleets, eight 40 s turns each, off-on-on-off-on-off-off-on):

| fleet | heartbeat | writes | write p99 | searches | search p50 | search p99 | reads a minute | under cluster/members/ |
|---|---|---|---|---|---|---|---|---|
| 1 | off | 5,159 | 146.6 ms | 5,177 | 34.5 ms | 240.9 ms | 1,035 | 159.0 |
| 1 | on | 5,092 | 151.8 ms | 2,825 | 35.2 ms | 781.8 ms | 873 | 107.6 |
| 2 | off | 5,175 | 235.1 ms | 6,605 | 25.6 ms | 103.1 ms | 1,027 | 133.9 |
| 2 | on | 5,164 | 146.0 ms | 3,738 | 28.9 ms | 564.6 ms | 859 | 106.1 |
| 3 | off | 5,159 | 156.0 ms | 5,508 | 36.3 ms | 126.1 ms | 1,156 | 264.0 |
| 3 | on | 5,128 | 141.8 ms | 3,213 | 39.4 ms | 640.9 ms | 900 | 142.9 |

**Fleets started in one mode and kept in it** (`measure_steady_fleets_with_the_heartbeat_off_and_on`: four fresh fleets, off-on-on-off, two 40 s turns each):

| fleet | heartbeat | writes | write p99 | searches | search p50 | search p99 | reads a minute | under cluster/members/ |
|---|---|---|---|---|---|---|---|---|
| 1 | off | 2,541 | 149.2 ms | 1,269 | 60.3 ms | 585.9 ms | 1,107 | 181.5 |
| 2 | on | 2,581 | 233.1 ms | 2,446 | 6.5 ms | 416.8 ms | 1,140 | 198.0 |
| 3 | on | 2,531 | 232.1 ms | 1,694 | 41.3 ms | 620.9 ms | 1,133 | 198.0 |
| 4 | off | 2,599 | 151.9 ms | 4,565 | 3.3 ms | 193.1 ms | 1,108 | 175.5 |

- Writes: the same count in both modes. Write p99 sits on one of two levels, about 145 ms or 235 ms, in either mode.
- Searches, when switching: every fleet answered about 40% fewer searches with the heartbeat on, at a 3 to 6 times higher p99. Within a fleet the on turns were not all slow: the last on turn of fleet 3 had p99 129 ms.
- Searches, steady: fleets in the same mode differ more than the modes do. The off fleets ran at p99 586 ms and 193 ms, with 1,269 and 4,565 searches. So this rig cannot say whether the switching runs show a cost of the heartbeat, a cost of switching it, or fleet-to-fleet noise.
- Reads: switching, fewer with the heartbeat on (all keys about 15% fewer, `cluster/members/` about 30% fewer); steady, slightly more (`cluster/members/` 198 against 176 to 182 a minute for the fleet, about 1.5 a node a minute). Neither direction is explained.
- Not settled here. It needs a quieter rig: nodes in separate processes, more fleets, and per-node counts of suspects and store reads.

## Z13: fleets of node processes, heartbeat off and on (2026-12-15, provisional)

`crates/node/tests/heartbeat_load_procs.rs`, `measure_process_fleets_with_the_heartbeat_off_and_on` (ignored; run with `--ignored --nocapture`). Twelve `oss-node` processes in three zones over the S3 emulator with latency, 60 s leases, the Z12 load (four writers of 10-document bulks without a pause, two searchers every 20 ms, a six-shard hybrid index). Six fleets, each started in its mode and kept in it, counted for 60 s from a refresh period after every lease showed the mode. One run, one sandbox.

| fleet | heartbeat | bulk writes | write p50 | write p99 | searches | search p50 | search p99 | reads/min | under members/ /min |
|---|---|---|---|---|---|---|---|---|---|
| 0 | off | 1,927 | 121.9 ms | 234.6 ms | 1,887 | 33.2 ms | 266.9 ms | 676 | 149 |
| 1 | on | 1,949 | 121.0 ms | 236.6 ms | 2,955 | 3.1 ms | 95.1 ms | 647 | 168 |
| 2 | on | 1,952 | 120.9 ms | 233.6 ms | 4,126 | 2.4 ms | 85.5 ms | 635 | 156 |
| 3 | off | 1,957 | 120.8 ms | 161.4 ms | 4,128 | 2.4 ms | 82.1 ms | 678 | 151 |
| 4 | off | 1,951 | 121.0 ms | 228.8 ms | 2,963 | 3.3 ms | 92.6 ms | 678 | 151 |
| 5 | on | 1,943 | 120.8 ms | 235.5 ms | 2,994 | 3.1 ms | 95.1 ms | 643 | 156 |

Heartbeat counts over each turn, summed over the twelve nodes: every step zero in every fleet (no suspect, so no held-lease judgement, store check or verdict). Searches answered vary with the fleet (2,955 to 4,128 in both modes); fleet 0 was the slowest. Write p50 is the same everywhere; write p99 is at the high level (about 235 ms) in all three on-fleets and two of three off-fleets, each p99 from about 1,950 writes. With the heartbeat on, store reads were about 5% fewer a minute and those under `cluster/members/` about 7% more (see Z15). Unlike Z11 and Z12, where twelve nodes shared one process, no mode shows a search cost here.

## Z15: reads under `cluster/members/` by key (2026-12-15, provisional)

`measure_process_fleets_with_the_heartbeat_off_and_on` again (Z13 setup, six fleets off-on-on-off-off-on), printing for each fleet's counted minute every key read under `cluster/members/` and the other keys by shape (digits as `#`), from the emulator's read counts by key (`Emulator::read_counts`, through the suite rig's `reads_by_key`). The emulator counts reads (GET, ranged GET, HEAD) by key and PUT, Copy, List and Delete by kind only, so the Z12 and Z13 counts above were reads. One run; every fleet of a mode gave the same counts.

| reads a minute, fleet of twelve | off (fleets 0, 3, 4) | on (fleets 1, 2, 5) |
|---|---|---|
| all keys | 678 | 635 |
| under `cluster/members/` | 151 | 156 |
| each lease, p2 to p11 | 7 | 7 |
| lease of p1 | 6 | 7 |
| lease of p0 (lowest id, the digest writer) | 3 | 7 |
| members index | 36 | 36 |
| members digest | 36 | 36 |
| pack-epoch HEADs (`packs/p#/e=#/#`) | 240 | 192 |

- The `cluster/members/` difference is all in two leases: with the heartbeat on, the digest writer's lease and the next one are read as often as every other lease; off, less often. It follows the mode in all six fleets, so the setting causes it, about 5 reads a minute for the fleet. Not traced to a code path. A likely cause: a node turning on its heartbeat asks for a renewal at once (`set_heartbeat_advertised`), which moves its renewal against the refresh that writes the digest, so the digest's copy of those leases runs down before the next one and other nodes read them from the store (inferred).
- Pack-epoch HEADs were 48 a minute fewer with it on (an earlier run of the same test, printing these shapes, gave 240 off and 208 on). Not explained: no node judged anything (every heartbeat count was zero).
- All keys: 43 reads a minute fewer with it on. The other key shapes printed (index-change stripes, cluster settings, pack ledgers and index, transport secret) were equal.

## Z18: five-minute process fleets, heartbeat off and on (2026-12-16, provisional)

`measure_long_process_fleets_in_a_random_order` (ignored): the Z13 fleet and load, each fleet counted for 300 s, in an order drawn from a printed seed. The sandbox restarted after eight of its ten fleets (seed 1797380270289398336: off, off, on, off, on, off, on, off); three more five-minute fleets (on, off, on) ran from the same build through `measure_process_fleets_with_the_heartbeat_off_and_on` with its turn set to 300 s for the run, printing reads by key. Eleven fleets, six off and five on:

| fleet | heartbeat | bulk writes | write p50 | write p99 | searches | search p99 | reads/min | under members/ /min |
|---|---|---|---|---|---|---|---|---|
| A0 | off | 9,569 | 123.6 ms | 151.1 ms | 5,516 | 665.0 ms | 614 | 193.6 |
| A1 | off | 9,669 | 120.7 ms | 236.8 ms | 9,108 | 401.2 ms | 497 | 191.8 |
| A2 | on | 9,670 | 120.8 ms | 236.6 ms | 11,688 | 331.4 ms | 648 | 288.0 |
| A3 | off | 9,710 | 121.3 ms | 233.6 ms | 8,211 | 405.9 ms | 496 | 190.8 |
| A4 | on | 9,725 | 120.9 ms | 234.2 ms | 8,798 | 403.8 ms | 578 | 283.2 |
| A5 | off | 9,779 | 119.9 ms | 235.2 ms | 10,047 | 343.4 ms | 703 | 190.0 |
| A6 | on | 9,847 | 119.4 ms | 232.9 ms | 11,828 | 239.9 ms | 584 | 288.0 |
| A7 | off | 9,898 | 119.0 ms | 232.7 ms | 12,390 | 212.4 ms | 646 | 190.6 |
| B0 | on | 9,479 | 125.1 ms | 150.0 ms | 3,906 | 744.9 ms | 727 | 307.2 |
| B1 | off | 9,776 | 120.1 ms | 234.7 ms | 9,925 | 356.0 ms | 495 | 189.8 |
| B2 | on | 9,722 | 120.2 ms | 236.6 ms | 10,894 | 331.9 ms | 642 | 283.2 |

- Writes: the mean of the fleets' write p99 is 220.7 ms off and 218.1 ms on, within the 5% rule; p99 sits at about 150 ms or 235 ms in either mode, and the 150 ms fleets were each the first of their run (A0 off, B0 on), as was the slowest search p99 of each run.
- Searches: p99 212 to 665 ms off, 240 to 745 ms on; fleet-to-fleet spread is larger than any difference between modes.
- Every heartbeat count stayed zero: no suspect in any fleet.
- Reads under `cluster/members/`: about 190 a minute off and 283 to 307 on. By key (B0 on, B1 off): the members index and digest 36 a minute each in both; with it on every lease was read 19.6 times a minute, with it off 3.0 (the digest writer, p0) rising with the node id to 18.0 (p9 to p11). Over one minute (Z15) the same fleets read each lease 3 to 7 times a minute, so the reads grow after the first minute in both modes. A fleet whose lease digest worked as designed would read each lease about 3 times a minute (the digest writer's reads) plus few others: the digest is not saving most of the reads it should, in either mode, and the heartbeat's renewals make it worse. Followed up as Z19.

## Z19: process fleets with the peer view off and on (2026-12-16, provisional)

`measure_process_fleets_with_the_peer_view_off_and_on` (ignored): the Z18 fleet and load, heartbeat off, six fleets of five minutes with `serverless.lease.peer_view` off, on, on, off, off, on. Raw output kept at `/mnt/project-files/zone-loss/z19-peer-view.txt`.

| fleet | peer view | bulk writes | write p99 | searches | search p99 | reads/min | under members/ /min |
|---|---|---|---|---|---|---|---|
| 0 | off | 9,699 | 228.7 ms | 7,115 | 509.0 ms | 501 | 191.2 |
| 1 | on | 9,786 | 235.4 ms | 18,123 | 205.3 ms | 509 | 101.2 |
| 2 | on | 9,771 | 236.0 ms | 18,029 | 215.1 ms | 403 | 98.8 |
| 3 | off | 9,752 | 234.4 ms | 8,754 | 426.9 ms | 550 | 187.8 |
| 4 | off | 9,792 | 235.6 ms | 26,827 | 5.4 ms | 493 | 189.8 |
| 5 | on | 9,775 | 236.1 ms | 26,843 | 5.5 ms | 389 | 85.4 |

- By key, off: the members index and digest 36 a minute each, each lease 3 (the digest writer) to 18 a minute, rising with the node id. On: index and digest about 14 each, leases 3 to 10.
- The lease reads off reproduce on a simulated clock (twelve memberships, one refresh and renewal a period each, phases 0, 0.3, 1.6 and 5 s apart): from 3 a lease a minute when every node ticks together to 15 for the leases renewed just after the digest writer's read. The digest holds a lease as old as a renewal period, and a reader re-reads any copy with less than half a lifetime left.
- Write p99 within 3.2%; search p99 not worse (the slow off fleets answered far fewer searches: run noise, not a gain).

## Z20: re-reading running-out copies when a peer view is taken (2026-12-16, provisional)

The peer-view idle hour (`crates/cluster/tests/it/leases/peer_view.rs`, 20 nodes, the other 19 nodes' GETs together; emulator) with the Z19 precondition (1) built: every adopted live copy with less than a refresh period, a 5 s tick and the skew margin left read again, one GET each.

| Variant | Nodes ticking at once | Ticks spread 1 s apart |
|---|---|---|
| No peer view (table note) | about 6,800 | about 6,800 |
| Peer view, no re-read (today) | 876 | 2,697 |
| Re-read every running-out copy | 15,482 | 12,659 |
| Same, keeping the later of the pulled and held copy, and re-reading copies lapsed since the peer read | 14,708 | 12,173 |
| Re-read at most k, else a store refresh: k=0 | 2,110 | 7,790 |
| k=1 | 2,110 | 7,137 |
| k=2 | 2,110 | 6,467 |
| k=4 | 2,110 | 5,193 |

Copies reach a peer view with as little as half a lifetime left (the store path's run-down), the view is up to a period old, and the horizon is about 27 s, so most copies run out within it every period. The re-read costs more than no peer view at all. The patch is kept at /mnt/project-files/zone-loss/peer-view-reread.patch, unmerged.

## Z21: the digest twice a period (2026-12-16, simulated clock, provisional)

`crates/cluster/tests/it/leases/phase.rs` (`measure_lease_reads_with_spread_phases`, ignored): an idle hour, 60 s leases, node i ticking every 5 s at phase i x 20 s / n, renewing and refreshing once a period; reads under `cluster/members/` and PUTs.

| Nodes | Usual pace reads | Fast reads | Extra PUTs | GETs saved |
|---|---|---|---|---|
| 12 | 8,287 | 7,206 | 180 | 1,081 |
| 14 | 10,275 | 8,294 | 180 | 1,981 |
| 16 | 12,445 | 9,384 | 180 | 3,061 |
| 20 | 17,331 | 11,570 | 180 | 5,761 |
| 24 | 22,945 | 13,764 | 180 | 9,181 |
| 50 | 77,181 | 28,220 | 180 | 48,961 |
| 100 | 267,931 | 56,970 | 180 | 210,961 |

180 PUTs are about 2,250 GETs at a PUT's price, so the break-even falls between 14 and 16 nodes; the default is 20, leaving room while the numbers are simulated. Floor (index and digest each refresh, the writer reading each lease once a period): 100 nodes about 53,800. Readers holding copies to 27 s instead (option A, not built): 7,563 / 13,533 / 51,911 / 156,961 at 12 / 20 / 50 / 100 nodes. The writer's due time leaned early by the skew margin: 7,563 / 11,927 / 60,183 at 12 / 20 / 100; leaned late: 11,372 at 20 and 69,464 at 100.

## Z22: fleets switched between heartbeat modes under load (2026-12-16, provisional)

`crates/node/tests/heartbeat_load_procs.rs` (`measure_process_fleets_switched_between_modes`, ignored): two fleets of twelve node processes, each kept up under the Z13 load while the heartbeat (`verdict` and the zone verdict) is switched before each of six five-minute turns, three a mode, in an order drawn from seed 1797398564039763099; each turn counted a renewal period after every lease shows the mode. Raw output: project files zone-loss/z22-switched.txt.

| Mode | Write p99 by turn (ms) | Mean | Search p99 by turn (ms) | Reads under `cluster/members/` a minute |
|---|---|---|---|---|
| off | 232.8, 152.9, 227.0, 234.6, 234.1, 236.2 | 219.6 | 445, 113, 217, 5.3, 5.2, 5.7 | 187, 161, 134, 311, 305, 107 |
| on | 231.1, 137.8, 138.9, 234.3, 233.4, 234.1 | 201.6 | 69, 207, 235, 5.6, 4.8, 5.1 | 103, 106, 105, 280, 470, 470 |

Every write and search answered in all twelve turns; no node counted a suspect, a held-lease judgement, a store check or a verdict in any turn. Write p99 meets the 5% rule (on lower). Search p99 follows the fleet and the index's growth within it (fleet 0 slowed turn by turn, fleet 1 stayed near 5 ms), not the mode. Reads under `cluster/members/` moved by turn in both modes (107 to 311 off, 103 to 470 on) with no consistent sign; the fleet is under the digest's fast pace size (12 < 20).

## Z23: a starved node and a lost node under load (2026-12-16, provisional)

`crates/node/tests/heartbeat_stall_procs.rs` (ignored): twelve node processes under the Z13 load, one node (p5, called by no client) stopped by signal; heartbeat `verdict` and the zone verdict on, or both off. Raw output: project files zone-loss/z23-stall.txt.

| Run | Mode | Bulks | Write p99 | Failed bulks | Others' heartbeat steps (suspects, held fresh, store checks, not missed, verdicts) | Victim's lease |
|---|---|---|---|---|---|---|
| starved, stopped 2 s of every 3 s, 5 min | off | 3,557 | 2.07 s | 0 | 0, 0, 0, 0, 0 | kept |
| same | on | 3,556 | 2.07 s | 0 | 0, 0, 0, 0, 0 | kept |
| starved, stopped 4 s of every 5 s, 5 min | off | 2,106 | 4.11 s | 0 | 0, 0, 0, 0, 0 | kept |
| same | on | 2,101 | 4.09 s | 0 | 0, 0, 0, 0, 0 | kept |
| lost, stopped for good, 150 s | off | 3,062 | 235 ms | 8 | 0, 0, 0, 0, 0 | ran out 53.2 s after the stop |
| same | on | 3,354 | 233 ms | 8 | 3, 0, 3, 0, 3 | revoked 39.5 s after the stop (one verdict slot) |

A node starved this hard is never suspected: its pings are answered within the suspect window, its renewals land, and its slow writes (p99 the stop length) are the same in both modes. The lost node's lease is revoked about 14 s sooner with the heartbeat on; in both modes the 8 failed bulks carry one 503 item each, forwards to the stopped owner that waited out the 30 s forward timeout before its lease was revoked or ran out.

## Z25: renewals moved off the refresh tick (2026-12-16, simulated clock, provisional)

A guess for Z24's extra reads: turning the heartbeat on asks each node for one renewal at once (`set_heartbeat_advertised`), which moves its renewals off the tick of its refreshes for good. `crates/cluster/tests/it/leases/phase.rs` (`measure_lease_reads_with_renewals_moved_off_the_refresh`, ignored) moves node i's renewals (i x 7 mod 4) ticks after its refreshes: 12 nodes 8,287 to 8,801 reads an hour (+6%), 20 nodes 17,331 to 19,948 (+15%); with the digest's fast pace 7,206 to 7,540 and 11,570 to 11,859. With phases 0.2 s or 1 s apart, as a fleet booted together has them: 6,447 to 6,447 and 6,459 to 6,809. The process fleets read about 50% more with the heartbeat on, uniformly across leases (19.6 a lease a minute against 3 to 18 graded by node id): moved renewals do not explain it. Next: count each node's lease reads by path.

## Z26: lease reads by reason, and refreshes kept with renewals (2026-12-16, provisional)

`crates/node/tests/lease_reads_procs.rs` (ignored): twelve node processes in three zones under the Z13 load, 60 s leases, four fleets (off, on, on, off), three minutes counted each; each node's `serverless_cost.lease_reads` and the store's reads of each members key. Raw output: project files zone-loss/z26-reads-by-reason-before.txt, z26-reads-by-reason-after.txt (first fix), z26-reads-by-reason-kept-phase.txt (the fix kept), z26-renewal-phases.txt. The nodes' counts equal the store's members reads in every fleet (no swap read its own register first and no role read a lease directly in these runs; either would show as the store serving more).

| Build | Mode | Members reads a minute | Writer | Run-down | Index | Digest | Others |
|---|---|---|---|---|---|---|---|
| before | off | 179.3, 180.7 | 36 | 71.3, 72.7 | 36 | 36 | 0 |
| before | on | 228.0, 220.0 | 36 | 120.0, 112.0 | 36 | 36 | 0 |
| first fix (refresh in the asked renewal's tick, dropped) | off | 188.3, 189.7 | 36 | 80.3, 81.7 | 36 | 36 | 0 |
| first fix | on | 189.3, 185.3 | 36 | 81.3, 77.3 | 36 | 36 | 0 |
| kept fix (an asked or retried renewal keeps the period's phase) | off | 179.3, 191.7 | 36 | 71.3, 83.7 | 36 | 36 | 0 |
| kept fix | on | 179.0, 185.0 | 36 | 71.0, 77.0 | 36 | 36 | 0 |

Before, with the heartbeat off the run-down reads were graded by node (p1 26.7 a minute down to none from p6) and by lease (lease-p0 3 to lease-p6..p11 11.7); on, p1 re-read all twelve leases at every refresh and every lease was read alike (12.3 to 13 a minute). Renewal phases read from the store (idle fleets): within 2.4 s of one another in both modes, each node a fixed tick offset; the heartbeat's first renewal, asked for when the node first advertises, moves renewals a tick or more off the refresh. With either fix both modes read alike, within what fleets of one mode differ by (about 7%). The first fix was dropped: its early refresh left a booting writer without the whole fleet in view, and `ebs_zone_verdict_boot` could not write (SPEC Z26). Write p99 137 to 148 ms in every fleet but one (225 ms, fleet 2 of the kept fix, heartbeat on, its search p99 the lowest of all at 8 ms: fleet noise); search p99 by fleet. Z25's simulation shifted each node by a different number of ticks; the fleet shifts every node alike, which it did not model.

## Z27: kept fleets of both modes and a 20-node fleet (2026-12-16, provisional)

`crates/node/tests/lease_reads_procs.rs` (`measure_kept_fleets_of_both_modes_and_a_large_fleet`, ignored): with the Z26 fix, ten twelve-node fleets started in one mode and kept in it (order off, on, on, off, on, off, off, on, off, on), then one 20-node fleet a mode; each under the Z13 load, five minutes counted. Raw output: project files zone-loss/z27-kept-fleets.txt.

| Fleets | Mode | Members reads a minute | Run-down | Writer | Write p99 (ms) |
|---|---|---|---|---|---|
| 12 nodes, 5 fleets | off | 193.0, 193.4, 192.8, 193.0, 190.8 (mean 192.6) | 82.8 to 85.4 | 36 | 135.9 to 143.7 |
| 12 nodes, 5 fleets | on | 193.8, 190.0, 190.4, 193.2, 190.0 (mean 191.5) | 82.0 to 85.8 | 36 | 139.6 to 144.2 |
| 20 nodes | off | 187.6 | 0 | 62.0 | 138.5 |
| 20 nodes | on | 189.0 | 0 | 63.0 | 141.1 |

Every request answered; every read counted came from the refresh (writer, run-down, index, digest): no node read a lease to revoke, judge or take a verdict slot. At 20 nodes the digest's fast pace (Z21) is on: no reader re-reads a run-down copy, and the fleet reads fewer members registers than the twelve-node one. Search p99 varies by fleet (9 ms to 630 ms in either mode), not by mode.

## Z28: a store outage under load (2026-12-16, provisional)

`crates/node/tests/heartbeat_outage_procs.rs` (ignored): twelve node processes (hybrid storage: the object store keeps every commit, no copy confirmation) under the Z13 load, 60 s leases; 30 s into the count every request of every kind is answered unavailable for 20 s or 35 s, then the store comes back and the load runs 120 s more. A probe writes one document a half second through one node. Raw output: project files zone-loss/z28-store-outage.txt.

| Outage | Mode | Failed bulks | Probe's first ack after the store came back | Probe refusals after | Heartbeat steps (suspects, held fresh, store checks, not missed, verdicts) | Leases revoked |
|---|---|---|---|---|---|---|
| 20 s | off | 325 | 4.4 s | 1 | 0, 0, 0, 0, 0 | none |
| 20 s | on | 331 | 4.5 s | 0 | 0, 0, 0, 0, 0 | none |
| 35 s | off | 596 | 5.5 s | 3 | 0, 0, 0, 0, 0 | none |
| 35 s | on | 570 | 0.2 s | 0 | 0, 0, 0, 0, 0 | none |

Writes stop within half a second of the outage in both modes (every write needs the store here) and come back within seconds of it; the failed bulks follow the outage's length, not the mode. With the heartbeat on no node was suspected and no lease revoked, though renewals failed for up to 35 s (past two missed renewals for some nodes): every node kept answering pings, so no judgement started. Not covered: an EBS-mode fleet, where the shorter self-fence (Z17) stops copy confirmation sooner with the heartbeat on; the booted EBS rig runs over the file store, which cannot be taken down.

## Z30. A store outage under an ebs index (2026-12-16, provisional)

`cargo test -p oss-node --all-features --test ebs_outage_measure -- --ignored --nocapture` (`EBS_OUTAGE_ONE=1`: 35 s, heartbeat off), six in-process nodes over the emulator, 60 s leases, one `ebs` index written every 250 ms and refreshed every 2 s through node 1.

| Run | Heartbeat | Writes acked before / during / after | First write after the store returned | Refreshes after | `not_valid` refusals |
|---|---|---|---|---|---|
| 1 | off | 78/78, 19/67, 0/141 | never | 0/28 | 0 |
| 1 | on | 78/78, 19/66, 0/141 | never | 0/28 | 0 |
| 2 (lease-read fix) | off | 78/78, 19/65, 151/154 | 5.3 s | 15/29 (first 30.0 s) | 0 |
| 3 (lease-read fix) | off | 78/78, 18/66, 0/141 | never | 0/28 | 0 |
| 4 (lease-read fix) | off | 78/78, 19/66, 0/139 | never | 0/28 | 0 |

Writes stop about 5 s into the outage (the coordinator's descriptor cache lapses and the lookup answers 404). Where they never come back, writes answer 503 `NO_EBS_TAKEOVER`: the writer let go of the shard after a quorum append failed for want of a live peer lease in its view, and cannot reopen it (docs/specs/ebs-own-reopen). Raw lines: `/mnt/project-files/zone-loss/z30-ebs-store-outage.txt` (not in the repository).

## Z31. The store outage again, with the own-log reopen (2026-12-17, provisional)

Same rig and command as Z30 (full run: 35 s and 50 s, heartbeat off and on), after docs/specs/ebs-own-reopen was built: a refused quorum append no longer wedges the shard; the next write closes the writer's own epoch and reopens the shard from it, and a lookup finding no live peer lease asks for a membership refresh at the next lease tick.

| Outage | Heartbeat | Writes acked before / during / after | First write after the store returned | Refreshes after (first) |
|---|---|---|---|---|
| 35 s | off | 78/78, 19/48, 156/163 | 4.9 s | 18/28 (5.8 s) |
| 35 s | on | 78/78, 19/48, 158/177 | 4.9 s | 16/29 (28.0 s) |
| 50 s | off | 78/78, 19/63, 210/213 | 5.6 s | 25/28 (6.9 s) |
| 50 s | on | 78/78, 19/62, 208/212 | 5.9 s | 25/28 (7.2 s) |

Before (Z30) writes never came back in 3 of 4 runs. The refusals just after the store returns are the first append failing for want of a live peer lease (`no live lease`), one `NO_EBS_TAKEOVER` "try again" while the epoch closes, and, heartbeat on, the writer's own lapsed lease ("holds no shard until it renews"). Writes during the outage answer 500 `index_create_failure` "templates: store unavailable" once the descriptor cache lapses (about 5 s in): the coordinator takes the failed lookup for a missing index and tries to create it; a store outage should answer 503 (follow-up). Raw output: `/mnt/project-files/zone-loss/z31-ebs-own-reopen-outage.txt` (not in the repository).

## Z32. When holders stop confirming copies in a store outage (2026-12-17, provisional)

`cargo test -p oss-node --all-features --test ebs_store_outage_boot -- --ignored --nocapture`: six in-process nodes in three zones over the emulator, one `ebs` index, 60 s leases, the store down 65 s. A probe asks each of the shard's two holders every 200 ms to confirm a copy it refuses before copying: `stale` or `need_whole` means the holder holds its own lease good (it would confirm a real ask), `not_valid` means its self-fence stopped it. Times are after the holder's last renewal that landed before the outage. Expected (Z17): 38.1 s under `verdict` (two thirds of the lifetime less the 1.9 s skew margin), 58.1 s off (expiry less the margin).

| Run | Heartbeat | Holder | Last renewal before the outage | Last lease-good answer | First `not_valid` | Lease good again after the store returned |
|---|---|---|---|---|---|---|
| 1 | verdict | n1 | 13.3 s | 38.0 s | 38.2 s | 1.5 s |
| 1 | verdict | n6 | 12.6 s | 38.1 s | 38.3 s | 7.3 s |
| 1 | off | n1 | 13.4 s | 58.1 s | 58.3 s | 1.5 s |
| 1 | off | n6 | 12.7 s | 57.6 s | 58.1 s | 1.7 s |
| 2 | verdict | n1 | 1.1 s | 38.1 s | 38.5 s | 3.0 s |
| 2 | verdict | n6 | 19.0 s | 37.8 s | 38.0 s | 0.7 s |
| 2 | off | n1 | 1.1 s | 58.0 s | 58.2 s | 3.1 s |
| 2 | off | n6 | 19.1 s | 57.9 s | 58.1 s | 0.9 s |

Under `verdict` holders stop holding their leases good, and so stop confirming copies, 20 s sooner than with the heartbeat off, within 0.4 s of the time Z17 gives. Into the outage that is 19 to 37.5 s under `verdict` and 39 to 57 s off, depending on where the renewal phase stood when the store went down. In both modes every holder holds its lease good again 0.7 to 7.3 s after the store's return, although the 65 s outage outlasted every lease. Run 1's probe had no base, and n1 answered it 251 times with something other than `stale` or `not_valid` (the run printed only the count; the confirmations that the next booted run printed, on a holder with empty pins, are the likely kind; Z32 in SPEC.md); its fence times are unaffected. Run 2 used a base of term 1, generation 0; the probe now asks over a term no writer reaches. Raw output, with the booted test's runs and its planted failure: `/mnt/project-files/zone-loss/z32-ebs-holder-fence-outage.txt` (not in the repository).

The booted test (15 s leases, 17 s outage) saw, in its three green runs with a base in the probe, 9.6 to 9.7 s under `verdict` (expected 9.5 s) and 14.5 to 14.7 s off (expected 14.5 s), and holders held their leases good again 0.3 to 6.6 s after the store returned.

## Z33. A booted partition (2026-12-17, provisional: one sandbox)

Nine node processes, zones a, b, c; zone c cut from a and b on the transport for 90.1 s, the store reachable from all. Heartbeat counts at the end of the cut (suspects, held fresh, store checks, not missed, verdicts): p0 5/2/2/2/0, p1 0/0/0/0/0, p2 4/0/0/0/0, p3 4/2/1/1/0, p4 4/2/1/1/0, p5 3/0/0/0/0, p6 3/1/1/1/0, p7 3/2/1/1/0, p8 5/0/0/0/0. No lease revoked; every lease renewed. Single writes through the cut, one every 100 ms round the nodes: 2 acknowledged and 2 refused, since a write forwarded across the cut waits for the forward timeout (30 s) before its refusal. Every node wrote a 24-document bulk 1.3 s after the heal. A second run after the review's fixes (cut checked from both sides, a store check required): the same shape, held fresh 9 and store checks 5, all not missed, 0 verdicts, writes back 1.4 s after the heal. Zone c's nodes suspected a and b but never read a stored lease.

## Z35. The peer view again, after the digest pace (2026-12-17, simulated)

The idle hour of `crates/cluster/tests/it/leases/phase.rs` (60 s leases, 5 s ticks, nodes at spread phases, `measure_lease_reads_with_peer_views`), reads an hour by all nodes. "Store" is the default path; "peer view" takes a peer's view up to a period old, as `serverless.lease.peer_view` does today; "peer view + re-read" adds Z19 precondition (1), the parked patch rebuilt on this code (re-read each adopted copy that runs out within a period, a tick and the skew margin), not merged.

| nodes | digest pace | store | peer view | peer view + re-read |
|---|---|---|---|---|
| 12 | usual | 8,287 | 3,639 | 6,608 |
| 20 | fast (default 20) | 11,570 | 6,178 | 13,100 |
| 50 | fast | 28,220 | 14,358 | 72,040 |
| 100 | fast | 56,970 | 27,592 | 273,400 |

PUTs are equal on every row. The fast digest halved the store path's reads from 20 nodes, but the re-read still reads every copy near its end on every adopting node, so it grows with nodes squared: from 20 nodes the peer view with its safety precondition costs more than no peer view, 4.8 times as much at 100.

## Z36. The peer view without re-reads, asking the digest writer first (2026-12-17, simulated)

The idle hour of Z35, reads an hour by all nodes. Instead of re-reading short copies, a view that would leave a live member looking gone by the next refresh is refused whole and the store read (peer-view SPEC AC-17 to 19, horizon at least half a lifetime); "writer first" pulls the digest writer's view first, whose copies are the freshest (`measure_peer_views_asking_the_digest_writer_first`).

| nodes | store | refuse, random peer | refuse, digest writer first |
|---|---|---|---|
| 12 | 8,287 | 6,823 | 5,738 |
| 20 | 11,570 | 8,312 | 4,796 |
| 50 | 28,220 | 20,624 | 10,751 |
| 100 | 56,970 | 41,880 | 21,676 |

In the peer-view test rig without the digest pace (`peer_view.rs` idle hour, nodes one second apart, so the row `lease.peer_view.idle.spread_others_gets_per_hour`), the other 19 nodes read 9,296 an hour with the setting against 13,256 reading the store each time (measured once with a throwaway variant of the same rig); the row was 2,697 while unsafe views were taken.

A refusal costs exactly a store refresh, so no row costs more than the store path, and the reads grow with nodes, not their square. Two design reviews agreed on the design with changes, all made: a refresh after a dead notice reads the store, a view leaving out or showing dead a member held live is refused, the horizon is at least half a lifetime, the writer is asked first only in its own zone. Transport bytes, a crash (every view refused while its copy runs down) and the writer's pull load are measured on booted fleets before any default changes; the setting stays off.

Booted (provisional: one sandbox), `crates/node/tests/peer_view_procs.rs` (ignored): node processes in three zones over the S3 emulator, 60 s leases, the shipped heartbeat mode, idle; three minutes counted, then 90 s after one node is killed. Members reads are the store's; transport is what all running nodes sent. Raw output: project files zone-loss/z36-peer-view-procs-12.txt, z36-peer-view-procs-20.txt.

| nodes | peer view | members reads a minute, idle | one killed | transport KB a minute, idle |
|---|---|---|---|---|
| 12 | off | 185.7, 183.7 | 160.0, 156.7 | 171.7, 170.7 |
| 12 | on | 138.3, 135.3 | 124.0, 125.3 | 346.6, 337.5 |
| 20 | off | 189.0 | 224.0 | 291.2 |
| 20 | on | 102.3 | 141.3 | 729.7 |

With the setting, members reads fall 26% at 12 nodes and 46% at 20, and stay lower while a killed node's lease runs down. The views add about 170 KB a minute at 12 nodes and 440 KB at 20, all asked of peers in the asker's own zone when it has one.

Loaded (provisional), `crates/node/tests/heartbeat_load_procs.rs` (`measure_process_fleets_with_the_peer_view_off_and_on`, ignored, now in the shipped heartbeat mode): the Z19 fleet and load, twelve node processes, six fleets of five minutes. Raw output: project files zone-loss/z36-peer-view-loaded.txt.

| fleet | peer view | bulk writes | write p99 | searches | search p99 | reads/min | under members/ /min |
|---|---|---|---|---|---|---|---|
| 0 | off | 9,808 | 231.0 ms | 9,270 | 380.6 ms | 515 | 191.6 |
| 1 | on | 9,898 | 233.0 ms | 11,765 | 206.3 ms | 555 | 141.4 |
| 2 | on | 10,041 | 133.9 ms | 12,357 | 194.5 ms | 460 | 139.8 |
| 3 | off | 10,080 | 129.7 ms | 12,613 | 120.3 ms | 512 | 190.8 |
| 4 | off | 10,162 | 131.0 ms | 27,756 | 3.2 ms | 715 | 187.8 |
| 5 | on | 10,103 | 132.2 ms | 12,813 | 107.6 ms | 459 | 138.8 |

Members reads fall about 26% under load as idle. Write p99 by fleet pair is within 2%; search p99 swings from 3 ms to 381 ms with how many searches a fleet answered, in both modes (run noise). All reads a minute: 515, 512, 715 off (the 715 fleet answered twice the searches); 555, 460, 459 on.

View counts (`serverless_cost.peer_view`, 2026-12-18), the 20-node pair again (raw: project files zone-loss/z36-peer-view-procs-20-views.txt): idle with the setting, 99.7 members reads a minute against 189.0 off; across the fleet 44.7 views taken a minute at a mean age of 2.6 s, 32.3 refused (each then a store refresh), none unanswered; the digest writer served 18.0 views a minute (0.3 a second). With one node killed: 33.3 taken at a mean age of 5.0 s, 60.7 refused, 2.7 unanswered (the killed node asked), the writer served 22.0; members reads 148.0 against 224.0 off.

## Z37. The peer view deflated (2026-12-19, provisional: one sandbox)

The pull is sent compressed, so the view answer comes back deflated (peer-view AC-24). `peer_view_procs.rs::measure_twenty_node_fleets_with_the_peer_view_off_and_on`, same rig and timing as Z36's booted pairs (raw: project files zone-loss/z37-peer-view-compressed-20.txt):

| 20 nodes | members reads a minute | transport KB a minute | over off |
|---|---|---|---|
| off | 189.0 | 291.8 | |
| on, before (Z36) | 102.3 | 729.7 | +437.9 |
| on, deflated | 103.0 | 370.9 | +79.1 |

The view traffic is 5.5 times smaller; members reads are unchanged. With one node killed: 418.8 KB on against 325.6 off (+93.2; +325.3 before). Release timing of the handler (`lease_view/wire_tests.rs::measure_answering_and_deflating_views`): answering and deflating a view of 100 members takes 0.43 ms (27.4 KB to 4.2 KB), 400 members 1.95 ms (110 KB to 17.3 KB), 4,096 members 23 ms (1.15 MB to 178 KB). At 400 nodes in 3 zones the digest writer would spend about 1.4% of a core on views (about 7 pulls a second, extrapolated).
