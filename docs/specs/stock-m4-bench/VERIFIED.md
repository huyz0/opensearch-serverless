# Stock M4 bench: verified

2026-12-28, on the branch of this slice's PR, in the cloud sandbox (4 cores, 15 GB), against `scripts/stock-rig/rig.py up --nodes 3` (min distribution). Numbers are provisional: one machine runs three Java nodes, the Rust member, RustFS and the clients.

- AC-1: `scripts/stock-rig/bench/datanode.py --rust none` (50,000 docs, 600 queries, 4 clients, 3 shards, 1 warm-up and 3 counted rounds) ran in 31 s. Java side (`stock-1`), docs/s to searchable and search p50 / p99 ms: round 0 24,292, 19.6 / 75.8 (reference); round 1 34,397, 16.4 / 68.7 (equal); round 2 46,545, 12.2 / 54.5 (equal); medians 34,397 docs/s, p99 68.7 ms. Verdict "not decided: no measured rust round". With `--keep`, `_cat/shards` listed all 3 primaries of `m4-bench-java` on `stock-1`.
- AC-2: `scripts/stock-rig/bench/selftest.py`. Planting a fixed side order, one replica, or a reference taken from a warm-up round each made it fail.
- AC-3: `scripts/stock-rig/bench/selftest.py`. Planting a mean for either median, a 1 ms p99 slack, a 1 doc/s throughput slack, ignoring failed queries, or counting warm-up rounds each made it fail.
- AC-4: `scripts/stock-rig/bench/selftest.py`.
- AC-5: `scripts/stock-rig/bench/selftest.py` (opt-in from a planted `names.tsv`; none before it has the row; extra values cannot replace the node id; a Rust side that cannot start skips both its rounds and the Java side still runs).
- AC-6: NOT-RUN: the Rust side needs a Rust data node that holds stock shards (M4 S1 to S6, not merged); this line gets the run once S6 merges.
