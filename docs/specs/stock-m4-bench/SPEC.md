# Stock M4 bench: a Rust data node against a Java data node (M4 S7)

## Serves

Milestone M4 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a Rust node with the `data` role holds shards of ordinary stock indices. M4 is accepted only when, on the same machine with a recorded corpus and query set, a Rust data node's indexing throughput and search p99 are at least a Java data node's (M4 item 6). This slice (S7) is the harness that makes that comparison one command and gives the verdict. The Java half runs now; the Rust half runs once the local shard engine, the replication wire, recovery, node wiring and search on stock shards (S1 to S6) land. Profiling and fixing until the verdict holds is later work of this slice, after S6.

## Change

- `scripts/stock-rig/bench/datanode.py`: against a rig that is up (`scripts/stock-rig/rig.py up --nodes 3`), two sides. The client always talks to the Java node `stock-0`, which holds no copy of the bench index, so only the data node differs: each side's index is an ordinary stock index (no serverless marker) with `--shards` primaries and no replicas, pinned by `index.routing.allocation.require._name` to the Java node `stock-1` or to the Rust member `rust-bench-1`, with `index.translog.durability: request` and `index.refresh_interval: 1s` on both, the node query cache off and `request_cache=false` on every search. Each load and query pass reuses `bench.py`'s phases: the seeded corpus as `_bulk` bodies built before the clock, refresh, the primaries' live documents from index stats equal to the documents sent (both data nodes answer stats; a Rust data node does not serve `_count` until search lands), a warm-up pass of other queries, then the measured queries from `--clients` threads; answers compared on totals, sort values and buckets.
- Rounds: `--warm-rounds` (default 2) uncounted rounds, then `--rounds` (default 4, even so each side runs first equally often) counted ones, of `--docs` (default 200,000) documents; each round loads a fresh index on each side, Java first in even rounds and Rust first in odd ones, so a warming JVM favours neither side. The Java side's first counted answers are the reference of every other round.
- Output: one line per counted round and side (documents per second to searchable, search p50 and p99, queries per second, failed queries, the answers check, the data node process's peak resident memory since it started), the median and spread (min to max) of each side's documents per second over every round that loaded and of its p99 over the rounds whose searches answered, so a side that loads but cannot search yet still shows its throughput, a reason for every side that did not run, and the verdict, which also gives how many rounds the Rust side won on both numbers: **holds** when the Rust median documents per second is at least the Java one, the Rust median p99 at most the Java one, and every Rust round ran with no failed query and answers equal to the reference; **does not hold**, naming each failing part, otherwise; **not decided** when a side has no measured round, the Java side's first counted round gave no reference, or a Java round was skipped, failed a query or disagreed with the reference. `--check` exits 1 unless it holds. The header gives SHA-256 prefixes of the corpus's documents and of the query bodies, so two runs show they used the same set.
- Rust side: the bench starts RustFS and one Rust member as `bench.py` does, which runs the placement installer (`scripts/stock-placement/install.py`). Its awareness attribute `shard_indexing_pressure_enabled` keeps every stock shard off a Rust node until the node opts in with `serverless.node.stock_shards` (decision G, added by S5), which announces that attribute. When the node's `names.tsv` has a row for that setting, the member gets its variable set to `true`, a fresh `serverless.node.local_copy_dir` under the rig home with an 8 GiB `serverless.node.local_copy_bytes`, and no storage mode (local copies run only on a member without one), and the bench sets the transient `cluster.routing.rebalance.enable: none` such a member asks for, reset when the run ends; before, the Rust side is skipped at once with that reason. With the opt-in, a Rust index not started within `--ready-timeout` skips that round and every later Rust round names it, without waiting again. `--rust none` runs the Java side alone. Every started process is stopped when the run ends, even when one stop fails (`bench.py` too).
- `rust_node.py`: `environment` takes extra node-local values (never replacing the bench's own), and `stock_shards_env` reads the opt-in's variable name from the node's `names.tsv`. `bench.py`'s `start_rust` passes such extra values through.
- `datanode_selftest.py`, run by `selftest.py` (already in `scripts/tree-checks.sh`): offline checks of the above against `selftest.py`'s stub cluster.

- Fix found by the bench: the transport server set no `TCP_NODELAY` on the channels it accepts (its client already did), so the last part-filled segment of an answer larger than one segment, or the next answer on the same channel, waited for the Java peer's delayed ACK, about 40 ms on Linux. Every search a Java coordinator sent to a Rust data node had a p99 of 45 to 70 ms whatever the query, and shard bulks queued behind the same waits. `crates/transport/src/server/inbound.rs` `tune` sets it on every accepted channel, with the write and handshake timeouts it already set.

Not changed otherwise: any setting, request or default. Nothing outside `scripts/stock-rig/bench/`, the transport server's accepted-socket setup and this spec.

## Acceptance criteria

- AC-1: with a rig up, `scripts/stock-rig/bench/datanode.py --rust none` measures the Java side in every round and prints the table, the medians and "not decided"; every shard of the Java side's index is on `stock-1`, none on the coordinator (`_cat/shards` with `--keep`).
- AC-2: each side's index is an ordinary stock index pinned to its data node with no replicas and the query cache off; the sides alternate by round; warm-up rounds are not counted; the Java side's first counted answers are the reference (`selftest.py`, each check seen to fail on a planted fault).
- AC-3: the verdict uses medians (not means) of documents per second and p99; it does not hold for fewer documents per second, a higher p99, a differing answer, a failed query or a skipped Rust round; it is undecided without either side, without a Java reference, or with a Java round that failed a query or disagreed; paired wins count only rounds the Rust side won on both numbers; the table prints each side's spread (`selftest.py`, each seen to fail on a planted fault).
- AC-4: the same seed and sizes give the same corpus and query fingerprints, and another size or query count gives others (`selftest.py`).
- AC-5: the Rust member gets the stock-shards opt-in exactly when the node's `names.tsv` names `serverless.node.stock_shards`, and extra values never replace the bench's own (`selftest.py`); without it the Rust side is skipped naming the placement attribute; a Rust side that cannot start or whose index stays unassigned is printed with the reason, later Rust rounds do not wait again, and the Java side still runs (`selftest.py` and the live run); RustFS and the Rust member are stopped when the run ends (live run, checked with pgrep).
- AC-8: an accepted transport channel has Nagle off and the server's write and handshake timeouts (`crates/transport/src/server/inbound_tests.rs`, seen to fail without the line).
- AC-7: both sides pin the same translog durability and refresh interval, and each measured round reports its data node's peak resident memory (`selftest.py`; live run).
- AC-6: once S1 to S6 are merged, the same command measures both sides end to end and `--check` passes; that run goes in VERIFIED.md and is M4 item 6's evidence.

## Test plan

- AC-2 to AC-5: `scripts/stock-rig/bench/selftest.py`, offline, in `scripts/tree-checks.sh`.
- AC-1, AC-5 live: by hand in the sandbox, output in VERIFIED.md.
- AC-6: by hand once S6 merges, output in VERIFIED.md.
- AC-8: `cargo test -p oss-transport --lib server::inbound`.

## S3 request budget

None: no shipping code changes. The Rust member's bucket is the bench's local RustFS; stock shards are on local disk.

## Risks

- Sandbox numbers are provisional: one 4-core machine runs three Java nodes, the Rust member, RustFS and the clients; the medians of alternating rounds damp, but do not remove, a warming JVM and noisy neighbours.
- The Java data node runs with the rig's 512 MiB heap; the Rust member has no such cap. The table gives both processes' peak resident memory, so a verdict that holds is read with them; a larger Java heap is a rig option, not this slice's.
- A strict comparison of medians at parity is a coin flip in the sandbox; the spread and the paired wins are printed so a reader sees how close it is. Python clients time every request, which adds the same overhead to both sides.
- No replicas: the comparison is of one data node holding primaries. Replication cost (Rust primary to Java replica and back) is M4 item 2's, measured once S5 lands, by giving `--shards` copies a replica on a second pinned node.
- The bench's member also has hybrid storage on RustFS (it needs a bucket to start); the bench index is not hybrid, so the bucket sees no load from it.
