#!/usr/bin/env python3
"""AC-1 rig check: reads of a hybrid index through a Rust member against a stock index through Java.

  rig_compare.py [--binary target/debug/oss-node] [--docs 200]

Needs a 3-node rig that is up (`scripts/stock-rig/rig.py up --nodes 3`) and the
node binary built with every feature. It installs placement, starts two members
serving `hybrid,ebs` over one fs object store (the first serving HTTP), creates
`cmp-hybrid` through the member and `cmp-stock` through a Java node with the same
mappings and two shards, writes the same documents to both by `_bulk` through the
member, and sends each read below four ways: the hybrid index through the member
and through a Java node, the stock index through the member and through a Java
node. Answers are compared after dropping `took` (and the node of a failed shard)
and naming both indices `cmp`:

- hybrid through the member equals hybrid through Java (the forward is exact);
- hybrid equals stock, request by request, except where a difference is one the
  specs name (`--allow` lists them; each is printed with both bodies).

It prints one line per request and fails on any difference not allowed.
Members are stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import json
import random
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import rig_create as rc  # noqa: E402

HYBRID, STOCK = "cmp-hybrid", "cmp-stock"
MAPPINGS = {"properties": {
    "title": {"type": "text"},
    "tag": {"type": "keyword"},
    "n": {"type": "long"},
    "price": {"type": "double"},
    "at": {"type": "date"},
}}
WORDS = ["river", "stone", "light", "cloud", "north", "amber", "quiet", "storm", "field", "glass"]


def docs(count, seed=7):
    rnd = random.Random(seed)
    for i in range(count):
        yield str(i), {
            "title": " ".join(rnd.choice(WORDS) for _ in range(rnd.randint(2, 8))),
            "tag": rnd.choice(["a", "b", "c", "d"]),
            "n": rnd.randint(0, 1000),
            "price": round(rnd.uniform(1, 100), 2),
            "at": f"2026-12-{rnd.randint(1, 28):02d}T{rnd.randint(0, 23):02d}:00:00Z",
        }


READS = [
    ("get", "GET", "/{i}/_doc/7", None),
    ("get missing", "GET", "/{i}/_doc/nope", None),
    ("mget", "POST", "/{i}/_mget", {"ids": ["1", "2", "3", "nope", "150"]}),
    ("match_all", "POST", "/{i}/_search", {"query": {"match_all": {}}, "size": 5}),
    ("match", "POST", "/{i}/_search", {"query": {"match": {"title": "river storm"}}, "size": 10}),
    ("scored term", "POST", "/{i}/_search", {"query": {"term": {"title": "river"}}, "size": 10}),
    ("scored bool should", "POST", "/{i}/_search",
     {"query": {"bool": {"should": [{"term": {"title": "storm"}}, {"term": {"title": "amber"}}],
                         "filter": {"range": {"price": {"lt": 60}}}}}, "size": 10}),
    ("bool filter", "POST", "/{i}/_search",
     {"query": {"bool": {"must": {"match": {"title": "light"}}, "filter": {"term": {"tag": "b"}}}}, "size": 10}),
    ("range count", "POST", "/{i}/_count", {"query": {"range": {"n": {"gte": 100, "lt": 600}}}}),
    ("size 0 total", "POST", "/{i}/_search", {"size": 0, "track_total_hits": True, "query": {"term": {"tag": "a"}}}),
    ("metric aggs", "POST", "/{i}/_search", {"size": 0, "aggs": {
        "min": {"min": {"field": "n"}}, "max": {"max": {"field": "price"}}, "sum": {"sum": {"field": "n"}},
        "avg": {"avg": {"field": "price"}}, "stats": {"stats": {"field": "n"}},
        "count": {"value_count": {"field": "tag"}}, "first": {"min": {"field": "at"}}}}),
    ("terms agg", "POST", "/{i}/_search", {"size": 0, "aggs": {"tags": {"terms": {"field": "tag"},
                                            "aggs": {"avg_n": {"avg": {"field": "n"}}}}}}),
    ("histogram", "POST", "/{i}/_search", {"size": 0, "aggs": {"h": {"histogram": {"field": "n", "interval": 250}}}}),
    ("date histogram", "POST", "/{i}/_search",
     {"size": 0, "aggs": {"d": {"date_histogram": {"field": "at", "calendar_interval": "week"}}}}),
    ("range agg", "POST", "/{i}/_search",
     {"size": 0, "aggs": {"r": {"range": {"field": "price", "ranges": [{"to": 25}, {"from": 25, "to": 75}, {"from": 75}]}}}}),
    ("cardinality", "POST", "/{i}/_search", {"size": 0, "aggs": {"c": {"cardinality": {"field": "tag"}}}}),
    ("sort by field", "POST", "/{i}/_search", {"query": {"match_all": {}}, "sort": [{"n": "desc"}], "size": 5}),
    ("from and size", "POST", "/{i}/_search", {"query": {"match": {"title": "cloud"}}, "from": 3, "size": 4}),
]


def normal(index, answer):
    """The answer with `took` dropped and the index's name written `cmp`."""
    text = json.dumps(answer, sort_keys=False).replace(f'"{index}"', '"cmp"')
    value = json.loads(text)
    if isinstance(value, dict):
        value.pop("took", None)
        # Which copy failed a shard is the coordinator's pick, not the answer.
        for failed in value.get("error", {}).get("failed_shards", []) if isinstance(value.get("error"), dict) else []:
            failed.pop("node", None)
    return value


def run(binary, log_dir, count, allow):
    out = rc.subprocess.run([sys.executable, str(rc.INSTALL), "--url", f"http://127.0.0.1:{rc.JAVA}"],
                            capture_output=True, text=True, check=False)
    if out.returncode != 0:
        rc.fail(f"install.py: {out.stdout} {out.stderr}")
    for index in (HYBRID, STOCK):
        rc.http("DELETE", f"/{index}")
    root = tempfile.mkdtemp(prefix="stock-compare-")
    rc.atexit.register(shutil.rmtree, root, True)
    for i, (name, port) in enumerate(rc.MEMBERS.items()):
        rc.member(binary, name, port, root, log_dir, rc.MEMBER_HTTP if i == 0 else None)

    def joined():
        status, rows = rc.http("GET", "/_cat/nodes?h=name&format=json")
        return status == 200 and all(n in [r["name"] for r in rows] for n in rc.MEMBERS)
    rc.wait("both members in _cat/nodes", joined, 60)
    rc.wait("the member's HTTP", lambda: rc.http("GET", "/_cluster/health", port=rc.MEMBER_HTTP)[0] == 200, 60)

    settings = {"number_of_shards": 2, "refresh_interval": "-1"}
    status, answer = rc.http("PUT", f"/{HYBRID}", {"settings": {**settings, "index.serverless.storage.mode": "hybrid"},
                                                   "mappings": MAPPINGS}, port=rc.MEMBER_HTTP)
    if status != 200:
        rc.fail(f"create {HYBRID}: {status} {answer}")
    status, answer = rc.http("PUT", f"/{STOCK}", {"settings": {**settings, "number_of_replicas": 1},
                                                  "mappings": MAPPINGS})
    if status != 200:
        rc.fail(f"create {STOCK}: {status} {answer}")
    for index in (HYBRID, STOCK):
        status, answer = rc.http("GET", f"/_cluster/health/{index}?wait_for_status=green&timeout=60s")
        if answer.get("status") != "green":
            rc.fail(f"{index} not green: {answer}")
    for index in (HYBRID, STOCK):
        lines = "".join(json.dumps({"index": {"_index": index, "_id": i}}) + "\n" + json.dumps(d) + "\n"
                        for i, d in docs(count))
        status, answer = rc.http("POST", "/_bulk", lines, port=rc.MEMBER_HTTP)
        if status != 200 or answer.get("errors"):
            rc.fail(f"bulk {index}: {status} {json.dumps(answer)[:400]}")
        status, answer = rc.http("POST", f"/{index}/_refresh", port=rc.MEMBER_HTTP)
        if status != 200:
            rc.fail(f"refresh {index}: {status} {answer}")

    def counted():
        status, answer = rc.http("GET", f"/{HYBRID}/_count")
        return status == 200 and answer.get("count") == count
    rc.wait(f"{count} documents counted in {HYBRID}", counted, 60)
    rc.step(f"{HYBRID} (through the member) and {STOCK} (through Java) hold the same {count} documents")

    unexplained = []
    for name, method, path, body in READS:
        got = {}
        for index in (HYBRID, STOCK):
            for where, port in (("member", rc.MEMBER_HTTP), ("java", rc.JAVA + 1)):
                status, answer = rc.http(method, path.format(i=index), body, port=port)
                got[(index, where)] = (status, normal(index, answer))
        if got[(HYBRID, "member")] != got[(HYBRID, "java")]:
            unexplained.append(name)
            print(f"DIFF {name}: hybrid through the member {got[(HYBRID, 'member')]} | through Java {got[(HYBRID, 'java')]}")
            continue
        if got[(HYBRID, "java")] == got[(STOCK, "java")]:
            print(f"same: {name} ({got[(HYBRID, 'java')][0]})", flush=True)
            continue
        verdict = "allowed" if name in allow else "DIFF"
        if verdict == "DIFF":
            unexplained.append(name)
        print(f"{verdict} {name}: hybrid {json.dumps(got[(HYBRID, 'java')])[:1500]}\n   stock  {json.dumps(got[(STOCK, 'java')])[:1500]}",
              flush=True)
    if unexplained:
        rc.fail(f"{len(unexplained)} of {len(READS)} reads differ: {unexplained}")
    rc.step(f"{len(READS)} reads: hybrid through the member equals hybrid through Java; "
            f"hybrid equals stock but for {sorted(allow & {n for n, *_ in READS})}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(rc.ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=200)
    parser.add_argument("--allow", action="append", default=[], help="a read whose hybrid and stock answers may differ")
    args = parser.parse_args()
    log_dir = tempfile.mkdtemp(prefix="stock-compare-logs-")
    print(f"member logs in {log_dir}", flush=True)
    run(args.binary, log_dir, args.docs, set(args.allow))
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
