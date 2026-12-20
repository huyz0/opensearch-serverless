# Results: zone loss with `ebs` indices (EA-viii)

Provisional: one sandbox (4 cores), six nodes in one process over a file store, emulated nothing else. Numbers compare runs made the same way; they are not absolute.

## How it was run

`cargo test -p oss-node --features reader,writer,coordinator --test ebs_zone_loss_boot -- --nocapture`, three runs, 2026-12-14. Six nodes (`n1`..`n6`), two in each of three zones; leases of 3 s, grace of 1 s; one `ebs` shard of two copies in two zones, quorum log on; the bucket holding no segment object (EA-vii), checked at the start, after the loss and after the return; a thread writes one document a request through a node outside the lost zone; both nodes of one zone are then killed (`Node::crash`) and, once the lost zone's lines are copied up, restarted over their own disks.

## Rows

| zone lost | run | acked in all | acked after the loss | refused | lines copied up s | first write after the zone returned s |
|---|---|---|---|---|---|---|
| holder's | 1 | 4038 | 2511 | 0 | 6.0 | 0.0 (never stopped) |
| holder's | 2 | 4046 | 2722 | 0 | 6.0 | 0.0 |
| holder's | 3 | 4004 | 2616 | 0 | 6.1 | 0.0 |
| writer's | 1 | 1479 | 0 | 49 | 5.1 | 4.2 |
| writer's | 2 | 1246 | 0 | 50 | 5.3 | 4.0 |
| writer's | 3 | 1052 | 0 | 48 | 5.1 | 4.0 |
| writer's, four zones (8 nodes) | 1 | 3012 | 1599 | 21 | 5.3 | 0.0 (resumed under the loss) |

Rerun 2026-12-17 on feature/ebs-mode after main was merged in (c07cdb25 plus this change), one test at a time. The four-zone case now runs with degraded epochs off and asserts no survivor opened one, so only the fourth zone can let writes go on; the other cases run as before (degraded epochs on, the setting's default, except where named). "first write after the loss" is from the kill to the first acknowledgement after it.

| zone lost | run | acked in all | acked after the loss | refused | first write after the loss s | lines copied up s | first write after the zone returned s |
|---|---|---|---|---|---|---|---|
| writer's, four zones (8 nodes), degraded off | 1 | 3593 | 1990 | 1 | 2.4 | 5.4 | 0.0 (resumed under the loss) |
| writer's, four zones (8 nodes), degraded off | 2 | 3296 | 1828 | 1 | 2.4 | 5.2 | 0.0 |
| writer's, four zones (8 nodes), degraded off | 3 | 3464 | 1870 | 1 | 2.4 | 5.4 | 0.0 |
| writer's, three zones, degraded on | 1 | 3640 | 2067 | 1 | 2.4 | 5.1 | 0.0 |
| writer's, three zones, degraded off | 1 | 1272 | 0 | 27 | none | 5.1 | 4.0 |
| holder's, three zones | 1 | 3893 | 2585 | 0 | 0.0 (never stopped) | 6.0 | 0.0 |

The one refused write with the writer's zone lost is the write in flight on the dead writer (its replica closed under it); later writes wait for the takeover instead of being refused (docs/specs/zone-loss-takeover). The rows of 2026-12-14 above, with 21 to 50 refusals, predate that wait and the degraded epoch.

"Lines copied up" is the time from the kill until the lost nodes' holdings records are empty and the pending repairs register is empty, with the shard held by nodes in both surviving zones. Acknowledged counts differ by run because the writer thread runs until the repair ends.

## Reading

- **No acknowledged document was lost** in any run: every id acknowledged, before or after the loss, was served by a survivor and by a node of the returned zone, with no segment object in the bucket.
- **Losing the writer's zone no longer stops writes to its shards** (2026-12-17 rows). With four zones a takeover opens an ordinary epoch with a replica in each of two zones besides its own, with degraded epochs off, and writes resume 2.4 s after the kill in each of three runs. With three zones the successor opens a degraded epoch (both peers in the one other zone, docs/specs/ebs-zone-loss-writes), also 2.4 s after the kill. With degraded epochs off and three zones the open is `TooFewZones` and every write is refused with a 503 until the zone returns (4.0 s after its nodes start), as the 2026-12-14 rows show for the build before the degraded epoch.
- **Repair of the lost zone's copies took 5 to 6 s** from the kill for one tiny shard (a few KiB): the lease expiry (3 s), the grace (1 s) and a walk. This is the double-failure window for a small shard on this rig; the large-shard figures are in `docs/specs/ebs-recopy-time/RESULTS.md` (10 to 32 s for 20 to 140 MiB on its rig).
- **No segment object was in the bucket** at the start, after the loss or after the return in any run, so every read was from local copies and holders. Since 2026-12-17 the check also looks at node packs (`packs/<node>/e=<epoch>/`): a small hybrid shard's publish lands there, not under `segments/<index>#.../t=`, so the earlier check could not have seen a small `ebs` shard that packed. Each run ends by writing a hybrid index `control` in the same bucket and requires the check to see its bytes (it did, in a pack, in every run).

## Plugin registers on the group (plugin-state AC-10)

`crates/node/tests/ebs_plugin_state_group_boot.rs`, one node, one monitor: on the blob backend 4 state writes; on the group backend 4 group writes (none counted on the blob family). Files in the bucket whose key names alert, monitor, schedule or plugin: 9 on the blob backend, 1 on the group (a first count that included the temp directory's name is withdrawn).
