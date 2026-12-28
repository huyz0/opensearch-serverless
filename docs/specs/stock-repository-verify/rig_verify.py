#!/usr/bin/env python3
"""Repository verification with a Rust member in the stock rig
(docs/specs/stock-repository-verify, AC-6).

  rig_verify.py [--binary target/debug/oss-node]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`,
which gives every Java node the shared `path.repo` run/repo) and the node
binary built with every feature. One member serving hybrid and ebs joins,
reading stock repositories under run/repo/main. It checks, printing each
step:

- an fs repository under the member's root registers with verification on
  (the default) and `_verify` names every node, the member among them;
- so does one outside the member's root, which the member does not read;
- a read-only registration of the first verifies too.

The member is stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
import cluster  # noqa: E402
from rig_lifecycle import INSTALL, Member, fail, nodes, step, wait  # noqa: E402

RUN = ROOT / "target" / "stock-rig" / "run"
MAIN, OUTSIDE = RUN / "repo" / "main", RUN / "repo" / "outside"


def verified(name, location, readonly=False):
    for path in (MAIN, OUTSIDE):
        path.mkdir(parents=True, exist_ok=True)
        shutil.chown(path.parent, 65534, 65534)
        shutil.chown(path, 65534, 65534)
    settings = {"location": str(location), **({"readonly": True} if readonly else {})}
    status, answer = cluster.http("PUT", f"/_snapshot/{name}", {"type": "fs", "settings": settings},
                                  port=cluster.HTTP_BASE)
    if status != 200:
        fail(f"registering {name} with verification: {status} {answer}")
    status, answer = cluster.http("POST", f"/_snapshot/{name}/_verify", None, port=cluster.HTTP_BASE)
    names = sorted(n["name"] for n in answer.get("nodes", {}).values()) if status == 200 else []
    if status != 200 or "rust-1" not in names:
        fail(f"verifying {name}: {status} {answer}")
    cluster.http("DELETE", f"/_snapshot/{name}", None, port=cluster.HTTP_BASE)
    return names


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{cluster.HTTP_BASE}"],
                                       capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    root, logs = tempfile.mkdtemp(prefix="stock-verify-"), tempfile.mkdtemp(prefix="stock-verify-logs-")
    atexit.register(shutil.rmtree, root, True)
    print(f"member logs in {logs}", flush=True)
    MAIN.mkdir(parents=True, exist_ok=True)
    member = Member(args.binary, "rust-1", 19310, root, logs, {"OSS_STOCK_REPO_ROOTS": str(MAIN)})
    atexit.register(member.stop)
    wait("rust-1 in _cat/nodes", lambda: "rust-1" in nodes(), 60)
    step("placement installed, member rust-1 reading run/repo/main joined")
    names = verified("inside", MAIN / "verify")
    step(f"a repository under the member's root registered and verified on {names}")
    names = verified("outside", OUTSIDE / "verify")
    step(f"a repository outside the member's root registered and verified on {names}")
    verified("inside", MAIN / "verify", readonly=True)
    step("a read-only registration verified on every node")
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
