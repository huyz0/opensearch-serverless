#!/usr/bin/env python3
"""Moving a stock index to `hybrid` with scripts/stock-switch/switch.py, in
the stock rig (docs/specs/stock-switch, the slice's acceptance run).

  rig_switch.py [--binary target/debug/oss-node] [--docs 20000]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. It checks, printing each
step:

- sources the switch cannot keep are refused by name, and nothing is made;
- a run stopped before the flip, resumed (the finished copy is not made
  again), then rolled back, leaves no target and a writable source;
- while a client writes through the write alias the whole time, the switch
  is killed during the reindex and resumed; then every acknowledged write
  is found through the alias, every refused one was refused by the write
  block, and writes after the flip land in the target;
- the filtered alias counts what it counted before, a routed document is
  found through the routing alias, the target keeps the routing shards.

The member is stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import json
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
import cluster  # noqa: E402
from rig_lifecycle import INSTALL, JAVA, Member, call, fail, nodes, step, wait  # noqa: E402

SWITCH = ROOT / "scripts" / "stock-switch" / "switch.py"
SRC, TARGET = "orders", "orders-hybrid"
URL = f"http://127.0.0.1:{JAVA[0]}"
MAPPING = {"dynamic": "strict", "properties": {
    "n": {"type": "long"}, "k": {"type": "keyword"}, "t": {"type": "text", "analyzer": "folded"}}}
ANALYSIS = {"analyzer": {"folded": {"type": "custom", "tokenizer": "standard", "filter": ["lowercase"]}}}


def switch(*args, kill_on=None):
    """(exit code, output) of one switch.py run; with `kill_on`, the run is
    killed once a line of its output holds that text."""
    proc = subprocess.Popen([sys.executable, str(SWITCH), "--url", URL, *args],
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    out = []
    for line in proc.stdout:
        out.append(line.rstrip())
        print(f"  | {line.rstrip()}", flush=True)
        if kill_on and kill_on in line:
            proc.kill()
            break
    proc.wait()
    return proc.returncode, "\n".join(out)


def make(index, settings, mapping, aliases=None):
    call("DELETE", f"/{index}", ok=(200, 404))
    body = {"settings": {"number_of_shards": 2, "number_of_replicas": 1, **settings}, "mappings": mapping}
    if aliases:
        body["aliases"] = aliases
    call("PUT", f"/{index}", body)


def load(docs):
    for start in range(0, docs, 2000):
        lines = []
        for i in range(start, min(docs, start + 2000)):
            routed = i % 10 == 0
            lines.append(json.dumps({"index": {"_index": SRC, "_id": f"d-{i}", **({"routing": "r1"} if routed else {})}}))
            lines.append(json.dumps({"n": i, "k": "even" if i % 2 == 0 else "odd", "t": f"Doc {i} TEXT"}))
        answer = call("POST", "/_bulk", "\n".join(lines) + "\n")
        if answer.get("errors"):
            fail(f"load failed: {[it for it in answer['items'] if it['index'].get('error')][:2]}")
    call("POST", f"/{SRC}/_refresh")


def refusals():
    cases = {
        "src-nosource": ({}, {"dynamic": "strict", "_source": {"enabled": False}, "properties": {"k": {"type": "keyword"}}},
                         "_source is disabled"),
        "src-sorted": ({"index.sort.field": "k"}, {"dynamic": "strict", "properties": {"k": {"type": "keyword"}}},
                       "an index sort"),
        "src-dynamic": ({}, {"properties": {"k": {"type": "keyword"}}}, "dynamic mapping at <root>"),
    }
    for index, (settings, mapping, reason) in cases.items():
        make(index, settings, mapping)
        code, out = switch(index)
        if code != 2 or reason not in out:
            fail(f"{index}: not refused with '{reason}': {code} {out[-400:]}")
        if call("GET", f"/{index}-hybrid", ok=(200, 404)).get(f"{index}-hybrid"):
            fail(f"{index}: a target was made")
        call("DELETE", f"/{index}")
    step(f"refused by name with nothing made: {', '.join(cases)}")


def rollback():
    code, out = switch(SRC, "--stop-before-flip")
    if code != 0 or "stopped before the flip" not in out:
        fail(f"stop before flip: {code} {out[-400:]}")
    code, out = switch(SRC, "--resume", "--stop-before-flip")
    if code != 0 or "is whole, not copied again" not in out:
        fail(f"a resume after a finished copy: {code} {out[-400:]}")
    code, out = switch(SRC, "--rollback")
    if code != 0:
        fail(f"rollback: {code} {out[-400:]}")
    if call("GET", f"/{TARGET}", ok=(200, 404)).get(TARGET):
        fail("the target is left after the rollback")
    call("POST", f"/{SRC}/_doc/rollback-probe", {"n": -1, "k": "probe", "t": "probe"})
    call("DELETE", f"/{SRC}/_doc/rollback-probe?refresh=true")
    step("stopped before the flip, resumed without copying again, rolled back: no target, source writable")


class Writer(threading.Thread):
    """Writes one document at a time through the write alias and keeps a ledger."""

    def __init__(self):
        super().__init__(daemon=True)
        self.acked, self.blocked, self.other, self.stop = [], [], [], False

    def run(self):
        i = 0
        while not self.stop:
            doc_id = f"w-{i}"
            i += 1
            try:
                status, answer = cluster.http("PUT", f"/orders-w/_doc/{doc_id}",
                                              {"n": i, "k": "writer", "t": "w"}, port=JAVA[1])
            except OSError as e:
                self.other.append((doc_id, str(e)))
                continue
            if status in (200, 201):
                self.acked.append((doc_id, answer.get("_index")))
            elif status == 403 and "cluster_block_exception" in json.dumps(answer):
                self.blocked.append(doc_id)
            else:
                self.other.append((doc_id, status, json.dumps(answer)[:300]))
            time.sleep(0.02)


def missing(ids):
    gone = []
    for start in range(0, len(ids), 500):
        docs = call("POST", "/orders-w/_mget", {"ids": ids[start:start + 500]})["docs"]
        gone += [d["_id"] for d in docs if not d.get("found")]
    return gone


def run(binary, docs, logs):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", URL], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    for index in (SRC, TARGET):
        call("DELETE", f"/{index}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-switch-")
    atexit.register(shutil.rmtree, root, True)
    member = Member(binary, "rust-1", 19310, root, logs)
    atexit.register(member.stop)
    wait("the member in _cat/nodes", lambda: "rust-1" in nodes(), 60)
    step("placement installed, member rust-1 (hybrid) joined")

    refusals()
    make(SRC, {"number_of_routing_shards": 8, "analysis": ANALYSIS}, MAPPING, {
        "orders-w": {"is_write_index": True},
        "orders-f": {"filter": {"term": {"k": "even"}}},
        "orders-r": {"index_routing": "r1", "search_routing": "r1"},
    })
    load(docs)
    even = call("GET", "/orders-f/_count")["count"]
    step(f"{SRC}: {docs} documents, 2 shards, 8 routing shards, 3 aliases; filtered alias counts {even}")
    rollback()

    writer = Writer()
    writer.start()
    time.sleep(1)
    code, out = switch(SRC, kill_on="reindex task")
    if "reindex task" not in out:
        fail(f"the first run did not reach the reindex: {code} {out[-400:]}")
    step("switch killed during the reindex")
    code, out = switch(SRC, "--resume")
    if code != 0 or "aliases moved" not in out:
        fail(f"resumed switch: {code} {out[-600:]}")
    time.sleep(3)
    writer.stop = True
    writer.join()
    if writer.other:
        fail(f"writes failed other than by the block: {writer.other[:3]}")
    after = [d for d, index in writer.acked if index == TARGET]
    if not writer.blocked or not after:
        fail(f"ledger: {len(writer.blocked)} blocked, {len(after)} written to the target")
    lost = missing([d for d, _ in writer.acked])
    if lost:
        fail(f"acknowledged writes not found: {len(lost)}, {lost[:5]}")
    step(f"writer: {len(writer.acked)} acknowledged (all found, {len(after)} after the flip), "
         f"{len(writer.blocked)} refused by the block, none failed otherwise")

    call("POST", f"/{TARGET}/_refresh")
    now = call("GET", "/orders-f/_count")["count"]
    if now != even:
        fail(f"filtered alias counts {now}, was {even}")
    routed = call("GET", "/orders-r/_doc/d-10")
    if not routed.get("found") or routed.get("_index") != TARGET:
        fail(f"routed get through the alias: {routed}")
    meta = call("GET", f"/_cluster/state/metadata/{TARGET}")["metadata"]["indices"][TARGET]
    if meta.get("routing_num_shards") != 8:
        fail(f"routing shards {meta.get('routing_num_shards')}")
    # A term query: `match` is not read from a Java coordinator's shard
    # request yet (docs/specs/stock-switch, "Not in slice 1").
    hits = call("POST", "/orders-w/_search", {"query": {"term": {"k": "even"}}, "size": 3,
                                       "track_total_hits": True})["hits"]
    if hits["total"]["value"] != even or hits["hits"][0]["_index"] != TARGET:
        fail(f"search through the alias: {json.dumps(hits)[:300]}")
    placed = call("GET", f"/_cat/shards/{TARGET}?h=prirep,node&format=json")
    if {r["node"] for r in placed} != {"rust-1"}:
        fail(f"target copies not on the member: {placed}")
    step(f"filtered alias counts {now}, routed get found, routing shards 8, term search through the alias "
         f"reaches {TARGET} on rust-1")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=20000)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-switch-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
