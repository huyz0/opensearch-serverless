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
same seeded queries (after a warm-up pass of other queries, with the request
and query caches off) from `--clients` threads. It prints one table: documents
per second to searchable, search p50 and p99 and queries per second over the
answered queries, failed queries, and whether every query's total, sort values
and buckets equal the stock index's through a Java node. A row the cluster cannot serve yet (no Rust REST, hybrid
shards not started) is printed with the reason and the rest still run. Numbers
from the sandbox are provisional: one machine runs every node, RustFS and the
clients.
"""
import argparse
import datetime
import http.client
import json
import signal
import subprocess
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
import s3count  # noqa: E402

BUCKET = "oss-stock-bench"
HYBRID_MARKER = "index.routing.allocation.require.oss_storage_hybrid"


def decode(raw):
    try:
        return json.loads(raw)
    except ValueError:
        return raw.decode(errors="replace")


class Client:
    """One keep-alive HTTP connection; not shared between threads."""

    def __init__(self, addr, timeout=120):
        host, port = addr.rsplit(":", 1)
        self.conn = http.client.HTTPConnection(host, int(port), timeout=timeout)

    def send(self, method, path, data=None, content_type="application/json"):
        """(status, raw body) of one request whose body is already bytes."""
        headers = {"Content-Type": content_type} if data is not None else {}
        try:
            self.conn.request(method, path, body=data, headers=headers)
            resp = self.conn.getresponse()
            return resp.status, resp.read()
        except (OSError, http.client.HTTPException):
            self.conn.close()
            raise

    def call(self, method, path, body=None):
        data, content_type = None, "application/json"
        if isinstance(body, str):
            data, content_type = body.encode(), "application/x-ndjson"
        elif body is not None:
            data = json.dumps(body).encode()
        status, raw = self.send(method, path, data, content_type)
        return status, decode(raw)

    def close(self):
        self.conn.close()


def answers_http(addr):
    try:
        c = Client(addr, timeout=5)
        status, _ = c.call("GET", "/")
        c.close()
        return status == 200
    except (OSError, http.client.HTTPException):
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
    # The node query cache would answer repeated filters from memory on
    # Java nodes; the request cache is off per search.
    settings = {"number_of_shards": shards, "index.queries.cache.enabled": False}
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
        # Keeps the stock index off Rust nodes once they carry the data role.
        settings["index.routing.allocation.exclude.oss_storage_hybrid"] = "true"
    status, body = c.call("PUT", f"/{name}", {"settings": settings, "mappings": corpus.MAPPING})
    c.close()
    if status != 200:
        raise RuntimeError(f"create {name}: {status} {body}")


def wait_ready(java, name, timeout_s):
    """None once every copy of the index is started (green), so no recovery
    runs during the load, else why it is not."""
    c = Client(java, timeout=timeout_s + 10)
    status, body = c.call("GET", f"/_cluster/health/{name}?wait_for_status=green&timeout={timeout_s}s")
    c.close()
    if status == 200 and not body.get("timed_out"):
        return None
    health = body.get("status") if isinstance(body, dict) else body
    unassigned = body.get("unassigned_shards") if isinstance(body, dict) else "?"
    return f"health {health} after {timeout_s} s, {unassigned} shards unassigned"


def count_by_search(client, name):
    """The documents `_count` finds in `name`, or None."""
    status, body = client.call("GET", f"/{name}/_count")
    return body.get("count") if status == 200 and isinstance(body, dict) else None


def index_phase(addr, name, docs, batch, clients, count=count_by_search):
    """(docs per second to searchable, documents counted) for one load;
    `count(client, name)` checks the load after the clock stops."""
    # ALLOC: the whole corpus as encoded bulk bodies (about 200 bytes a document, 10 MB at 50,000
    # documents), built before the clock starts so it times the cluster.
    bodies = iter([body.encode() for _, body in corpus.Corpus(docs).bulk_bodies(name, batch)])
    lock = threading.Lock()
    failures = []

    def work(_):
        c = Client(addr)
        try:
            while not failures:
                with lock:
                    body = next(bodies, None)
                if body is None:
                    return
                status, raw = c.send("POST", "/_bulk", body, "application/x-ndjson")
                resp = decode(raw)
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
    counted = count(c, name)
    c.close()
    if counted != docs:
        raise RuntimeError(f"{name} via {addr} counts {counted} documents, sent {docs}")
    return docs / elapsed, counted


def search_phase(addr, name, bodies, warmup, clients):
    """(latencies in ms of the answered queries, answer keys by query position,
    seconds) of one pass of `bodies` from `clients` threads, after a warm-up
    pass of `warmup`, which are other queries. Bodies are encoded before the
    clock starts and answers decoded after it stops; the request cache is off."""
    path = f"/{name}/_search?request_cache=false"
    c = Client(addr)
    for _, body in warmup:
        c.call("POST", path, body)
    c.close()
    encoded = [json.dumps(body).encode() for _, body in bodies]
    latencies = [None] * len(bodies)
    raws = [None] * len(bodies)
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
                raws[i] = c.send("POST", path, encoded[i])
                latencies[i] = (time.perf_counter() - start) * 1000
        finally:
            c.close()

    began = time.monotonic()
    run_threads(clients, work)
    seconds = time.monotonic() - began
    keys = [
        corpus.answer_key(decode(raw)) if status == 200 else ("error", f"status {status}: {raw[:200]!r}")
        for status, raw in raws
    ]
    answered = [ms for ms, key in zip(latencies, keys) if not corpus.is_error(key)]
    return answered, keys, seconds


def refuse_reference(keys):
    """Why answers with a failed query cannot be the reference, or None."""
    failed = [k for k in keys if corpus.is_error(k)]
    if not failed:
        return None
    return f"{len(failed)} queries failed on the reference, so it compares nothing: {failed[0][1]}"


def compare(keys, reference, is_reference):
    """The answers cell: `reference` for the stock index through a Java node,
    else how many answers differ from it."""
    if is_reference:
        return "reference"
    if reference is None:
        return "no reference"
    differ = [i for i, (a, b) in enumerate(zip(keys, reference)) if a != b]
    return "equal" if not differ else f"{len(differ)} differ"


def measure(row, addr, java, args, bodies, warmup, reference, counter=None):
    """Fills `row` from one fresh index; (row, answer keys or None). Any
    failure of the row skips it with the reason; the other rows still run."""
    name = f"bench-{row.index}"
    is_reference = row.index == "stock" and row.via == "java"
    try:
        create_index(java, name, args.shards, row.index == "hybrid", args.stock_replicas)
        why = wait_ready(java, name, args.ready_timeout)
        if why:
            if row.index == "hybrid":
                why += "; needs a Rust node that holds hybrid shards (M2-A data role, M2-C shard lifecycle)"
            return row.skip(why), None
        snap = counter.counts.snapshot if counter and row.index == "hybrid" else None
        before = snap() if snap else None
        row.docs_per_s, row.docs = index_phase(addr, name, args.docs, args.batch, args.clients)
        loaded = snap() if snap else None
        latencies, keys, seconds = search_phase(addr, name, bodies, warmup, args.clients)
        if snap:
            row.s3_index = s3count.delta(loaded, before)
            row.s3_search = s3count.delta(snap(), loaded)
        row.errors = sum(1 for k in keys if corpus.is_error(k))
        if is_reference:
            refused = refuse_reference(keys)
            if refused:
                return row.skip(refused), None
        if latencies:
            row.p50_ms = report.percentile(latencies, 50)
            row.p99_ms = report.percentile(latencies, 99)
        row.qps = len(latencies) / seconds
        row.answers = compare(keys, reference, is_reference)
        return row, keys
    except Exception as e:  # noqa: BLE001 - a row's failure is its reason
        return row.skip(f"{type(e).__name__}: {e}"), None
    finally:
        if not args.keep:
            try:
                c = Client(java)
                c.call("DELETE", f"/{name}")
                c.close()
            except (OSError, http.client.HTTPException) as e:
                print(f"bench: could not delete {name}: {e}", flush=True)


def only_templates(pairs, templates):
    """The (template, body) pairs of the named templates; all when None. The
    bodies stay those of the full seeded list, so a filtered run sends the
    same bodies of a template as a full one."""
    if not templates:
        return pairs
    wanted = set(templates.split(","))
    unknown = wanted - set(corpus.TEMPLATES)
    if unknown:
        sys.exit(f"bench: unknown templates {sorted(unknown)}; known {list(corpus.TEMPLATES)}")
    return [(t, b) for t, b in pairs if t in wanted]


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


def install_placement(java):
    """Runs the placement installer (docs/specs/stock-placement) once: a Rust
    data node refuses to join a cluster without it."""
    out = subprocess.run(
        [sys.executable, str(rig.REPO / "scripts" / "stock-placement" / "install.py"), "--url", f"http://{java}"],
        capture_output=True,
        text=True,
        check=False,
    )
    if out.returncode != 0:
        raise RuntimeError(f"stock-placement install.py: {out.stdout} {out.stderr}")


def start_rust(args, java, nodes, home, stops, extra_env=None):
    """(Rust HTTP address or None, why not, the S3 counting proxy or None).
    Each process it starts goes onto `stops` as it starts, so the caller
    stops it whatever fails later. `extra_env` adds node-local values to
    every member's environment."""
    binary = Path(args.binary)
    if not binary.is_file():
        return None, f"no node binary at {binary}; cargo build --release -p oss-node --all-features --bin oss-node", None
    store = rustfs.RustFs(rustfs.install(home / "rustfs-dist", home / "bench"), home / "bench" / "rustfs-data")
    stops.insert(0, store.stop)
    store.create_bucket(BUCKET)
    counter = s3count.Proxy(store.host, rustfs.PORT + 1)
    stops.insert(0, counter.stop)
    install_placement(java)
    members = []
    for m in range(args.members):
        env = rust_node.environment(
            counter.endpoint, BUCKET, rustfs.ACCESS, rustfs.SECRET, rustfs.REGION, nodes, m, extra_env
        )
        node = rust_node.RustNode(binary, env)
        stops.insert(0, node.stop)
        members.append(node)
    for m, node in enumerate(members):
        if not joined(java, rust_node.node_id(m), 60):
            state = "exited" if not node.running() else "runs"
            tail = node.problems()[-3:] or node.lines[-3:]
            return None, f"{rust_node.node_id(m)} did not join in 60 s ({state}): {tail}", counter
    addr = f"127.0.0.1:{rust_node.HTTP_PORT}"
    if not answers_http(addr):
        return None, f"the Rust node joined but {addr} does not answer HTTP (REST coordinator, M2-E)", counter
    return addr, None, counter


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
    parser.add_argument("--members", type=int, default=1, help="Rust members the bench starts (hybrid copies)")
    parser.add_argument("--rust", default="start", help="start | none | HOST:PORT of a running Rust node")
    parser.add_argument("--binary", default=str(rig.REPO / "target" / "release" / "oss-node"))
    parser.add_argument("--only", choices=["stock", "hybrid"], help="run the rows of one index only")
    parser.add_argument(
        "--templates",
        help=f"comma-separated query templates to run, of {','.join(corpus.TEMPLATES)} (default all)",
    )
    parser.add_argument("--keep", action="store_true", help="keep the bench indices")
    args = parser.parse_args()
    # A SIGTERM ends the run through `finally`, so RustFS and the Rust node stop.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))

    state = rig.load_state()
    if not state:
        sys.exit("bench: no rig is up; rig.py up --nodes 3")
    java = java_node(state)
    nodes = len(state["pids"])
    stops = []
    rust_addr, rust_why, counter = None, "--rust none", None
    rust_desc = "none (--rust none)"
    try:
        if args.rust == "start":
            try:
                rust_addr, rust_why, counter = start_rust(args, java, nodes, rig.rig_home(), stops)
            except Exception as e:  # noqa: BLE001 - the Rust rows say why
                rust_addr, rust_why = None, f"starting RustFS or the Rust node failed: {type(e).__name__}: {e}"
            rust_desc = (
                f"{args.members} member(s), {rust_node.NODE_ID} at {rust_addr}"
                if rust_addr
                else f"{rust_node.NODE_ID}: {rust_why}"
            )
        elif args.rust != "none":
            rust_addr = args.rust if answers_http(args.rust) else None
            rust_why = None if rust_addr else f"{args.rust} does not answer HTTP"
            rust_desc = args.rust
        bodies = only_templates(corpus.queries(args.queries), args.templates)
        warmup = only_templates(corpus.queries(args.warmup, seed=corpus.WARMUP_SEED), args.templates)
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
                _, keys = measure(
                    row, java if via == "java" else rust_addr, java, args, bodies, warmup, reference, counter
                )
                if index == "stock" and via == "java" and keys is not None:
                    reference = keys
        header = [
            f"stock M2 bench, {datetime.datetime.now(datetime.timezone.utc):%Y-%m-%d %H:%M}Z, provisional (one sandbox machine)",
            f"corpus {args.docs:,} docs in bulks of {args.batch:,}, {len(bodies)} queries"
            f" ({args.templates or 'all templates'}) after {len(warmup)} warm-up, "
            f"{args.clients} clients; {args.shards} shards; stock {args.stock_replicas} replica(s), "
            f"hybrid auto_expand_replicas 0-all{' on RustFS 1.0.6 (loopback)' if args.rust == 'start' else ''}; "
            "request and query caches off; p50/p99/qps over answered queries",
            f"rig: {nodes} Java 3.10.0 nodes; Rust node: {rust_desc}",
            "",
        ]
        print(report.table(rows, header))
        for row in rows:
            if row.s3_index is not None:
                print(f"{row.index} via {row.via}: S3 requests while loading {s3count.describe(row.s3_index)}")
                print(f"{row.index} via {row.via}: S3 requests while searching {s3count.describe(row.s3_search)}")
    finally:
        for stop in stops:
            try:
                stop()
            except Exception as e:  # noqa: BLE001 - stop every other process anyway
                print(f"bench: a stop failed: {type(e).__name__}: {e}", flush=True)


if __name__ == "__main__":
    main()
