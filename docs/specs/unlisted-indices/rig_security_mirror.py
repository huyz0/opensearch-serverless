#!/usr/bin/env python3
"""The security config mirror written by a Rust member of a stock cluster
running the security plugin (docs/specs/unlisted-indices AC-34 and AC-35).

  rig_security_mirror.py [--binary target/debug/oss-node]

Needs a rig up with the security plugin and HTTPS
(`scripts/stock-rig/rig.py up --nodes 3 --dist bundle --security --placement --https`)
and the node binary built with every feature. It checks, printing each step:

- a member holding storage joins and, as the only member announcing the
  mirror, publishes a pointer and a body under its base within a heartbeat;
- the body holds the config types the plugin stores, no `audit`, and no
  password hash other than bcrypt; the pointer names Java's cluster uuid and
  the config index's uuid;
- a user created through the plugin's REST API reaches the body within a few
  seconds (the reload broadcast wakes the writer), under a new body key, the
  old one retired;
- with nothing changed, the next heartbeat moves only `checked_at`.

The member is stopped at the end; `rig.py down` stops the rest. Exits 1 on
the first failed check.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO / "scripts" / "stock-rig"))
sys.path.insert(0, str(REPO / "docs" / "specs" / "stock-transport-tls"))
import cluster  # noqa: E402
import member  # noqa: E402
import rig  # noqa: E402
import security  # noqa: E402
from rig_security_reload import put_user  # noqa: E402


def fail(why):
    print(f"security-mirror: FAILED: {why}", flush=True)
    sys.exit(1)


def step(what):
    print(f"security-mirror: {what}", flush=True)


def start(binary, certs, root):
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
    }
    proc = subprocess.Popen([binary, *security.member_args(certs, member.MEMBER)], env=env,
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    lines = []

    def read():
        for line in proc.stderr:
            lines.append(line.rstrip("\n"))
    threading.Thread(target=read, daemon=True).start()
    return proc, lines


def find(root, name):
    for path in Path(root).rglob(name):
        return path
    return None


def pointer(root):
    path = find(root, "pointer")
    if path is None or "security-mirror" not in str(path):
        return None
    data = path.read_bytes()
    text = data[data.index(b"security-mirror 1"):].decode()
    fields = {}
    for line in text.splitlines():
        key, _, rest = line.partition(" ")
        fields.setdefault(key, []).append(rest)
    return fields, path


def body(root, ptr):
    key = ptr["body"][0].split(" ")[0]
    path = find(root, key)
    return json.loads(path.read_bytes()) if path else None


def wait_for(what, check, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        got = check()
        if got:
            return got
        time.sleep(0.5)
    fail(f"{what} not within {seconds} s")
    return None


def wait_for_quiet(check, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if check():
            return True
        time.sleep(0.5)
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", default=str(REPO / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    state = rig.load_state()
    if not state or not state.get("certs"):
        fail("needs a rig up with --security --placement --https")
    certs = state["certs"]
    work = tempfile.mkdtemp(prefix="oss-mirror-")
    root = str(Path(work) / "bucket")
    Path(root).mkdir()
    proc, lines = start(args.binary, certs, root)
    try:
        def joined():
            status, nodes = cluster.http("GET", "/_cat/nodes?h=name&format=json")
            return status == 200 and any(n.get("name") == member.MEMBER for n in nodes)
        if not wait_for_quiet(joined, 120):
            fail("the member never joined: " + "\n".join(lines[-15:]))
        step("the member joined")
        first = wait_for("a pointer", lambda: pointer(root), 90)
        ptr, _ = first
        status, cstate = cluster.http("GET", "/_cluster/state/metadata?filter_path=metadata.cluster_uuid")
        if ptr["cluster"][0] != cstate["metadata"]["cluster_uuid"]:
            fail(f"the pointer names cluster {ptr['cluster']}, Java {cstate}")
        status, idx = cluster.http("GET", "/.opendistro_security/_settings/index.uuid?expand_wildcards=all")
        uuid = next(iter(idx.values()))["settings"]["index"]["uuid"] if status == 200 else None
        if uuid and ptr["index"][0] != uuid:
            fail(f"the pointer names index {ptr['index']}, Java {uuid}")
        b = body(root, ptr)
        if b is None:
            fail("the pointer names no body")
        if "audit" in b or "internalusers" not in b or "roles" not in b:
            fail(f"the body's types: {sorted(b)}")
        hashes = [u.get("hash") for u in b["internalusers"].values() if "hash" in u]
        if any(not h.startswith("$2") for h in hashes):
            fail(f"a hash that is not bcrypt was copied: {hashes}")
        step(f"published: types {sorted(b)}, {len(b['internalusers'])} users, "
             f"checked {ptr['checked'][0]}")
        name = f"mirror-{int(time.time())}"
        status, text = put_user(certs, name)
        if status not in (200, 201):
            fail(f"creating {name} answered {status}: {text}")
        began = time.monotonic()

        def has_user():
            got = pointer(root)
            if not got:
                return None
            b = body(root, got[0])
            return got if b and name in b.get("internalusers", {}) else None
        changed, _ = wait_for(f"{name} in the mirror", has_user, 15)
        took = time.monotonic() - began
        old_key = ptr["body"][0].split(" ")[0]
        if changed["body"][0].split(" ")[0] == old_key:
            fail("the body key did not change")
        if not any(r.startswith(old_key + " ") for r in changed.get("retired", [])):
            fail(f"the old body is not retired: {changed.get('retired')}")
        step(f"a new user reached the mirror in {took:.1f} s, old body retired")
        beat = wait_for("a heartbeat", lambda: (lambda p: p and p[0]["checked"] != changed["checked"] and p[0])(pointer(root)), 90)
        if beat["body"] != changed["body"]:
            fail("a heartbeat changed the body")
        step(f"heartbeat moved checked_at only: {changed['checked'][0]} -> {beat['checked'][0]}")
        warned = [l for l in lines if "security mirror was not published" in l]
        if warned:
            fail(f"the member warned: {warned[-1]}")
        step("ok")
    finally:
        proc.terminate()
        try:
            proc.wait(30)
        except Exception:
            proc.kill()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
