#!/usr/bin/env python3
"""Rig check: a stock index whose settings define analyzers, a normalizer,
a stored-field codec and vector fields, written by one copy and recovered by
the other, answers alike on Java and on the Rust member, both ways round.

The Java copy that recovers from a Rust primary opens the files Rust wrote,
so a codec or vector format Java does not read fails it. Runs on
`scripts/stock-rig/rig.py up --nodes 2` with a debug `oss-node`, as
docs/specs/stock-search/rig_compare.py does, whose comparison it reuses;
`--vectors` adds vector fields, exact-only and with graphs, which needs the
k-NN plugin: `rig.py up --nodes 2 --dist bundle`. `--faiss` instead runs
only indices on the k-NN default engine, faiss, whose native library the
bundle's Java nodes load from the k-NN plugin's `lib` (the rig puts it on
the library path); it also checks that the copy Java wrote holds native
faiss files and the one it recovered from Rust holds none.
"""

import argparse
import json
import os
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
# Lucene engine's HNSW, which Rust writes.
EXACT = {"v": {"type": "knn_vector", "dimension": 3},
         # Each other data type's exact-only bytes (docs/specs/stock-index-schema AC-8).
         "b": {"type": "knn_vector", "dimension": 4, "data_type": "byte"},
         "h": {"type": "knn_vector", "dimension": 3, "data_type": "half_float"},
         "bits": {"type": "knn_vector", "dimension": 16, "data_type": "binary"}}
# Whether the documents carry the fields only EXACT maps, or only FAISS.
OTHER_TYPES = False
FAISS_TYPES = False
GRAPH = {"v": {"type": "knn_vector", "dimension": 3, "method": {"name": "hnsw", "engine": "lucene", "space_type": "l2"}}}
# No method at `index.knn: true`: the k-NN default, faiss HNSW; in cosine, and
# an explicit faiss method in inner product with its own graph parameters.
FAISS = {"v": {"type": "knn_vector", "dimension": 3},
         "cv": {"type": "knn_vector", "dimension": 3, "space_type": "cosinesimil"},
         "iv": {"type": "knn_vector", "dimension": 3, "method": {
             "name": "hnsw", "engine": "faiss", "space_type": "innerproduct",
             "parameters": {"m": 8, "ef_construction": 64, "ef_search": 50}}}}
FAISS_FIELDS = ("v", "cv", "iv")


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
        if VECTORS and FAISS_TYPES:
            doc["cv"] = [round(rng.uniform(-1, 1), 3) for _ in range(3)]
            doc["iv"] = [round(rng.uniform(-1, 1), 3) for _ in range(3)]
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
FAISS_SEARCHES = {
    **GRAPH_SEARCHES,
    "knn cosine": {"query": {"knn": {"cv": {"vector": [0.1, -0.2, 0.3], "k": 10}}}, "size": 10, "_source": ["n"]},
    "knn inner product": {"query": {"knn": {"iv": {"vector": [0.4, 0.2, -0.3], "k": 10}}}, "size": 10, "_source": ["n"]},
    "knn inner product filtered": {"query": {"knn": {"iv": {"vector": [-0.5, 0.0, 0.5], "k": 5,
                                                            "filter": {"term": {"tag": "red"}}}}},
                                   "size": 5, "_source": ["n"]},
}
# Compared between the copies: stock 3.10.0's faiss cosine search found 9
# of k=10 on this data, over its own files as over Rust's, where Rust finds
# the same 9 and the true tenth; it is compared on Java over both files only.
FAISS_COPY_SEARCHES = {k: v for k, v in FAISS_SEARCHES.items() if k != "knn cosine"}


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
    searched = (EXACT_SEARCHES if vectors is EXACT else GRAPH_SEARCHES if vectors is GRAPH
                else FAISS_COPY_SEARCHES if vectors is FAISS else {})
    rc.SEARCHES = {**SEARCHES, **searched}
    global OTHER_TYPES, FAISS_TYPES
    OTHER_TYPES = vectors is EXACT
    FAISS_TYPES = vectors is FAISS
    rig.call("PUT", f"/{index}", {"settings": settings, "mappings": mapping})
    rig.wait(f"{index} primary on {primary}", lambda: rig.copies(index) == [(primary, True, "STARTED")])
    rc.load(index)
    rig.add_replica(index, primary, replica)
    rig.call("POST", f"/{index}/_refresh")
    bad = rc.compare(index)
    if bad:
        raise AssertionError(f"{index}: {len(bad)} differences:\n  " + "\n  ".join(bad))
    return f"{index} {extra}: {len(rc.SEARCHES)} searches, gets and an mget answer alike on {primary} (primary) and {replica} (replica)"


def native_files(index):
    """The faiss files of the Java node's copy of `index`."""
    # The rig's home, as scripts/stock-rig/rig.py finds it.
    home = Path(os.environ.get("STOCK_RIG_HOME", rig.REPO / "target" / "stock-rig"))
    run = Path(json.loads((home / "state.json").read_text())["run"])
    uuid = rig.call("GET", f"/{index}/_settings")[index]["settings"]["index"]["uuid"]
    return sorted(f.name for f in (run / rc.JAVA_NODE / "data").glob(f"nodes/*/indices/{uuid}/*/index/*")
                  if f.suffix in (".faiss", ".faissc"))


def graph_queries():
    """The k-NN plugin's count, summed over the nodes that answer it, of
    segment searches run through a native index: it counts only once the
    segment's faiss file was found, never an exact fallback."""
    stats = rig.call("GET", "/_plugins/_knn/stats/graph_query_requests")
    return sum(n.get("graph_query_requests", 0) for n in stats["nodes"].values())


def vectors_alike(java_written, rust_written, searches):
    """Java's answers over the copy Java wrote and over the copy it recovered
    from Rust's files: the vectors Rust wrote, as Java reads them."""
    bad = []
    pin = f"preference=_only_nodes:{rc.JAVA_NODE}"
    native = 0
    for name, body in searches.items():
        a = rc.shape(rig.call("POST", f"/{java_written}/_search?{pin}", body))
        before = graph_queries()
        b = rc.shape(rig.call("POST", f"/{rust_written}/_search?{pin}", body))
        native += graph_queries() > before
        if a["failed"] or not rc.close(a, b):
            bad.append(f"[{name}]: java-written {a} rust-written {b}")
    # Over faiss fields, every unfiltered `knn` search of Rust's files runs
    # natively; a filter this narrow is scored exactly, as on Java's files.
    wanted = sum("knn" in body["query"] and not any("filter" in f for f in body["query"]["knn"].values())
                 for body in searches.values()) if FAISS_TYPES else 0
    if native < wanted:
        bad.append(f"{wanted - native} knn searches of {rust_written} ran exact on Java, not through faiss")
    if bad:
        raise AssertionError("\n  ".join(bad))
    return f"{len(searches)} vector searches answer alike on Java over {java_written} and over {rust_written}, whose files Rust wrote"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    modes = p.add_mutually_exclusive_group()
    modes.add_argument("--vectors", action="store_true", help="vector fields too (needs --dist bundle)")
    modes.add_argument("--faiss", action="store_true",
                       help="only faiss default-engine indices (needs --dist bundle, whose k-NN native libraries the rig loads)")
    p.add_argument("--keep", action="store_true", help="leave the indices and member log behind")
    args = p.parse_args()
    rc.documents = documents
    global VECTORS
    VECTORS = args.vectors or args.faiss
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
    if args.faiss:
        # Every segment gets a native graph, however few its vectors.
        native = {**graph, "index.knn.advanced.approximate_threshold": 0}
        indices = {
            "rig-schema-java-faiss": (rc.JAVA_NODE, rc.RUST, native, FAISS),
            "rig-schema-rust-faiss": (rc.RUST, rc.JAVA_NODE, native, FAISS),
        }
    try:
        rig.wait("the Rust member to join", lambda: rc.RUST in {n["name"] for n in rig.call("GET", "/_nodes")["nodes"].values()}, 120)
        for index, (primary, replica, extra, vectors) in indices.items():
            try:
                print("PASS", case(index, primary, replica, extra, vectors), flush=True)
                if vectors is FAISS:
                    files = native_files(index)
                    # Whichever copy wrote the segment, Java's copy holds a
                    # faiss index a field: its own, or the one Rust wrote.
                    fields = sorted({f.rsplit(".", 1)[0].split("_", 3)[3] for f in files})
                    if fields != sorted(FAISS_FIELDS):
                        raise AssertionError(f"{index}: Java's copy holds faiss files {files}")
                    print("PASS", index, "Java's copy holds faiss files", files, flush=True)
            except (RuntimeError, AssertionError) as e:
                failed = True
                print("FAIL", index, str(e)[:3000], flush=True)
        if VECTORS:
            kinds = (("exact", {**EXACT_SEARCHES, **JAVA_EXACT_SEARCHES}), ("graph", GRAPH_SEARCHES))
            if args.faiss:
                kinds = (("faiss", FAISS_SEARCHES),)
            for kind, searches in kinds:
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
