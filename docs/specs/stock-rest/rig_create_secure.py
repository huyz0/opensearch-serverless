#!/usr/bin/env python3
"""Rig check: a serverless create through a Rust member under the security plugin.

  rig_create_secure.py [--binary target/debug/oss-node]

Needs a 3-node bundle rig with the security plugin and stock placement installed
by its admin (`scripts/stock-rig/rig.py up --nodes 3 --dist bundle --security
--placement`) and the node binary built with every
feature. It starts two members serving `hybrid,ebs` over one fs object store
(the first serving HTTP on 127.0.0.1:19210) and checks that the member has
Java authorize a create before it writes the index's settings record:

- a wrong password, a user who may only read, and a user who may create only
  other names each get through the member the status and
  body Java answers the same user for that create, and no record is written;
- a bad setting value gets Java's 400 and no record; a key Java would judge
  after the probe key is refused by the member, and no record;
- the user allowed to create gets the create acknowledged, with `filter_path`
  and a YAML answer asked, exactly one record is written and the index names
  it; it goes green on the members and documents written through the member
  by that user are found.

On a rig up with `--https` every Java node serves HTTPS and the member
forwards to them over it, trusting the rig's CA and presenting no
certificate, and the member serves HTTPS with its own certificate. On a
rig up with `--no-detailed-errors` (`http.detailed_errors.enabled:
false`) every check holds the same way: Java's summary of the probe key's
refusal lets the create go on when the elected manager gave it, and the
check also shows that another node sums up the transport hop instead.

Members are stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import base64
import json
import shutil
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import rig_create as rc  # noqa: E402

sys.path.insert(0, str(rc.ROOT / "scripts" / "stock-rig"))
import rig  # noqa: E402
import security  # noqa: E402

PROBE_KEY = "index.~serverless.authorize_only"


def call(method, path, body=None, port=rc.JAVA, user=None, password=None, headers=None):
    """(status, raw body text, headers) of one request, with basic auth when `user` is named."""
    sent = {"Content-Type": "application/json", **(headers or {})}
    if user:
        token = base64.b64encode(f"{user}:{password}".encode()).decode()
        sent["Authorization"] = f"Basic {token}"
    data = json.dumps(body).encode() if isinstance(body, dict) else body
    req = urllib.request.Request(f"{rig.cluster.base(port)}{path}", data=data, method=method, headers=sent)
    try:
        with rig.cluster.opener().open(req, timeout=60) as resp:
            return resp.status, resp.read().decode(errors="replace"), dict(resp.headers)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors="replace"), dict(e.headers)


def as_user(name):
    return {"user": name, "password": security.USERS[name][0]}


def run(binary, log_dir):
    state = rig.load_state()
    if not state or not state.get("certs"):
        rc.fail("needs `rig.py up --nodes 3 --dist bundle --security --placement`")
    certs = state["certs"]
    # Indices a plugin made since the rig installed placement (the ML config index); the
    # security index is already done, by the admin, so this runs anonymously.
    https = bool(state.get("https"))
    tls = ["--cacert", str(Path(certs) / "root-ca.pem")] if https else []
    out = rc.subprocess.run([sys.executable, str(rc.INSTALL), "--url", rig.cluster.base(rc.JAVA), *tls],
                            capture_output=True, text=True, check=False)
    if out.returncode != 0:
        rc.fail(f"install.py: {out.stdout} {out.stderr}")
    for index in ("sec-denied", "other-denied", "sec-bad", "sec-a", "sec-probe"):
        rc.http("DELETE", f"/{index}")
    root = tempfile.mkdtemp(prefix="stock-create-secure-")
    atexit.register(shutil.rmtree, root, True)
    for i, (name, port) in enumerate(rc.MEMBERS.items()):
        rc.member(binary, name, port, root, log_dir, rc.MEMBER_HTTP if i == 0 else None,
                  security.member_args(certs, name, https))

    def joined():
        status, rows = rc.http("GET", "/_cat/nodes?h=name&format=json")
        return status == 200 and all(n in [r["name"] for r in rows] for n in rc.MEMBERS)
    rc.wait("both members in _cat/nodes", joined, 90)
    rc.wait("the member's HTTP", lambda: rc.http("GET", "/_cluster/health", port=rc.MEMBER_HTTP)[0] == 200, 60)
    rc.step(f"members joined over transport TLS; the member and the Java nodes serve {'HTTPS' if https else 'HTTP'}")

    # What Java answers a probe of a user allowed to create: the refusal the member reads as authorized,
    # from the elected manager; with detailed errors off, any other node's answer differs.
    status, state = rc.http("GET", "/_cluster/state/cluster_manager_node,nodes")
    manager = state["nodes"][state["cluster_manager_node"]]["name"]
    java_nodes = sorted(n["name"] for n in state["nodes"].values() if n["name"].startswith("stock-"))
    terse = None
    for name in java_nodes:
        port = rc.JAVA + int(name.rsplit("-", 1)[1])
        status, text, _ = call("PUT", "/sec-probe", {"settings": {PROBE_KEY: True}}, port=port,
                               **as_user("creator"))
        error = json.loads(text)["error"]
        terse = isinstance(error, str)
        unknown = f"unknown setting [{PROBE_KEY}]"
        if terse:
            ok = error.startswith(f"SettingsException[{unknown}") if name == manager \
                else error.startswith("RemoteTransportException[")
        else:
            ok = error["type"] == "settings_exception" and error["reason"].startswith(unknown)
        if status != 400 or not ok:
            rc.fail(f"Java's answer to a probe on {name} (manager {manager}): {status} {text}")
        rc.step(f"{name}{' (manager)' if name == manager else ''} refuses the probe key after authorizing: {text[:200]}")
    rc.step(f"detailed errors {'off' if terse else 'on'}")

    hybrid = {"index.serverless.storage.mode": "hybrid", "number_of_shards": 1, "refresh_interval": "1s"}
    stock = {"number_of_shards": 1}
    cases = [
        ("a wrong password", "sec-denied", {"user": "creator", "password": "wrong"}, {}),
        ("a user who may only read", "sec-denied", as_user("reader"), {}),
        ("a name outside the user's index patterns", "other-denied", as_user("creator"), {}),
    ]
    for what, index, who, extra in cases:
        got = call("PUT", f"/{index}", {"settings": hybrid, **extra}, port=rc.MEMBER_HTTP, **who)
        java = call("PUT", f"/{index}", {"settings": stock, **extra}, **who)
        if got[0] not in (401, 403) or (got[0], got[1]) != (java[0], java[1]):
            rc.fail(f"{what}: member {got[0]} {got[1]} | java {java[0]} {java[1]}")
        if got[0] == 401 and "WWW-Authenticate" not in got[2] and "www-authenticate" not in got[2]:
            rc.fail(f"{what}: no challenge relayed: {got[2]}")
        rc.step(f"{what}: {got[0]} as Java answers it: {got[1][:120]}")
    for what, setting, says in [("a bad value", {"number_of_replicas": "x"}, ""),
                                ("another bad value", {"index.translog.durability": "bogus"}, ""),
                                ("a key judged after the probe key", {"index.~x": "1"}, "must judge last")]:
        got = call("PUT", "/sec-bad", {"settings": {**hybrid, **setting}}, port=rc.MEMBER_HTTP,
                   **as_user("creator"))
        if got[0] != 400 or says not in got[1]:
            rc.fail(f"{what}: {got[0]} {got[1]}")
        rc.step(f"{what}: 400 {got[1][:160]}")
    for index in ("sec-denied", "other-denied", "sec-bad"):
        if rc.http("HEAD", f"/{index}")[0] != 404:
            rc.fail(f"{index} was created")
    if rc.records(root):
        rc.fail(f"records written by refused creates: {rc.records(root)}")
    rc.step("no index created and no record written by a refused create")

    got = call("PUT", "/sec-a?filter_path=acknowledged", {"settings": hybrid}, port=rc.MEMBER_HTTP,
               headers={"Accept": "application/yaml"}, **as_user("creator"))
    if got[0] != 200 or "acknowledged: true" not in got[1]:
        rc.fail(f"authorized create: {got[0]} {got[1]}")
    written = rc.records(root)
    if len(written) != 1:
        rc.fail(f"records after the authorized create: {written}")
    status, answer = rc.http("GET", "/sec-a/_settings?flat_settings=true")
    if answer["sec-a"]["settings"].get(rc.RECORD_KEY) != written[0]:
        rc.fail(f"sec-a names {answer['sec-a']['settings'].get(rc.RECORD_KEY)}, written {written}")
    rc.step(f"authorized create acknowledged as asked ({got[1].strip()!r}); one record {written[0]}, named by the index")

    status, answer = rc.http("GET", "/_cluster/health/sec-a?wait_for_status=green&timeout=60s")
    if answer.get("status") != "green":
        rc.fail(f"sec-a not green: {answer}")
    lines = "".join(json.dumps({"index": {"_index": "sec-a", "_id": str(i)}}) + "\n"
                    + json.dumps({"n": i}) + "\n" for i in range(50)).encode()
    got = call("POST", "/_bulk", lines, port=rc.MEMBER_HTTP, headers={"Content-Type": "application/x-ndjson"},
               **as_user("creator"))
    if got[0] != 200 or json.loads(got[1]).get("errors"):
        rc.fail(f"bulk: {got[0]} {got[1][:300]}")

    def found():
        got = call("POST", "/sec-a/_mget", {"ids": [str(i) for i in range(50)]}, port=rc.MEMBER_HTTP,
                   **as_user("reader"))
        return got[0] == 200 and all(d.get("found") for d in json.loads(got[1])["docs"])
    rc.wait("all 50 documents found by the reader", found, 30)
    rc.step("sec-a green on the members; 50 documents written by creator and read by reader through the member")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(rc.ROOT / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    log_dir = tempfile.mkdtemp(prefix="stock-create-secure-logs-")
    print(f"member logs in {log_dir}", flush=True)
    run(args.binary, log_dir)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
