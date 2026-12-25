#!/usr/bin/env python3
"""Hybrid index against stock index in one rig cluster: indexing throughput and
search latency, through a Java node and through the Rust node (docs/specs/stock-m2-bench).

  bench.py [--docs 50000] [--queries 600] [--clients 4] [--only stock]

Needs a rig that is up (`rig.py up --nodes 3`). For the Rust rows it starts a
RustFS process (the pinned vendor build, loopback, throwaway keys) and a Rust
stock member whose bucket is on it, from `--binary` (build it with
`cargo build --release -p oss-node --all-features --bin oss-node`); `--rust
HOST:PORT` uses a Rust node that already runs instead, `--rust none` skips it.

For each row (stock or hybrid index, Java or Rust node) the bench creates the
index fresh through a Java node, sends the same seeded corpus as `_bulk`
bodies from `--clients` threads, refreshes, checks the count, then runs the
same seeded queries (after a warm-up pass) from `--clients` threads. It prints
one table: documents per second to searchable, search p50 and p99, queries per
second, and whether every query's total and buckets equal the stock index's
through a Java node. A row the cluster cannot serve yet (no Rust REST, hybrid
shards not started) is printed with the reason and the rest still run. Numbers
from the sandbox are provisional: one machine runs every node, RustFS and the
clients.
"""
import argparse
import datetime
import http.client
import json
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import cluster  # noqa: E402
import corpus  # noqa: E402
import report  # noqa: E402
import rig  # noqa: E402
import rust_node  # noqa: E402
import rustfs  # noqa: E402

BUCKET = "oss-stock-bench"
HYBRID_MARKER = "index.routing.allocation.require.oss_storage_hybrid"


class Client:
    """One keep-alive HTTP connection; not shared between threads."""

    def __init__(self, addr, timeout=120):
        host, port = addr.rsplit(":", 1)
        self.conn = http.client.HTTPConnection(host, int(port), timeout=timeout)

    def call(self, method, path, body=None):
        headers = {}
        data = None
        if body is not None:
            if isinstance(body, str):
                data, headers["Content-Type"] = body.encode(), "application/x-ndjson"
            else:
                data, headers["Content-Type"] = json.dumps(body).encode(), "application/json"
        try:
            self.conn.request(method, path, body=data, headers=headers)
            resp = self.conn.getresponse()
            raw = resp.read()
        except (OSError, http.client.HTTPException):
            self.conn.close()
            raise
        try:
            return resp.status, json.loads(raw)
        except ValueError:
            return resp.status, raw.decode(errors="replace")

    def close(self):
        self.conn.close()


def answers_http(addr):
    try:
        c = Client(addr, timeout=5)
        status, _ = c.call("GET", "/")
        c.close()
        return status == 200
    except OSError:
        return False


def run_threads(count, work):
    """Runs `work(i)` on `count` threads; re-raises the first failure."""
    errors = []

    def wrap(i):
        try:
            work(i)
        except BaseException as e:  # noqa: BLE001 - reported below
            errors.append(e)

    threads = [threading.Thread(target=wrap, args=(i,), daemon=True) for i in range(count)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    if errors:
        raise errors[0]


def create_index(java, name, shards, hybrid, stock_replicas):
    c = Client(java)
    c.call("DELETE", f"/{name}")
    settings = {"number_of_shards": shards}
    if hybrid:
        settings.update(
            {
                HYBRID_MARKER: "true",
                "auto_expand_replicas": "0-all",
                "index.unassigned.node_left.delayed_timeout": "0",
            }
        )
    else:
        settings["number_of_replicas"] = stock_replicas
    status, body = c.call("PUT", f"/{name}", {"settings": settings, "mappings": corpus.MAPPING})
    c.close()
    if status != 200:
        raise RuntimeError(f"create {name}: {status} {body}")


def wait_ready(java, name, timeout_s):
    """None once the index is at least yellow, else why it is not."""
    c = Client(java, timeout=timeout_s + 10)
    status, body = c.call("GET", f"/_cluster/health/{name}?wait_for_status=yellow&timeout={timeout_s}s")
    c.close()
    if status == 200 and not body.get("timed_out"):
        return None
    health = body.get("status") if isinstance(body, dict) else body
    unassigned = body.get("unassigned_shards") if isinstance(body, dict) else "?"
    return f"health {health} after {timeout_s} s, {unassigned} shards unassigned"


def index_phase(addr, name, docs, batch, clients):
    """(docs per second to searchable, documents counted) for one load."""
    bodies = corpus.Corpus(docs).bulk_bodies(name, batch)
    lock = threading.Lock()
    failures = []

    def work(_):
        c = Client(addr)
        try:
            while True:
                with lock:
                    item = next(bodies, None)
                if item is None:
                    return
                n, body = item
                status, resp = c.call("POST", "/_bulk", body)
                if status != 200 or not isinstance(resp, dict) or resp.get("errors"):
                    failures.append((status, str(resp)[:300]))
                    return
        finally:
            c.close()

    began = time.monotonic()
    run_threads(clients, work)
    if failures:
        raise RuntimeError(f"bulk into {name} via {addr} failed: {failures[0]}")
    c = Client(addr)
    status, body = c.call("POST", f"/{name}/_refresh")
    elapsed = time.monotonic() - began
    if status != 200:
        raise RuntimeError(f"refresh {name}: {status} {body}")
    status, body = c.call("GET", f"/{name}/_count")
    c.close()
    counted = body.get("count") if isinstance(body, dict) else None
    if counted != docs:
        raise RuntimeError(f"{name} via {addr} counts {counted} documents, sent {docs}")
    return docs / elapsed, counted


def search_phase(addr, name, bodies, clients, warmup):
    """(latencies in ms, answer keys by query position, seconds) of one pass of
    `bodies` from `clients` threads, after a warm-up pass of `warmup` queries."""
    c = Client(addr)
    for _, body in bodies[:warmup]:
        c.call("POST", f"/{name}/_search", body)
    c.close()
    latencies = [None] * len(bodies)
    keys = [None] * len(bodies)
    cursor = iter(range(len(bodies)))
    lock = threading.Lock()

    def work(_):
        c = Client(addr)
        try:
            while True:
                with lock:
                    i = next(cursor, None)
                if i is None:
                    return
                start = time.perf_counter()
                status, resp = c.call("POST", f"/{name}/_search", bodies[i][1])
                latencies[i] = (time.perf_counter() - start) * 1000
                keys[i] = corpus.answer_key(resp) if status == 200 else ("status", status, str(resp)[:200])
        finally:
            c.close()

    began = time.monotonic()
    run_threads(clients, work)
    return latencies, keys, time.monotonic() - began


def compare(keys, reference):
    if reference is None:
        return "reference"
    differ = [i for i, (a, b) in enumerate(zip(keys, reference)) if a != b]
    return "equal" if not differ else f"{len(differ)} differ"


def measure(row, addr, java, args, bodies, reference):
    """Fills `row` from one fresh index; (row, answer keys or None)."""
    name = f"bench-{row.index}"
    create_index(java, name, args.shards, row.index == "hybrid", args.stock_replicas)
    try:
        why = wait_ready(java, name, args.ready_timeout)
        if why:
            if row.index == "hybrid":
                why += "; needs a Rust node that holds hybrid shards (M2-A data role, M2-C shard lifecycle)"
            return row.skip(why), None
        try:
            row.docs_per_s, row.docs = index_phase(addr, name, args.docs, args.batch, args.clients)
        except (RuntimeError, OSError) as e:
            return row.skip(f"indexing failed: {e}"), None
        latencies, keys, seconds = search_phase(addr, name, bodies, args.clients, args.warmup)
        row.p50_ms = report.percentile(latencies, 50)
        row.p99_ms = report.percentile(latencies, 99)
        row.qps = len(bodies) / seconds
        row.answers = compare(keys, reference)
        return row, keys
    finally:
        if not args.keep:
            c = Client(java)
            c.call("DELETE", f"/{name}")
            c.close()


def java_node(state):
    for i, pid in enumerate(state["pids"]):
        if cluster.alive(pid):
            return f"127.0.0.1:{cluster.HTTP_BASE + i}"
    sys.exit("bench: no Java node of the rig runs; rig.py up --nodes 3")


def joined(java, node_id, deadline_s):
    end = time.monotonic() + deadline_s
    while time.monotonic() < end:
        c = Client(java)
        status, rows = c.call("GET", "/_cat/nodes?h=name&format=json")
        c.close()
        if status == 200 and any(r.get("name") == node_id for r in rows):
            return True
        time.sleep(0.5)
    return False


def start_rust(args, java, nodes, home):
    """(Rust HTTP address or None, why not, things to stop)."""
    binary = Path(args.binary)
    if not binary.is_file():
        return None, (
            f"no node binary at {binary}; cargo build --release -p oss-node --all-features --bin oss-node"
        ), []
    store = rustfs.RustFs(rustfs.install(home / "rustfs-dist"), home / "bench" / "rustfs-data")
    stops = [store.stop]
    store.create_bucket(BUCKET)
    env = rust_node.environment(store.endpoint, BUCKET, rustfs.ACCESS, rustfs.SECRET, rustfs.REGION, nodes)
    node = rust_node.RustNode(binary, env)
    stops.insert(0, node.stop)
    if not joined(java, rust_node.NODE_ID, 60):
        state = "exited" if not node.running() else "runs"
        tail = node.problems()[-3:] or node.lines[-3:]
        return None, f"the Rust node did not join in 60 s ({state}): {tail}", stops
    addr = f"127.0.0.1:{rust_node.HTTP_PORT}"
    if not answers_http(addr):
        return None, f"the Rust node joined but {addr} does not answer HTTP (REST coordinator, M2-E)", stops
    return addr, None, stops


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--docs", type=int, default=50_000)
    parser.add_argument("--batch", type=int, default=1_000)
    parser.add_argument("--queries", type=int, default=600)
    parser.add_argument("--warmup", type=int, default=60)
    parser.add_argument("--clients", type=int, default=4)
    parser.add_argument("--shards", type=int, default=3)
    parser.add_argument("--stock-replicas", type=int, default=1)
    parser.add_argument("--ready-timeout", type=int, default=60)
    parser.add_argument("--rust", default="start", help="start | none | HOST:PORT of a running Rust node")
    parser.add_argument("--binary", default=str(rig.REPO / "target" / "release" / "oss-node"))
    parser.add_argument("--only", choices=["stock", "hybrid"], help="run the rows of one index only")
    parser.add_argument("--keep", action="store_true", help="keep the bench indices")
    args = parser.parse_args()

    state = rig.load_state()
    if not state:
        sys.exit("bench: no rig is up; rig.py up --nodes 3")
    java = java_node(state)
    nodes = len(state["pids"])
    stops = []
    rust_addr, rust_why = None, "--rust none"
    rust_desc = "none (--rust none)"
    try:
        if args.rust == "start":
            rust_addr, rust_why, stops = start_rust(args, java, nodes, rig.rig_home())
            rust_desc = f"{rust_node.NODE_ID} at {rust_addr}" if rust_addr else f"{rust_node.NODE_ID}: {rust_why}"
        elif args.rust != "none":
            rust_addr = args.rust if answers_http(args.rust) else None
            rust_why = None if rust_addr else f"{args.rust} does not answer HTTP"
            rust_desc = args.rust
        bodies = corpus.queries(args.queries)
        rows = []
        reference = None
        for index in ("stock", "hybrid"):
            for via in ("java", "rust"):
                row = report.Row(index, via)
                rows.append(row)
                if args.only and index != args.only:
                    row.skip(f"--only {args.only}")
                    continue
                if via == "rust" and rust_addr is None:
                    row.skip(rust_why)
                    continue
                print(f"bench: {index} via {via}", flush=True)
                _, keys = measure(row, java if via == "java" else rust_addr, java, args, bodies, reference)
                if index == "stock" and via == "java" and keys is not None:
                    reference = keys
        header = [
            f"stock M2 bench, {datetime.datetime.now(datetime.timezone.utc):%Y-%m-%d %H:%M}Z, provisional (one sandbox machine)",
            f"corpus {args.docs:,} docs in bulks of {args.batch:,}, {args.queries} queries after {args.warmup} warm-up, "
            f"{args.clients} clients; {args.shards} shards; stock {args.stock_replicas} replica(s), "
            f"hybrid auto_expand_replicas 0-all on RustFS 1.0.6 (loopback)",
            f"rig: {nodes} Java 3.10.0 nodes; Rust node: {rust_desc}",
            "",
        ]
        print(report.table(rows, header))
    finally:
        for stop in stops:
            stop()


if __name__ == "__main__":
    main()
