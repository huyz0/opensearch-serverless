#!/usr/bin/env python3
"""How long scripts/slot-move/move.py takes to move a span of many indices
with its calls asked in turn and with them asked at once (AC-45): two
serverless clusters, one oss-node each on its own fs root, fresh for each
run; N one-shard indices in the span, a few documents each. Prints the
seconds of each run and checks every index moved with its documents.
Numbers from the fs store on one machine are provisional.

  rig_move_time.py [--bin target/debug/oss-node] [--indices 64]
                   [--workers 1,16]

Exits 0 with PASS, else names what failed.
"""

import argparse
import shutil
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rig_move  # noqa: E402

SPAN = "0-5000"


def names_in_span(n):
    """`n` index names whose slots fall in SPAN, as the tool computes them."""
    sys.path.insert(0, str(rig_move.ROOT / "scripts" / "slot-move"))
    import plan  # noqa: E402
    found, tenant = [], 0
    while len(found) < n:
        name = f"tenant-{tenant}_x"
        if plan.slot_of(name, "_") <= 5000:
            found.append(name)
        tenant += 1
    return found


def one_run(binary, names, workers):
    work = Path(tempfile.mkdtemp(prefix="rig-move-time-"))
    procs = []
    try:
        (work / "a").mkdir(), (work / "b").mkdir()
        pa, a = rig_move.start(binary, "na", work / "a", {})
        procs.append(pa)
        pb, b = rig_move.start(binary, "nb", work / "b",
                               {"OSS_REPLICATION_REMOTE_ROOTS": str(work / "a")})
        procs.append(pb)
        rig_move.must(b, "PUT", "/_cluster/settings", {"persistent": {
            "cluster.remote.src.store.type": "fs",
            "cluster.remote.src.store.root": str(work / "a")}})
        for url, this in ((a, "a"), (b, "b")):
            rig_move.must(url, "PUT", "/_cluster/settings", {"persistent": {
                "serverless.clusters.origins": f"a={a},b={b}",
                "serverless.clusters.self": this,
                "serverless.clusters.slots": "1;_;0-16383=a"}})
        for name in names:
            rig_move.must(a, "PUT", f"/{name}", {"settings": {"number_of_shards": 1}})
            rig_move.bulk(a, name, 0, 3)
        started = time.monotonic()
        rc, err = rig_move.tool("--cluster", f"a={a}", "--cluster", f"b={b}",
                                "--slots", SPAN, "--to", "b", "--remote", "src",
                                "--wait-seconds", "300", "--workers", str(workers))
        took = time.monotonic() - started
        if rc != 0:
            raise SystemExit(f"FAIL: the move with {workers} workers: {err}")
        for name in names:
            if rig_move.count(b, name) != 3:
                raise SystemExit(f"FAIL: [{name}] on b counts {rig_move.count(b, name)}")
        return took
    finally:
        for proc in procs:
            proc.kill()
            proc.wait()
        shutil.rmtree(work, ignore_errors=True)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--bin", default=str(rig_move.ROOT / "target" / "debug" / "oss-node"))
    p.add_argument("--indices", type=int, default=64)
    p.add_argument("--workers", default="1,16")
    args = p.parse_args()
    names = names_in_span(args.indices)
    for workers in (int(w) for w in args.workers.split(",")):
        took = one_run(args.bin, names, workers)
        print(f"{len(names)} indices, {workers} workers: {took:.1f} s", flush=True)
    print("PASS")


if __name__ == "__main__":
    main()
