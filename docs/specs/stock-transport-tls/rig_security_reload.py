#!/usr/bin/env python3
"""A change to the security plugin's configuration with a Rust member joined
(docs/specs/stock-transport-tls AC-9).

  rig_security_reload.py [--binary target/debug/oss-node]

Needs a rig up with the security plugin and HTTPS
(`scripts/stock-rig/rig.py up --nodes 3 --dist bundle --security --placement --https`)
and the node binary built with every feature. It checks, printing each step:

- the plugin's admin certificate creates an internal user through
  `PUT _plugins/_security/api/internalusers/<name>` before the member joins;
- the member `rust-1` joins;
- the same call for another user then answers 200 or 201: the plugin's reload
  broadcast (`cluster:admin/opendistro_security/config/update[n]`) reaches
  every node, the member included, and a node that does not answer fails the
  change with 500 "Failed node [...]";
- the member logs the broadcast's types.

The member is stopped at the end; `rig.py down` stops the rest. Exits 1 on
the first failed check.
"""
import argparse
import json
import ssl
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO / "scripts" / "stock-rig"))
import cluster  # noqa: E402
import member  # noqa: E402
import rig  # noqa: E402


def fail(why):
    print(f"security-reload: FAILED: {why}", flush=True)
    sys.exit(1)


def step(what):
    print(f"security-reload: {what}", flush=True)


def put_user(certs, name):
    ctx = ssl.create_default_context(cafile=str(Path(certs) / "root-ca.pem"))
    ctx.load_cert_chain(str(Path(certs) / "admin.pem"), str(Path(certs) / "admin-key.pem"))
    body = json.dumps({"password": "Rig-pw-123456789!", "backend_roles": []}).encode()
    req = urllib.request.Request(
        f"https://127.0.0.1:{cluster.HTTP_BASE}/_plugins/_security/api/internalusers/{name}",
        data=body, method="PUT", headers={"Content-Type": "application/json"})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                                         urllib.request.HTTPSHandler(context=ctx))
    try:
        with opener.open(req, timeout=60) as resp:
            return resp.status, resp.read().decode(errors="replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors="replace")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", default=str(REPO / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    state = rig.load_state()
    if not state or not state.get("certs"):
        fail("needs a rig up with --security --placement --https")
    certs = state["certs"]
    suffix = str(int(time.time()))
    status, body = put_user(certs, f"before-{suffix}")
    if status not in (200, 201):
        fail(f"the user change before the member answered {status}: {body}")
    step(f"before the member joined: {status}")
    joined = member.Member(args.binary, certs=certs)
    try:
        end = time.monotonic() + 120
        while time.monotonic() < end:
            status, nodes = cluster.http("GET", "/_cat/nodes?h=name&format=json")
            if status == 200 and any(n.get("name") == member.MEMBER for n in nodes):
                break
            time.sleep(1)
        else:
            fail("the member never joined: " + "\n".join(joined.lines[-10:]))
        step("the member joined")
        status, body = put_user(certs, f"with-{suffix}")
        if status not in (200, 201):
            fail(f"the user change with the member joined answered {status}: {body}")
        step(f"with the member joined: {status}")
        time.sleep(1)
        logged = joined.logged("the stock cluster's security configuration changed")
        if not logged:
            fail("the member logged no reload broadcast")
        step(f"the member logged the broadcast: types {logged[-1].get('types')}")
        step("ok")
    finally:
        joined.proc.terminate()
        try:
            joined.proc.wait(30)
        except Exception:
            joined.proc.kill()


if __name__ == "__main__":
    main()
