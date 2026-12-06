"""Record a stock LTR store, model upload, rerank, and feature-log workflow."""

import sys

from lib import run, step

INDEX = "/compat-ltr-xgboost"
STORE = "/_ltr/compat-ltr-xgboost"
SET = STORE + "/_featureset/scoring"
TREE = {
    "nodeid": 0,
    "depth": 0,
    "split": "present",
    "split_condition": 1,
    "yes": 4,
    "no": 8,
    "missing": 8,
    "children": [{"nodeid": 4, "leaf": 2}, {"nodeid": 8, "leaf": 5}],
}


def upload(name, definition):
    return step(
        "upload " + name, "POST", SET + "/_createmodel",
        {"model": {"name": name, "model": {"type": "model/xgboost+json", "definition": definition}}},
    )


def search(name, log=False):
    body = {
        "_source": False,
        "query": {"match_all": {}},
        "rescore": {
            "window_size": 10,
            "query": {"rescore_query": {"sltr": {
                "store": "compat-ltr-xgboost", "model": name, "params": {"name": "present"},
            }}, "query_weight": 0},
        },
    }
    if log:
        body["ext"] = {"ltr_log": {"log_specs": {"name": "training", "rescore_index": 0}}}
    return step("rescore " + name, "POST", INDEX + "/_search", body)


def log_features():
    return step("log named feature set", "POST", INDEX + "/_search", {
        "_source": False,
        "query": {"bool": {"filter": [{"match_all": {}}, {"sltr": {
            "_name": "logged", "store": "compat-ltr-xgboost", "featureset": "scoring",
            "params": {"name": "present"},
        }}]}},
        "ext": {"ltr_log": {"log_specs": {"name": "training", "named_query": "logged"}}},
    })


def main():
    steps = [
        step("create index", "PUT", INDEX, {
            "settings": {"number_of_shards": 1, "number_of_replicas": 0},
            "mappings": {"properties": {"tag": {"type": "keyword"}}},
        }),
        step("index matching document", "PUT", INDEX + "/_doc/match",
             {"tag": "present"}, query={"refresh": "true"}),
        step("index missing document", "PUT", INDEX + "/_doc/missing",
             {"tag": "other"}, query={"refresh": "true"}),
        step("create named store", "PUT", STORE),
        step("create standalone feature", "PUT", STORE + "/_feature/unused", {
            "feature": {"name": "unused", "template": {"match_all": {}}},
        }),
        step("create ordered feature set", "PUT", SET, {"featureset": {"features": [
            {"name": "unused", "template": {"match_all": {}}},
            {"name": "present", "params": ["name"], "template": {"constant_score": {
                "filter": {"term": {"tag": "{{name}}"}}, "boost": 0,
            }}},
        ]}}),
        upload("dump", [TREE]),
        upload("zero", {"splits": [TREE], "objective": "rank:pairwise", "missing_as_zero": True}),
        step("read model", "GET", STORE + "/_model/dump"),
        log_features(),
        search("dump", log=True),
        search("zero", log=True),
        upload("invalid", [{**TREE, "missing": 9}]),
        step("delete model", "DELETE", STORE + "/_model/dump"),
    ]
    run(
        sys.argv[1:], "Stock XGBoost LTR migration",
        "Named store, ordered Mustache features, XGBoost tree dump and logging",
        steps, volatile=("took", "_seq_no", "_primary_term", "_version"),
        cleanup=[("DELETE", INDEX), ("DELETE", STORE)],
    )


if __name__ == "__main__":
    main()
