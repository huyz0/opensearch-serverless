# Stock M4 bench: a Rust data node against a Java data node (M4 S7)

## Serves

Milestone M4 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a Rust node with the `data` role holds shards of ordinary stock indices. M4 is accepted only when, on the same machine with a recorded corpus and query set, a Rust data node's indexing throughput and search p99 are at least a Java data node's (M4 item 6). This slice (S7) is the harness that makes that comparison one command and gives the verdict. The Java half runs now; the Rust half runs once the local shard engine, the replication wire, recovery, node wiring and search on stock shards (S1 to S6) land. Profiling and fixing until the verdict holds is later work of this slice, after S6.

## Change

- `scripts/stock-rig/bench/datanode.py`: against a rig that is up (`scripts/stock-rig/rig.py up --nodes 3`), two sides. The client always talks to the Java node `stock-0`, which holds no copy of the bench index, so only the data node differs: each side's index is an ordinary stock index (no serverless marker) with `--shards` primaries and no replicas, pinned by `index.routing.allocation.require._name` to the Java node `stock-1` or to the Rust member `rust-bench-1`, with the node query cache off and `request_cache=false` on every search. Each load and query pass reuses `bench.py`'s phases: the seeded corpus as `_bulk` bodies built before the clock, refresh, `_count` equal to the documents sent, a warm-up pass of other queries, then the measured queries from `--clients` threads; answers compared on totals, sort values and buckets.
- Rounds: `--warm-rounds` (default 1) uncounted rounds, then `--rounds` (default 3) counted ones; each round loads a fresh index on each side, Java first in even rounds and Rust first in odd ones, so a warming JVM favours neither side. The Java side's first counted answers are the reference of every other round.
- Output: one line per counted round and side (documents per second to searchable, search p50 and p99, queries per second, failed queries, the answers check), the median documents per second and p99 of each side, a reason for every side that did not run, and the verdict: **holds** when the Rust median documents per second is at least the Java one, the Rust median p99 at most the Java one, and every Rust round ran with no failed query and answers equal to the reference; **does not hold**, naming each failing part, otherwise; **not decided** when a side has no measured round. `--check` exits 1 unless it holds. The header gives SHA-256 prefixes of the corpus's bulk bodies and of the query bodies, so two runs show they used the same set.
- Rust side: the bench starts RustFS and one Rust member as `bench.py` does. When the node's `names.tsv` has a row for the per-node opt-in `serverless.node.stock_shards` (decision G, added by S5), the member gets that variable set to `true`; before, the Rust side's index stays unassigned and the row says it needs S1 to S6. `--rust none` runs the Java side alone.
- `rust_node.py`: `environment` takes extra node-local values (never replacing the bench's own), and `stock_shards_env` reads the opt-in's variable name from the node's `names.tsv`. `bench.py`'s `start_rust` passes such extra values through.
- `datanode_selftest.py`, run by `selftest.py` (already in `scripts/tree-checks.sh`): offline checks of the above against `selftest.py`'s stub cluster.

Not changed: any shipping code, setting, request or default. Nothing outside `scripts/stock-rig/bench/` and this spec.

## Acceptance criteria

- AC-1: with a rig up, `scripts/stock-rig/bench/datanode.py --rust none` measures the Java side in every round and prints the table, the medians and "not decided"; every shard of the Java side's index is on `stock-1`, none on the coordinator (`_cat/shards` with `--keep`).
- AC-2: each side's index is an ordinary stock index pinned to its data node with no replicas and the query cache off; the sides alternate by round; warm-up rounds are not counted; the Java side's first counted answers are the reference (`selftest.py`, each check seen to fail on a planted fault).
- AC-3: the verdict uses medians (not means) of documents per second and p99; it does not hold for fewer documents per second, a higher p99, a differing answer, a failed query or a skipped Rust round, and is undecided without either side (`selftest.py`, each seen to fail on a planted fault).
- AC-4: the same seed and sizes give the same corpus and query fingerprints, and another size or query count gives others (`selftest.py`).
- AC-5: the Rust member gets the stock-shards opt-in exactly when the node's `names.tsv` names `serverless.node.stock_shards`, and extra values never replace the bench's own (`selftest.py`); a Rust side that cannot start or whose index stays unassigned is printed with the reason and the Java side still runs (`selftest.py` and the live run); RustFS and the Rust member are stopped when the run ends.
- AC-6: once S1 to S6 are merged, the same command measures both sides end to end and `--check` passes; that run goes in VERIFIED.md and is M4 item 6's evidence.

## Test plan

- AC-2 to AC-5: `scripts/stock-rig/bench/selftest.py`, offline, in `scripts/tree-checks.sh`.
- AC-1, AC-5 live: by hand in the sandbox, output in VERIFIED.md.
- AC-6: by hand once S6 merges, output in VERIFIED.md.

## S3 request budget

None: no shipping code changes. The Rust member's bucket is the bench's local RustFS; stock shards are on local disk.

## Risks

- Sandbox numbers are provisional: one 4-core machine runs three Java nodes, the Rust member, RustFS and the clients; the medians of alternating rounds damp, but do not remove, a warming JVM and noisy neighbours.
- The Java data node runs with the rig's 512 MiB heap; the Rust member has no such cap. A fair acceptance run states both memory footprints; a larger Java heap is a rig option, not this slice's.
- No replicas: the comparison is of one data node holding primaries. Replication cost (Rust primary to Java replica and back) is M4 item 2's, measured once S5 lands, by giving `--shards` copies a replica on a second pinned node.
- The bench's member also has hybrid storage on RustFS (it needs a bucket to start); the bench index is not hybrid, so the bucket sees no load from it.
