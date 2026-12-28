# Stock M2 bench

A hybrid index on Rust nodes against a stock index on Java nodes, in one rig cluster: indexing throughput and search latency, through a Java node and through the Rust node. Spec: [docs/specs/stock-m2-bench](../../../docs/specs/stock-m2-bench/SPEC.md).

```bash
python3 scripts/stock-rig/rig.py up --nodes 3
cargo build --release -p oss-node --all-features --bin oss-node
python3 scripts/stock-rig/bench/bench.py                 # all four rows; RustFS and a Rust member started and stopped
python3 scripts/stock-rig/bench/bench.py --rust none     # the Java rows only
python3 scripts/stock-rig/bench/bench.py --only stock    # the stock index only
python3 scripts/stock-rig/bench/bench.py --members 2 --templates match_one,terms_agg   # two Rust members, two query kinds
python3 scripts/stock-rig/bench/selftest.py              # offline
python3 scripts/stock-rig/rig.py down
```

Each row gets a fresh index created through a Java node, the same seeded corpus (`--docs`, default 50,000, in bulks of `--batch`) and the same seeded queries (`--queries` after `--warmup`), from `--clients` threads. The table gives documents per second to searchable (bulk and refresh), search p50 and p99, queries per second, failed queries, and whether each query's total, sort values and buckets equal the stock index's through a Java node. The request and query caches are off on both indices. A row the cluster cannot serve yet says why.

The Rust node's bucket is RustFS 1.0.6 on `127.0.0.1:19500`, the vendor zip checked against the SHA-256 in `rustfs.py` (the project's RustFS recipe) before it is extracted, cached under `target/stock-rig/rustfs-dist/`. Rust members listen on transport 19310 and HTTP 19210 (the next member one port up each). Their bucket requests pass through a counting proxy on 19501, and the table is followed by each hybrid row's requests while loading and while searching, by kind.

Numbers from the sandbox are provisional: every node, RustFS and the clients share one machine.

## Data node bench (M4)

`datanode.py` holds the same ordinary stock index on a Java data node (`stock-1`) and on a Rust data node (`rust-bench-1`), always through the Java coordinator `stock-0`, in alternating rounds (same translog durability and refresh interval), with each data node's peak memory, and gives M4's verdict: the Rust medians of documents per second and search p99 at least as good as Java's, with equal answers. Spec: [docs/specs/stock-m4-bench](../../../docs/specs/stock-m4-bench/SPEC.md).

```bash
python3 scripts/stock-rig/bench/datanode.py --rust none        # the Java side alone
python3 scripts/stock-rig/bench/datanode.py --rounds 6 --check  # both sides; exit 1 unless the Rust side holds
```

The placement installer's awareness attribute keeps stock shards off a Rust node until it opts in with `serverless.node.stock_shards`; the member gets that value once the node's `names.tsv` names it, and before that the Rust side is skipped with that reason.

## Files

- `bench.py`: the command line and the rows.
- `corpus.py`: documents, mapping, queries, and what two answers must agree on.
- `report.py`: percentiles and the table.
- `rustfs.py`: the pinned RustFS download, its process, and the SigV4 bucket create.
- `rust_node.py`: the Rust stock members' environment and process.
- `s3count.py`: the proxy that counts the members' bucket requests.
- `datanode.py`: the M4 data node bench, rounds and verdict.
- `selftest.py`: offline checks of the above (`datanode_selftest.py` for `datanode.py`).
