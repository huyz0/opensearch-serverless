#!/usr/bin/env python3
"""Closing and opening a `hybrid` index whose copies two Rust members hold,
in the stock rig (docs/specs/stock-index-close, its acceptance run).

  rig_close.py [--binary target/debug/oss-node] [--docs 5000]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. It checks, printing
each step:

- while a client writes one document at a time the whole time, the index
  closes, acknowledged; every write was acknowledged, or refused by the
  close's block or the closed index, never failed otherwise;
- the closed index is green, every copy started (primaries and replicas,
  on both members), and a write to it is refused as closed;
- a member killed and started again while the index is closed holds its
  closed copies again, green;
- opened again, every acknowledged write is found, the count is the
  loaded documents plus the acknowledged writes, and new writes land on
  every shard.

The members are stopped at the end; `rig.py down` stops the rest.
"""

import argparse
import atexit
import json
import shutil
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))

import cluster  # noqa: E402
from rig_lifecycle import INSTALL, JAVA, Member, call, fail, health, nodes, shards, step, wait  # noqa: E402,I100

INDEX = "closing"
URL = f"http://127.0.0.1:{JAVA[0]}"


class Writer(threading.Thread):
    """Writes one document at a time and keeps a ledger."""

    def __init__(self):
        super().__init__(daemon=True)
        self.acked, self.refused, self.other, self.stop = [], [], [], False

    def run(self):
        i = 0
        while not self.stop:
            doc_id = f"w-{i}"
            i += 1
            try:
                status, answer = cluster.http("PUT", f"/{INDEX}/_doc/{doc_id}", {"n": i}, port=JAVA[1])
            except OSError as e:
                self.other.append((doc_id, str(e)))
                continue
            text = json.dumps(answer)
            if status in (200, 201):
                self.acked.append(doc_id)
            elif "cluster_block_exception" in text or "index_closed_exception" in text:
                self.refused.append(doc_id)
            else:
                self.other.append((doc_id, status, text[:300]))
            time.sleep(0.01)


def started_everywhere(expect):
    rows = shards(INDEX)
    started = [r for r in rows if r["state"] == "STARTED"]
    return len(rows) == expect and len(started) == expect and {r["node"] for r in rows} == {"rust-1", "rust-2"}


def missing(ids):
    gone = []
    for start in range(0, len(ids), 500):
        docs = call("POST", f"/{INDEX}/_mget", {"ids": ids[start:start + 500]})["docs"]
        gone += [d["_id"] for d in docs if not d.get("found")]
    return gone


def run(binary, docs, logs):
    out = __import__("subprocess").run([sys.executable, str(INSTALL), "--url", URL], capture_output=True,
                                       text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    call("DELETE", f"/{INDEX}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-close-")
    atexit.register(shutil.rmtree, root, True)

    def start(name, port):
        member = Member(binary, name, port, root, logs)
        atexit.register(member.stop)
        wait(f"{name} in _cat/nodes", lambda: name in nodes(), 60)
        return member

    members = {"rust-1": start("rust-1", 19310), "rust-2": start("rust-2", 19311)}
    call("PUT", f"/{INDEX}", {
        "settings": {
            "number_of_shards": 2,
            "index.routing.allocation.require.oss_storage_hybrid": "true",
            "auto_expand_replicas": "0-all",
            "index.unassigned.node_left.delayed_timeout": "0",
        },
        "mappings": {"properties": {"n": {"type": "long"}}},
    })
    wait("every copy started on both members", lambda: started_everywhere(4), 60)
    for start_at in range(0, docs, 1000):
        call("POST", f"/{INDEX}/_bulk", "".join(
            json.dumps({"index": {"_id": f"d-{i}"}}) + "\n" + json.dumps({"n": i}) + "\n"
            for i in range(start_at, min(docs, start_at + 1000))))
    step(f"members rust-1 and rust-2 joined; {INDEX} (2 shards, 0-all) holds {docs} documents")

    writer = Writer()
    writer.start()
    wait("writes acknowledged", lambda: len(writer.acked) >= 20, 30)
    closed = call("POST", f"/{INDEX}/_close")
    if not (closed.get("acknowledged") and closed["indices"][INDEX].get("closed")):
        fail(f"close: {closed}")
    wait("writes refused as closed", lambda: len(writer.refused) >= 20, 30)
    writer.stop = True
    writer.join()
    if writer.other:
        fail(f"writes failed otherwise: {writer.other[:5]}")
    step(f"closed while writing: {len(writer.acked)} acknowledged, {len(writer.refused)} refused by the "
         f"close, none failed otherwise")

    wait("the closed index's copies started", lambda: started_everywhere(4), 60)
    status, _ = health(INDEX, "green", 30)
    if status != "green":
        fail(f"closed index is {status}")
    status, answer = cluster.http("PUT", f"/{INDEX}/_doc/late", {"n": -1}, port=JAVA[0])
    if status != 400 or "index_closed_exception" not in json.dumps(answer):
        fail(f"a write to the closed index: {status} {answer}")
    step("closed: green, 4 copies started on rust-1 and rust-2, a write refused as index_closed_exception")

    members.pop("rust-1").kill()
    wait("rust-1 gone", lambda: "rust-1" not in nodes(), 60)
    members["rust-1"] = start("rust-1", 19310)
    wait("the closed copies started again on both members", lambda: started_everywhere(4), 90)
    step("rust-1 killed and started again while closed: its closed copies started again")

    opened = call("POST", f"/{INDEX}/_open")
    if not opened.get("acknowledged"):
        fail(f"open: {opened}")
    wait("the opened index's copies started", lambda: started_everywhere(4), 90)
    status, _ = health(INDEX, "green", 60)
    if status != "green":
        fail(f"opened index is {status}")
    call("POST", f"/{INDEX}/_refresh")
    gone = missing(writer.acked)
    if gone:
        fail(f"{len(gone)} acknowledged writes not found: {gone[:5]}")
    count = call("GET", f"/{INDEX}/_count")["count"]
    if count != docs + len(writer.acked):
        fail(f"count {count}, not {docs} + {len(writer.acked)}")
    def per_shard():
        return [call("GET", f"/{INDEX}/_count?preference=_shards:{n}")["count"] for n in (0, 1)]
    before = per_shard()
    for i in range(40):
        call("PUT", f"/{INDEX}/_doc/after-{i}", {"n": i})
    call("POST", f"/{INDEX}/_refresh")
    after = per_shard()
    if sum(after) != count + 40 or not all(a > b for a, b in zip(after, before)):
        fail(f"after 40 new writes the shards count {after}, before {before}")
    step(f"opened: green, all {len(writer.acked)} acknowledged writes found, count {count}, 40 new writes land "
         f"on both shards ({after[0] - before[0]} and {after[1] - before[1]})")
    for member in members.values():
        member.stop()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=5000)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-close-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
