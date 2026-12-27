#!/usr/bin/env python3
"""A deleted `hybrid` index's node packs are collected by the members, in
the stock rig (docs/specs/stock-pack-collect, AC-4).

  rig_collect.py [--binary target/debug/oss-node] [--docs 200]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. Two members share one fs
bucket. It writes two hybrid indices through Java, one flush apart so their
bytes land in different node packs, deletes one, restarts the members and
writes a third index: a live member's newest block of reserved ordinals is
never judged (an ordinal there may be reserved and not yet written), and the
first pack after a restart starts a new epoch. The reclaim removes the deleted index's commit registers about
two minutes after the delete, and the collector deletes a pack 15 minutes
after it landed once two passes of the elected member, a window apart, find
nothing naming it. The kept index's packs must stay and it must still count
its documents. The run takes about 40 minutes. The members are stopped at
the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import glob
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
KEPT = "collect-kept"
LATER = "collect-later"
PACK = re.compile(r"packs/[^/]+/e=\d+/\d+$")


def packs(root):
    """The node packs in the bucket under `root`."""
    return sorted(p for p in rig_delete.files(root, "packs/") if PACK.search(p))


def run(binary, docs, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    for name in (INDEX, KEPT, LATER):
        call("DELETE", f"/{name}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-collect-")
    atexit.register(shutil.rmtree, root, True)
    members = {name: Member(binary, name, p, root, log_dir) for name, p in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("both members in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 60)
    call("PUT", "/_cluster/settings", {"transient": rig_delete.SHORT})
    atexit.register(lambda: call("PUT", "/_cluster/settings",
                                 {"transient": {k: None for k in rig_delete.SHORT}}))
    rig_delete.make(KEPT, docs)
    call("POST", f"/{KEPT}/_flush")
    kept = wait("the kept index's node packs", lambda: packs(root), 60)
    uuid = rig_delete.make(INDEX, docs)
    call("POST", f"/{INDEX}/_flush")
    wait("the deleted index's node packs", lambda: len(packs(root)) > len(kept), 60)
    gone = sorted(set(packs(root)) - set(kept))
    step(f"{docs} documents each; kept index {len(kept)} packs, deleted index {len(gone)} packs")
    call("DELETE", f"/{INDEX}")
    wait("the reclaim", lambda: not rig_delete.files(root, f"{INDEX}#{uuid}#"), 300)
    step("deleted; its commit registers reclaimed")
    for m in members.values():
        m.stop()
    wait("both members gone", lambda: not any(n in nodes() for n in MEMBERS), 60)
    for name, p in MEMBERS.items():
        members[name] = Member(binary, name, p, root, log_dir)
    wait("both members back", lambda: all(n in nodes() for n in MEMBERS), 60)
    rig_delete.make(LATER, docs)
    call("POST", f"/{LATER}/_flush")
    wait("a new epoch on each member", lambda: all(
        len(glob.glob(os.path.join(root, "packs", m, "e=*"))) > 1 for m in MEMBERS), 60)
    step("members restarted and wrote again: their earlier packs are in an epoch no longer the newest")
    start = time.monotonic()
    end = start + 60 * 60
    while any(os.path.exists(p) for p in gone):
        if time.monotonic() > end:
            fail(f"packs left after 60 minutes: {[os.path.relpath(p, root) for p in gone]}")
        time.sleep(15)
    step(f"the deleted index's packs collected {int(time.monotonic() - start)} s after the restart")
    missing = [os.path.relpath(p, root) for p in kept if not os.path.exists(p)]
    if missing:
        fail(f"the kept index's packs went: {missing}")
    status, _ = rig_delete.health(KEPT, "green", 120)
    if status != "green":
        fail(f"{KEPT} {status} after the restart")
    count = call("GET", f"/{KEPT}/_count")
    if count.get("count") != docs:
        fail(f"the kept index counts {count}")
    step(f"the kept index's packs kept; it counts {docs}")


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
