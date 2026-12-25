"""AC-8 rig check: 1,000 publications, the member's local health each time.

Run as rig_check.py is run, with index rig-a. Each publication is one
refresh_interval update; the member's `_cluster/health?local=true` is
compared with a Java non-manager's (bytes) and the manager's (node-local
fields dropped) at one state version.
"""
import json, time, urllib.request, urllib.error
M = "http://127.0.0.1:19210"; ANY = "http://127.0.0.1:19200"
def get(b, p):
    try:
        with urllib.request.urlopen(b + p, timeout=30) as r: return r.status, r.read().decode()
    except urllib.error.HTTPError as e: return e.code, e.read().decode()
def manager_and_other():
    """The manager's HTTP URL, and another Java node's."""
    rows = get(ANY, "/_cat/nodes?h=name,cluster_manager,http_address")[1].split()
    urls = {}
    for name, star, http in zip(rows[0::3], rows[1::3], rows[2::3]):
        if name.startswith("stock-"):
            urls[name] = (star == "*", "http://" + http)
    manager = next(u for m, u in urls.values() if m)
    other = next(u for m, u in urls.values() if not m)
    return manager, other
J, J1 = manager_and_other()
def put(p, body):
    r = urllib.request.Request(J + p, method="PUT", data=json.dumps(body).encode(), headers={"content-type": "application/json"})
    urllib.request.urlopen(r, timeout=60).read()
NODE_LOCAL = ("number_of_pending_tasks", "number_of_in_flight_fetch", "task_max_waiting_in_queue_millis")
def norm(body):
    d = json.loads(body)
    for k in NODE_LOCAL: d.pop(k, None)
    return d
start = int(json.loads(get(M, "/_cluster/state/version?local=true")[1])["version"])
same_bytes = same_manager = compared = 0; bad = []
for i in range(1000):
    put("/rig-a/_settings", {"index": {"refresh_interval": f"{i % 50 + 1}s"}})
    for _ in range(100):
        v = lambda b: json.loads(get(b, "/_cluster/state/version?local=true")[1])["version"]
        vm, vj, vmgr = v(M), v(J1), json.loads(get(J, "/_cluster/state/version")[1])["version"]
        hm = get(M, "/_cluster/health?local=true"); hj = get(J1, "/_cluster/health?local=true"); hmgr = get(J, "/_cluster/health")
        if vm == vj == vmgr == v(M) == v(J1) == json.loads(get(J, "/_cluster/state/version")[1])["version"]: break
        time.sleep(0.02)
    else:
        bad.append((i, "never at one version")); continue
    compared += 1
    if hm == hj: same_bytes += 1
    else: bad.append((i, "bytes", hm, hj))
    if norm(hm[1]) == norm(hmgr[1]): same_manager += 1
    else: bad.append((i, "manager", hm, hmgr))
end = int(json.loads(get(M, "/_cluster/state/version?local=true")[1])["version"])
print(json.dumps({"publications": end - start, "compared": compared, "byte_equal_java_local": same_bytes, "equal_manager_normalised": same_manager, "bad": len(bad)}))
for b in bad[:3]: print(b)
