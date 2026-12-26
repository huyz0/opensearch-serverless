#!/usr/bin/env python3
"""Numeric `histogram` aggregations through a Java coordinator on a hybrid
index held by a Rust member, compared with the same requests on a stock
index (docs/specs/stock-shard-actions AC-12c).

  rig_histogram.py [--binary target/debug/oss-node] [--docs 500]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. One member joins; a
`hybrid` index (2 shards, both on the member) and a stock index (2 shards on
the Java nodes) get the same documents through a Java node; each histogram
request below is sent through a Java node to both and the `aggregations`
must be equal. The member is stopped at the end; `rig.py down` stops the
rest.
"""
import argparse
import atexit
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
from rig_lifecycle import INSTALL, JAVA, Member, call, fail, nodes, step, wait  # noqa: E402

HYBRID, STOCK = "histo-hybrid", "histo-stock"
MAPPING = {"properties": {"n": {"type": "long"}, "d": {"type": "double"}, "k": {"type": "keyword"},
                          "t": {"type": "date"}}}

REQUESTS = {
    "default": {"h": {"histogram": {"field": "n", "interval": 50}}},
    "fraction offset": {"h": {"histogram": {"field": "d", "interval": 2.5, "offset": 1.25}}},
    "min_doc_count and count order": {"h": {"histogram": {
        "field": "n", "interval": 7, "min_doc_count": 3, "order": {"_count": "desc"}}}},
    "key desc, keyed": {"h": {"histogram": {"field": "n", "interval": 100, "order": {"_key": "desc"},
                                            "keyed": True}}},
    "extended bounds": {"h": {"histogram": {"field": "n", "interval": 100,
                                            "extended_bounds": {"min": -300, "max": 900}}}},
    "hard bounds": {"h": {"histogram": {"field": "n", "interval": 25,
                                        "hard_bounds": {"min": 100, "max": 300}}}},
    "sub-aggregations": {"h": {"histogram": {"field": "n", "interval": 100}, "aggs": {
        "mx": {"max": {"field": "d"}}, "s": {"stats": {"field": "n"}},
        "k": {"terms": {"field": "k"}}}}},
    "named compound order": {"h": {"histogram": {
        "field": "n", "interval": 7, "order": [{"_count": "asc"}, {"_key": "desc"}]}}},
    "gaps filled with sub-aggregations": {"h": {"histogram": {
        "field": "n", "interval": 40, "extended_bounds": {"min": -400, "max": 1000}}, "aggs": {
        "mx": {"max": {"field": "d"}}, "c": {"value_count": {"field": "n"}}}}},
    "under terms": {"k": {"terms": {"field": "k"}, "aggs": {
        "h": {"histogram": {"field": "d", "interval": 10}}}}},
    "over a date field": {"h": {"histogram": {"field": "t", "interval": 86400000, "min_doc_count": 1}}},
    "with a query": {"h": {"histogram": {"field": "n", "interval": 10}}},
}
QUERIES = {"with a query": {"range": {"n": {"gte": 120, "lt": 260}}}}


def make(index, settings):
    call("DELETE", f"/{index}", ok=(200, 404))
    call("PUT", f"/{index}?wait_for_active_shards=0", {
        "settings": {"number_of_shards": 2, "index.refresh_interval": "1s", **settings},
        "mappings": MAPPING})
    def green():
        return call("GET", f"/_cluster/health/{index}?wait_for_status=green&timeout=10s",
                    ok=(200, 408)).get("status") == "green"
    if not wait(f"{index} green", lambda: green() or None, 90):
        fail(f"{index} not green")


def load(docs):
    lines = []
    for i in range(docs):
        doc = {"n": (i * 37) % 500 - 40, "d": ((i * 13) % 97) / 3.0, "k": f"k{i % 4}",
               "t": 1_700_000_000_000 + (i % 9) * 86_400_000}
        for index in (HYBRID, STOCK):
            lines.append(json.dumps({"index": {"_index": index, "_id": str(i)}}))
            lines.append(json.dumps(doc))
    answer = call("POST", "/_bulk?refresh=true", "\n".join(lines) + "\n")
    if answer.get("errors"):
        bad = [it for it in answer["items"] if it["index"].get("status") not in (200, 201)]
        fail(f"bulk errors: {bad[:3]}")


def run(binary, docs, logs):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    root = tempfile.mkdtemp(prefix="stock-histogram-")
    atexit.register(shutil.rmtree, root, True)
    member = Member(binary, "rust-1", 19310, root, logs)
    atexit.register(member.stop)
    wait("the member in _cat/nodes", lambda: "rust-1" in nodes(), 60)
    step("placement installed, member rust-1 (hybrid) joined")
    make(HYBRID, {"auto_expand_replicas": "0-all",
                  "index.routing.allocation.require.oss_storage_hybrid": "true"})
    make(STOCK, {"number_of_replicas": 0})
    placed = call("GET", f"/_cat/shards/{HYBRID}?h=node&format=json")
    if {r["node"] for r in placed} != {"rust-1"}:
        fail(f"{HYBRID} copies not on the member: {placed}")
    load(docs)
    counts = [call("GET", f"/{i}/_count")["count"] for i in (HYBRID, STOCK)]
    if counts != [docs, docs]:
        fail(f"counts {counts}")
    step(f"{docs} documents in {HYBRID} (2 shards on rust-1) and {STOCK} (2 shards on Java)")
    for name, aggs in REQUESTS.items():
        body = {"size": 0, "aggs": aggs}
        if name in QUERIES:
            body["query"] = QUERIES[name]
        got = {}
        for index in (HYBRID, STOCK):
            answer = call("POST", f"/{index}/_search", body)
            if answer["_shards"].get("failed"):
                fail(f"{name} on {index}: {json.dumps(answer['_shards'])[:800]}")
            got[index] = answer["aggregations"]
        if got[HYBRID] != got[STOCK]:
            fail(f"{name}: hybrid {json.dumps(got[HYBRID])[:600]} != stock {json.dumps(got[STOCK])[:600]}")
        buckets = got[STOCK].get("h", got[STOCK].get("k", {})).get("buckets", [])
        step(f"{name}: equal ({len(buckets)} top buckets)")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=500)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-histogram-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
