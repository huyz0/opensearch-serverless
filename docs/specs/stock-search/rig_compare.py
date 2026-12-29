"""Search and get on a stock shard held by Rust answer as the same shard on Java (docs/specs/stock-search).

With `rig.py up --nodes 2` running, starts a Rust member holding stock shards
and builds one index whose shard 0 has a copy on `stock-1` and a copy on the
Rust member, in each direction (Java primary with a Rust replica, Rust
primary with a Java replica). Then every query, aggregation, get and mget of
a fixed set runs twice, pinned by `preference=_only_nodes:` to each copy, and
the two answers must be equal: totals, hits (ids, sources, scores within a
float's rounding), sort values, aggregations, documents with their
`_seq_no`, `_version` and `_primary_term`. Exits 1 on any difference.

    python3 docs/specs/stock-search/rig_compare.py [--binary target/debug/oss-node]
"""
import argparse
import json
import math
import random
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-recovery-source"))
import rig_replicas as rig  # noqa: E402

JAVA_NODE = rig.JAVA_NODE
RUST = rig.RUST
DOCS = 3_000
TAGS = ["red", "green", "blue", "amber", "violet"]
WORDS = ["quick", "brown", "fox", "lazy", "dog", "jumps", "over", "river", "stone", "cloud"]

MAPPING = {
    "properties": {
        "n": {"type": "long"},
        "price": {"type": "double"},
        "tag": {"type": "keyword"},
        "body": {"type": "text"},
        "at": {"type": "date"},
        "flag": {"type": "boolean"},
    }
}


def documents():
    """The fixed corpus: the same documents every run."""
    rng = random.Random(7)
    for i in range(DOCS):
        doc = {
            "n": i,
            "price": round(rng.uniform(1, 500), 2),
            "tag": TAGS[i % len(TAGS)],
            "body": " ".join(rng.choice(WORDS) for _ in range(rng.randint(3, 12))),
            "at": f"2026-{1 + i % 12:02d}-{1 + i % 28:02d}T{i % 24:02d}:00:00Z",
            "flag": i % 3 == 0,
        }
        if i % 11 == 0:
            del doc["price"]
        yield str(i), doc


def load(index):
    docs = list(documents())
    for at in range(0, len(docs), 500):
        lines = []
        for id_, doc in docs[at:at + 500]:
            lines.append(json.dumps({"index": {"_index": index, "_id": id_}}))
            lines.append(json.dumps(doc))
        answer = rig.call("POST", "/_bulk", "\n".join(lines) + "\n", ndjson=True)
        if answer.get("errors"):
            raise RuntimeError(f"bulk into {index}: {answer['items'][:2]}")
    # Updates and deletes, so the copies carry soft deletes and versions.
    lines = []
    for i in range(0, DOCS, 97):
        lines.append(json.dumps({"index": {"_index": index, "_id": str(i)}}))
        lines.append(json.dumps({"n": i, "tag": "updated", "body": "updated fox", "price": 1.5}))
    for i in range(5, DOCS, 131):
        lines.append(json.dumps({"delete": {"_index": index, "_id": str(i)}}))
    answer = rig.call("POST", "/_bulk", "\n".join(lines) + "\n", ndjson=True)
    if answer.get("errors"):
        raise RuntimeError(f"updates into {index}: {answer['items'][:2]}")
    rig.call("POST", f"/{index}/_refresh")


SEARCHES = {
    "match_all": {"query": {"match_all": {}}, "size": 0, "track_total_hits": True},
    "term keyword": {"query": {"term": {"tag": "green"}}, "size": 1000, "sort": [{"n": "asc"}]},
    "terms": {"query": {"terms": {"tag": ["red", "updated"]}}, "size": 50, "sort": [{"n": "desc"}]},
    "range long": {"query": {"range": {"n": {"gte": 100, "lt": 400}}}, "size": 400, "sort": ["n"]},
    "range date": {"query": {"range": {"at": {"gte": "2026-03-01", "lt": "2026-05-01"}}}, "size": 0, "track_total_hits": True},
    "ids": {"query": {"ids": {"values": ["1", "2", "5", "97", "999", "nope"]}}, "size": 10, "sort": ["n"]},
    "exists": {"query": {"exists": {"field": "price"}}, "size": 0, "track_total_hits": True},
    "bool": {"query": {"bool": {
        "must": [{"term": {"flag": True}}],
        "filter": [{"range": {"price": {"gte": 50}}}],
        "must_not": [{"term": {"tag": "blue"}}],
    }}, "size": 100, "sort": [{"price": "desc"}, {"n": "asc"}]},
    "match scored": {"query": {"match": {"body": "fox river"}}, "size": 3000},
    "match and": {"query": {"match": {"body": {"query": "lazy dog", "operator": "and"}}}, "size": 0, "track_total_hits": True},
    "from size": {"query": {"match_all": {}}, "from": 30, "size": 10, "sort": [{"n": "asc"}]},
    "source filter": {"query": {"term": {"tag": "amber"}}, "size": 5, "sort": ["n"], "_source": ["n", "tag"]},
    "aggs terms": {"size": 0, "aggs": {"tags": {"terms": {"field": "tag", "size": 10}}}},
    "aggs metrics": {"size": 0, "aggs": {
        "avg": {"avg": {"field": "price"}}, "max": {"max": {"field": "n"}},
        "min": {"min": {"field": "price"}}, "sum": {"sum": {"field": "n"}},
        "count": {"value_count": {"field": "price"}},
    }},
    "aggs histogram": {"size": 0, "aggs": {"h": {"histogram": {"field": "price", "interval": 100}}}},
    "aggs date histogram": {"size": 0, "aggs": {"months": {"date_histogram": {"field": "at", "calendar_interval": "month"}}}},
    "aggs nested terms": {"size": 0, "query": {"range": {"n": {"lt": 1000}}}, "aggs": {
        "tags": {"terms": {"field": "tag"}, "aggs": {"avg": {"avg": {"field": "price"}}}},
    }},
}


def close(a, b):
    if isinstance(a, float) or isinstance(b, float):
        if a is None or b is None:
            return a == b
        return math.isclose(a, b, rel_tol=1e-5, abs_tol=1e-9)
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(close(a[k], b[k]) for k in a)
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(close(x, y) for x, y in zip(a, b))
    return a == b


def shape(answer):
    """What must be equal of a search answer: shards, totals, hits and aggregations."""
    hits = answer["hits"]
    rows = [
        {"_id": h["_id"], "_score": h.get("_score"), "_source": h.get("_source"), "sort": h.get("sort")}
        for h in hits["hits"]
    ]
    if rows and all(r["sort"] is None for r in rows):
        # By score alone: best first, then hits of one score may come in
        # either copy's document order, so they are compared as a set per
        # score. Every match is in the window, so no tie is cut.
        scores = [r["_score"] or 0 for r in rows]
        if any(a < b for a, b in zip(scores, scores[1:])):
            raise AssertionError(f"hits not best first: {scores[:20]}")
        rows.sort(key=lambda r: (-(r["_score"] or 0), r["_id"]))
    return {
        "failed": answer["_shards"]["failed"],
        "total": hits.get("total"),
        "max_score": hits.get("max_score"),
        "hits": rows,
        "aggregations": answer.get("aggregations"),
    }


def compare(index):
    """Every search, get and mget pinned to each copy; the differences, by name."""
    bad = []
    pin = {node: f"preference=_only_nodes:{node}" for node in (JAVA_NODE, RUST)}
    for name, body in SEARCHES.items():
        answers = {node: shape(rig.call("POST", f"/{index}/_search?{p}", body)) for node, p in pin.items()}
        java, rust = answers[JAVA_NODE], answers[RUST]
        if java["failed"] or not close(java, rust):
            bad.append(f"search [{name}]: java {json.dumps(java)[:600]} rust {json.dumps(rust)[:600]}")
    for id_ in ["0", "1", "5", "97", "194", "2999", "missing"]:
        for realtime in ("true", "false"):
            answers = {}
            for node, p in pin.items():
                try:
                    answers[node] = rig.call("GET", f"/{index}/_doc/{id_}?{p}&realtime={realtime}")
                except RuntimeError as e:
                    answers[node] = str(e).replace(node, "<node>")
            if answers[JAVA_NODE] != answers[RUST]:
                bad.append(f"get [{id_}] realtime={realtime}: java {answers[JAVA_NODE]} rust {answers[RUST]}")
    ids = {"ids": ["3", "4", "5", "194", "missing"]}
    answers = {node: rig.call("POST", f"/{index}/_mget?{p}", ids) for node, p in pin.items()}
    if answers[JAVA_NODE] != answers[RUST]:
        bad.append(f"mget: java {answers[JAVA_NODE]} rust {answers[RUST]}")
    return bad


def case(index, primary, replica):
    rig.call("PUT", f"/{index}", {
        "settings": {
            "number_of_shards": 1,
            "number_of_replicas": 0,
            "index.routing.allocation.require._name": primary,
            "index.translog.durability": "request",
            "index.refresh_interval": "-1",
        },
        "mappings": MAPPING,
    })
    rig.wait(f"{index} primary on {primary}", lambda: rig.copies(index) == [(primary, True, "STARTED")])
    load(index)
    rig.add_replica(index, primary, replica)
    rig.call("POST", f"/{index}/_refresh")
    bad = compare(index)
    if bad:
        raise AssertionError(f"{index}: {len(bad)} differences:\n  " + "\n  ".join(bad))
    return f"{index}: {len(SEARCHES)} searches, 14 gets and an mget answer alike on {primary} (primary) and {replica} (replica)"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    p.add_argument("--keep", action="store_true", help="leave the indices and member log behind")
    args = p.parse_args()
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-compare-"))
    proc, lines = rig.member(args.binary, root)
    failed = False
    indices = {"rig-compare-java-primary": (JAVA_NODE, RUST), "rig-compare-rust-primary": (RUST, JAVA_NODE)}
    try:
        rig.wait("the Rust member to join", lambda: RUST in {n["name"] for n in rig.call("GET", "/_nodes")["nodes"].values()}, 120)
        for index, (primary, replica) in indices.items():
            try:
                print("PASS", case(index, primary, replica), flush=True)
            except (RuntimeError, AssertionError) as e:
                failed = True
                print("FAIL", index, e, flush=True)
    finally:
        if not args.keep:
            for index in indices:
                try:
                    rig.call("DELETE", f"/{index}")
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
            shutil.rmtree(root, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
