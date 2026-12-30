"""Replicas across the two engines on the stock rig (docs/specs/stock-recovery-source).

With `rig.py up --nodes 2` running, starts a Rust member holding stock shards
beside the Java nodes and checks both directions:

- `java-primary`: a primary on `stock-1` loads documents, gets a replica the
  Rust member recovers, then takes more writes the Rust replica holds too.
- `rust-primary`: a primary on the Rust member loads documents, gets a replica
  `stock-1` recovers from it, then takes more writes; `stock-1` answers a
  count of every document from its copy alone.
- `promotion`: a primary on `stock-1` with a Rust replica has its copy
  cancelled; the Rust replica is promoted, takes more writes, and the Java
  copy assigned again recovers from it and counts every document.
- `follow`: a primary on `stock-1` with replicas on `stock-0` and the Rust
  member has its copy cancelled; the manager promotes the Java replica, and
  the Rust replica follows it under the new term, keeping its allocation id
  (not failed and recovered again), and holds every later write.
- `relocate-off`: a primary on the Rust member relocates to `stock-1`
  while a writer keeps writing; the Java primary counts every write
  acknowledged.
- `relocate`: a replica on `stock-0` of a primary on `stock-1` moves to the
  Rust member; then the primary moves to the Rust member, takes more
  writes, and a Java replica recovered from it counts every document.

Each copy must be started and in sync, the Java copy must hold every
operation, and a Java primary's global checkpoint must cover them all (it
moves only once the Rust replica's local checkpoint does). Exits 1 on any failure.

    python3 docs/specs/stock-recovery-source/rig_replicas.py [--binary target/debug/oss-node]
"""
import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO / "scripts" / "stock-rig"))
import cluster  # noqa: E402

JAVA = "http://127.0.0.1:19200"
RUST = "rust-rig-1"
JAVA_NODE = "stock-1"
FIRST, MORE = 2_000, 1_000


def call(method, path, body=None, ndjson=False):
    """The JSON answer of `method path`; a refusal raises with its body."""
    data = None
    headers = {}
    if body is not None:
        data = body.encode() if ndjson else json.dumps(body).encode()
        headers["Content-Type"] = "application/x-ndjson" if ndjson else "application/json"
    req = urllib.request.Request(JAVA + path, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=120) as res:
            return json.loads(res.read() or b"{}")
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"{method} {path}: {e.code} {e.read()[:2000]!r}") from None


def member(binary, root, unset=()):
    """The Rust member process: stock coordination, stock shards on local
    disk; the variables named in `unset` left out."""
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "OSS_NODE_COORDINATION": "stock",
        "OSS_CLUSTER": cluster.CLUSTER,
        "OSS_NODE_ID": RUST,
        "OSS_TRANSPORT_ADDR": "127.0.0.1:19310",
        "OSS_HTTP_ADDR": "127.0.0.1:19210",
        "OSS_DISCOVERY_SEED_HOSTS": "127.0.0.1:19300,127.0.0.1:19301",
        "OSS_NODE_STOCK_SHARDS": "true",
        "OSS_LOCAL_COPY_DIR": str(root / "copies"),
        "OSS_LOCAL_COPY_BYTES": str(4 << 30),
        "OSS_STORE": "fs",
        "OSS_FS_ROOT": str(root / "bucket"),
    }
    for key in unset:
        env.pop(key, None)
    proc = subprocess.Popen([str(binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    lines = []

    def read():
        for line in proc.stderr:
            lines.append(line.rstrip("\n"))

    threading.Thread(target=read, daemon=True).start()
    return proc, lines


def wait(what, check, seconds=180):
    """Polls `check` until it answers true, else raises naming `what`."""
    end = time.time() + seconds
    last = None
    while time.time() < end:
        try:
            if check():
                return
        except RuntimeError as e:
            last = e
        time.sleep(1)
    raise RuntimeError(f"timed out waiting for {what}: {last}")


def load(index, start, count):
    """Bulk-indexes documents `start..start+count` into `index`, refusing any item failure."""
    for at in range(start, start + count, 500):
        lines = []
        for i in range(at, min(at + 500, start + count)):
            lines.append(json.dumps({"index": {"_index": index, "_id": str(i)}}))
            lines.append(json.dumps({"n": i, "text": f"document {i}"}))
        answer = call("POST", "/_bulk", "\n".join(lines) + "\n", ndjson=True)
        if answer.get("errors"):
            bad = next(i for i in answer["items"] if i["index"].get("error"))
            raise RuntimeError(f"bulk into {index}: {bad}")


def copies(index):
    """Each copy of shard 0: (node name, primary, state)."""
    nodes = call("GET", "/_nodes")["nodes"]
    names = {k: v["name"] for k, v in nodes.items()}
    shards = call("GET", "/_cluster/state/routing_table/" + index)["routing_table"]["indices"][index]["shards"]["0"]
    return [(names.get(s["node"]), s["primary"], s["state"]) for s in shards]


def seq_nos(index):
    """Each copy's (max seq no, local checkpoint, global checkpoint) by node name."""
    nodes = call("GET", "/_nodes")["nodes"]
    names = {k: v["name"] for k, v in nodes.items()}
    stats = call("GET", f"/{index}/_stats?level=shards")["indices"][index]["shards"]["0"]
    out = {}
    for s in stats:
        seq = s.get("seq_no") or {}
        out[names.get(s["routing"]["node"])] = (seq.get("max_seq_no"), seq.get("local_checkpoint"), seq.get("global_checkpoint"))
    return out


def create(index, on):
    call("PUT", f"/{index}", {
        "settings": {
            "number_of_shards": 1,
            "number_of_replicas": 0,
            "index.routing.allocation.require._name": on,
            "index.translog.durability": "request",
        },
        "mappings": {"properties": {"n": {"type": "long"}, "text": {"type": "text"}}},
    })
    wait(f"{index} primary on {on}", lambda: copies(index) == [(on, True, "STARTED")])


def add_replica(index, primary, replica):
    call("PUT", f"/{index}/_settings", {
        "index.routing.allocation.require._name": None,
        "index.routing.allocation.include._name": f"{primary},{replica}",
        "index.number_of_replicas": 1,
    })
    want = sorted([(primary, True, "STARTED"), (replica, False, "STARTED")], key=str)
    wait(f"{index} replica on {replica}", lambda: sorted(copies(index), key=str) == want, 300)


def in_sync(index):
    """The in-sync allocation ids of shard 0 and the allocation id of each copy."""
    state = call("GET", f"/_cluster/state/metadata,routing_table/{index}")
    ids = set(state["metadata"]["indices"][index]["in_sync_allocations"]["0"])
    shards = state["routing_table"]["indices"][index]["shards"]["0"]
    return ids, {s["allocation_id"]["id"] for s in shards if s.get("allocation_id")}


def settled(index, total, java_holds_gcp, node=JAVA_NODE, count=2):
    """The Java copy has every operation, both copies are in sync, and, when
    `java_holds_gcp` (a Java primary), its global checkpoint covers them all,
    which it takes only once the Rust replica's local checkpoint does. The
    Rust member answers no sequence number stats yet, so its copy is seen
    through these."""
    last = total - 1

    def same():
        max_seq_no, local, gcp = seq_nos(index)[node]
        ids, copies_ = in_sync(index)
        return (
            max_seq_no == last
            and local == last
            and (gcp == last or not java_holds_gcp)
            and len(copies_) == count
            and ids == copies_
        )
    wait(f"{index} copies in step at {total}", same, 120)


def java_primary():
    index = "rig-java-primary"
    create(index, JAVA_NODE)
    load(index, 0, FIRST)
    call("POST", f"/{index}/_flush")
    load(index, FIRST, 100)
    add_replica(index, JAVA_NODE, RUST)
    load(index, FIRST + 100, MORE)
    call("POST", f"/{index}/_refresh")
    total = FIRST + 100 + MORE
    settled(index, total, True)
    assert sorted(copies(index), key=str) == sorted([(JAVA_NODE, True, "STARTED"), (RUST, False, "STARTED")], key=str), copies(index)
    return f"{index}: Rust replica recovered and holds {total} operations in step with the Java primary"


def rust_primary():
    index = "rig-rust-primary"
    create(index, RUST)
    load(index, 0, FIRST)
    call("POST", f"/{index}/_flush")
    load(index, FIRST, 100)
    add_replica(index, RUST, JAVA_NODE)
    load(index, FIRST + 100, MORE)
    call("POST", f"/{index}/_refresh")
    total = FIRST + 100 + MORE
    settled(index, total, False)
    count = call("GET", f"/{index}/_count?preference=_only_nodes:{JAVA_NODE}")["count"]
    assert count == total, f"Java replica counts {count}, want {total}"
    assert sorted(copies(index), key=str) == sorted([(RUST, True, "STARTED"), (JAVA_NODE, False, "STARTED")], key=str), copies(index)
    return f"{index}: Java replica recovered from the Rust primary and counts all {total} documents"


def promotion():
    """A Java primary with a Rust replica loses its copy: the Rust replica
    is promoted, takes more writes, and the Java copy assigned again
    recovers from it and counts every document."""
    index = "rig-promotion"
    create(index, JAVA_NODE)
    load(index, 0, FIRST)
    add_replica(index, JAVA_NODE, RUST)
    load(index, FIRST, 100)
    call("POST", "/_cluster/reroute", {
        "commands": [{"cancel": {"index": index, "shard": 0, "node": JAVA_NODE, "allow_primary": True}}],
    })
    want = sorted([(RUST, True, "STARTED"), (JAVA_NODE, False, "STARTED")], key=str)
    wait(f"{index} promoted on {RUST}", lambda: sorted(copies(index), key=str) == want, 300)
    load(index, FIRST + 100, MORE)
    call("POST", f"/{index}/_refresh")
    total = FIRST + 100 + MORE
    settled(index, total, False)
    count = call("GET", f"/{index}/_count?preference=_only_nodes:{JAVA_NODE}")["count"]
    assert count == total, f"Java replica counts {count}, want {total}"
    return f"{index}: Rust replica promoted, Java copy recovered from it and counts all {total} documents"


def rust_allocation_id(index):
    nodes = call("GET", "/_nodes")["nodes"]
    names = {k: v["name"] for k, v in nodes.items()}
    shards = call("GET", "/_cluster/state/routing_table/" + index)["routing_table"]["indices"][index]["shards"]["0"]
    return next((s["allocation_id"]["id"] for s in shards if names.get(s["node"]) == RUST and s.get("allocation_id")), None)


def follow(lines):
    """A Java primary with a Java and a Rust replica loses its copy: the
    Java replica is promoted, and the Rust replica follows it without being
    failed, then holds every later write."""
    index = "rig-follow"
    other = "stock-0"
    create(index, JAVA_NODE)
    load(index, 0, FIRST)
    call("PUT", f"/{index}/_settings", {
        "index.routing.allocation.require._name": None,
        "index.routing.allocation.include._name": f"{JAVA_NODE},{other},{RUST}",
        "index.number_of_replicas": 2,
    })
    want = sorted([(JAVA_NODE, True, "STARTED"), (other, False, "STARTED"), (RUST, False, "STARTED")], key=str)
    wait(f"{index} replicas on {other} and {RUST}", lambda: sorted(copies(index), key=str) == want, 300)
    load(index, FIRST, 100)
    before = rust_allocation_id(index)
    call("POST", "/_cluster/reroute", {
        "commands": [{"cancel": {"index": index, "shard": 0, "node": JAVA_NODE, "allow_primary": True}}],
    })
    wait(f"{index} primary moved off {JAVA_NODE}", lambda: (JAVA_NODE, True, "STARTED") not in copies(index), 120)
    primary = next(n for n, p, st in copies(index) if p)
    if primary == RUST:
        raise RuntimeError("the manager promoted the Rust replica, so no Rust copy followed a Java one")
    load(index, FIRST + 100, MORE)
    call("POST", f"/{index}/_refresh")
    total = FIRST + 100 + MORE
    want = sorted([(other, True, "STARTED"), (JAVA_NODE, False, "STARTED"), (RUST, False, "STARTED")], key=str)
    wait(f"{index} copies started again", lambda: sorted(copies(index), key=str) == want, 300)
    settled(index, total, True, node=other, count=3)
    after = rust_allocation_id(index)
    assert after == before, f"the Rust copy was failed and recovered again: {before} then {after}"
    assert any("stock replica detected a new primary" in l for l in lines), "the member logged no term transition"
    return f"{index}: Rust replica followed the Java replica promoted on {other} as {before} and holds {total} operations"


def relocate():
    """A replica, then the primary, relocate from Java nodes onto the Rust
    member, which then leads; a Java replica recovered from it counts every
    document."""
    index = "rig-relocate"
    other = "stock-0"
    create(index, JAVA_NODE)
    load(index, 0, FIRST)
    add_replica(index, JAVA_NODE, other)
    call("PUT", f"/{index}/_settings", {"index.routing.allocation.include._name": f"{JAVA_NODE},{RUST}"})
    want = sorted([(JAVA_NODE, True, "STARTED"), (RUST, False, "STARTED")], key=str)
    wait(f"{index} replica relocated to {RUST}", lambda: sorted(copies(index), key=str) == want, 300)
    load(index, FIRST, 100)
    call("PUT", f"/{index}/_settings", {
        "index.routing.allocation.include._name": None,
        "index.number_of_replicas": 0,
        "index.routing.allocation.require._name": RUST,
    })
    wait(f"{index} primary relocated to {RUST}", lambda: copies(index) == [(RUST, True, "STARTED")], 300)
    load(index, FIRST + 100, MORE)
    call("POST", f"/{index}/_refresh")
    total = FIRST + 100 + MORE
    add_replica(index, RUST, JAVA_NODE)
    settled(index, total, False)
    count = call("GET", f"/{index}/_count?preference=_only_nodes:{JAVA_NODE}")["count"]
    assert count == total, f"Java replica counts {count}, want {total}"
    return f"{index}: replica then primary relocated onto {RUST}; a Java replica of it counts all {total} documents"


def relocate_off():
    """The Rust member's primary relocates to a Java node while a writer
    keeps writing: every acknowledged write is on the Java primary."""
    index = "rig-relocate-off"
    create(index, RUST)
    load(index, 0, FIRST)
    call("POST", f"/{index}/_flush")
    load(index, FIRST, 100)
    written = [FIRST + 100]
    stop = threading.Event()
    errors = []

    def writer():
        while not stop.is_set():
            try:
                load(index, written[0], 20)
                written[0] += 20
            except RuntimeError as e:
                errors.append(str(e))
                return

    thread = threading.Thread(target=writer)
    thread.start()
    try:
        time.sleep(1)
        call("PUT", f"/{index}/_settings", {"index.routing.allocation.require._name": JAVA_NODE})
        wait(f"{index} primary relocated to {JAVA_NODE}", lambda: copies(index) == [(JAVA_NODE, True, "STARTED")], 300)
        time.sleep(1)
    finally:
        stop.set()
        thread.join()
    assert not errors, f"a write failed during the relocation: {errors[0]}"
    total = written[0]
    call("POST", f"/{index}/_refresh")
    count = call("GET", f"/{index}/_count")["count"]
    assert count == total, f"Java primary counts {count}, want {total}"
    max_seq, local, glob = seq_nos(index)[JAVA_NODE]
    assert max_seq == local == glob == total - 1, f"Java primary checkpoints {max_seq, local, glob}, want {total - 1}"
    return f"{index}: Rust primary relocated onto {JAVA_NODE} under writes; it counts all {total} documents, checkpoints at {glob}"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(REPO / "target" / "debug" / "oss-node"))
    p.add_argument("--only", choices=["java-primary", "rust-primary", "promotion", "follow", "relocate", "relocate-off"])
    p.add_argument("--keep", action="store_true", help="leave the indices and member log behind")
    args = p.parse_args()
    call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-replicas-"))
    proc, lines = member(args.binary, root)
    failed = False
    try:
        wait("the Rust member to join", lambda: RUST in {n["name"] for n in call("GET", "/_nodes")["nodes"].values()}, 120)
        runs = {
            "java-primary": java_primary,
            "rust-primary": rust_primary,
            "promotion": promotion,
            "follow": lambda: follow(lines),
            "relocate": relocate,
            "relocate-off": relocate_off,
        }
        for name, run in runs.items():
            if args.only and name != args.only:
                continue
            try:
                print("PASS", run(), flush=True)
            except (RuntimeError, AssertionError) as e:
                failed = True
                print("FAIL", name, e, flush=True)
    finally:
        if not args.keep:
            for index in ("rig-java-primary", "rig-rust-primary", "rig-promotion", "rig-follow", "rig-relocate", "rig-relocate-off"):
                try:
                    call("DELETE", f"/{index}")
                except RuntimeError:
                    pass
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(30)
        except subprocess.TimeoutExpired:
            proc.kill()
        problems = [l for l in lines if '"WARN"' in l or '"ERROR"' in l]
        for line in problems[:40]:
            print("member:", line)
        (root / "member.log").write_text("\n".join(lines))
        print("member log:", root / "member.log")
        if not args.keep and not failed:
            shutil.rmtree(root / "copies", ignore_errors=True)
            shutil.rmtree(root / "bucket", ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
