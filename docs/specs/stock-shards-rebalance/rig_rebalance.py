#!/usr/bin/env python3
"""Java's balancer moving stock copies on and off a Rust member, under
writes, in a cluster that rebalances.

    python3 docs/specs/stock-shards-rebalance/rig_rebalance.py [--binary target/debug/oss-node] [--unset]

Needs `scripts/stock-rig/rig.py up --nodes 3` (3.10.0 min) and the member
built with `cargo build -p oss-node --features stock`. With
`cluster.routing.rebalance.enable: all`, six indices are made on the Java
nodes (one with no replica), a writer per index indexes without pause, and
the member joins: the balancer moves copies onto it. Then the member is
excluded by name and the balancer moves every copy off it. At the end each
index is green, its copies in sync, alike and holding every acknowledged
id; the member reported its copies' directory as its data path, which
the disk threshold decider reads. With `--unset` the member is started
without `serverless.node.stock_shards`, holding stock shards by default.
"""

import argparse
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(REPO / "docs" / "specs" / "stock-shards-soak"))
import rig_soak as soak  # noqa: E402

rig = soak.rig
INDICES = {f"balance-{i}": (0 if i == 0 else 1) for i in range(6)}


def on_member():
    """The copies on the member, started or moving: (index, primary, state)."""
    shards = rig.call("GET", "/_cat/shards?format=json&h=index,prirep,state,node")
    return [(s["index"], s["prirep"] == "p", s["state"]) for s in shards
            if s["index"] in INDICES and (s.get("node") or "").startswith(rig.RUST)]


def settled():
    health = rig.call("GET", "/_cluster/health?timeout=1s")
    return health["status"] == "green" and health["relocating_shards"] == 0 and health["initializing_shards"] == 0


def data_path(root):
    """The paths the member reports in its node stats."""
    stats = rig.call("GET", f"/_nodes/{rig.RUST}/stats/fs")["nodes"]
    return [p["path"] for node in stats.values() for p in node["fs"]["data"]]


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(REPO / "target" / "debug" / "oss-node"))
    p.add_argument("--unset", action="store_true",
                   help="start the member without serverless.node.stock_shards, as by default")
    args = p.parse_args()
    root = Path(tempfile.mkdtemp(prefix="rig-rebalance-"))
    logs = []
    member = None
    writers = []
    failed = False
    try:
        rig.call("PUT", "/_cluster/settings", {"persistent": {
            "cluster.routing.rebalance.enable": "all",
            "cluster.routing.allocation.exclude._name": None,
        }})
        for index, replicas in INDICES.items():
            rig.call("PUT", f"/{index}", {
                "settings": {"number_of_shards": 1, "number_of_replicas": replicas,
                             "index.translog.durability": "request"},
                "mappings": {"properties": {"n": {"type": "long"}, "text": {"type": "text"}}},
            })
        soak.green("the indices made")
        writers = [soak.Writer(index) for index in INDICES]
        for w in writers:
            w.start()
        time.sleep(10)
        unset = ("OSS_NODE_STOCK_SHARDS",) if args.unset else ()
        member = soak.member_start(args.binary, root, logs, unset)
        rig.wait("the balancer to move copies onto the member",
                 lambda: len([c for c in on_member() if c[2] == "STARTED"]) >= 2 and settled(), 600)
        moved_on = sorted(c for c in on_member() if c[2] == "STARTED")
        paths = data_path(root)
        if paths != [str(root / "copies" / "stock")]:
            raise RuntimeError(f"the member reports data paths {paths}")
        time.sleep(20)
        rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.allocation.exclude._name": rig.RUST}})
        rig.wait("every copy moved off the member", lambda: not on_member() and settled(), 600)
        for w in writers:
            w.stop.set()
        for w in writers:
            w.join(60)
        soak.green("the writers stopped")
        problems = soak.check([w for w in writers if INDICES[w.index] == 1])
        single = [w for w in writers if INDICES[w.index] == 0]
        for w in single:
            seen = soak.counts(w.index)
            node, n = next(iter(seen.items()))
            if n < len(w.acked) or n > len(w.sent):
                problems.append(f"{w.index}: {node} holds {n}, acked {len(w.acked)}")
        acked = sum(len(w.acked) for w in writers)
        if problems:
            failed = True
            print("FAIL rebalance:", "; ".join(problems), flush=True)
        else:
            how = "with serverless.node.stock_shards unset" if args.unset else "with serverless.node.stock_shards true"
            print(f"PASS rebalance ({how}): the balancer moved {moved_on} onto the member and every copy off it "
                  f"under writes; {acked} documents acknowledged across {len(writers)} indices, every copy "
                  f"alike and holding them; the member reported {paths[0]} as its data path", flush=True)
    except (RuntimeError, AssertionError) as e:
        failed = True
        print("FAIL rebalance:", e, flush=True)
    finally:
        for w in writers:
            w.stop.set()
        if member is not None:
            member.kill()
            member.wait()
        with open(root / "member.log", "w") as out:
            for lines in logs:
                out.write("\n".join(lines) + "\n")
        rig.call("PUT", "/_cluster/settings", {"persistent": {
            "cluster.routing.allocation.exclude._name": None,
            "cluster.routing.rebalance.enable": None,
        }})
        for index in INDICES:
            try:
                rig.call("DELETE", f"/{index}")
            except RuntimeError:
                pass
        print(f"member log: {root / 'member.log'}", flush=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
