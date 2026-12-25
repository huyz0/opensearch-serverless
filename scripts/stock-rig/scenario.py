"""The REST calls a recording drives, so the transport carries the actions the
stock-mode slices decode: publications with full states and diffs (index
creation, a mapping update, a dynamic mapping update, a settings update, a
deletion), shard bulk on primary and replica, get, mget, the query and fetch
phases with aggregations, refresh, flush and the node stats a member answers.
Get and search prefer the other nodes' copies, so they cross the transport
rather than being served by the coordinating node's own shards.

Each call's request and response go to OUT/rest/<nn>-<name>.json (nn is the
step's place in steps(), state and health steps included, so numbers skip), and each
`GET _cluster/state` snapshot to OUT/cluster-state/<name>.json, so a frame can
be checked against what the REST layer saw at the same moment.
"""
import json
from pathlib import Path

from cluster import HTTP_BASE, http, wait_green

DOCS = 40


def bulk_body(index, start, count):
    lines = []
    for n in range(start, start + count):
        lines.append(json.dumps({"index": {"_index": index, "_id": str(n)}}))
        lines.append(json.dumps({"title": f"stock rig doc {n}", "n": n, "tag": f"t{n % 4}", "price": n * 1.5}))
    return "\n".join(lines) + "\n"


SEARCH = {
    "size": 3,
    "query": {"match": {"title": "rig"}},
    "sort": [{"n": "desc"}],
    "aggs": {
        "tags": {"terms": {"field": "tag"}, "aggs": {"avg_price": {"avg": {"field": "price"}}}},
        "hist": {"histogram": {"field": "n", "interval": 10}},
        "price_stats": {"stats": {"field": "price"}},
        "ranges": {"range": {"field": "n", "ranges": [{"to": 10}, {"from": 10, "to": 30}, {"from": 30}]}},
        "uniq": {"cardinality": {"field": "tag"}},
    },
}

MAPPINGS = {"properties": {"title": {"type": "text"}, "n": {"type": "long"}, "tag": {"type": "keyword"}, "price": {"type": "double"}}}


def coordinating_port(nodes):
    """The HTTP port of a node that is not the elected cluster manager, so that
    admin actions (create, put mapping, settings, delete) cross the transport."""
    _, managers = http("GET", "/_cat/cluster_manager?h=node")
    manager = str(managers).strip()
    for i in range(nodes):
        if f"stock-{i}" != manager:
            return HTTP_BASE + i
    return HTTP_BASE


def steps(nodes, coord):
    replicas = min(1, nodes - 1)
    others = ",".join(f"stock-{i}" for i in range(nodes) if HTTP_BASE + i != coord) or "stock-0"
    prefer = f"preference=_prefer_nodes:{others}"
    return [
        ("state", "empty"),
        ("create-a", "PUT", "/rig-a", {"settings": {"number_of_shards": 2, "number_of_replicas": replicas}, "mappings": MAPPINGS}),
        ("create-b", "PUT", "/rig-b", {"settings": {"number_of_shards": 1, "number_of_replicas": max(0, nodes - 1)}, "mappings": MAPPINGS}),
        ("green",),
        ("state", "two-indices"),
        ("bulk-a", "POST", "/_bulk?refresh=true", bulk_body("rig-a", 0, DOCS)),
        ("bulk-b", "POST", "/_bulk?refresh=true", bulk_body("rig-b", 0, DOCS // 2)),
        ("get", "GET", f"/rig-a/_doc/7?{prefer}"),
        ("mget", "POST", "/_mget", {"docs": [{"_index": "rig-a", "_id": "1"}, {"_index": "rig-b", "_id": "2"}, {"_index": "rig-a", "_id": "missing"}]}),
        ("search", "POST", f"/rig-a/_search?{prefer}", SEARCH),
        ("search-b", "POST", "/rig-b/_search", {"query": {"term": {"tag": "t1"}}, "size": 2}),
        ("count", "GET", "/rig-a/_count"),
        ("put-mapping", "PUT", "/rig-a/_mapping", {"properties": {"added": {"type": "keyword"}}}),
        ("dynamic-mapping", "PUT", "/rig-a/_doc/dyn?refresh=true", {"title": "dynamic", "n": 999, "fresh_field": 3}),
        ("state", "after-mapping"),
        ("settings", "PUT", "/_cluster/settings", {"persistent": {"cluster.routing.allocation.cluster_concurrent_rebalance": 3}}),
        ("refresh", "POST", "/_refresh"),
        ("flush", "POST", "/_flush"),
        ("nodes-stats", "GET", "/_nodes/stats"),
        ("stats", "GET", "/_stats"),
        ("delete-b", "DELETE", "/rig-b"),
        ("green",),
        ("state", "after-delete"),
    ]


def run(out, nodes):
    out = Path(out)
    (out / "rest").mkdir(parents=True, exist_ok=True)
    (out / "cluster-state").mkdir(parents=True, exist_ok=True)
    coord = coordinating_port(nodes)
    for n, step in enumerate(steps(nodes, coord)):
        if step[0] == "green":
            wait_green(nodes)  # through node 0: health is cheap and not a fixture
            continue
        if step[0] == "state":
            status, body = http("GET", "/_cluster/state", port=coord)
            if status != 200:
                raise RuntimeError(f"cluster state {step[1]}: {status}: {body}")
            (out / "cluster-state" / f"{step[1]}.json").write_text(json.dumps(body, indent=1, sort_keys=True) + "\n")
            continue
        name, method, path = step[:3]
        body = step[3] if len(step) > 3 else None
        port = step[4] if len(step) > 4 else coord
        status, resp = http(method, path, body, port=port)
        record = {"request": {"method": method, "path": path, "node": port - HTTP_BASE, "body": body}, "status": status, "response": resp}
        (out / "rest" / f"{n:02d}-{name}.json").write_text(json.dumps(record, indent=1) + "\n")
        if status >= 300:
            raise RuntimeError(f"scenario step {name}: {method} {path} answered {status}: {resp}")
