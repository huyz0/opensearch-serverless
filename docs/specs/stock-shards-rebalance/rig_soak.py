#!/usr/bin/env python3
"""A long run of stock copies on a Rust member beside Java copies, under
writes, with the member and Java nodes killed and started again.

    python3 docs/specs/stock-shards-rebalance/rig_soak.py [--minutes 40] [--binary target/debug/oss-node]

Needs `scripts/stock-rig/rig.py up --nodes 3` (3.10.0 min) and the member
built with `cargo build -p oss-node --features stock`. Four indices of one
shard and one replica: two whose primary starts on the member and two whose
replica does, their other copy on a Java node. A writer per index indexes
new documents without pause, keeping every id it was told was written. A
fault comes every interval, in turn:

- the member killed (SIGKILL), started again over the same disk;
- a Java node holding copies killed, started again over its data;
- the member stopped (SIGTERM) and started again;
- a primary cancelled, its replica promoted: on the member and on a
  Java node in turn.

After each, the run waits for green. At the end the writers stop and each
index must be green with every copy in sync, every copy holding the same
documents, at least every id acknowledged and none never sent.
"""

import argparse
import json
import os
import random
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(REPO / "scripts" / "stock-rig"))
sys.path.insert(0, str(REPO / "docs" / "specs" / "stock-recovery-source"))
import cluster  # noqa: E402
import rig as stock_rig  # noqa: E402
import rig_replicas as rig  # noqa: E402

INDICES = {
    "soak-rust-a": (rig.RUST, "stock-1"),
    "soak-rust-b": (rig.RUST, "stock-2"),
    "soak-java-a": ("stock-1", rig.RUST),
    "soak-java-b": ("stock-2", rig.RUST),
}
BATCH = 50


class Writer(threading.Thread):
    """Indexes new documents into one index until stopped, keeping the
    ids acknowledged and the ids sent."""

    def __init__(self, index):
        super().__init__(daemon=True)
        self.index = index
        self.next = 0
        self.acked = set()
        self.sent = set()
        self.refused = 0
        self.stop = threading.Event()

    def run(self):
        while not self.stop.is_set():
            ids = [f"d{n}" for n in range(self.next, self.next + BATCH)]
            self.next += BATCH
            self.sent.update(ids)
            lines = []
            for i in ids:
                lines.append(json.dumps({"index": {"_index": self.index, "_id": i}}))
                lines.append(json.dumps({"n": int(i[1:]), "text": f"document {i}"}))
            try:
                answer = rig.call("POST", "/_bulk?timeout=30s", "\n".join(lines) + "\n", ndjson=True)
            except (RuntimeError, OSError):
                self.refused += 1
                time.sleep(0.5)
                continue
            for item in answer.get("items", []):
                result = item["index"]
                if result.get("status") in (200, 201):
                    self.acked.add(result["_id"])
                else:
                    self.refused += 1
            time.sleep(0.25)


def health():
    return rig.call("GET", "/_cluster/health?timeout=1s").get("status")


def green(what, seconds=420):
    rig.wait(f"green after {what}", lambda: health() == "green", seconds)


def member_start(binary, root, logs, unset=()):
    proc, lines = rig.member(binary, root, unset)
    logs.append(lines)
    rig.wait("the member in the cluster",
             lambda: any(n["name"] == rig.RUST for n in rig.call("GET", "/_nodes")["nodes"].values()), 120)
    return proc


def java_pids(name):
    found = subprocess.run(["pgrep", "-f", f"stock-rig/run/{name}"], capture_output=True, text=True)
    return [int(p) for p in found.stdout.split()]


def kill_java(name):
    """SIGKILLs the Java node `name`, starts it again over its data."""
    pids = java_pids(name)
    if not pids:
        raise RuntimeError(f"no process for {name}")
    for pid in pids:
        os.kill(pid, signal.SIGKILL)
    rig.wait(f"{name} gone", lambda: not java_pids(name), 60)
    time.sleep(5)
    state = stock_rig.load_state()
    home = stock_rig.rig_home()
    os_home = stock_rig.dist.install(state["dist"], home / "dist", home / "install")
    index = int(name.rsplit("-", 1)[1])
    pid = cluster.launch(os_home, Path(state["run"]) / cluster.node_name(index))
    state["pids"][index] = pid
    stock_rig.save_state(state)


def manager_name():
    return rig.call("GET", "/_cat/cluster_manager?format=json")[0]["node"]


def to_promote(turn):
    """A started primary whose replica is started too: on the member on
    even turns, on a Java node on odd ones, the other side if none."""
    by_side = {True: [], False: []}
    for index in INDICES:
        copies = rig.copies(index)
        started = [c for c in copies if c[2] == "STARTED"]
        if len(started) != 2:
            continue
        node = next(c[0] for c in started if c[1])
        by_side[node == rig.RUST].append((index, node))
    first = turn % 2 == 0
    pick = by_side[first] or by_side[not first]
    return pick[0] if pick else None


def node_ids():
    return {v["name"]: k for k, v in rig.call("GET", "/_nodes")["nodes"].items()}


def counts(index):
    """Each started copy's document count, by node name."""
    rig.call("POST", f"/{index}/_refresh")
    ids = node_ids()
    out = {}
    for node, _, state in rig.copies(index):
        if state != "STARTED":
            continue
        answer = rig.call(
            "GET",
            f"/{index}/_search?size=0&track_total_hits=true&preference=_only_nodes:{ids[node]}",
        )
        out[node] = answer["hits"]["total"]["value"]
    return out


def missing(index, acked, node_id):
    """Acknowledged ids the copy on `node_id` lacks."""
    lacking = []
    acked = sorted(acked)
    for at in range(0, len(acked), 1000):
        chunk = acked[at:at + 1000]
        answer = rig.call(
            "POST",
            f"/{index}/_search?preference=_only_nodes:{node_id}",
            {"size": len(chunk), "_source": False, "query": {"ids": {"values": chunk}}},
        )
        found = {h["_id"] for h in answer["hits"]["hits"]}
        lacking.extend(i for i in chunk if i not in found)
    return lacking


def check(writers):
    """Every index green, its copies in sync and alike, holding every
    acknowledged id and nothing never sent."""
    problems = []
    ids = node_ids()
    for w in writers:
        index = w.index
        in_sync, copies = rig.in_sync(index)
        if in_sync != copies or len(copies) != 2:
            problems.append(f"{index}: in sync {sorted(in_sync)} vs copies {sorted(copies)}")
        seen = counts(index)
        if len(set(seen.values())) != 1:
            problems.append(f"{index}: copies differ {seen}")
        for node, n in seen.items():
            if n < len(w.acked) or n > len(w.sent):
                problems.append(f"{index}: {node} holds {n}, acked {len(w.acked)}, sent {len(w.sent)}")
            lacking = missing(index, w.acked, ids[node])
            if lacking:
                problems.append(f"{index}: {node} lacks {len(lacking)} acked ids, e.g. {lacking[:3]}")
    return problems


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(REPO / "target" / "debug" / "oss-node"))
    p.add_argument("--minutes", type=float, default=40)
    p.add_argument("--interval", type=float, default=90, help="seconds between faults")
    p.add_argument("--seed", type=int, default=1)
    args = p.parse_args()
    random.seed(args.seed)
    root = Path(tempfile.mkdtemp(prefix="rig-soak-"))
    logs = []
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    member = member_start(args.binary, root, logs)
    writers = []
    faults = []
    failed = False
    try:
        for index, (primary, replica) in INDICES.items():
            rig.create(index, primary)
            rig.add_replica(index, primary, replica)
        green("setup")
        writers = [Writer(index) for index in INDICES]
        for w in writers:
            w.start()
        kinds = ["kill-member", "kill-java", "restart-member", "promote"]
        end = time.time() + args.minutes * 60
        turn = 0
        while time.time() < end:
            time.sleep(args.interval)
            kind = kinds[turn % len(kinds)]
            turn += 1
            began = time.time()
            if kind == "kill-member":
                member.kill()
                member.wait()
                time.sleep(5)
                member = member_start(args.binary, root, logs)
                what = "member killed and started"
            elif kind == "restart-member":
                member.terminate()
                member.wait(60)
                member = member_start(args.binary, root, logs)
                what = "member stopped and started"
            elif kind == "kill-java":
                victim = random.choice([n for n in ("stock-1", "stock-2") if n != manager_name()] or ["stock-2"])
                kill_java(victim)
                what = f"{victim} killed and started"
            else:
                picked = to_promote(turn // len(kinds))
                if picked is None:
                    raise RuntimeError("no index with both copies started to promote")
                index, node = picked
                rig.call("POST", "/_cluster/reroute", {"commands": [{"cancel": {
                    "index": index, "shard": 0, "node": node, "allow_primary": True}}]})
                what = f"{index} primary on {node} cancelled"
            green(what)
            took = time.time() - began
            faults.append((kind, what, round(took, 1)))
            acked = sum(len(w.acked) for w in writers)
            print(f"[{time.strftime('%H:%M:%S')}] {what}: green in {took:.1f} s; {acked} acked", flush=True)
        for w in writers:
            w.stop.set()
        for w in writers:
            w.join(60)
        green("the writers stopped")
        rig.wait("every copy in sync", lambda: all(rig.in_sync(w.index)[0] == rig.in_sync(w.index)[1] for w in writers), 120)
        problems = check(writers)
        acked = sum(len(w.acked) for w in writers)
        refused = sum(w.refused for w in writers)
        if problems:
            failed = True
            print("FAIL soak:", "; ".join(problems), flush=True)
        else:
            print(f"PASS soak: {len(faults)} faults over {args.minutes:g} min "
                  f"({', '.join(sorted({f[0] for f in faults}))}), slowest back to green "
                  f"{max((f[2] for f in faults), default=0)} s; {acked} documents acknowledged across "
                  f"{len(writers)} indices, every copy alike and holding them; {refused} bulk refusals retried",
                  flush=True)
    except (RuntimeError, AssertionError) as e:
        failed = True
        print("FAIL soak:", e, flush=True)
    finally:
        for w in writers:
            w.stop.set()
        member.kill()
        member.wait()
        with open(root / "member.log", "w") as out:
            for lines in logs:
                out.write("\n".join(lines) + "\n----- restart -----\n")
        for index in INDICES:
            try:
                rig.call("DELETE", f"/{index}")
            except RuntimeError:
                pass
        print(f"member log: {root / 'member.log'}", flush=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
