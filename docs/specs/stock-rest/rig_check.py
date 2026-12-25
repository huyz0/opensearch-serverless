"""AC-9 rig check: the member's local reads against a Java non-manager's.

Run with the stock rig up (scripts/stock-rig/rig.py up --nodes 3), indices
rig-a and rig-b created, and a member serving HTTP on 127.0.0.1:19210. Each
check waits until both nodes report one state version, then compares the
bodies byte for byte.
"""
import json, sys, time, urllib.request, urllib.error
M = "http://127.0.0.1:19210"; J = "http://127.0.0.1:19200"
METRICS = "version,master_node,cluster_manager_node,blocks,nodes,routing_table,routing_nodes"
def get(base, path):
    try:
        with urllib.request.urlopen(base + path, timeout=30) as r: return r.status, r.read().decode()
    except urllib.error.HTTPError as e: return e.code, e.read().decode()
def non_manager():
    """A Java node that is not the cluster manager, so its local answers come from an applied state as the member's do."""
    rows = get(J, "/_cat/nodes?h=name,cluster_manager,http_address")[1].split()
    for name, star, http in zip(rows[0::3], rows[1::3], rows[2::3]):
        if name.startswith("stock-") and star != "*":
            return "http://" + http
    raise SystemExit("no Java node other than the manager")
J1 = non_manager()
def ver(base): return json.loads(get(base, "/_cluster/state/version?local=true")[1])["version"]
def req(method, path, body=None):
    r = urllib.request.Request(J + path, method=method, data=json.dumps(body).encode() if body else None, headers={"content-type": "application/json"})
    try: urllib.request.urlopen(r, timeout=60).read()
    except urllib.error.HTTPError as e: print("step", method, path, e.code, e.read()[:200])
results = {"health_bytes_equal": 0, "state_equal": 0, "state_bytes_equal": 0, "checks": 0, "skipped": 0, "diffs": []}
def check(label):
    for _ in range(50):
        v1, v2 = ver(M), ver(J1)
        hp = ["/_cluster/health?local=true&level=shards", "/_cluster/health?local=true&level=indices", "/_cluster/health/rig-a,rig-b?local=true&level=indices", "/_cluster/health?local=true"]
        h_m = [get(M, p) for p in hp]; h_j = [get(J1, p) for p in hp]
        s_m = get(M, f"/_cluster/state/{METRICS}?local=true"); s_j = get(J1, f"/_cluster/state/{METRICS}?local=true")
        if v1 == v2 == ver(M) == ver(J1): break
        time.sleep(0.1)
    else:
        results["skipped"] += 1; return
    results["checks"] += 1
    for a, b in zip(h_m, h_j):
        if a == b: results["health_bytes_equal"] += 1
        else: results["diffs"].append((label, "health", a, b))
    if s_m[0] == 200 and json.loads(s_m[1]) == json.loads(s_j[1]):
        results["state_equal"] += 1
        if s_m[1] == s_j[1]: results["state_bytes_equal"] += 1
    else: results["diffs"].append((label, "state", s_m[1][:300], s_j[1][:300]))
check("start")
steps = [
 ("PUT", "/rig-c", {"settings": {"number_of_shards": 4, "number_of_replicas": 1}}),
 ("PUT", "/rig-a/_settings", {"index": {"number_of_replicas": 2}}),
 ("POST", "/rig-b/_close", None),
 ("PUT", "/rig-d", {"settings": {"number_of_shards": 1, "number_of_replicas": 5}}),
 ("POST", "/rig-b/_open", None),
 ("PUT", "/rig-a/_settings", {"index": {"blocks.write": True}}),
 ("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.allocation.exclude._name": "stock-0"}}),
 ("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.allocation.exclude._name": None}}),
 ("DELETE", "/rig-c", None),
 ("PUT", "/rig-a/_settings", {"index": {"blocks.write": False}}),
]
for m, p, b in steps:
    req(m, p, b)
    for i in range(6):
        check(f"{m} {p} +{i}"); time.sleep(0.3)
print(json.dumps({k: v for k, v in results.items() if k != "diffs"}))
for d in results["diffs"][:5]: print(d)
