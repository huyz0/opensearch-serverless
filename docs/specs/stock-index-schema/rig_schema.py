#!/usr/bin/env python3
"""Rig check: a stock index whose settings define analyzers, a normalizer,
a stored-field codec and vector fields, written by one copy and recovered by
the other, answers alike on Java and on the Rust member, both ways round.

The Java copy that recovers from a Rust primary opens the files Rust wrote,
so a codec or vector format Java does not read fails it. Runs on
`scripts/stock-rig/rig.py up --nodes 2` with a debug `oss-node`, as
docs/specs/stock-search/rig_compare.py does, whose comparison it reuses;
`--vectors` adds vector fields, exact-only and with graphs, which needs the
k-NN plugin: `rig.py up --nodes 2 --dist bundle`.
"""

import argparse
import random
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-search"))
sys.path.insert(0, str(HERE.parent / "stock-recovery-source"))
import rig_compare as rc  # noqa: E402

rig = rc.rig
VECTORS = False
WORDS = ["Café", "naïve", "Quick", "brown", "FOX", "résumé", "Über", "dog", "river", "stone"]
CODES = ["AB-1", "ab-2", "Cd-3", "cd-4", "EF-5"]

ANALYSIS = {
    "analyzer": {
        "whole": {"type": "custom", "tokenizer": "keyword", "filter": ["lowercase"]},
        "folded": {"type": "custom", "tokenizer": "standard", "filter": ["lowercase", "asciifolding"]},
        # Wider than the default `index.max_ngram_diff` of 1: built only
        # because the index raises it.
        "grams": {"type": "custom", "tokenizer": "grams", "filter": ["lowercase"]},
    },
    "tokenizer": {"grams": {"type": "ngram", "min_gram": 2, "max_gram": 4}},
    "normalizer": {"lower": {"type": "custom", "filter": ["lowercase"]}},
}

MAPPING = {
    "properties": {
        "n": {"type": "long"},
        "price": {"type": "double"},
        "tag": {"type": "keyword"},
        "body": {"type": "text", "analyzer": "folded"},
        "title": {"type": "text", "analyzer": "whole"},
        "code": {"type": "keyword", "normalizer": "lower"},
        "gram": {"type": "text", "analyzer": "grams"},
    }
}
# Exact-only: no method, as `index.knn` unset allows. With graphs, the
# Lucene engine's HNSW, which Rust writes; the rig's Java nodes do not load
# the faiss library, the k-NN default engine.
EXACT = {"v": {"type": "knn_vector", "dimension": 3},
         # Each other data type's exact-only bytes (docs/specs/stock-index-schema AC-8).
         "b": {"type": "knn_vector", "dimension": 4, "data_type": "byte"},
         "h": {"type": "knn_vector", "dimension": 3, "data_type": "half_float"},
         "bits": {"type": "knn_vector", "dimension": 16, "data_type": "binary"}}
# Whether the documents carry the fields only EXACT maps.
OTHER_TYPES = False
GRAPH = {"v": {"type": "knn_vector", "dimension": 3, "method": {"name": "hnsw", "engine": "lucene", "space_type": "l2"}}}


def documents():
    rng = random.Random(11)
    for i in range(rc.DOCS):
        words = [rng.choice(WORDS) for _ in range(rng.randint(2, 6))]
        doc = {
            "n": i,
            "price": round(rng.uniform(1, 500), 2),
            "tag": rc.TAGS[i % len(rc.TAGS)],
            "body": " ".join(words),
            "title": " ".join(words[:2]),
            "code": CODES[i % len(CODES)],
            "gram": " ".join(words[:2]),
            "v": [round(rng.uniform(-1, 1), 3) for _ in range(3)],
        }
        if VECTORS and OTHER_TYPES:
            doc["b"] = [rng.randint(-128, 127) for _ in range(4)]
            doc["h"] = [round(rng.uniform(-1, 1), 3) for _ in range(3)]
            doc["bits"] = [rng.randint(-128, 127) for _ in range(2)]
        if not VECTORS:
            del doc["v"]
        yield str(i), doc


SEARCHES = {
    "match_all": {"query": {"match_all": {}}, "size": 0, "track_total_hits": True},
    "folded match": {"query": {"match": {"body": "cafe resume"}}, "size": 3000},
    "folded term": {"query": {"term": {"body": "uber"}}, "size": 0, "track_total_hits": True},
    "whole term": {"query": {"term": {"title": "café naïve"}}, "size": 100, "sort": ["n"]},
    "whole is not split": {"query": {"term": {"title": "café"}}, "size": 0, "track_total_hits": True},
    "normalized term": {"query": {"term": {"code": "AB-1"}}, "size": 0, "track_total_hits": True},
    "ngram match": {"query": {"match": {"gram": "rown"}}, "size": 0, "track_total_hits": True},
    "ngram term": {"query": {"term": {"gram": "dog"}}, "size": 0, "track_total_hits": True},
    "normalized terms agg": {"size": 0, "aggs": {"codes": {"terms": {"field": "code", "size": 10}}}},
}
def knn_score(vector, field="v", space="l2"):
    return {"script_score": {"query": {"match_all": {}}, "script": {
        "source": "knn_score", "lang": "knn",
        "params": {"field": field, "query_value": vector, "space_type": space}}}}


# A field without a graph is searched by the k-NN script; one with, by `knn`.
EXACT_SEARCHES = {
    "knn script": {"query": knn_score([0.1, 0.2, 0.3]), "size": 10, "_source": ["n"]},
    "knn script filtered": {"query": {"script_score": {**knn_score([-0.5, 0.0, 0.5])["script_score"],
                                                       "query": {"term": {"tag": "red"}}}},
                            "size": 5, "_source": ["n"]},
    "knn script floored": {"query": {"script_score": {**knn_score([-0.5, 0.0, 0.5])["script_score"],
                                                      "boost": 2.0, "min_score": 0.5}},
                           "size": 20, "_source": ["n"]},
    **{f"byte {space}": {"query": knn_score([3, -100, 127, 0], "b", space), "size": 10, "_source": ["n"]}
       for space in ("l2", "l1", "linf", "innerproduct", "cosinesimil")},
    **{f"half float {space}": {"query": knn_score([0.25, -0.5, 0.75], "h", space), "size": 10, "_source": ["n"]}
       for space in ("l2", "cosinesimil")},
}
# Java alone: the Rust reader does not serve the hamming space.
JAVA_EXACT_SEARCHES = {
    "binary hamming": {"query": knn_score([5, -1], "bits", "hamming"), "size": 10, "_source": ["n"]},
}
GRAPH_SEARCHES = {
    "knn": {"query": {"knn": {"v": {"vector": [0.1, 0.2, 0.3], "k": 10}}}, "size": 10, "_source": ["n"]},
    "knn filtered": {"query": {"knn": {"v": {"vector": [-0.5, 0.0, 0.5], "k": 5,
                                             "filter": {"term": {"tag": "red"}}}}}, "size": 5, "_source": ["n"]},
    "knn script floored": EXACT_SEARCHES["knn script floored"],
}


def case(index, primary, replica, extra, vectors=None):
    settings = {
        "number_of_shards": 1,
        "number_of_replicas": 0,
        "index.routing.allocation.require._name": primary,
        "index.translog.durability": "request",
        "index.refresh_interval": "-1",
        "analysis": ANALYSIS,
        "index.max_ngram_diff": 2,
        **extra,
    }
    mapping = {"properties": {**MAPPING["properties"], **(vectors or {})}}
    # Vector searches pinned to each copy, the Rust one taking them from a
    # Java coordinator (docs/specs/stock-vector-queries).
    searched = EXACT_SEARCHES if vectors is EXACT else GRAPH_SEARCHES if vectors is GRAPH else {}
    rc.SEARCHES = {**SEARCHES, **searched}
    global OTHER_TYPES
    OTHER_TYPES = vectors is EXACT
    rig.call("PUT", f"/{index}", {"settings": settings, "mappings": mapping})
    rig.wait(f"{index} primary on {primary}", lambda: rig.copies(index) == [(primary, True, "STARTED")])
    rc.load(index)
    rig.add_replica(index, primary, replica)
    rig.call("POST", f"/{index}/_refresh")
    bad = rc.compare(index)
    if bad:
        raise AssertionError(f"{index}: {len(bad)} differences:\n  " + "\n  ".join(bad))
    return f"{index} {extra}: {len(rc.SEARCHES)} searches, gets and an mget answer alike on {primary} (primary) and {replica} (replica)"


def vectors_alike(java_written, rust_written, searches):
    """Java's answers over the copy Java wrote and over the copy it recovered
    from Rust's files: the vectors Rust wrote, as Java reads them."""
    bad = []
    pin = f"preference=_only_nodes:{rc.JAVA_NODE}"
    for name, body in searches.items():
        a, b = (rc.shape(rig.call("POST", f"/{i}/_search?{pin}", body)) for i in (java_written, rust_written))
        if a["failed"] or not rc.close(a, b):
            bad.append(f"[{name}]: java-written {a} rust-written {b}")
    if bad:
        raise AssertionError("\n  ".join(bad))
    return f"{len(searches)} vector searches answer alike on Java over {java_written} and over {rust_written}, whose files Rust wrote"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    p.add_argument("--vectors", action="store_true", help="vector fields too (needs --dist bundle)")
    p.add_argument("--keep", action="store_true", help="leave the indices and member log behind")
    args = p.parse_args()
    rc.documents = documents
    global VECTORS
    VECTORS = args.vectors
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-schema-"))
    proc, lines = rig.member(args.binary, root)
    failed = False
    exact = {"index.codec": "best_compression"}
    graph = {"index.knn": True}
    flat = EXACT if args.vectors else None
    indices = {
        "rig-schema-java-exact": (rc.JAVA_NODE, rc.RUST, exact, flat),
        "rig-schema-rust-exact": (rc.RUST, rc.JAVA_NODE, exact, flat),
    }
    if args.vectors:
        indices["rig-schema-java-graph"] = (rc.JAVA_NODE, rc.RUST, graph, GRAPH)
        indices["rig-schema-rust-graph"] = (rc.RUST, rc.JAVA_NODE, graph, GRAPH)
    try:
        rig.wait("the Rust member to join", lambda: rc.RUST in {n["name"] for n in rig.call("GET", "/_nodes")["nodes"].values()}, 120)
        for index, (primary, replica, extra, vectors) in indices.items():
            try:
                print("PASS", case(index, primary, replica, extra, vectors), flush=True)
            except (RuntimeError, AssertionError) as e:
                failed = True
                print("FAIL", index, str(e)[:3000], flush=True)
        if args.vectors:
            for kind, searches in (("exact", {**EXACT_SEARCHES, **JAVA_EXACT_SEARCHES}), ("graph", GRAPH_SEARCHES)):
                try:
                    print("PASS", vectors_alike(f"rig-schema-java-{kind}", f"rig-schema-rust-{kind}", searches), flush=True)
                except (RuntimeError, AssertionError) as e:
                    failed = True
                    print("FAIL vectors", kind, str(e)[:3000], flush=True)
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
