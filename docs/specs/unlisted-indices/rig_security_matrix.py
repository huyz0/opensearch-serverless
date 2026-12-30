#!/usr/bin/env python3
"""The same users asked of Java and of a route node reading the security
config mirror (docs/specs/unlisted-indices AC-36 and AC-37), and how soon a
user Java revokes is refused by the route node.

  rig_security_matrix.py [--binary target/debug/oss-node]

Needs a rig up with the security plugin and HTTPS
(`scripts/stock-rig/rig.py up --nodes 3 --dist bundle --security --placement --https`)
and the node binary built with every feature. It:

- starts a Rust member holding storage under the base `stock/` of a
  file-system store, which writes the mirror, and a serverless route node on
  the same store under `route/` with a static administrator;
- creates, through the plugin's REST API, roles `mx_read` (read on `mx-*`),
  `mx_dls` (read on `mx-*` with a document-level filter) and users `alice`
  (mapped to `mx_read`), `bob` (mapped to both), `carol` (mapped to neither);
- points the route node at the mirror with persisted cluster settings, and
  creates the index `mx-logs` with one document on both sides;
- asks each user, on both sides, to search `mx-logs`, to write to it and to
  search `other-logs`, and checks the route node never allows what Java
  refuses, and agrees with Java for every user without a filtering role
  (bob is refused by the route node by design: AC-37);
- takes alice out of `mx_read` in Java and times until the route node
  refuses her.

The two Rust processes are stopped at the end; `rig.py down` stops the rest.
Exits 1 on the first failed check.
"""
import argparse
import base64
import json
import os
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO / "scripts" / "stock-rig"))
import cluster  # noqa: E402
import member  # noqa: E402
import rig  # noqa: E402
import security  # noqa: E402

ROUTE_HTTP = 19410
PASSWORD = "Mx-pw-123456789!"
ADMIN_PASSWORD = "Route-admin-123456789!"


def fail(why):
    print(f"security-matrix: FAILED: {why}", flush=True)
    sys.exit(1)


def step(what):
    print(f"security-matrix: {what}", flush=True)


def call(url, method="GET", body=None, auth=None, ctx=None, cert=None, timeout=30):
    """(status, parsed JSON or text) of one request."""
    data = json.dumps(body).encode() if body is not None else None
    headers = {"Content-Type": "application/json"} if data else {}
    if auth:
        headers["Authorization"] = "Basic " + base64.b64encode(auth.encode()).decode()
    handlers = [urllib.request.ProxyHandler({})]
    if url.startswith("https"):
        c = ssl.create_default_context(cafile=str(Path(ctx) / "root-ca.pem"))
        if cert:
            c.load_cert_chain(str(Path(ctx) / "admin.pem"), str(Path(ctx) / "admin-key.pem"))
        handlers.append(urllib.request.HTTPSHandler(context=c))
    req = urllib.request.Request(url, data=data, method=method, headers=headers)
    try:
        with urllib.request.build_opener(*handlers).open(req, timeout=timeout) as resp:
            status, raw = resp.status, resp.read()
    except urllib.error.HTTPError as e:
        status, raw = e.code, e.read()
    except (urllib.error.URLError, OSError) as e:
        return 0, str(e)
    try:
        return status, json.loads(raw)
    except ValueError:
        return status, raw.decode(errors="replace")


def java(certs, method, path, body=None, auth=None):
    base = f"https://127.0.0.1:{cluster.HTTP_BASE}"
    return call(base + path, method, body, auth=auth, ctx=certs, cert=auth is None)


def route(method, path, body=None, auth=None):
    return call(f"http://127.0.0.1:{ROUTE_HTTP}{path}", method, body, auth=auth)


def spawn(cmd, env):
    proc = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    lines = []

    def read():
        for line in proc.stderr:
            lines.append(line.rstrip("\n"))
    threading.Thread(target=read, daemon=True).start()
    return proc, lines


def start_member(binary, certs, root):
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "OSS_NODE_COORDINATION": "stock",
        "OSS_CLUSTER": cluster.CLUSTER,
        "OSS_NODE_ID": member.MEMBER,
        "OSS_TRANSPORT_ADDR": f"127.0.0.1:{member.MEMBER_PORT}",
        "OSS_HTTP_ADDR": f"127.0.0.1:{member.MEMBER_HTTP_PORT}",
        "OSS_DISCOVERY_SEED_HOSTS": ",".join(
            f"127.0.0.1:{cluster.TRANSPORT_BASE + i}" for i in range(3)),
        "OSS_NODE_STOCK_STORAGE": "hybrid",
        "OSS_STORE": "fs",
        "OSS_FS_ROOT": root,
        "OSS_BASE": "stock/",
    }
    return spawn([binary, *security.member_args(certs, member.MEMBER)], env)


def start_route(binary, root, admin_hash):
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "OSS_NODE_ID": "route-1",
        "OSS_HTTP_ADDR": f"127.0.0.1:{ROUTE_HTTP}",
        "OSS_STORE": "fs",
        "OSS_FS_ROOT": root,
        "OSS_BASE": "route/",
        "OSS_SECURITY_ADMIN_USER": "routeadmin",
        "OSS_SECURITY_ADMIN_HASH": admin_hash,
    }
    return spawn([binary], env)


def wait_for(what, check, seconds, lines=None):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        got = check()
        if got:
            return got
        time.sleep(0.5)
    tail = ("\n" + "\n".join(lines[-15:])) if lines else ""
    fail(f"{what} not within {seconds} s{tail}")
    return None


def allowed(status):
    if 200 <= status < 300:
        return True
    if status in (401, 403):
        return False
    return None


def asks(user):
    auth = f"{user}:{PASSWORD}"
    return [
        ("search mx-logs", "GET", "/mx-logs/_search", None, auth),
        ("write mx-logs", "PUT", f"/mx-logs/_doc/{user}", {"by": user}, auth),
        ("search other-logs", "GET", "/other-logs/_search", None, auth),
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", default=str(REPO / "target" / "debug" / "oss-node"))
    parser.add_argument("--home", default=str(REPO / "target" / "stock-rig" / "install" / "bundle-3.10.0"))
    args = parser.parse_args()
    state = rig.load_state()
    if not state or not state.get("certs"):
        fail("needs a rig up with --security --placement --https")
    certs = state["certs"]
    work = tempfile.mkdtemp(prefix="oss-matrix-")
    root = str(Path(work) / "bucket")
    Path(root).mkdir()
    procs = []
    try:
        m, mlines = start_member(args.binary, certs, root)
        procs.append(m)
        admin_hash = security.password_hash(args.home, ADMIN_PASSWORD)
        r, rlines = start_route(args.binary, root, admin_hash)
        procs.append(r)
        admin = f"routeadmin:{ADMIN_PASSWORD}"
        wait_for("the route node", lambda: route("GET", "/", auth=admin)[0] == 200, 60, rlines)
        step("the route node answers")
        # Roles, users and mappings in Java.
        roles = {
            "mx_read": {"cluster_permissions": ["cluster_composite_ops"],
                        "index_permissions": [{"index_patterns": ["mx-*"], "allowed_actions": ["read", "write", "create_index"]}]},
            "mx_dls": {"index_permissions": [{"index_patterns": ["mx-*"], "allowed_actions": ["read"],
                                              "dls": "{\"term\":{\"by\":\"nobody\"}}"}]},
        }
        for name, role in roles.items():
            status, text = java(certs, "PUT", f"/_plugins/_security/api/roles/{name}", role)
            if status not in (200, 201):
                fail(f"role {name}: {status} {text}")
        for user in ("alice", "bob", "carol"):
            status, text = java(certs, "PUT", f"/_plugins/_security/api/internalusers/{user}",
                                {"password": PASSWORD, "backend_roles": []})
            if status not in (200, 201):
                fail(f"user {user}: {status} {text}")
        for name, users in (("mx_read", ["alice", "bob"]), ("mx_dls", ["bob"])):
            status, text = java(certs, "PUT", f"/_plugins/_security/api/rolesmapping/{name}", {"users": users})
            if status not in (200, 201):
                fail(f"mapping {name}: {status} {text}")
        step("roles, users and mappings made in Java")
        # The mirror, then the route node pointed at it.
        status, cstate = java(certs, "GET", "/_cluster/state/metadata?filter_path=metadata.cluster_uuid")
        uuid = cstate["metadata"]["cluster_uuid"] if status == 200 else fail(f"cluster uuid: {status}")

        def mirror_has_users():
            for path in Path(root).rglob("pointer"):
                if "security-mirror" in str(path):
                    return path
            return None
        wait_for("the mirror", mirror_has_users, 120, mlines)
        status, text = route("PUT", "/_cluster/settings", {"persistent": {
            "serverless.security.source": "stock",
            "serverless.stock.base": "stock/",
            "serverless.security.stock_cluster_uuid": uuid,
        }}, auth=admin)
        if status != 200:
            fail(f"route settings: {status} {text}")
        step(f"the route node reads the mirror of {uuid}")
        for name in ("mx-logs", "other-logs"):
            status, text = java(certs, "PUT", f"/{name}", {"settings": {"number_of_replicas": 0}})
            if status not in (200, 201) and "already_exists" not in str(text):
                fail(f"java {name}: {status} {text}")
            java(certs, "PUT", f"/{name}/_doc/1?refresh=true", {"by": "admin"})
            status, text = route("PUT", f"/{name}", {}, auth=admin)
            if status not in (200, 201) and "already_exists" not in str(text):
                fail(f"route {name}: {status} {text}")
            route("PUT", f"/{name}/_doc/1?refresh=true", {"by": "admin"}, auth=admin)

        def alice_signs_in():
            return route("GET", "/mx-logs/_search", auth=f"alice:{PASSWORD}")[0] == 200
        wait_for("alice on the route node", alice_signs_in, 60, rlines)
        # The matrix.
        rows = []
        for user in ("alice", "bob", "carol"):
            for what, method, path, body, auth in asks(user):
                j = allowed(java(certs, method, path, body, auth=auth)[0])
                rs = route(method, path, body, auth=auth)[0]
                rows.append((user, what, j, allowed(rs), rs))
        for user, what, j, rr, rs in rows:
            print(f"  {user:6} {what:18} java={'allow' if j else 'deny ' if j is False else '?    '} "
                  f"route={'allow' if rr else 'deny ' if rr is False else '?    '} ({rs})", flush=True)
        for user, what, j, rr, rs in rows:
            if rr is None or j is None:
                fail(f"{user} {what}: an answer neither allows nor refuses ({rs})")
            if rr and not j:
                fail(f"{user} {what}: the route node allows what Java refuses")
            if user != "bob" and rr != j:
                fail(f"{user} {what}: the route node and Java differ")
            if user == "bob" and rr:
                fail(f"bob {what}: a holder of a filtering role is allowed")
        step("the route node never allows more than Java, and agrees for users without filters")
        # Revocation.
        status, text = java(certs, "PUT", "/_plugins/_security/api/rolesmapping/mx_read", {"users": ["bob"]})
        if status not in (200, 201):
            fail(f"revoking alice: {status} {text}")
        began = time.monotonic()
        wait_for("alice refused on the route node",
                 lambda: route("GET", "/mx-logs/_search", auth=f"alice:{PASSWORD}")[0] in (401, 403), 60, rlines)
        step(f"alice revoked in Java was refused by the route node after {time.monotonic() - began:.1f} s")
        step("ok")
    finally:
        for p in procs:
            p.terminate()
            try:
                p.wait(30)
            except Exception:
                p.kill()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
