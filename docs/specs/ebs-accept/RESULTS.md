# Results: zone loss with `ebs` indices (EA-viii)

Provisional: one sandbox (4 cores), six nodes in one process over a file store, emulated nothing else. Numbers compare runs made the same way; they are not absolute.

## How it was run

`cargo test -p oss-node --features reader,writer,coordinator --test ebs_zone_loss_boot -- --nocapture`, three runs, 2026-12-14. Six nodes (`n1`..`n6`), two in each of three zones; leases of 3 s, grace of 1 s; one `ebs` shard of two copies in two zones, quorum log on; every published segment blob deleted from the bucket before the loss; a thread writes one document a request through a node outside the lost zone; both nodes of one zone are then killed (`Node::crash`) and, once the lost zone's lines are copied up, restarted over their own disks.

## Rows

| zone lost | run | acked in all | acked after the loss | refused | lines copied up s | first write after the zone returned s |
|---|---|---|---|---|---|---|
| holder's | 1 | 4038 | 2511 | 0 | 6.0 | 0.0 (never stopped) |
| holder's | 2 | 4046 | 2722 | 0 | 6.0 | 0.0 |
| holder's | 3 | 4004 | 2616 | 0 | 6.1 | 0.0 |
| writer's | 1 | 1479 | 0 | 49 | 5.1 | 4.2 |
| writer's | 2 | 1246 | 0 | 50 | 5.3 | 4.0 |
| writer's | 3 | 1052 | 0 | 48 | 5.1 | 4.0 |

"Lines copied up" is the time from the kill until the lost nodes' holdings records are empty and the pending repairs register is empty, with the shard held by nodes in both surviving zones. Acknowledged counts differ by run because the writer thread runs until the repair ends.

## Reading

- **No acknowledged document was lost** in any run: every id acknowledged, before or after the loss, was served by a survivor and by a node of the returned zone, with the segment blobs deleted from the bucket again just before the reads. Only the returned zone's nodes, started fresh over their disks, prove the read came from local copies and holders; the survivors' reads prove "served".
- **Losing the writer's zone with three zones stops writes to its shards until the zone returns.** A takeover opens a quorum epoch with a replica in each of two zones besides the successor's own; two zones are left, so the open is `TooFewZones` and writes are 503 `node_log_exception` ("could not record a new epoch of the node log in the lease"), as ADR 0901 builds it. Writes resumed about 4 s after the zone's nodes were started (their leases, then the shard's takeover). This is the availability cost of three zones; a fourth zone, or opening an epoch on two zones for a lost third, would avoid it, and neither is built. The cause (`TooFewZones`) is read from the code; the test asserts every refusal is a 503.
- **Repair of the lost zone's copies took 5 to 6 s** from the kill for one tiny shard (a few KiB): the lease expiry (3 s), the grace (1 s) and a walk. This is the double-failure window for a small shard on this rig; the large-shard figures are in `docs/specs/ebs-recopy-time/RESULTS.md` (10 to 32 s for 20 to 140 MiB on its rig).
- **Uploads still run** (EA-vii is not built): 3 to 9 segment blobs were written to the bucket during each run and deleted again before the reads, so the check that no segment is uploaded is NOT-RUN here.

## Plugin registers on the group (plugin-state AC-10)

`crates/node/tests/ebs_plugin_state_group_boot.rs`, one node, one monitor: on the blob backend 4 state writes; on the group backend 4 group writes (none counted on the blob family). Files in the bucket whose key names alert, monitor, schedule or plugin: 9 on the blob backend, 1 on the group (a first count that included the temp directory's name is withdrawn).
