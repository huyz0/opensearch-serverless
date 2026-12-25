"""AC-9 rig check: a member that loses its cluster manager says so.

Run as rig_check.py is run. Kills the Java cluster manager's process, then
polls `_cluster/health?local=true` on the member and on a surviving Java
node every 20 ms until both follow a new manager, recording each distinct
(status, discovered_cluster_manager) seen.
"""
import json, os, signal, subprocess, time, urllib.request, urllib.error
M = "http://127.0.0.1:19210"
def get(b, p):
    try:
        with urllib.request.urlopen(b + p, timeout=5) as r: return r.status, r.read().decode()
    except urllib.error.HTTPError as e: return e.code, e.read().decode()
    except OSError as e: return 0, str(e)
rows = get("http://127.0.0.1:19200", "/_cat/nodes?h=name,cluster_manager,http_address")[1].split()
nodes = {n: (s == "*", "http://" + h) for n, s, h in zip(rows[0::3], rows[1::3], rows[2::3]) if n.startswith("stock-")}
manager = next(n for n, (m, _) in nodes.items() if m)
other = next(u for n, (m, u) in nodes.items() if not m)
pid = int(subprocess.check_output(["pgrep", "-f", f"stock-rig/.*{manager}"]).split()[0])
os.kill(pid, signal.SIGKILL)
seen = {"member": [], "java": []}
deadline = time.time() + 90
while time.time() < deadline:
    for who, base in (("member", M), ("java", other)):
        code, body = get(base, "/_cluster/health?local=true")
        if code in (200, 503):
            d = json.loads(body)
            key = (code, d.get("status"), d.get("discovered_cluster_manager"))
            if not seen[who] or seen[who][-1] != key: seen[who].append(key)
    if all(len(v) > 1 and v[-1][2] is True for v in seen.values()): break
    time.sleep(0.02)
print(json.dumps({"killed": manager, "member": seen["member"], "java": seen["java"]}))
