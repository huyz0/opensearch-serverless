#!/usr/bin/env python3
"""A member restarted after writes keeps no earlier process's write-log
epoch in its lease once its shards publish, and never numbers an epoch
below one used (docs/specs/stock-log-upkeep, AC-6).

  rig_upkeep.py [--binary target/debug/oss-node] [--restarts 3]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. Two members share one fs
bucket. Each round writes to one hybrid index through Java, then stops and
starts both members; the lease must name an earlier process's epoch right
after a restart, and none once the pass settles them (its first look is a
minute after the start, a later one ten minutes after one that waited).
After a restart with nothing left to inherit, a write must open an epoch
numbered above every one used before, and the index must count every
document at the end. The members are stopped at the end; `rig.py down`
stops the rest.
"""
import argparse
import atexit
import json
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
import rig_delete  # noqa: E402
from rig_lifecycle import INSTALL, JAVA, MEMBERS, Member, call, fail, nodes, step, wait  # noqa: E402

INDEX = "upkeep"


def epochs(root, name):
    """The write-log epochs member `name`'s lease names: the fs store keeps
    a register's generation ahead of its JSON value."""
    with open(os.path.join(root, "cluster", "members", f"lease-{name}"), "rb") as f:
        raw = f.read()
    # The generation is binary and may hold a "{" byte itself.
    at = raw.index(b"{")
    while True:
        try:
            lease = json.loads(raw[at:].decode())
            break
        except ValueError:
            at = raw.index(b"{", at + 1)
    return [e["epoch"] for e in lease.get("node_log", [])]


def write(start, count):
    lines = []
    for i in range(start, start + count):
        lines.append(json.dumps({"index": {"_index": INDEX, "_id": str(i)}}))
        lines.append(json.dumps({"n": i}))
    answer = call("POST", "/_bulk?refresh=true", "\n".join(lines) + "\n")
    if answer.get("errors"):
        fail("writes failed")


def run(binary, restarts, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    call("DELETE", f"/{INDEX}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-upkeep-")
    atexit.register(shutil.rmtree, root, True)
    members = {name: Member(binary, name, p, root, log_dir) for name, p in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("both members in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 60)
    rig_delete.make(INDEX, 100)
    total = 100
    most = 0
    used = {name: 0 for name in MEMBERS}
    for round_ in range(restarts):
        write(total, 100)
        total += 100
        for m in members.values():
            m.stop()
        wait("both members gone", lambda: not any(n in nodes() for n in MEMBERS), 60)
        for name, p in MEMBERS.items():
            members[name] = Member(binary, name, p, root, log_dir)
        wait("both members back", lambda: all(n in nodes() for n in MEMBERS), 60)
        status, _ = rig_delete.health(INDEX, "green", 120)
        if status != "green":
            fail(f"{INDEX} {status} after restart {round_ + 1}")
        named = {name: epochs(root, name) for name in MEMBERS}
        most = max(most, *(len(e) for e in named.values()))
        used = {n: max([used[n], *named[n]]) for n in MEMBERS}
        step(f"restart {round_ + 1}: leases name {named}")
    if most < 2:
        fail("no restart left an earlier process's epoch in a lease")
    start = time.monotonic()
    wait("each lease naming no epoch",
         lambda: all(not epochs(root, name) for name in MEMBERS), 15 * 60)
    step(f"settled {int(time.monotonic() - start)} s after the last restart")
    for m in members.values():
        m.stop()
    wait("both members gone", lambda: not any(n in nodes() for n in MEMBERS), 60)
    for name, p in MEMBERS.items():
        members[name] = Member(binary, name, p, root, log_dir)
    wait("both members back", lambda: all(n in nodes() for n in MEMBERS), 60)
    status, _ = rig_delete.health(INDEX, "green", 120)
    if status != "green":
        fail(f"{INDEX} {status} after the restart with nothing inherited")
    write(total, 100)
    total += 100
    opened = {name: epochs(root, name) for name in MEMBERS}
    if not any(opened.values()):
        fail("no member opened an epoch for the last write")
    if any(e <= used[n] for n in MEMBERS for e in opened[n]):
        fail(f"an epoch number went back: used {used}, then {opened}")
    step(f"after a restart with nothing inherited: {opened}, above {used}")
    count = call("GET", f"/{INDEX}/_count")
    if count.get("count") != total:
        fail(f"{INDEX} counts {count}, wrote {total}")
    step(f"{INDEX} counts {total}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--restarts", type=int, default=3)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-upkeep-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.restarts, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
