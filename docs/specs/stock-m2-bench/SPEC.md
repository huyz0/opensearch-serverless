# Stock M2 bench: hybrid index against stock index in one cluster (M2-F)

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) ("Milestones, ordered for value"): M2 is accepted with a first performance comparison of a `hybrid` index on Rust nodes against a stock index on Java nodes, in the same cluster. This slice is the harness that makes that comparison one command. The rows that need M2-C (hybrid shards on Rust nodes), M2-D (shard actions) and M2-E (REST on the Rust node) run once those land; the harness and the stock half run now.

## Change

- `scripts/stock-rig/bench/bench.py`: against a rig that is up (`scripts/stock-rig/rig.py up --nodes 3`), four rows: stock and hybrid index, each through a Java node and through the Rust node. Per row it creates the index fresh through a Java node (the hybrid one with the marker `index.routing.allocation.require.oss_storage_hybrid: true`, `auto_expand_replicas: 0-all` and `index.unassigned.node_left.delayed_timeout: 0`, as M2-C creates it; the stock one with `index.routing.allocation.exclude.oss_storage_hybrid: true`, so it stays on Java nodes once Rust nodes carry the data role) and waits for green, so no recovery runs during the load. It sends the corpus as `_bulk` bodies from `--clients` threads (encoded before the clock starts), refreshes, checks `_count`, then runs the queries from `--clients` threads on keep-alive connections, after a warm-up pass of other queries, with `request_cache=false` and `index.queries.cache.enabled: false` (Java's shard request cache and node query cache would answer repeated searches and filters from memory; the hybrid engine has no twin of them). It prints one table: documents per second to searchable (bulk plus refresh), search p50 and p99 and queries per second over the answered queries, the count of failed queries, and whether each query's answer equals the stock index's through a Java node. A row the cluster cannot serve yet is printed with its reason; the other rows still run.
- `corpus.py`: a seeded corpus of small log-like documents (Zipf title words, a keyword category and status, an integer price, a date) and seeded queries of six kinds the Rust reader serves and the shard wire carries (match, match with `and`, bool with a term filter and a sort, range, terms aggregation, date_histogram), each with exact total hits. Answers compare on total, the hits' sort values and the buckets, which neither score ties nor shard placement change; a shard failure or a timeout is no answer.
- `rustfs.py`: the Rust node's bucket is a RustFS process on loopback with throwaway keys, from the vendor's versioned 1.0.6 zip, used only when its SHA-256 is the one the project's RustFS recipe recorded; a zip of another hash is refused before it is extracted. The bucket is created with a SigV4-signed `PUT`. Never a real S3 endpoint.
- `rust_node.py`: starts a Rust stock member (`--binary`, a release build with the `stock` feature) with bootstrap and node-local values only (`OSS_NODE_COORDINATION=stock`, seeds, transport and HTTP addresses, the bucket), and waits for it in `_cat/nodes`. `--rust HOST:PORT` uses a running Rust node instead; `--rust none` skips the Rust rows.
- `report.py`: nearest-rank percentiles and the table. `selftest.py`: offline checks of all of the above.
- `s3count.py`: a loopback proxy between the Rust members and RustFS that counts every bucket request by kind (GET, ranged GET, HEAD, PUT, conditional PUT, LIST, DELETE) and bytes, relaying each unchanged (the `Host` header too, so SigV4 still verifies). The table is followed by each hybrid row's requests while loading and while searching.
- `bench.py --members N` starts N Rust members (each its own node name and ports) after running the placement installer (`scripts/stock-placement/install.py`), which a Rust data node needs; `--templates` runs only the named query templates, with the same bodies a full run sends.

- `scripts/tree-checks.sh`: one line runs `stock-rig/bench/selftest.py` with the other offline checks.

Not changed: any shipping code, setting, request or default. Nothing outside `scripts/stock-rig/bench/`, this spec and that one line.

## Acceptance criteria

- AC-1: with a rig up, `scripts/stock-rig/bench/bench.py` prints a table of four rows (stock and hybrid index, through a Java and through the Rust node) with documents per second to searchable, search p50 and p99 in ms and queries per second over answered queries, failed queries, and the answers check; a row the cluster cannot serve is printed with the reason (no Rust node binary, RustFS or the Rust node failing to start, Rust node not joined, no HTTP on the Rust node, index not green within `--ready-timeout`, any failure while loading or searching) and does not stop the other rows; RustFS and the Rust node are stopped when the run ends, fails, or gets Ctrl-C or SIGTERM. A failing bulk, count or search, a refused connection, and a reference with failed queries are each checked against a stub cluster (`selftest.py`).
- AC-2: every row indexes the same documents and runs the same queries: two runs with the same seed and size give byte-identical bulk and query bodies, and another seed gives others (`selftest.py`); each load is checked by `_count` equal to the documents sent, and a bulk with an item error fails the row.
- AC-3: answers compare on hit total, hits' sort values and aggregation buckets, not on timings, scores or ids under ties; a different total, sort value or bucket count is a difference, and a shard failure, timeout or error status is no answer (`selftest.py`). The table gives the number of queries whose answer differs from the stock index through a Java node, labels only that row `reference` (others `no reference` when it did not run), and a reference with a failed query is refused.
- AC-4: the Rust node's bucket is RustFS 1.0.6 on loopback, used only when the zip's SHA-256 is the recipe's: a planted zip of another hash is refused before extraction, naming the expected hash (`selftest.py`); the SigV4 signing key reproduces AWS's published derivation example, the canonical request equals the one `oss-blob`'s signer test pins, and RustFS accepts the signed bucket create. The binary is extracted afresh from the zip verified on each run.
- AC-5: percentiles are nearest-rank (p50 and p99 of 1..100 are 50 and 99; p99 of 10 samples is the largest), and an empty sample or a percentile outside (0, 100] is refused (`selftest.py`).
- AC-6: the stock half runs now: in the sandbox rig, the stock index through a Java node is measured and printed, and the Rust member the bench starts on RustFS joins the rig; the rows that need M2-C, M2-D and M2-E are printed with their reasons.
- AC-7: once M2-C, M2-D and M2-E are merged, the same command measures all four rows end to end, with every hybrid query's answer equal to the stock index's.
- AC-8: each hybrid row reports the bucket requests it made while loading and while searching, counted at the bucket by kind: a conditional PUT, a ranged GET, a bucket GET (LIST), a batch delete and a HEAD are each classified as such, a request and its answer reach the bucket and the client unchanged (Host header and body), and the counts and bytes of a relayed pair are exact (`selftest.py`).

## Test plan

- AC-1 (row error paths) and AC-2 to AC-5: `scripts/stock-rig/bench/selftest.py`, offline, in `scripts/tree-checks.sh`; each check was seen to fail on a planted fault.
- AC-1, AC-6: run by hand in the sandbox against `rig.py up --nodes 3`, the output in VERIFIED.md.
- AC-7: run by hand in the sandbox once M2-C/D/E merged, the output in VERIFIED.md.
- AC-8: `selftest.py` against a stub bucket; planting a mislabelled conditional PUT or a rewritten Host header makes it fail.

## S3 request budget

None: no shipping code changes. The bench's own RustFS bucket is local; the bench reports the requests the hybrid rows made, as a measurement, not a budget (M2-D's budget rows hold those).

## Risks

- Sandbox numbers are provisional: one 4-core machine runs three Java nodes, the Rust node, RustFS and the clients, so a row's numbers include the others' load. The bench reports relative numbers from one run, never absolutes.
- The Python clients bound the measured queries per second; both indices pay the same client cost. Encoding and decoding stay outside the timed calls.
- M2-A defines how a Rust node announces the `data` role and `node.attr.oss_storage_hybrid`; `rust_node.py` adds those bootstrap values once it lands, or AC-7 cannot place hybrid shards on the bench's member.
- Durability differs by design: the stock index's copies are local disks with `--stock-replicas` replicas, the hybrid index's are in the bucket. The table header says which.
