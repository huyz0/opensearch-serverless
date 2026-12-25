# Stock M2 bench: hybrid index against stock index in one cluster (M2-F)

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) ("Milestones, ordered for value"): M2 is accepted with a first performance comparison of a `hybrid` index on Rust nodes against a stock index on Java nodes, in the same cluster. This slice is the harness that makes that comparison one command. The rows that need M2-C (hybrid shards on Rust nodes), M2-D (shard actions) and M2-E (REST on the Rust node) run once those land; the harness and the stock half run now.

## Change

- `scripts/stock-rig/bench/bench.py`: against a rig that is up (`scripts/stock-rig/rig.py up --nodes 3`), four rows: stock and hybrid index, each through a Java node and through the Rust node. Per row it creates the index fresh through a Java node (the hybrid one with the marker `index.routing.allocation.require.oss_storage_hybrid: true`, `auto_expand_replicas: 0-all` and `index.unassigned.node_left.delayed_timeout: 0`, as M2-C creates it), sends the corpus as `_bulk` bodies from `--clients` threads, refreshes, checks `_count`, then runs the queries after a warm-up pass from `--clients` threads on keep-alive connections. It prints one table: documents per second to searchable (bulk plus refresh), search p50 and p99, queries per second, and whether each query's total and buckets equal the stock index's through a Java node. A row the cluster cannot serve yet is printed with its reason; the other rows still run.
- `corpus.py`: a seeded corpus of small log-like documents (Zipf title words, a keyword category and status, an integer price, a date) and seeded queries of six kinds the Rust reader serves and the shard wire carries (match, match with `and`, bool with a term filter and a sort, range, terms aggregation, date_histogram), each with exact total hits. Answers compare on total and buckets, which neither score ties nor shard placement change.
- `rustfs.py`: the Rust node's bucket is a RustFS process on loopback with throwaway keys, from the vendor's versioned 1.0.6 zip, used only when its SHA-256 is the one the project's RustFS recipe recorded; a zip of another hash is refused before it is extracted. The bucket is created with a SigV4-signed `PUT`. Never a real S3 endpoint.
- `rust_node.py`: starts a Rust stock member (`--binary`, a release build with the `stock` feature) with bootstrap and node-local values only (`OSS_NODE_COORDINATION=stock`, seeds, transport and HTTP addresses, the bucket), and waits for it in `_cat/nodes`. `--rust HOST:PORT` uses a running Rust node instead; `--rust none` skips the Rust rows.
- `report.py`: nearest-rank percentiles and the table. `selftest.py`: offline checks of all of the above.

Not changed: any shipping code, setting, request or default. Nothing outside `scripts/stock-rig/bench/` and this spec.

## Acceptance criteria

- AC-1: with a rig up, `scripts/stock-rig/bench/bench.py` prints a table of four rows (stock and hybrid index, through a Java and through the Rust node) with documents per second to searchable, search p50 and p99 in ms, queries per second and the answers check; a row the cluster cannot serve is printed with the reason (no Rust node binary, Rust node not joined, no HTTP on the Rust node, hybrid index not allocated within `--ready-timeout`) and does not stop the other rows.
- AC-2: every row indexes the same documents and runs the same queries: two runs with the same seed and size give byte-identical bulk and query bodies, and another seed gives others (`selftest.py`); each load is checked by `_count` equal to the documents sent, and a bulk with an item error fails the row.
- AC-3: answers compare on hit total and aggregation buckets only, not on timings, scores or ids under ties; a different total or bucket count is a difference (`selftest.py`), and the table gives the number of queries whose answer differs from the stock index through a Java node.
- AC-4: the Rust node's bucket is RustFS 1.0.6 on loopback, used only when the zip's SHA-256 is the recipe's: a planted zip of another hash is refused before extraction, naming the expected hash (`selftest.py`); the SigV4 signing key reproduces AWS's published derivation example, and RustFS accepts the signed bucket create.
- AC-5: percentiles are nearest-rank (p50 and p99 of 1..100 are 50 and 99; p99 of 10 samples is the largest), and an empty sample or a percentile outside (0, 100] is refused (`selftest.py`).
- AC-6: the stock half runs now: in the sandbox rig, the stock index through a Java node is measured and printed, and the Rust member the bench starts on RustFS joins the rig; the rows that need M2-C, M2-D and M2-E are printed with their reasons.
- AC-7: once M2-C, M2-D and M2-E are merged, the same command measures all four rows end to end, with every hybrid query's answer equal to the stock index's.

## Test plan

- AC-2 to AC-5: `scripts/stock-rig/bench/selftest.py`, offline; each check was seen to fail on a planted fault.
- AC-1, AC-6: run by hand in the sandbox against `rig.py up --nodes 3`, the output in VERIFIED.md.
- AC-7: the stock-mode thread's M2 acceptance run, after M2-C/D/E.

## S3 request budget

None: no shipping code changes. The bench's own RustFS bucket is local; it reports no request counts (M2-D's budget rows hold those).

## Risks

- Sandbox numbers are provisional: one 4-core machine runs three Java nodes, the Rust node, RustFS and the clients, so a row's numbers include the others' load. The bench reports relative numbers from one run, never absolutes.
- The Python clients bound the measured queries per second; both indices pay the same client cost.
- Durability differs by design: the stock index's copies are local disks with `--stock-replicas` replicas, the hybrid index's are in the bucket. The table header says which.
