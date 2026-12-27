#!/usr/bin/env python3
"""Writes, reads and searches through a Java coordinator on a hybrid index
held by a Rust member, compared with the same requests on a stock index
(docs/specs/stock-shard-actions).

  rig_compare.py [--binary target/debug/oss-node] [--docs 400] [--count]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. One member joins; a
`hybrid` index (2 shards, both on the member) and a stock index (2 shards on
the Java nodes) take the same `_bulk` through a Java node, and every request
below is sent through a Java node to both. Statuses and answers are
compared after masking what differs by design: `_shards.total` and
`_shards.successful` of a write or a refresh (the hybrid index has no
replica phase), the index name and uuid (each must be there on both
sides), `took`, and `_seq_no` and `_primary_term`, in answers and in the
words of a conflict (the writer's own). Scores are compared to six
significant digits. With `--count` the member's bucket is on RustFS behind
the bench's counting proxy, and its store requests are counted per phase
and checked against the serverless budget rows (`rig_count.py`). The
member is stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import contextlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
import cluster  # noqa: E402
from rig_lifecycle import INSTALL, JAVA, Member, call, fail, nodes, step, wait  # noqa: E402

HYBRID, STOCK = "compare-hybrid", "compare-stock"
MAPPING = {"properties": {
    "n": {"type": "long"}, "d": {"type": "double"}, "k": {"type": "keyword"},
    "t": {"type": "date"}, "msg": {"type": "text"}, "b": {"type": "boolean"}}}
WORDS = ["alpha", "beta", "gamma", "delta", "error", "warning", "disk", "network", "timeout",
         "retry"]

SEARCHES = {
    "match_all": {"query": {"match_all": {}}, "size": 0},
    "term on keyword": {"query": {"term": {"k": "k2"}}, "size": 20},
    "range": {"query": {"range": {"n": {"gte": 100, "lt": 200}}}, "size": 20},
    "match on text": {"query": {"match": {"msg": "error disk"}}, "size": 10},
    "bool must filter": {"query": {"bool": {
        "must": [{"match": {"msg": "network"}}],
        "filter": [{"term": {"k": "k1"}}, {"range": {"n": {"gte": 0}}}]}}, "size": 10},
    "bool should": {"query": {"bool": {"should": [
        {"term": {"k": "k0"}}, {"term": {"k": "k3"}}]}}, "size": 10},
    "ids": {"query": {"ids": {"values": ["1", "7", "99", "nope"]}}, "size": 10},
    "exists": {"query": {"exists": {"field": "b"}}, "size": 3},
    "from and size": {"query": {"match": {"msg": "alpha"}}, "from": 5, "size": 5},
    "source filter": {"query": {"term": {"k": "k1"}}, "size": 3, "_source": ["n", "k"]},
    "metrics": {"size": 0, "aggs": {
        "mn": {"min": {"field": "n"}}, "mx": {"max": {"field": "d"}}, "s": {"sum": {"field": "n"}},
        "a": {"avg": {"field": "d"}}, "c": {"value_count": {"field": "k"}},
        "st": {"stats": {"field": "n"}}}},
    "terms with sub": {"size": 0, "aggs": {"k": {"terms": {"field": "k"}, "aggs": {
        "a": {"avg": {"field": "n"}}}}}},
    "date_histogram": {"size": 0, "aggs": {"t": {"date_histogram": {
        "field": "t", "calendar_interval": "day", "min_doc_count": 1}}}},
    "cardinality": {"size": 0, "aggs": {"u": {"cardinality": {"field": "n"}}}},
    "aggs under a query": {"size": 0, "query": {"match": {"msg": "timeout"}},
                           "aggs": {"k": {"terms": {"field": "k"}}}},
}


# Refused by name on the hybrid index, answered by the stock one.
REFUSED = {
    "sort by a field": ({"query": {"match_all": {}}, "sort": [{"n": "asc"}]},
                        "sorting by a field or ascending score"),
}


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


def doc(i):
    words = [WORDS[(i * p) % len(WORDS)] for p in (1, 3, 7) if (i + p) % 4]
    return {"n": (i * 37) % 500 - 40, "d": ((i * 13) % 97) / 3.0, "k": f"k{i % 4}",
            "t": 1_700_000_000_000 + (i % 9) * 86_400_000, "msg": " ".join(words) or "empty",
            **({"b": i % 2 == 0} if i % 5 == 0 else {})}


def strip(value):
    """`value` without what differs by design."""
    if isinstance(value, dict):
        out = {}
        for key, v in value.items():
            if key in ("took", "_seq_no", "_primary_term"):
                continue
            if key in ("_index", "index", "index_uuid"):
                out[key] = "*"
                continue
            if key == "_shards" and isinstance(v, dict) and "failed" in v and "skipped" not in v:
                out[key] = {"failed": v["failed"]}
                continue
            if key in ("_score", "max_score") and isinstance(v, float):
                out[key] = float(f"{v:.6g}")
                continue
            out[key] = strip(v)
        return out
    if isinstance(value, (list, tuple)):
        return [strip(v) for v in value]
    if isinstance(value, str):
        return re.sub(r"current document has seqNo \[\d+\] and primary term \[\d+\]",
                      "current document has seqNo [*] and primary term [*]", value)
    return value


def same(what, hybrid, stock):
    a, b = strip(hybrid), strip(stock)
    if a != b:
        fail(f"{what}:\n  hybrid {json.dumps(a, sort_keys=True)[:1500]}\n"
             f"  stock  {json.dumps(b, sort_keys=True)[:1500]}")


def both(method, path, body=None):
    """The statuses and answers of `path` on each index, `{}` standing for
    the index."""
    return [cluster.http(method, path.format(i), body, port=JAVA[0]) for i in (HYBRID, STOCK)]


def bulk(lines_of):
    answers = []
    for index in (HYBRID, STOCK):
        lines = []
        for action, body in lines_of():
            (op, meta), = action.items()
            lines.append(json.dumps({op: {**meta, "_index": index}}))
            if body is not None:
                lines.append(json.dumps(body))
        answers.append(cluster.http("POST", "/_bulk?refresh=wait_for", "\n".join(lines) + "\n",
                                    port=JAVA[0]))
    return answers


def run(binary, docs, logs, meter):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    root = tempfile.mkdtemp(prefix="stock-compare-")
    atexit.register(shutil.rmtree, root, True)
    member = Member(binary, "rust-1", 19310, root, logs, meter.env() if meter else None)
    atexit.register(member.stop)
    wait("the member in _cat/nodes", lambda: "rust-1" in nodes(), 60)
    step("placement installed, member rust-1 (hybrid) joined")
    make(HYBRID, {"auto_expand_replicas": "0-all",
                  "index.routing.allocation.require.oss_storage_hybrid": "true"})
    make(STOCK, {"number_of_replicas": 0})
    placed = call("GET", f"/_cat/shards/{HYBRID}?h=node&format=json")
    if {r["node"] for r in placed} != {"rust-1"}:
        fail(f"{HYBRID} copies not on the member: {placed}")

    phase = meter.phase if meter else (lambda _: contextlib.nullcontext())
    if meter:
        meter.settle()
        meter.idle(10)
    with phase("a bulk of new documents"):
        first = bulk(lambda: (({"index": {"_id": str(i)}}, doc(i)) for i in range(docs)))
    same("a bulk of new documents", *first)
    step(f"_bulk of {docs} index items: equal answers")
    with phase("a next bulk"):
        second = bulk(lambda: [
            ({"index": {"_id": "1"}}, {**doc(1), "n": 1}),
            ({"create": {"_id": "2"}}, doc(2)),
            ({"create": {"_id": "fresh"}}, doc(9999)),
            ({"delete": {"_id": "3"}}, None),
            ({"delete": {"_id": "absent"}}, None),
            ({"index": {"_id": "4", "if_seq_no": 100000, "if_primary_term": 1}}, doc(4)),
        ])
    same("a bulk of overwrite, create conflicts and deletes", *second)
    step("_bulk with an overwrite, create conflicts, deletes, a seq-no conflict: equal answers")

    if meter:
        meter.settle(quiet_s=2)
    with phase("gets and an mget"):
        for i in ("1", "2", "3", "fresh", "absent", "17"):
            same(f"GET _doc/{i}", *both("GET", "/{}/_doc/" + i))
        same("GET _doc with _source filter", *both("GET", "/{}/_doc/17?_source_includes=n,k"))
        step("GET _doc (found, overwritten, deleted, absent, filtered): equal answers")
        same("_mget", *both("POST", "/{}/_mget", {"ids": ["1", "3", "5", "absent", "fresh"]}))
        step("_mget: equal answers")
    with phase("a count, the first search of the shards"):
        same("_count", *both("GET", "/{}/_count"))
    for name, body in SEARCHES.items():
        with phase(f"search {name}"):
            hybrid, stock = both("POST", "/{}/_search", body)
        if hybrid[1].get("_shards", {}).get("failed"):
            fail(f"{name} on {HYBRID}: {json.dumps(hybrid[1])[:800]}")
        same(f"search {name}", hybrid, stock)
        if meter:
            # The same search again: what its first run read is held.
            with phase(f"warm search {name}"):
                again = call("POST", f"/{HYBRID}/_search", body)
            same(f"search {name} again", (200, again), hybrid)
        step(f"search {name}: equal ({stock[1]['hits']['total']['value']} hits)")
    with phase("refused searches"):
        for name, (body, words) in REFUSED.items():
            status, answer = cluster.http("POST", f"/{HYBRID}/_search", body, port=JAVA[0])
            if status != 400 or words not in json.dumps(answer):
                fail(f"{name} on {HYBRID}: {status} {json.dumps(answer)[:400]}")
            call("POST", f"/{STOCK}/_search", body)
            step(f"search {name}: refused by name on {HYBRID}, answered on {STOCK}")
    with phase("a refresh"):
        same("_refresh", *both("POST", "/{}/_refresh"))
    with phase("index stats"):
        docs_stats = [call("GET", f"/{i}/_stats/docs")["_all"]["primaries"]["docs"]["count"]
                      for i in (HYBRID, STOCK)]
    if docs_stats[0] != docs_stats[1]:
        fail(f"_stats docs.count hybrid {docs_stats[0]} != stock {docs_stats[1]}")
    step(f"_refresh and _stats docs count: equal ({docs_stats[1]})")
    if meter:
        # The passes a write leaves behind (the shared packs' collector, each
        # slept shard's head given back) are counted, then an idle member
        # holding a written, published index asks nothing, its lease renewals
        # apart.
        with meter.phase("the passes after the writes"):
            meter.settle(quiet_s=40, deadline_s=600)
        meter.idle(60)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=400)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-compare-logs-"))
    parser.add_argument("--count", action="store_true",
                        help="put the member's bucket on RustFS and count its requests per phase")
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    meter = None
    if args.count:
        import rig_count
        meter = rig_count.Meter(ROOT / "target" / "stock-rig" / "rustfs-dist")
        atexit.register(meter.stop)
    run(args.binary, args.docs, args.logs, meter)
    if meter:
        meter.report()
        wrong = meter.check(SEARCHES)
        if wrong:
            fail("store requests differ from the budget rows: " + "; ".join(wrong))
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
