#!/usr/bin/env python3
"""Searches sorted by fields on a `hybrid` index held by Rust members,
through a Java 3.10.0 coordinator, against the same searches on a stock
index with the same documents (docs/specs/stock-shard-actions, AC-19b).

  rig_sort.py [--binary target/debug/oss-node]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. It checks, printing each
step:

- two members join and a two-shard `hybrid` index goes green on them, beside
  a two-shard stock index with the same mapping and documents (every field
  type the sort serves, values missing and multi-valued);
- for each sort (long, integer, short, boolean, keyword, date, double,
  float, half_float, scaled_float, ip, `_score` both ways, `_doc` excepted,
  `missing`, `mode`, `numeric_type`, `unmapped_type`, `from`, a query), the
  response through a Java node is the stock index's, byte for byte, once
  `took` and the index name are left out;
- a search over the stock and the hybrid index at once merges their shards:
  the sort values, in order, are those of the same search over two stock
  indices.

The members are stopped at the end; `rig.py down` stops the rest.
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
from rig_lifecycle import INSTALL, JAVA, MEMBERS, Member, call, fail, health, nodes, step, wait  # noqa: E402

STOCK, STOCK_B, HYBRID = "sort-stock", "sort-stock-b", "sort-hybrid"
DOCS = 60
MAPPING = {"dynamic": "strict", "properties": {
    "u": {"type": "long"}, "n": {"type": "long"}, "i": {"type": "integer"}, "s": {"type": "short"},
    "b": {"type": "boolean"}, "k": {"type": "keyword"}, "d": {"type": "date"},
    "x": {"type": "double"}, "f": {"type": "float"}, "h": {"type": "half_float"},
    "sf": {"type": "scaled_float", "scaling_factor": 100}, "ip": {"type": "ip"}}}

SORTS = [
    [{"n": "asc"}], [{"n": "desc"}], [{"i": "asc"}], [{"s": "desc"}],
    [{"b": "asc"}], [{"b": "desc"}], [{"k": "asc"}], [{"k": "desc"}],
    [{"k": {"order": "desc", "missing": "_first"}}], [{"k": {"order": "asc", "missing": "_first"}}],
    [{"d": "desc"}], [{"d": "asc"}], [{"x": "asc"}], [{"x": "desc"}], [{"f": "desc"}], [{"f": "asc"}],
    [{"h": "asc"}], [{"h": "desc"}], [{"sf": "desc"}], [{"sf": "asc"}], [{"ip": "asc"}], [{"ip": "desc"}],
    [{"_score": "asc"}], [{"_score": "desc"}, {"n": "asc"}], [{"_score": "asc"}, {"k": "desc"}],
    [{"n": {"order": "asc", "mode": "max"}}], [{"n": {"order": "desc", "mode": "min"}}],
    [{"n": {"order": "asc", "missing": 5}}], [{"x": {"order": "desc", "missing": "_first"}}],
    [{"i": {"order": "asc", "numeric_type": "double"}}], [{"i": {"order": "desc", "numeric_type": "long"}}],
    [{"nope": {"order": "asc", "unmapped_type": "long"}}], [{"nope": {"unmapped_type": "keyword"}}],
    [{"b": "desc"}, {"k": "asc"}, {"d": "desc"}],
    [{"b": {"order": "asc", "numeric_type": "long"}}], [{"nope": {"order": "desc", "unmapped_type": "boolean"}}],
    [{"n": {"order": "asc", "mode": "avg"}}], [{"n": {"order": "desc", "mode": "sum"}}],
    [{"d": {"order": "asc", "numeric_type": "long"}}], [{"h": {"order": "desc", "missing": "_first"}}],
    [{"sf": {"order": "asc", "missing": 3}}],
]


def doc(i):
    """Document `i`: every field set, some left out, `n` and `k` multi-valued
    for some; values repeat so later keys and `u` break ties."""
    body = {"u": i, "n": (i * 7) % 23, "i": (i % 9) - 4, "s": (i % 5) * 100, "b": i % 3 == 0,
            "k": f"k{i % 6}", "d": 1_577_836_800_000 + (i % 8) * 86_400_000, "x": (i % 7) / 3,
            "f": (i % 4) / 8 - 0.3, "h": (i % 6) / 4, "sf": (i % 11) * 1.237, "ip": f"10.0.{i % 4}.{i % 13}"}
    if i % 7 == 3:
        for field in ("n", "k", "d", "x", "f", "h", "sf", "ip", "b", "i"):
            body.pop(field)
    if i % 11 == 5:
        body["n"] = [i, i + 100, 1]
        body["k"] = ["zz", "a0"]
    return body


def make(index, hybrid):
    call("DELETE", f"/{index}", ok=(200, 404))
    settings = {"number_of_shards": 2, "number_of_replicas": 0, "index.refresh_interval": "1s"}
    if hybrid:
        settings.update({"auto_expand_replicas": "0-all", "index.unassigned.node_left.delayed_timeout": "0",
                         "index.routing.allocation.require.oss_storage_hybrid": "true"})
        del settings["number_of_replicas"]
    call("PUT", f"/{index}?wait_for_active_shards=0", {"settings": settings, "mappings": MAPPING})
    status, answer = health(index, "green", 60)
    if status != "green":
        fail(f"{index} {status}: {json.dumps(answer)[:600]}")
    lines = []
    for i in range(DOCS):
        lines.append(json.dumps({"index": {"_index": index, "_id": f"d-{i}"}}))
        lines.append(json.dumps(doc(i)))
    answer = call("POST", "/_bulk?refresh=true", "\n".join(lines) + "\n")
    if answer.get("errors"):
        fail(f"bulk into {index}: {json.dumps(answer)[:600]}")
    call("POST", f"/{index}/_refresh")


def search(index, body):
    answer = call("POST", f"/{index}/_search", body, ok=(200, 400, 500))
    answer.pop("took", None)
    for hit in answer.get("hits", {}).get("hits", []):
        hit.pop("_index", None)
    return json.dumps(answer, sort_keys=True)


def bodies():
    for sort in SORTS:
        # `u` is unique: the order of ties is the shards' and docs', which differ.
        yield {"size": 25, "sort": sort + [{"u": "asc"}]}
    yield {"size": 10, "from": 5, "sort": [{"k": "asc"}, {"u": "desc"}]}
    yield {"size": 10, "query": {"range": {"u": {"gte": 10, "lt": 40}}}, "sort": [{"d": "desc"}, {"u": "asc"}]}
    yield {"size": 10, "query": {"term": {"k": "k2"}}, "sort": [{"x": "desc"}, {"u": "asc"}]}
    yield {"size": 0, "sort": [{"n": "asc"}]}
    yield {"size": 5, "track_total_hits": True, "sort": [{"f": "asc"}, {"u": "asc"}]}


def skipped_by_stock(body, hybrid):
    """Whether the stock index's own search of every hit, cut to `body`'s
    window, answers what the hybrid index answered: the stock shard then
    skipped competitive hits in the smaller search."""
    whole = dict(body, size=DOCS, **{"from": 0})
    answer = json.loads(search(STOCK, whole))
    start = body.get("from", 0)
    answer["hits"]["hits"] = answer["hits"]["hits"][start:start + body.get("size", 10)]
    return json.dumps(answer, sort_keys=True) == hybrid


def sort_values(index, body):
    answer = call("POST", f"/{index}/_search", body)
    return [hit.get("sort") for hit in answer["hits"]["hits"]], answer["_shards"]


def failed_on(shards, index=None):
    """The failed shards' (index, shard, reason type), of `index` alone when named."""
    return sorted((f.get("index"), f.get("shard"), f.get("reason", {}).get("type"))
                  for f in shards.get("failures", []) if index is None or f.get("index") == index)


def run(binary, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    root = tempfile.mkdtemp(prefix="stock-sort-")
    atexit.register(shutil.rmtree, root, True)
    members = {name: Member(binary, name, p, root, log_dir) for name, p in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("both members in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 60)
    step("members joined")
    make(STOCK, False)
    make(STOCK_B, False)
    make(HYBRID, True)
    count = call("GET", f"/{HYBRID}/_count")["count"]
    if count != DOCS:
        fail(f"{HYBRID} counts {count}")
    step(f"{STOCK}, {STOCK_B} and {HYBRID} hold {DOCS} documents each")

    failed, known = 0, []
    for body in bodies():
        want, got = search(STOCK, body), search(HYBRID, body)
        if want != got and skipped_by_stock(body, got):
            known.append(body)
            print(f"stock skips hits: {json.dumps(body)} (its own search of every hit, cut "
                  "to the same size, answers what the hybrid index answers)", flush=True)
        elif want != got:
            failed += 1
            print(f"DIFF {json.dumps(body)}\n  stock:  {want[:1500]}\n  hybrid: {got[:1500]}", flush=True)
        else:
            step(f"equal: {json.dumps(body)}")
    if failed:
        fail(f"{failed} sorted searches differ")

    mixed = 0
    for body in bodies():
        if body.get("size") == 0:
            continue
        want, stock_shards = sort_values(f"{STOCK},{STOCK_B}", body)
        got, shards = sort_values(f"{STOCK},{HYBRID}", body)
        if stock_shards.get("failed") and failed_on(shards) == failed_on(stock_shards, STOCK):
            # Stock 3.10.0 fails `mode: avg` and `sum` over two indices on its
            # own: the stock index's shards fail the same way beside the hybrid one.
            print(f"stock fails the search over two stock indices too: {json.dumps(body)} "
                  f"{failed_on(stock_shards)}", flush=True)
        elif not shards.get("failed") and want != got and body in known:
            print(f"stock skips hits in the mixed search too: {json.dumps(body)}", flush=True)
        elif shards.get("failed") or want != got:
            mixed += 1
            print(f"MIXED DIFF {json.dumps(body)} {shards}\n  stock+stock:  {want}\n  stock+hybrid: {got}", flush=True)
    if mixed:
        fail(f"{mixed} mixed searches differ")
    step("a search over a stock and the hybrid index merges as over two stock indices")
    print(f"PASS ({len(known)} searches where the stock index skips hits)", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-sort-logs-"))
    args = parser.parse_args()
    Path(args.logs).mkdir(parents=True, exist_ok=True)
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.logs)


if __name__ == "__main__":
    main()
