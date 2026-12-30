"""A stock copy's upkeep on a Rust member, on the stock rig (docs/specs/stock-shard-upkeep).

With `rig.py up --nodes 2` running, starts a Rust member holding stock shards
beside the Java nodes. A primary on the member with a Java replica on
`stock-1` and a small `index.translog.flush_threshold_size` takes writes,
then none:

- the Java replica's global checkpoint reaches the last write within the
  global checkpoint sync interval (30 s), which only a sync from the
  Rust primary tells it once writes stop;
- the member's translog stays near the threshold, as the primary flushes on
  size and drops what its safe commit holds.

Exits 1 on any failure.

    python3 docs/specs/stock-shard-upkeep/rig_upkeep.py [--binary target/debug/oss-node]
"""
import argparse
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-recovery-source"))
import rig_replicas as rig  # noqa: E402

INDEX = "rig-upkeep"
TOTAL = 5_000
THRESHOLD = 64 << 10


def translog_bytes(root, uuid):
    dirs = list((root / "copies").rglob(f"{uuid}/0/translog"))
    if len(dirs) != 1:
        raise RuntimeError(f"expected one translog of {uuid} under {root}: {dirs}")
    return sum(f.stat().st_size for f in dirs[0].glob("translog-*.tlog"))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    args = p.parse_args()
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-upkeep-"))
    proc, lines = rig.member(args.binary, root)
    failed = False
    try:
        rig.wait("the member to join", lambda: rig.RUST in {n["name"] for n in rig.call("GET", "/_nodes")["nodes"].values()}, 120)
        rig.create(INDEX, rig.RUST)
        rig.call("PUT", f"/{INDEX}/_settings", {
            "index.translog.flush_threshold_size": f"{THRESHOLD}b",
        })
        rig.add_replica(INDEX, rig.RUST, rig.JAVA_NODE)
        uuid = rig.call("GET", f"/{INDEX}/_settings")[INDEX]["settings"]["index"]["uuid"]
        rig.load(INDEX, 0, TOTAL)
        last = TOTAL - 1

        def replica_has_gcp():
            max_seq_no, _, gcp = rig.seq_nos(INDEX)[rig.JAVA_NODE]
            return max_seq_no == last and gcp == last
        rig.wait(f"{rig.JAVA_NODE}'s global checkpoint at {last}", replica_has_gcp, 90)
        # A flush trims what the safe commit holds; the next pass after the
        # sync leaves at most about one threshold behind.
        rig.wait("the member's translog trimmed",
                 lambda: translog_bytes(root, uuid) <= 2 * THRESHOLD, 60)
        size = translog_bytes(root, uuid)
        print(f"PASS upkeep: {rig.JAVA_NODE} took global checkpoint {last} from the Rust primary "
              f"with no write after; the member's translog holds {size} bytes "
              f"(threshold {THRESHOLD})")
    except RuntimeError as e:
        failed = True
        print("FAIL upkeep:", e)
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
