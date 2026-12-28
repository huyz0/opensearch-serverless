#!/usr/bin/env python3
"""A stock index held by a Rust data node against the same index held by a
Java data node: indexing throughput and search p99 (docs/specs/stock-m4-bench).

  datanode.py [--docs 200000] [--queries 600] [--clients 4] [--rounds 4] [--rust none] [--check]

Needs a rig that is up (`rig.py up --nodes 3`). The client always talks to the
Java node `stock-0`, which holds no copy of the bench index, so the
coordinator, the corpus and the queries are the same on both sides and only
the data node differs: the index's shards (no replicas) are pinned by
`index.routing.allocation.require._name` to the Java node `stock-1` on the
Java side and to the Rust member `rust-bench-1` on the Rust side. For the Rust
side the bench starts RustFS and a Rust member as `bench.py` does, which runs
the placement installer: its awareness attribute keeps stock shards off a
Rust node until the node opts in with `serverless.node.stock_shards`, which
announces that attribute. The member gets the opt-in once the node has that
setting; before, the Rust side is skipped and says so. `--rust none` runs the
Java side alone.

A round loads a fresh index on each side and runs the queries, the sides in
turn (Java first in even rounds, Rust first in odd ones, so a JVM still
warming up favours neither side); `--warm-rounds` rounds run first and are not
counted. Both sides' indices pin the same translog durability (`request`) and
refresh interval. The table gives every counted round with each data node's
peak resident memory, the medians and spread of each side, how many rounds
each side won, and the verdict: it holds when the Rust side's median
documents per second to searchable is at least the Java side's, its median
search p99 at most the Java side's, and every Rust answer equals the Java
side's first counted round. It is undecided when a side has no measured
round, when the Java side has no reference, or when a Java round failed a
query or disagreed with its own reference. `--check` exits 1 unless it
holds. Numbers from the sandbox are provisional: one machine runs every node
and the clients.
"""
import argparse
import datetime
import hashlib
import json
import shutil
import signal
import statistics
import sys
import types
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import bench  # noqa: E402
import cluster  # noqa: E402
import corpus  # noqa: E402
import dist  # noqa: E402
import report  # noqa: E402
import rig  # noqa: E402
import rust_node  # noqa: E402

COORDINATOR = 0
JAVA_DATA = 1
SIDES = ("java", "rust")


def holder(side):
    """The node name the bench index of `side` is pinned to."""
    return cluster.node_name(JAVA_DATA) if side == "java" else rust_node.NODE_ID


LOCAL_COPY_BYTES = 8 << 30
DURABILITY = "request"
REFRESH = "1s"


def index_settings(side, shards):
    """The bench index of `side`: an ordinary stock index (no serverless
    marker), its primaries pinned to one data node, no replicas, caches off,
    the same translog durability and refresh interval on both sides."""
    return {
        "number_of_shards": shards,
        "number_of_replicas": 0,
        "index.routing.allocation.require._name": holder(side),
        "index.translog.durability": DURABILITY,
        "index.refresh_interval": REFRESH,
        # Java's node query cache would answer repeated filters from memory;
        # the request cache is off per search.
        "index.queries.cache.enabled": False,
    }


def order(round_no):
    """The sides of round `round_no` in the order they run."""
    return SIDES if round_no % 2 == 0 else SIDES[::-1]


def fingerprint(docs, bodies):
    """SHA-256 of the corpus's documents (ids and sources, in order) and of
    the query bodies, so two runs can show they sent the same set; the bulk
    bodies differ by side only in the index name."""
    corpus_hash = hashlib.sha256()
    for doc_id, source in corpus.Corpus(docs).documents():
        corpus_hash.update(json.dumps([doc_id, source], separators=(",", ":")).encode())
    query_hash = hashlib.sha256()
    for _, body in bodies:
        query_hash.update(json.dumps(body, sort_keys=True).encode())
    return corpus_hash.hexdigest()[:16], query_hash.hexdigest()[:16]


class Result:
    """One side's measurement in one round, or why it did not run."""

    def __init__(self, side, round_no):
        self.side = side
        self.round_no = round_no
        self.skipped = None
        self.docs_per_s = None
        self.p50_ms = None
        self.p99_ms = None
        self.qps = None
        self.errors = None
        self.answers = None
        self.rss_mib = None

    def skip(self, why):
        self.skipped = why
        return self


def count_by_stats(client, name):
    """The live documents of `name`'s primaries from index stats, which both
    data nodes answer (a Rust data node does not serve `_count` yet)."""
    status, body = client.call("GET", f"/{name}/_stats/docs")
    try:
        return body["indices"][name]["primaries"]["docs"]["count"] if status == 200 else None
    except (KeyError, TypeError):
        return None


def peak_rss_mib(pid):
    """The peak resident memory (VmHWM) of process `pid` in MiB since it started, or None."""
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmHWM:"):
                return int(line.split()[1]) / 1024
    except (OSError, ValueError, IndexError):
        pass
    return None


def measure(side, round_no, coordinator, args, bodies, warmup, reference, pid=None):
    """(Result, answer keys or None) of one fresh index on `side`. A failure
    is the result's reason; the other side still runs."""
    out = Result(side, round_no)
    name = f"datanode-bench-{side}"
    c = bench.Client(coordinator)
    try:
        c.call("DELETE", f"/{name}")
        status, body = c.call(
            "PUT", f"/{name}", {"settings": index_settings(side, args.shards), "mappings": corpus.MAPPING}
        )
        if status != 200:
            return out.skip(f"create {name}: {status} {str(body)[:300]}"), None
        why = bench.wait_ready(coordinator, name, args.ready_timeout)
        if why:
            if side == "rust":
                why += "; the Rust member opted in, so its engine did not start the shards"
            return out.skip(why), None
        out.docs_per_s, _ = bench.index_phase(
            coordinator, name, args.docs, args.batch, args.clients, count_by_stats
        )
        latencies, keys, seconds = bench.search_phase(coordinator, name, bodies, warmup, args.clients)
        out.errors = sum(1 for k in keys if corpus.is_error(k))
        if reference is None and side == "java":
            refused = bench.refuse_reference(keys)
            if refused:
                return out.skip(refused), None
        if latencies:
            out.p50_ms = report.percentile(latencies, 50)
            out.p99_ms = report.percentile(latencies, 99)
        out.qps = len(latencies) / seconds
        out.answers = bench.compare(keys, reference, reference is None and side == "java")
        out.rss_mib = peak_rss_mib(pid) if pid else None
        return out, keys
    except Exception as e:  # noqa: BLE001 - a side's failure is its reason
        return out.skip(f"{type(e).__name__}: {e}"), None
    finally:
        if not args.keep:
            try:
                c.call("DELETE", f"/{name}")
            except Exception as e:  # noqa: BLE001 - reported, the run goes on
                print(f"datanode: could not delete {name}: {e}", flush=True)
        c.close()


def measured(results, side):
    return [r for r in results if r.side == side and not r.skipped and r.p99_ms is not None]


def medians(results, side):
    """(docs/s, p99 ms) medians of the measured results of `side`, or None."""
    done = measured(results, side)
    if not done:
        return None
    return statistics.median(r.docs_per_s for r in done), statistics.median(r.p99_ms for r in done)


def wins(results):
    """Rounds in which the Rust side had at least the Java side's docs/s and
    at most its p99, of the rounds both sides measured."""
    java = {r.round_no: r for r in measured(results, "java")}
    pairs = [(java[r.round_no], r) for r in measured(results, "rust") if r.round_no in java]
    return sum(1 for j, r in pairs if r.docs_per_s >= j.docs_per_s and r.p99_ms <= j.p99_ms), len(pairs)


def verdict(results):
    """(holds: True, False or None when undecided, why): the Rust data node
    has at least the Java data node's indexing throughput and search p99."""
    java, rust = medians(results, "java"), medians(results, "rust")
    if java is None or rust is None:
        missing = [s for s, m in (("java", java), ("rust", rust)) if m is None]
        return None, f"not decided: no measured {' or '.join(missing)} round"
    java_results = [r for r in results if r.side == "java"]
    if not any(r.answers == "reference" for r in java_results):
        return None, "not decided: the Java side's first counted round gave no reference"
    shaky = [r for r in java_results if r.skipped or r.errors or r.answers not in ("reference", "equal")]
    if shaky:
        return None, f"not decided: {len(shaky)} Java round(s) skipped, failed queries or disagreed with the reference"
    rust_results = [r for r in results if r.side == "rust"]
    unequal = [r for r in rust_results if r.skipped or r.errors or r.answers != "equal"]
    fails = []
    if rust[0] < java[0]:
        fails.append(f"indexing {rust[0]:,.0f} docs/s < Java {java[0]:,.0f}")
    if rust[1] > java[1]:
        fails.append(f"search p99 {rust[1]:.1f} ms > Java {java[1]:.1f}")
    if unequal:
        fails.append(f"{len(unequal)} Rust round(s) skipped, failed queries or answered differently")
    won, paired = wins(results)
    shape = (
        f"medians Rust {rust[0]:,.0f} docs/s, p99 {rust[1]:.1f} ms; Java {java[0]:,.0f} docs/s,"
        f" p99 {java[1]:.1f} ms; Rust won {won} of {paired} rounds"
    )
    if fails:
        return False, f"does not hold: {'; '.join(fails)} ({shape})"
    return True, f"holds ({shape})"


def table(results, header_lines):
    """The printed rounds, medians and skip reasons."""
    columns = (
        "round", "data node", "index docs/s", "search p50 ms", "search p99 ms", "qps", "errors", "answers", "peak MiB so far"
    )

    def num(v, fmt):
        return "-" if v is None else format(v, fmt)

    lines = [
        [
            str(r.round_no),
            f"{r.side} ({holder(r.side)})",
            num(r.docs_per_s, ",.0f"),
            num(r.p50_ms, ".1f"),
            num(r.p99_ms, ".1f"),
            num(r.qps, ",.0f"),
            num(r.errors, ","),
            r.answers or ("not run" if r.skipped else "-"),
            num(r.rss_mib, ",.0f"),
        ]
        for r in results
    ]
    for side in SIDES:
        # Throughput over every round that loaded, p99 over those whose
        # searches answered: a side that loads but cannot search yet still
        # shows its indexing numbers.
        docs = [r.docs_per_s for r in results if r.side == side and not r.skipped and r.docs_per_s is not None]
        p99 = [r.p99_ms for r in measured(results, side)]
        med_docs = num(statistics.median(docs), ",.0f") if docs else "-"
        med_p99 = num(statistics.median(p99), ".1f") if p99 else "-"
        lines.append(["median", side, med_docs, "", med_p99, "", "", "", ""])
        if docs:
            p99_spread = f"{min(p99):.1f}-{max(p99):.1f}" if p99 else "-"
            lines.append(["spread", side, f"{min(docs):,.0f}-{max(docs):,.0f}", "", p99_spread, "", "", "", ""])
    widths = [max(len(c), *(len(line[i]) for line in lines)) for i, c in enumerate(columns)]
    out = list(header_lines)
    out.append("  ".join(c.ljust(w) for c, w in zip(columns, widths)).rstrip())
    out.append("  ".join("-" * w for w in widths))
    out += ["  ".join(c.ljust(w) for c, w in zip(line, widths)).rstrip() for line in lines]
    for r in results:
        if r.skipped:
            out.append(f"round {r.round_no} {r.side}: not run: {r.skipped}")
    return "\n".join(out)


def run_rounds(coordinator, rust_why, args, bodies, warmup, log=print, pids=None):
    """Every counted Result, in run order. The Java side's first measured
    answers are the reference of every later one. Once the Rust side's index
    is not started in time, its later rounds are skipped with that reason
    rather than waiting again."""
    results, reference = [], None
    pids = pids or {}
    for round_no in range(-args.warm_rounds, args.rounds):
        for side in order(round_no):
            if side == "rust" and rust_why:
                result, keys = Result(side, round_no).skip(rust_why), None
            else:
                log(f"datanode: round {round_no} {side}", flush=True)
                result, keys = measure(side, round_no, coordinator, args, bodies, warmup, reference, pids.get(side))
                if side == "rust" and result.skipped and "health" in result.skipped:
                    rust_why = f"skipped after round {round_no}: {result.skipped}"
            if side == "java" and reference is None and keys is not None and round_no >= 0:
                reference = keys
            if round_no >= 0:
                results.append(result)
    return results


def set_rebalance(coordinator, value):
    """Sets (or with None resets) the transient cluster.routing.rebalance.enable."""
    c = bench.Client(coordinator)
    try:
        status, body = c.call("PUT", "/_cluster/settings", {"transient": {"cluster.routing.rebalance.enable": value}})
    finally:
        c.close()
    if status != 200:
        raise RuntimeError(f"cluster.routing.rebalance.enable {value}: {status} {str(body)[:200]}")


def start_rust_side(args, coordinator, nodes, stops, pids):
    """(why the Rust side cannot run or None, its description). Starts RustFS
    and the member; without the opt-in the member joins but the placement
    installer's awareness attribute keeps every stock shard off it, so the
    side is skipped without waiting for shards."""
    extra = rust_node.stock_shards_env()
    if extra:
        copies = rig.rig_home() / "bench" / "rust-copies"
        shutil.rmtree(copies, ignore_errors=True)
        copies.mkdir(parents=True)
        dir_name = rust_node.env_name(rust_node.LOCAL_COPY_DIR_KEY)
        bytes_name = rust_node.env_name(rust_node.LOCAL_COPY_BYTES_KEY)
        if dir_name:
            extra[dir_name] = str(copies)
        if bytes_name:
            # The member's local copy budget, which a member with a storage
            # mode needs once it has a local copy directory.
            extra[bytes_name] = str(LOCAL_COPY_BYTES)
        # Local copies run only on a member with no storage mode (or ebs,
        # which stock shards refuse), so this member serves none.
        extra["OSS_NODE_STOCK_STORAGE"] = None
        # A member holding stock shards joins only a cluster that does not
        # rebalance (it cannot move copies by peer recovery yet).
        set_rebalance(coordinator, "none")
        stops.append(lambda: set_rebalance(coordinator, None))
    start_args = types.SimpleNamespace(binary=args.binary, members=1)
    try:
        addr, why, _ = bench.start_rust(start_args, coordinator, nodes, rig.rig_home(), stops, extra)
        # The bench talks to the Java coordinator: a member that joined is
        # enough, its own HTTP is not used.
        rust_why = None if addr or bench.joined(coordinator, rust_node.NODE_ID, 1) else why
    except Exception as e:  # noqa: BLE001 - the Rust side says why
        rust_why = f"starting RustFS or the Rust node failed: {type(e).__name__}: {e}"
    for stop in stops:
        node = getattr(stop, "__self__", None)
        if isinstance(node, rust_node.RustNode):
            pids["rust"] = node.proc.pid
    if not extra:
        opt_in = f"no {rust_node.STOCK_SHARDS_KEY} in the node yet"
        rust_why = rust_why or (
            f"the node has no {rust_node.STOCK_SHARDS_KEY} setting yet, so it does not announce the"
            " placement awareness attribute and no stock shard can be placed on it"
        )
    else:
        opt_in = ", ".join(f"{k}={v}" for k, v in extra.items() if v is not None)
    return rust_why, f"{rust_node.NODE_ID} ({opt_in})" + (f": {rust_why}" if rust_why else "")


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--docs", type=int, default=200_000)
    parser.add_argument("--batch", type=int, default=1_000)
    parser.add_argument("--queries", type=int, default=600)
    parser.add_argument("--warmup", type=int, default=60)
    parser.add_argument("--clients", type=int, default=4)
    parser.add_argument("--shards", type=int, default=3)
    parser.add_argument("--rounds", type=int, default=4, help="counted rounds per side (even: each side first equally)")
    parser.add_argument("--warm-rounds", type=int, default=2, help="rounds run first and not counted")
    parser.add_argument("--ready-timeout", type=int, default=60)
    parser.add_argument("--rust", default="start", choices=["start", "none"])
    parser.add_argument("--binary", default=str(rig.REPO / "target" / "release" / "oss-node"))
    parser.add_argument("--templates", help=f"comma-separated query templates, of {','.join(corpus.TEMPLATES)}")
    parser.add_argument("--check", action="store_true", help="exit 1 unless the verdict is that the Rust side holds")
    parser.add_argument("--keep", action="store_true", help="keep the bench indices")
    args = parser.parse_args(argv)
    if args.rounds < 1 or args.warm_rounds < 0:
        parser.error("--rounds must be at least 1 and --warm-rounds at least 0")
    return args


def main():
    args = parse()
    # A SIGTERM ends the run through `finally`, so RustFS and the Rust node stop.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    state = rig.load_state()
    if not state or len(state["pids"]) < 2:
        sys.exit("datanode: needs a rig of at least 2 Java nodes; rig.py up --nodes 3")
    if not all(cluster.alive(state["pids"][i]) for i in (COORDINATOR, JAVA_DATA)):
        sys.exit(f"datanode: {cluster.node_name(COORDINATOR)} and {cluster.node_name(JAVA_DATA)} must run")
    coordinator = f"127.0.0.1:{cluster.HTTP_BASE + COORDINATOR}"
    nodes = len(state["pids"])
    stops = []
    pids = {"java": state["pids"][JAVA_DATA]}
    rust_why, rust_desc = "--rust none", "none (--rust none)"
    try:
        if args.rust == "start":
            rust_why, rust_desc = start_rust_side(args, coordinator, nodes, stops, pids)
        bodies = bench.only_templates(corpus.queries(args.queries), args.templates)
        warmup = bench.only_templates(corpus.queries(args.warmup, seed=corpus.WARMUP_SEED), args.templates)
        corpus_sha, query_sha = fingerprint(args.docs, bodies)
        results = run_rounds(coordinator, rust_why, args, bodies, warmup, pids=pids)
        holds, why = verdict(results)
        header = [
            f"stock data node bench, {datetime.datetime.now(datetime.timezone.utc):%Y-%m-%d %H:%M}Z,"
            " provisional (one sandbox machine)",
            f"corpus {args.docs:,} docs in bulks of {args.batch:,} (sha256 {corpus_sha}), {len(bodies)} queries"
            f" ({args.templates or 'all templates'}, sha256 {query_sha}) after {len(warmup)} warm-up;"
            f" {args.clients} clients; {args.shards} shards, 0 replicas, on one data node;"
            f" translog durability {DURABILITY}, refresh_interval {REFRESH};"
            f" {args.rounds} counted rounds after {args.warm_rounds} warm-up round(s); request and query caches off",
            f"rig: {nodes} Java {dist.VERSION} nodes (heap {cluster.HEAP}), coordinator {cluster.node_name(COORDINATOR)}"
            f" at {coordinator}; Rust node: {rust_desc}",
            "",
        ]
        print(table(results, header))
        print(f"Rust data node at least Java's indexing throughput and search p99, provisional: {why}")
        if args.check and holds is not True:
            sys.exit(1)
    finally:
        for stop in stops:
            try:
                stop()
            except Exception as e:  # noqa: BLE001 - stop every other process anyway
                print(f"datanode: a stop failed: {type(e).__name__}: {e}", flush=True)


if __name__ == "__main__":
    main()
