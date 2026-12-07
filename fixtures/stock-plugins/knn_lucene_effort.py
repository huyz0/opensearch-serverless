"""Check Lucene HNSW effort against stock OpenSearch 3.10.0 on a local port."""

import argparse
import json
import uuid

from lib import send


def vector(doc):
    mask = (1 << 64) - 1
    state = ((doc * 0x9E3779B97F4A7C15) & mask) | 1
    values = []
    for _ in range(32):
        state ^= (state << 13) & mask
        state ^= state >> 7
        state ^= (state << 17) & mask
        values.append((state >> 40) / (1 << 24))
    return values


def check_effort(url, index, docs):
    def search(value, effort):
        knn = {"vector": value, "k": 1}
        if effort is not None:
            knn["method_parameters"] = {"ef_search": effort}
        return send(url, "POST", index + "/_search", {
            "size": 10,
            "_source": False,
            "track_total_hits": True,
            "query": {"knn": {"v": knn}},
        })

    def hit(value, effort):
        status, body = search(value, effort)
        assert status == 200, body
        assert body["hits"]["total"]["value"] == 1, body
        [result] = body["hits"]["hits"]
        return result

    for doc, value in docs.items():
        narrow = hit(value, 1)
        if narrow["_id"] == doc:
            continue
        index_narrow = hit(value, 2)
        if index_narrow["_id"] == doc:
            continue
        wide = hit(value, 1024)
        if wide["_id"] == doc:
            assert wide["_score"] == 1.0, wide
            default = hit(value, None)
            assert default == hit(value, 100)
            status, updated = send(url, "PUT", index + "/_settings", {
                "index.knn.algo_param.ef_search": 2,
            })
            assert status == 200 and updated["acknowledged"], updated
            assert hit(value, None) == index_narrow
            status, updated = send(url, "PUT", index + "/_settings", {
                "index.knn.algo_param.ef_search": 1024,
            })
            assert status == 200 and updated["acknowledged"], updated
            status, settings = send(url, "GET", index + "/_settings", query={
                "flat_settings": "true",
            })
            assert status == 200, settings
            assert settings[index[1:]]["settings"]["index.knn.algo_param.ef_search"] == "1024"
            assert hit(value, None) == wide
            assert hit(value, 1) == narrow
            print(json.dumps({"target": doc, "ef_search_1": narrow,
                              "ef_search_1024": wide,
                              "default_at_index_effort_2": index_narrow,
                              "index_effort_readback": 1024,
                              "default_before_index_update": default,
                              "default_after_index_update": wide}))
            break
    else:
        raise AssertionError("No target showed improved recall with wider effort")

    status, body = search([0.0], 1024)
    assert status == 400 and "invalid dimension" in json.dumps(body), body
    print("Invalid dimension returned 400")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", type=int)
    args = parser.parse_args()
    url = f"http://127.0.0.1:{args.port}"
    status, root = send(url, "GET", "/")
    assert status == 200 and root["version"]["number"] == "3.10.0", root
    status, plugins = send(url, "GET", "/_cat/plugins", query={"format": "json"})
    assert status == 200 and any(
        p["component"] == "opensearch-knn" and p["version"] == "3.10.0.0"
        for p in plugins
    ), plugins

    docs = {str(i): vector(i) for i in range(1024) if i % 5 != 4}
    index = "/compat-knn-effort-" + uuid.uuid4().hex
    status, created = send(url, "PUT", index, {
        "settings": {"index.knn": True, "number_of_shards": 1, "number_of_replicas": 0},
        "mappings": {"properties": {"v": {
            "type": "knn_vector",
            "dimension": 32,
            "method": {"engine": "lucene", "name": "hnsw", "space_type": "l2",
                       "parameters": {"m": 4, "ef_construction": 8}},
        }}},
    })
    assert status == 200, created
    try:
        bulk = "".join(
            json.dumps(line) + "\n"
            for doc, value in docs.items()
            for line in ({"index": {"_id": doc}}, {"v": value})
        )
        status, written = send(url, "POST", index + "/_bulk",
                               query={"refresh": "true"}, raw=bulk,
                               ctype="application/x-ndjson")
        assert status == 200 and not written["errors"], written
        check_effort(url, index, docs)
    finally:
        status, deleted = send(url, "DELETE", index)
        assert status == 200, deleted


if __name__ == "__main__":
    main()
