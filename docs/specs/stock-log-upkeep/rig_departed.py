#!/usr/bin/env python3
"""A member that writes and then leaves for good: the lowest live member
collects its write log, so its lease names no epoch and its log slots are
deleted, while the index keeps every document (docs/specs/stock-log-upkeep,
AC-9).

  rig_departed.py [--binary target/debug/oss-node]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. Two members share one fs
bucket; both write to one hybrid index of two shards through Java, then
rust-2 stops for good. Once its lease runs out and the state no longer lists
it, rust-1 (the only live member) judges its log at its next look (a minute
apart): the shards rust-2 wrote to are promoted on rust-1, replayed and
published, so the log goes. The members are stopped at the end; `rig.py
down` stops the rest.
"""
import argparse
import atexit
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-index-delete"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import rig_delete  # noqa: E402
from rig_lifecycle import INSTALL, JAVA, MEMBERS, Member, call, fail, nodes, step, wait  # noqa: E402
from rig_upkeep import epochs, write  # noqa: E402

INDEX = "upkeep"
GONE = "rust-2"


def slots(root, name):
    """The blobs left in member `name`'s write log."""
    top = os.path.join(root, "nodelog", name)
    return sum(len(files) for _, _, files in os.walk(top))


def run(binary, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    call("DELETE", f"/{INDEX}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-departed-")
    atexit.register(shutil.rmtree, root, True)
    members = {name: Member(binary, name, p, root, log_dir) for name, p in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("both members in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 60)
    rig_delete.make(INDEX, 100)
    total = 100
    for _ in range(5):
        write(total, 100)
        total += 100
        if epochs(root, GONE):
            break
    if not epochs(root, GONE):
        fail(f"{GONE} wrote nothing: its lease names no epoch")
    step(f"{GONE} wrote: lease names {epochs(root, GONE)}, {slots(root, GONE)} log blobs")
    members[GONE].stop()
    wait(f"{GONE} gone", lambda: GONE not in nodes(), 60)
    status, _ = rig_delete.health(INDEX, "green", 120)
    if status != "green":
        fail(f"{INDEX} {status} after {GONE} left")
    start = time.monotonic()
    wait(f"{GONE}'s lease naming no epoch", lambda: not epochs(root, GONE), 15 * 60)
    step(f"collected {int(time.monotonic() - start)} s after {GONE} left")
    wait(f"{GONE}'s log blobs deleted", lambda: slots(root, GONE) == 0, 3 * 60)
    step(f"{GONE}'s write log holds no blob")
    count = call("GET", f"/{INDEX}/_count")
    if count.get("count") != total:
        fail(f"{INDEX} counts {count}, wrote {total}")
    step(f"{INDEX} counts {total}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-departed-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
