# 0104: the write-log window is 100 ms by default

**Status:** Accepted

## Context

Every write is acknowledged when the log window its records ride lands, so the window is the floor of write latency. It was fixed at 250 ms (the Java's default) and the registered setting `serverless.wal.node_log.window_millis` (100, 200 or 250) was never read at boot.

Measured on a booted node, fs store, shared 4-vCPU sandbox, open loop (a fixed offered rate, not clients that re-write on ack). Each row is one run (n=1) and the PUT columns count every PUT the node made (log, segment and commit), so they are provisional and not log PUTs alone:

| Offered | Window | docs/s | bulk p50 | bulk p99 | all PUTs/s | all PUTs per 1000 docs |
|---|---|---|---|---|---|---|
| 16k docs/s, 16 clients | 250 ms | 7.5k (saturated) | 512 ms | 903 ms | 7.6 | 1.02 |
| 16k docs/s | 100 ms | 15.8k | 91 ms | 312 ms | 14.1 | 0.89 |
| 16k docs/s | 50 ms | 15.8k | 39 ms | 141 ms | 21.1 | 1.33 |
| 4k docs/s, 4 clients | 250 ms | 3.96k | 151 ms | 403 ms | 8.2 | 2.08 |
| 4k docs/s | 100 ms | 4.0k | 107 ms | 116 ms | 12.5 | 3.12 |

At 4k docs/s offered, all PUTs a second rise from 8.2 to 12.5 (+50%) and per 1000 docs from 2.08 to 3.12; at 100 ms and below the rate is about one a bulk. At 16k docs/s the 250 ms row is saturated (7.5k docs/s of 16k offered), so its per-document figure is not comparable; at 50 ms the PUTs per 1000 docs (1.33) are above the 100 ms row (0.89). Real S3 PUT latency (30 to 60 ms) was not in the sandbox.

## Decision

The node reads `OSS_LOG_WINDOW_MILLIS` (100, 200 or 250; default 100) at boot and passes it to the committer, and the registered setting's default is 100. 250 stays available per node.

This is a switch with a measured downside (more log PUTs a second on a lightly loaded node), so it is a setting. The default is 100 because the measurements show lower bulk latency at both loads and a node that keeps up at 16k docs/s where 250 ms did not, and the owner chose it (2026-12-02).

Only the environment variable is read at boot; the registered setting `serverless.wal.node_log.window_millis` shows the default and is not read by the committer (it never was). `CommitterConfig::default()` stays 250 ms, the Java's, so test rigs that use it still run the 250 ms mode, and a booted node runs the 100 ms mode. `boot_write_concurrency` boots at 250 explicitly so its shared-versus-serial bound still separates.

## Consequences

- Bulk p50 falls 151 to 107 ms at 4k docs/s offered and 512 to 91 ms at 16k docs/s offered (single runs).
- A node writing lightly makes about 50% more PUTs a second (8.2 to 12.5 in the table). A window holds one PUT, so the log rate is about one PUT a window, 10 a second at most while windows close on time; a window that fills early, or a hedged PUT after 60 ms, sends more. An idle node opens no window and makes none.
- The request budget rows read (`write.next.requests`, `write.pipelined.requests`) use a 0 ms window and do not depend on 250 ms; `scripts/check-budgets.py` is run in the gate.
