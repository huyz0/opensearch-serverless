"""A Rust primary's replica phases tried again, on the stock rig (docs/specs/stock-replica-retry).

With `rig.py up --nodes 2` running, starts a Rust member holding stock shards
beside the Java nodes, as an otherwise unused uid so that a firewall rule can
reset only its own connections. A primary on the member with a replica on
the Java node that is not the manager takes bulks while every connection
from the member to that node's transport port is reset for a few seconds
(the member keeps its link to the manager). The member must try the
replica phases again rather than fail the replica: the replica stays in
sync under the same allocation id, and both copies count every write.

Needs root (iptables, setpriv). Exits 1 on any failure.

    python3 docs/specs/stock-replica-retry/rig_retry.py [--binary target/debug/oss-node]
"""
import argparse
import os
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-recovery-source"))
import rig_replicas as rig  # noqa: E402

INDEX = "rig-replica-retry"
NOBODY = 4242  # an unused uid: the rig runs its Java nodes as nobody
# Each Java node's transport port: the replica goes on the one that is not
# the manager, so cutting it leaves the member's link to the manager.
TRANSPORT = {"stock-0": 19300, "stock-1": 19301}
CUT_SECONDS = 4
BATCH, BATCHES = 50, 120


def rule(port):
    return ["OUTPUT", "-o", "lo", "-p", "tcp", "--dport", str(port),
            "-m", "owner", "--uid-owner", str(NOBODY), "-j", "REJECT", "--reject-with", "tcp-reset"]


def uncut():
    for port in TRANSPORT.values():
        while subprocess.run(["iptables", "-C", *rule(port)], capture_output=True).returncode == 0:
            subprocess.run(["iptables", "-D", *rule(port)], capture_output=True)


def wrapper(binary, root):
    """A launcher running `binary` as nobody, its environment kept."""
    run = root / "run-as-nobody.sh"
    run.write_text(f"#!/bin/sh\nexec setpriv --reuid={NOBODY} --regid={NOBODY} --clear-groups {binary}\n")
    run.chmod(0o755)
    return run


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    args = p.parse_args()
    uncut()
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-retry-"))
    os.chmod(root, 0o777)
    proc, lines = rig.member(wrapper(Path(args.binary).resolve(), root), root)
    failed = False
    try:
        rig.wait("the member to join", lambda: rig.RUST in {n["name"] for n in rig.call("GET", "/_nodes")["nodes"].values()}, 120)
        manager = rig.call("GET", "/_cluster/state/cluster_manager_node/")["cluster_manager_node"]
        names = {k: v["name"] for k, v in rig.call("GET", "/_nodes")["nodes"].items()}
        java = next(n for n in TRANSPORT if n != names.get(manager))
        rig.create(INDEX, rig.RUST)
        rig.add_replica(INDEX, rig.RUST, java)
        before = rig.in_sync(INDEX)[0]
        errors = []

        def write():
            try:
                for b in range(BATCHES):
                    rig.load(INDEX, b * BATCH, BATCH)
                    time.sleep(0.05)
            except RuntimeError as e:
                errors.append(e)

        writer = threading.Thread(target=write)
        writer.start()
        time.sleep(2)
        subprocess.run(["iptables", "-I", *rule(TRANSPORT[java])], check=True)
        time.sleep(CUT_SECONDS)
        uncut()
        writer.join()
        if errors:
            raise RuntimeError(f"a bulk failed: {errors[0]}")
        total = BATCH * BATCHES
        try:
            rig.settled(INDEX, total, True, node=java)
        except KeyError as e:
            raise RuntimeError(f"no copy on {e}: the replica was failed, copies {rig.copies(INDEX)}") from None
        after = rig.in_sync(INDEX)[0]
        if after != before:
            raise RuntimeError(f"the replica was failed: in-sync ids {before} became {after}")
        if any("stock replica failed a replica phase" in l for l in lines):
            raise RuntimeError("the member gave up a replica phase")
        rig.call("POST", f"/{INDEX}/_refresh")
        counts = {n: rig.call("GET", f"/{INDEX}/_count?preference=_only_nodes:{n}")["count"]
                  for n in (rig.RUST, java)}
        if set(counts.values()) != {total}:
            raise RuntimeError(f"copies count {counts}, not {total}")
        print(f"PASS replica-retry: {CUT_SECONDS} s of reset connections to {java} under writes; "
              f"its copy stayed in sync as {after}, both copies count {total}")
    except RuntimeError as e:
        failed = True
        print("FAIL replica-retry:", e)
    finally:
        uncut()
        try:
            rig.call("DELETE", f"/{INDEX}")
        except RuntimeError:
            pass
        proc.kill()
        proc.wait()
        log = root / "member.log"
        log.write_text("\n".join(lines))
        print("member log:", log)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
