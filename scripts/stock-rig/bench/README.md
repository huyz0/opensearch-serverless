# Stock M2 bench

A hybrid index on Rust nodes against a stock index on Java nodes, in one rig cluster: indexing throughput and search latency, through a Java node and through the Rust node. Spec: [docs/specs/stock-m2-bench](../../../docs/specs/stock-m2-bench/SPEC.md).

```bash
python3 scripts/stock-rig/rig.py up --nodes 3
cargo build --release -p oss-node --all-features --bin oss-node
python3 scripts/stock-rig/bench/bench.py                 # all four rows; RustFS and a Rust member started and stopped
python3 scripts/stock-rig/bench/bench.py --rust none     # the Java rows only
python3 scripts/stock-rig/bench/bench.py --only stock    # the stock index only
python3 scripts/stock-rig/bench/selftest.py              # offline
python3 scripts/stock-rig/rig.py down
```

Each row gets a fresh index created through a Java node, the same seeded corpus (`--docs`, default 50,000, in bulks of `--batch`) and the same seeded queries (`--queries` after `--warmup`), from `--clients` threads. The table gives documents per second to searchable (bulk and refresh), search p50 and p99, queries per second, failed queries, and whether each query's total, sort values and buckets equal the stock index's through a Java node. The request and query caches are off on both indices. A row the cluster cannot serve yet says why.

The Rust node's bucket is RustFS 1.0.6 on `127.0.0.1:19500`, the vendor zip checked against the SHA-256 in `rustfs.py` (the project's RustFS recipe) before it is extracted, cached under `target/stock-rig/rustfs-dist/`. The Rust member listens on transport 19310 and HTTP 19210.

Numbers from the sandbox are provisional: every node, RustFS and the clients share one machine.

## Files

- `bench.py`: the command line and the rows.
- `corpus.py`: documents, mapping, queries, and what two answers must agree on.
- `report.py`: percentiles and the table.
- `rustfs.py`: the pinned RustFS download, its process, and the SigV4 bucket create.
- `rust_node.py`: the Rust stock member's environment and process.
- `selftest.py`: offline checks of the above.
