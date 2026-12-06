"""Record the distributed stock LTR migration and replay its observable results."""

import argparse
import json
import sys
from pathlib import Path

from lib import run, send, step

INDEX = "/compat-ltr-parity"
STORE = "/_ltr/compat-ltr-parity"
SET = STORE + "/_featureset/scoring"
CLEANUP = [("DELETE", INDEX), ("DELETE", STORE)]
TREE = {
    "nodeid": 0, "depth": 0, "split": "present", "split_condition": 0,
    "yes": 1, "no": 2, "missing": 2,
    "children": [{"nodeid": 1, "leaf": 7}, {"nodeid": 2, "leaf": 3}],
}
STANDARD = {"present": {"standard": {"mean": "4", "standard_deviation": "2"}}}
MIN_MAX = {"present": {"min_max": {"minimum": 1, "maximum": 4}}}


def upload(name, kind, definition, normalizers=None):
    model = {"type": kind, "definition": definition}
    if normalizers is not None:
        model["feature_normalizers"] = normalizers
    return step("upload " + name, "POST", SET + "/_createmodel", {"model": {"name": name, "model": model}})


def read(name):
    return step("read " + name, "GET", STORE + "/_model/" + name)


def sltr(**target):
    return {"sltr": {"store": "compat-ltr-parity", "params": {"tag": "yes"}, **target}}


def logs(**target):
    return {"ltr_log": {"log_specs": {"name": "training", **target}}}


def named(name, scores=False, wrapper=None, featureset="scoring", **options):
    query = sltr(featureset=featureset, _name="logged", **options)
    if wrapper == "filter":
        query = {"bool": {"filter": [query]}}
    if wrapper == "constant_score":
        query = {"constant_score": {"filter": query}}
    return step(name, "POST", INDEX + "/_search", {
        "_source": False, "query": query, "ext": logs(named_query="logged"),
    }, query={"include_named_queries_score": "true"} if scores else None)


def rescore(name):
    return step("rescore " + name, "POST", INDEX + "/_search", {
        "_source": False, "query": {"match_all": {}}, "ext": logs(rescore_index=0),
        "rescore": {"window_size": 10, "query": {"rescore_query": sltr(model=name), "query_weight": 0}},
    })


def fixture_steps():
    return [
        step("create index", "PUT", INDEX, {
            "settings": {"number_of_shards": 3, "number_of_replicas": 0},
            "mappings": {"properties": {"tag": {"type": "keyword"}}},
        }),
        *[step(f"index document {i}", "PUT", f"{INDEX}/_doc/{i}",
              {"tag": "yes" if i % 2 == 0 else "no"}, query={"refresh": "true"})
          for i in range(6)],
        step("create named store", "PUT", STORE),
        step("create ordered feature set", "PUT", SET, {"featureset": {"features": [
            {"name": "present", "params": ["tag"], "template": {"constant_score": {
                "filter": {"term": {"tag": "{{tag}}"}}, "boost": 2,
            }}},
            {"name": "always", "template": {"match_all": {}}},
        ]}}),
        step("create feature set for score rounding", "PUT", STORE + "/_featureset/precision", {
            "featureset": {"features": [
                {"name": "large", "template": {"constant_score": {"filter": {"match_all": {}}, "boost": 16777216}}},
                {"name": "small", "template": {"match_all": {}}},
                {"name": "also_small", "template": {"match_all": {}}},
            ]},
        }),
        upload("standard", "model/xgboost+json", [TREE], STANDARD),
        upload("minmax", "model/linear", '{"present":1}', MIN_MAX),
        upload("dense", "model/xgboost+json", {"splits": [TREE], "missing_as_zero": True}, STANDARD),
        upload("plain", "model/linear", '{"present":1}'),
        read("standard"), read("minmax"), read("dense"), read("plain"),
        named("filtered names", wrapper="filter"),
        named("filtered named scores", scores=True, wrapper="filter"),
        named("direct named scores", scores=True),
        named("constant score with all features", scores=True, wrapper="constant_score", active_features=[]),
        named("subset of active features", scores=True, active_features=["present"]),
        named("ordered float feature sum", scores=True, featureset="precision"),
        rescore("standard"), rescore("minmax"), rescore("dense"),
        upload("unknown", "model/linear", '{"present":1}', {"unknown": MIN_MAX["present"]}),
        upload("bad-scale", "model/linear", '{"present":1}', {
            "present": {"standard": {"mean": 0, "standard_deviation": 0}},
        }),
    ]


def comparable(path, body):
    if path.endswith("/_search"):
        return [(hit["_id"], hit["_score"], hit["fields"]["_ltrlog"], hit.get("matched_queries"))
                for hit in body["hits"]["hits"]]
    if "/_model/" in path:
        return body["_source"]["model"]["model"]
    return None


def verify(args):
    parser = argparse.ArgumentParser(description="Replay LTR parity fixtures against an isolated cluster")
    parser.add_argument("--url", default="http://localhost:9200")
    parser.add_argument("fixtures", nargs="+", type=Path)
    options = parser.parse_args(args)
    for fixture in options.fixtures:
        steps = json.loads(fixture.read_text(encoding="utf-8"))["steps"]
        index = steps[0]["request"]["path"]
        cleanup = [("DELETE", index), ("DELETE", "/_ltr" + index)]
        for method, path in cleanup:
            send(options.url, method, path)
        compared = 0
        try:
            for item in steps:
                request, expected = item["request"], item["response"]
                method, path = request["method"], request["path"]
                status, body = send(options.url, method, path, request.get("body"), request.get("query"))
                assert status == expected["status"], (item["name"], expected["status"], status, body)
                if method == "DELETE" or status >= 400:
                    continue
                stock = comparable(path, expected["body"])
                if stock is not None:
                    actual = comparable(path, body)
                    assert actual == stock, (item["name"], "stock", stock, "replay", actual)
                    compared += 1
        finally:
            for method, path in cleanup:
                send(options.url, method, path)
        print(f"{fixture.name}: {len(steps)} HTTP statuses and {compared} search or model payloads matched stock")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--verify"]:
        verify(sys.argv[2:])
    else:
        run(sys.argv[1:], "Stock LTR workflow parity", "Named scores, model export and normalization on three shards",
            fixture_steps(), volatile=("took", "_seq_no", "_primary_term", "_version"), cleanup=CLEANUP)
