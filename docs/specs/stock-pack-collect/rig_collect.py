#!/usr/bin/env python3
"""A deleted `hybrid` index's node packs are collected by the members, in
the stock rig (docs/specs/stock-pack-collect, AC-4).

  rig_collect.py [--binary target/debug/oss-node] [--docs 200]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. Two members share one fs
bucket. It writes one hybrid index through Java, checks its bytes are in
node packs, deletes it, and waits for the packs to go: the reclaim removes
the commit registers about two minutes after the delete, and the collector
deletes a pack 15 minutes after it landed once two passes of the elected
member, a window apart, find nothing naming it. The run takes about 35
minutes. The members are stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import os
import re
import shutil
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-index-delete"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
import rig_delete  # noqa: E402
from rig_lifecycle import INSTALL, JAVA, MEMBERS, Member, call, fail, nodes, step, wait  # noqa: E402
import subprocess  # noqa: E402

INDEX = "collect-gone"
PACK = re.compile(r"packs/[^/]+/e=\d+/\d+$")


def packs(root):
    """The node packs in the bucket under `root`."""
    return sorted(p for p in rig_delete.files(root, "packs/") if PACK.search(p))


def run(binary, docs, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    call("DELETE", f"/{INDEX}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-collect-")
    atexit.register(shutil.rmtree, root, True)
    members = {name: Member(binary, name, p, root, log_dir) for name, p in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("both members in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 60)
    call("PUT", "/_cluster/settings", {"transient": rig_delete.SHORT})
    atexit.register(lambda: call("PUT", "/_cluster/settings",
                                 {"transient": {k: None for k in rig_delete.SHORT}}))
    uuid = rig_delete.make(INDEX, docs)
    call("POST", f"/{INDEX}/_flush")
    written = wait("node packs in the bucket", lambda: packs(root), 60)
    step(f"{docs} documents; {len(written)} node packs: {[os.path.relpath(p, root) for p in written][:4]}")
    call("DELETE", f"/{INDEX}")
    wait("the reclaim", lambda: not rig_delete.files(root, f"{INDEX}#{uuid}#"), 300)
    step("deleted; its commit registers reclaimed")
    start = time.monotonic()
    end = start + 50 * 60
    while packs(root):
        if time.monotonic() > end:
            fail(f"packs left after 50 minutes: {[os.path.relpath(p, root) for p in packs(root)]}")
        time.sleep(15)
    step(f"every node pack collected {int(time.monotonic() - start)} s after the reclaim")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=200)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-collect-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
