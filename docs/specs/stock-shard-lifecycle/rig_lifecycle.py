#!/usr/bin/env python3
"""The shard lifecycle on Rust members, in the stock rig
(docs/specs/stock-shard-lifecycle, the slice's acceptance run).

  rig_lifecycle.py [--binary target/debug/oss-node] [--docs 200]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. It checks, printing each
step:

- `install.py` keeps stock shards off the members; two members serving
  `hybrid` over one fs object store join with the `data` role;
- a `hybrid` index created through a Java node (one shard, `0-all`,
  `delayed_timeout: 0`) goes green with both copies on the members;
- writes acknowledged through a Java node are all found through a Java node,
  by get and by a search count; a write bringing a new field puts it in the
  cluster's mapping through the manager first;
- the member holding the primary is killed (SIGKILL): the other takes the
  primary and every acknowledged write is still found;
- an `ebs` index created through a Java node with one member left opens
  its primary there, acknowledges no write and serves none: its quorum log
  has no peers in other zones, so an acknowledgement would not be durable
  (docs/specs/stock-ebs/rig_ebs.py writes `ebs` across zones and checks
  every acknowledged write survives writer kills and restarts).

The members are stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
import cluster  # noqa: E402

INSTALL = ROOT / "scripts" / "stock-placement" / "install.py"
HYBRID, EBS = "lifecycle-hybrid", "lifecycle-ebs"
MEMBERS = {"rust-1": 19310, "rust-2": 19311}
JAVA = [cluster.HTTP_BASE + i for i in range(3)]


def fail(why):
    print(f"FAIL: {why}", flush=True)
    sys.exit(1)


def step(what):
    print(f"ok: {what}", flush=True)


def call(method, path, body=None, ok=(200, 201), port=None):
    for p in [port] if port else JAVA:
        try:
            status, answer = cluster.http(method, path, body, port=p)
        except OSError:
            continue
        if status in ok:
            return answer
        fail(f"{method} {path}: {status} {answer}")
    fail(f"{method} {path}: no Java node answers")
    return None


def wait(what, check, deadline_s):
    end = time.monotonic() + deadline_s
    while True:
        got = check()
        if got:
            return got
        if time.monotonic() > end:
            fail(f"{what} not within {deadline_s} s")
        time.sleep(0.5)


class Member:
    def __init__(self, binary, name, port, root, log_dir, extra=None):
        # A member serving ebs keeps its copies on its own disk.
        copies = tempfile.mkdtemp(prefix=f"stock-copies-{name}-")
        atexit.register(shutil.rmtree, copies, True)
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "OSS_NODE_COORDINATION": "stock",
            "OSS_CLUSTER": cluster.CLUSTER,
            "OSS_NODE_ID": name,
            "OSS_TRANSPORT_ADDR": f"127.0.0.1:{port}",
            "OSS_DISCOVERY_SEED_HOSTS": ",".join(
                f"127.0.0.1:{cluster.TRANSPORT_BASE + i}" for i in range(3)
            ),
            "OSS_NODE_STOCK_STORAGE": "hybrid,ebs",
            "OSS_STORE": "fs",
            "OSS_FS_ROOT": root,
            "OSS_LOCAL_COPY_DIR": copies,
            "OSS_LOCAL_COPY_BYTES": str(1 << 30),
            **(extra or {}),
        }
        self.name = name
        self.log = open(Path(log_dir) / f"{name}.log", "a")
        self.proc = subprocess.Popen([binary], env=env, stdout=subprocess.DEVNULL, stderr=self.log)

    def kill(self):
        self.proc.send_signal(signal.SIGKILL)
        self.proc.wait()

    def stop(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()


def nodes():
    return {r["name"]: r for r in call("GET", "/_cat/nodes?h=name,node.role&format=json")}


def shards(index):
    rows = call("GET", f"/_cat/shards/{index}?h=index,shard,prirep,state,node,unassigned.reason&format=json")
    return rows or []


def health(index, status, timeout_s):
    answer = call("GET", f"/_cluster/health/{index}?wait_for_status={status}&timeout={timeout_s}s", ok=(200, 408))
    return answer.get("status"), answer


def write(n0, n):
    lines = []
    for i in range(n0, n0 + n):
        lines.append(json.dumps({"index": {"_index": HYBRID, "_id": str(i)}}))
        lines.append(json.dumps({"n": i, "k": f"doc-{i}"}))
    answer = call("POST", "/_bulk", "\n".join(lines) + "\n")
    acked = [it["index"]["_id"] for it in answer["items"] if it["index"].get("status") in (200, 201)]
    failed = [it["index"] for it in answer["items"] if it["index"].get("status") not in (200, 201)]
    return acked, failed


def counted(expected):
    """The search count through a Java node once it is `expected`."""
    count = call("GET", f"/{HYBRID}/_count")["count"]
    return count if count == expected else None


def read(ids):
    """(ids not found, ids whose read failed)."""
    missing, failed = [], []
    for chunk in range(0, len(ids), 100):
        part = ids[chunk:chunk + 100]
        answer = call("POST", f"/{HYBRID}/_mget", {"ids": part})
        for d in answer["docs"]:
            if "error" in d:
                failed.append((d["_id"], d["error"].get("reason")))
            elif not d.get("found"):
                missing.append(d["_id"])
    return missing, failed


def found(ids, deadline_s=30):
    """The ids not found, once every read answers: a new primary may
    still be taking the shard when the routing table shows it started."""
    end = time.monotonic() + deadline_s
    while True:
        missing, failed = read(ids)
        if not failed:
            return missing
        if time.monotonic() > end:
            fail(f"reads still failing after {deadline_s} s: {len(failed)}, {failed[:3]}")
        time.sleep(0.5)


def run(binary, docs, log_dir):
    port = JAVA[0]
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{port}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    step("placement installed")
    for index in (HYBRID, EBS):
        call("DELETE", f"/{index}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-lifecycle-")
    atexit.register(shutil.rmtree, root, True)
    members = {name: Member(binary, name, p, root, log_dir) for name, p in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("both members in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 60)
    roles = {n: nodes()[n]["node.role"] for n in MEMBERS}
    if any("d" not in r for r in roles.values()):
        fail(f"member roles {roles}")
    step(f"members joined with roles {roles}")

    call("PUT", f"/{HYBRID}?wait_for_active_shards=0", {
        "settings": {
            "number_of_shards": 1, "auto_expand_replicas": "0-all",
            "index.unassigned.node_left.delayed_timeout": "0",
            "index.routing.allocation.require.oss_storage_hybrid": "true",
            "index.refresh_interval": "1s",
        },
        "mappings": {"properties": {"n": {"type": "long"}, "k": {"type": "keyword"}}},
    })
    status, answer = health(HYBRID, "green", 60)
    if status != "green":
        why = call("GET", "/_cluster/allocation/explain", {"index": HYBRID, "shard": 0, "primary": True}, ok=(200, 400))
        fail(f"{HYBRID} {status}: {shards(HYBRID)} {json.dumps(why)[:800]}")
    placed = shards(HYBRID)
    if sorted(r["node"] for r in placed) != sorted(MEMBERS):
        fail(f"{HYBRID} copies not on the members: {placed}")
    step(f"{HYBRID} green on the members: {[(r['prirep'], r['node']) for r in placed]}")

    acked, failed = write(0, docs)
    if failed:
        fail(f"writes failed: {failed[:3]}")
    missing = found(acked)
    if missing:
        fail(f"acknowledged writes not found: {missing[:10]}")
    call("POST", f"/{HYBRID}/_refresh")
    count = wait("the count", lambda: counted(len(acked)), 30)
    step(f"{len(acked)} writes acknowledged through a Java node, all found by get; count {count}")

    grown = call("POST", f"/{HYBRID}/_doc/grown?refresh=true", {"n": -1, "brand_new": "field"})
    mapping = call("GET", f"/{HYBRID}/_mapping")[HYBRID]["mappings"]["properties"]
    if grown.get("result") != "created" or "brand_new" not in mapping or found(["grown"]):
        fail(f"a write with a new field: {grown}, mapping {sorted(mapping)}")
    acked.append("grown")
    step(f"a write with a new field went through the manager's mapping: {sorted(mapping)}")
    primary = next(r["node"] for r in shards(HYBRID) if r["prirep"] == "p")
    other = next(n for n in MEMBERS if n != primary)
    more, failed = write(docs, docs // 2)
    if failed:
        fail(f"writes before the kill failed: {failed[:3]}")
    acked += more
    members[primary].kill()
    step(f"killed the writer {primary} after {len(acked)} acknowledged writes")

    def promoted():
        rows = shards(HYBRID)
        p = [r for r in rows if r["prirep"] == "p"]
        return p and p[0]["state"] == "STARTED" and p[0]["node"] == other and rows
    rows = wait(f"the primary on {other}", promoted, 90)
    step(f"{other} holds the primary: {[(r['prirep'], r['state'], r.get('node')) for r in rows]}")
    missing = found(acked)
    if missing:
        fail(f"acknowledged writes lost after the kill: {len(missing)}, {missing[:10]}")
    count = wait("the count after the move", lambda: counted(len(acked)), 30)
    step(f"count {count} on the new primary")
    after, failed = write(10 * docs, 10)
    if failed:
        fail(f"writes to the new primary failed: {failed[:3]}")
    step(f"all {len(acked)} acknowledged writes found after the move; the new primary takes writes")

    call("PUT", f"/{EBS}?wait_for_active_shards=0", {"settings": {
        "number_of_shards": 1, "auto_expand_replicas": "0-all",
        "index.routing.allocation.require.oss_storage_ebs": "true"}})
    def opened():
        p = [r for r in shards(EBS) if r["prirep"] == "p"]
        return p and p[0]["state"] == "STARTED" and p[0]["node"] == other
    wait(f"{EBS}'s primary open on {other}", opened, 60)
    answer = call("POST", "/_bulk?timeout=10s",
                  json.dumps({"index": {"_index": EBS, "_id": "1"}}) + "\n" + json.dumps({"n": 1}) + "\n")
    item = answer["items"][0]["index"]
    if item.get("status") in (200, 201):
        fail(f"{EBS} acknowledged a write with one member in one zone: {item}")
    # Refused, the write is not there either: an ebs write is acknowledged
    # only once its quorum log holds it in two zones, which one member in
    # one zone cannot give (rig_ebs.py writes across zones and keeps them).
    status, got = cluster.http("GET", f"/{EBS}/_doc/1", port=JAVA[0])
    if status == 200 and got.get("found"):
        fail(f"{EBS} refused a write yet serves it: {got}")
    step(f"{EBS} opened on {other}, acknowledges nothing and serves nothing: {json.dumps(item)[:200]}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=200)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-lifecycle-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
