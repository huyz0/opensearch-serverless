"""A stock copy failing while open on a Rust member, on the stock rig (docs/specs/stock-copy-failure).

With `rig.py up --nodes 2` running, starts a Rust member holding stock shards
beside the Java nodes. A primary on the member with a replica on `stock-1`
takes writes; then its translog directory is replaced by a file and a flush
asked, which fails its engine. The member must report the copy failed: the
manager promotes the Java replica. With the file removed again, the new
replica the manager assigns to the member recovers, and every write is
there on both copies.

Exits 1 on any failure.

    python3 docs/specs/stock-copy-failure/rig_failure.py [--binary target/debug/oss-node]
"""
import argparse
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-recovery-source"))
import rig_replicas as rig  # noqa: E402

INDEX = "rig-copy-failure"
FIRST, MORE = 2_000, 500


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    args = p.parse_args()
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-failure-"))
    proc, lines = rig.member(args.binary, root)
    failed = False
    try:
        rig.wait("the member to join", lambda: rig.RUST in {n["name"] for n in rig.call("GET", "/_nodes")["nodes"].values()}, 120)
        rig.create(INDEX, rig.RUST)
        rig.load(INDEX, 0, FIRST)
        rig.add_replica(INDEX, rig.RUST, rig.JAVA_NODE)
        first = rig.in_sync(INDEX)[0]
        uuid = rig.call("GET", f"/{INDEX}/_settings")[INDEX]["settings"]["index"]["uuid"]
        translogs = list((root / "copies").rglob(f"{uuid}/0/translog"))
        if len(translogs) != 1:
            raise RuntimeError(f"expected one translog of {uuid} under {root}: {translogs}")
        # A file where the directory was: the translog cannot roll into it.
        shutil.rmtree(translogs[0])
        translogs[0].write_bytes(b"in the way")
        try:
            rig.call("POST", f"/{INDEX}/_flush?force=true")
        except RuntimeError:
            pass  # the primary's flush fails: that is the point
        rig.wait(f"{INDEX} promoted on {rig.JAVA_NODE}",
                 lambda: (rig.JAVA_NODE, True, "STARTED") in rig.copies(INDEX), 120)
        if not any("stock shard copy failed while open" in l for l in lines):
            raise RuntimeError("the member never reported its copy failed")
        # The new copy's recovery needs the directory back.
        translogs[0].unlink()
        rig.call("POST", "/_cluster/reroute?retry_failed=true", {})
        want = sorted([(rig.JAVA_NODE, True, "STARTED"), (rig.RUST, False, "STARTED")], key=str)
        rig.wait(f"{INDEX} recovered again on the member",
                 lambda: sorted(rig.copies(INDEX), key=str) == want, 300)
        rig.load(INDEX, FIRST, MORE)
        rig.settled(INDEX, FIRST + MORE, True)
        rig.call("POST", f"/{INDEX}/_refresh")
        got = rig.call("GET", f"/{INDEX}/_count?preference=_only_nodes:{rig.RUST}")["count"]
        if got != FIRST + MORE:
            raise RuntimeError(f"the member's new copy counts {got}, not {FIRST + MORE}")
        ids = rig.in_sync(INDEX)[0]
        if ids == first:
            raise RuntimeError("the failed copy's allocation id is still in sync")
        print(f"PASS copy-failure: the failed Rust primary was reported, {rig.JAVA_NODE} promoted, "
              f"the member recovered a new copy counting {got}")
    except RuntimeError as e:
        failed = True
        print("FAIL copy-failure:", e)
    finally:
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
