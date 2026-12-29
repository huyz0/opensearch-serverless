"""A Rust member holding stock copies restarted on the stock rig (docs/specs/stock-gateway-restart).

With `rig.py up --nodes 2` running, starts a Rust member holding stock shards
beside the Java nodes and checks that what it held on its disk comes back:

- `primary`: a primary with no replica on the Rust member takes writes, then
  the member is killed (SIGKILL) and started again over the same disk. The
  manager finds the copy through the member's gateway answer, allocates the
  primary back to it from its own files, and every acknowledged write is
  there.
- `replica`: a primary on `stock-1` with a replica on the Rust member; the
  member is killed, the primary takes more writes, and the member started
  again. The replica comes back in sync and holds every write.

Exits 1 on any failure.

    python3 docs/specs/stock-gateway-restart/rig_restart.py [--binary target/debug/oss-node]
"""
import argparse
import shutil
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-recovery-source"))
import rig_replicas as rig  # noqa: E402

# Every member process started, each killed at the end.
STARTED = []


def start(binary, root):
    member = rig.member(binary, root)
    STARTED.append(member[0])
    return member

FIRST, MORE = 2_000, 1_000


def count(index):
    rig.call("POST", f"/{index}/_refresh")
    return rig.call("GET", f"/{index}/_count")["count"]


def restarted(binary, root, member):
    """Kills `member` hard and starts it again over `root`."""
    proc, lines = member
    proc.kill()
    proc.wait()
    rig.wait("the member to leave", lambda: rig.RUST not in names(), 120)
    return start(binary, root)


def names():
    return {v["name"] for v in rig.call("GET", "/_nodes")["nodes"].values()}


def primary(binary, root, member):
    index = "rig-restart-primary"
    rig.create(index, rig.RUST)
    rig.load(index, 0, FIRST)
    rig.call("POST", f"/{index}/_flush")
    # Acknowledged after the flush: in the translog only.
    rig.load(index, FIRST, MORE)
    member = restarted(binary, root, member)
    rig.wait("the member back", lambda: rig.RUST in names(), 120)
    rig.wait(f"{index} primary back on the member",
             lambda: rig.copies(index) == [(rig.RUST, True, "STARTED")], 300)
    got = count(index)
    if got != FIRST + MORE:
        raise RuntimeError(f"{index}: {got} documents after the restart, not {FIRST + MORE}")
    opened = [l for l in member[1] if "stock shard copy ready" in l and index in l]
    if not opened:
        raise RuntimeError(f"{index}: the restarted member never opened its copy")
    return member


def replica(binary, root, member):
    index = "rig-restart-replica"
    rig.create(index, rig.JAVA_NODE)
    rig.load(index, 0, FIRST)
    rig.add_replica(index, rig.JAVA_NODE, rig.RUST)
    rig.settled(index, FIRST, True)
    proc, lines = member
    proc.kill()
    proc.wait()
    rig.wait("the member to leave", lambda: rig.RUST not in names(), 120)
    rig.load(index, FIRST, MORE)
    member = start(binary, root)
    want = sorted([(rig.JAVA_NODE, True, "STARTED"), (rig.RUST, False, "STARTED")], key=str)
    rig.wait(f"{index} replica back on the member", lambda: sorted(rig.copies(index), key=str) == want, 300)
    rig.settled(index, FIRST + MORE, True)
    rig.call("POST", f"/{index}/_refresh")
    got = rig.call("GET", f"/{index}/_count?preference=_only_nodes:{rig.RUST}")["count"]
    if got != FIRST + MORE:
        raise RuntimeError(f"{index}: the member's copy counts {got}, not {FIRST + MORE}")
    return member


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    p.add_argument("--only", choices=["primary", "replica"])
    p.add_argument("--keep", action="store_true", help="leave the member's files and log behind")
    args = p.parse_args()
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-restart-"))
    member = start(args.binary, root)
    failed = False
    try:
        rig.wait("the member to join", lambda: rig.RUST in names(), 120)
        for name, case in [("primary", primary), ("replica", replica)]:
            if args.only and args.only != name:
                continue
            started = time.time()
            try:
                member = case(args.binary, root, member)
                print(f"PASS {name} ({time.time() - started:.0f} s)")
            except RuntimeError as e:
                failed = True
                print(f"FAIL {name}: {e}")
    finally:
        for proc in STARTED:
            proc.kill()
            proc.wait()
        lines = member[1]
        if failed or args.keep:
            log = root / "member.log"
            log.write_text("\n".join(lines))
            print(f"member log: {log}")
        else:
            shutil.rmtree(root, ignore_errors=True)
        for index in ("rig-restart-primary", "rig-restart-replica"):
            try:
                rig.call("DELETE", f"/{index}")
            except RuntimeError:
                pass
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
