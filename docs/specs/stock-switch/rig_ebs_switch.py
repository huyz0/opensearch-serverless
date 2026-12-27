#!/usr/bin/env python3
"""Moving a stock index to `ebs` with `scripts/stock-switch/switch.py
--storage ebs`, in the stock rig (docs/specs/stock-switch, AC-19).

  rig_ebs_switch.py [--binary target/debug/oss-node] [--docs 20000]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`,
which gives every Java node the shared `path.repo` run/repo) and the node
binary built with every feature. Five members serve `ebs` over one fs
object store, in zones az1, az2, az2, az3, az3 (as docs/specs/stock-ebs's
rig). It checks, printing each step:

- with members in two zones only, and with the cluster's awareness naming
  `rack`, the preflight refuses by name and makes nothing; `--via snapshot`
  with `--storage ebs` is refused;
- while a client writes through the write alias the whole time, the switch
  is killed during the reindex; a rollback with the default `--storage` is
  refused naming `ebs` and leaves the target, and the resume with `--storage ebs` finishes. Every acknowledged
  write is then found through the alias, every refused one was refused by
  the write block, and writes after the flip land in the target, on every
  member;
- the filtered alias counts what it counted before, and the routing alias
  finds a routed document;
- the target's writer is killed: another member takes the primary and the
  writes through the alias go on, none lost;
- a snapshot restored by hand into an index marked `ebs` fails each copy
  by name, and none starts.

The members are stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import json
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-ebs"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster  # noqa: E402
from rig_ebs import MEMBERS, Member  # noqa: E402
from rig_lifecycle import INSTALL, call, fail, nodes, step, wait  # noqa: E402
from rig_snapshot import register, snapshot  # noqa: E402
from rig_switch import ANALYSIS, MAPPING, SRC, URL, Writer, load, make, missing, switch  # noqa: E402

TARGET = f"{SRC}-ebs"
RESTORED = "orders-restored-ebs"
AWARENESS = "cluster.routing.allocation.awareness.attributes"
SENTINEL = "shard_indexing_pressure_enabled"
REPO = ROOT / "target" / "stock-rig" / "run" / "repo" / "main"
# Writes may be refused for this long after a writer's loss.
PROMOTED_S = 15


def absent(index):
    return not call("GET", f"/{index}", ok=(200, 404)).get(index)


def refused(what, words, *args):
    code, out = switch(SRC, "--storage", "ebs", *args)
    if code != 2 or words not in out:
        fail(f"{what}: not refused with '{words}': {code} {out[-500:]}")
    if not absent(TARGET):
        fail(f"{what}: a target was made")
    step(f"{what}: refused by name, nothing made")


def preflight(start):
    refused("members in two zones", "found 2 [az1, az2]")
    start(["rust-4", "rust-5"])
    call("PUT", "/_cluster/settings", {"transient": {AWARENESS: f"{SENTINEL},rack"}})
    try:
        refused("awareness naming rack", "the cluster's awareness names [rack]")
    finally:
        call("PUT", "/_cluster/settings", {"transient": {AWARENESS: None}})
    refused("a snapshot copy", "a snapshot restores only into a hybrid index", "--via", "snapshot",
            "--snapshot-repo", "rig")


def switched(even):
    writer = Writer()
    writer.start()
    time.sleep(1)
    code, out = switch(SRC, "--storage", "ebs", kill_on="reindex task")
    if "took a probe write" not in out or "reindex task" not in out:
        fail(f"the first run did not probe and reach the reindex: {code} {out[-400:]}")
    step("switch took its probe write, then was killed during the reindex")
    # Without --storage, the default names find the ebs target the killed
    # run made from this source.
    code, out = switch(SRC, "--rollback")
    if code != 2 or "pass --storage ebs" not in out or absent(TARGET):
        fail(f"a rollback with the other storage: {code} {out[-400:]}")
    code, out = switch(SRC, "--storage", "ebs", "--resume")
    if "probe" in out:
        fail(f"the resumed run probed its reused target: {out[-400:]}")
    for words in ("ebs member(s)", "counts what", "aliases moved"):
        if code != 0 or words not in out:
            fail(f"resumed switch ('{words}'): {code} {out[-800:]}")
    time.sleep(3)
    writer.stop = True
    writer.join()
    if writer.other:
        fail(f"writes failed other than by the block: {writer.other[:3]}")
    after = [d for d, index in writer.acked if index == TARGET]
    if not writer.blocked or not after:
        fail(f"ledger: {len(writer.blocked)} blocked, {len(after)} written to the target")
    lost = missing([d for d, _ in writer.acked])
    if lost:
        fail(f"acknowledged writes not found: {len(lost)}, {lost[:5]}")
    step(f"writer: {len(writer.acked)} acknowledged (all found, {len(after)} after the flip), "
         f"{len(writer.blocked)} refused by the block, none failed otherwise")
    call("POST", f"/{TARGET}/_refresh")
    now = call("GET", "/orders-f/_count")["count"]
    routed = call("GET", "/orders-r/_doc/d-10")
    if now != even or not routed.get("found") or routed.get("_index") != TARGET:
        fail(f"filtered alias counts {now} (was {even}), routed get {routed}")
    placed = call("GET", f"/_cat/shards/{TARGET}?h=shard,prirep,state,node&format=json")
    copies = Counter((r["shard"], r["node"]) for r in placed if r["state"] == "STARTED")
    if copies != Counter({(shard, node): 1 for shard in ("0", "1") for node in MEMBERS}):
        fail(f"target copies not started one a shard on every member: {placed}")
    step(f"filtered alias counts {now}, routed get found, {len(placed)} copies started, one a shard on every member")


def written(ids, bound_s):
    """Writes `ids` through the write alias, each retried while refused as
    unavailable for up to `bound_s`; returns the acknowledged ids."""
    acked = []
    for doc_id in ids:
        end = time.monotonic() + bound_s
        while True:
            status, answer = cluster.http("PUT", f"/orders-w/_doc/{doc_id}", {"n": 0, "k": "after", "t": "a"},
                                          port=cluster.HTTP_BASE)
            if status in (200, 201):
                acked.append(doc_id)
                break
            if status != 503 or time.monotonic() > end:
                fail(f"write {doc_id} through the alias: {status} {json.dumps(answer)[:300]}")
            time.sleep(0.5)
    return acked


def writer_killed(members):
    rows = call("GET", f"/_cat/shards/{TARGET}?h=shard,prirep,node&format=json")
    writer = next(r["node"] for r in rows if r["shard"] == "0" and r["prirep"] == "p")
    members[writer].kill()
    killed_at = time.monotonic()

    def promoted():
        rows = call("GET", f"/_cat/shards/{TARGET}?h=shard,prirep,state,node&format=json")
        return next((r["node"] for r in rows if r["shard"] == "0" and r["prirep"] == "p"
                     and r["state"] == "STARTED" and r["node"] != writer), None)
    other = wait("a promoted primary", promoted, 120)
    acked = written([f"after-kill-{i}" for i in range(200)], PROMOTED_S)
    call("POST", f"/{TARGET}/_refresh")
    lost = missing(acked)
    if lost:
        fail(f"writes after the writer's loss not found: {lost[:5]}")
    step(f"killed the writer {writer}; {other} holds the primary {time.monotonic() - killed_at:.1f} s after, "
         f"{len(acked)} writes through the alias found")
    members[writer].start()
    wait(f"{writer} back in _cat/nodes", lambda: writer in nodes(), 90)


def restored_by_hand(logs):
    register("rig", REPO)
    snapshot("rig", SRC, "ebs-by-hand")
    call("POST", "/_snapshot/rig/ebs-by-hand/_restore", {
        "indices": SRC, "rename_pattern": "(.+)", "rename_replacement": RESTORED,
        "include_aliases": False, "include_global_state": False,
        "ignore_index_settings": ["index.blocks.write"],
        "index_settings": {"index.routing.allocation.require.oss_storage_ebs": "true",
                           "index.auto_expand_replicas": "0-all",
                           "index.unassigned.node_left.delayed_timeout": "0"}})

    def seen():
        failed = set()
        for log in Path(logs).glob("rust-*.log"):
            for line in log.read_text().splitlines():
                if line.startswith("{") and RESTORED in line and "only into a hybrid index" in line:
                    entry = json.loads(line)
                    if entry.get("msg") == "stock shard copy failed":
                        failed.add(entry.get("shard"))
        return failed == {0, 1}
    wait(f"both shards of {RESTORED} failed their copy by name", seen, 90)
    started = [r for r in call("GET", f"/_cat/shards/{RESTORED}?format=json") if r["state"] == "STARTED"]
    if started:
        fail(f"{RESTORED}: a copy started: {started}")
    call("DELETE", f"/{RESTORED}")
    call("DELETE", "/_snapshot/rig/ebs-by-hand")
    step(f"a snapshot restored by hand into {RESTORED} (marked ebs) failed both shards' copies by name, none started")


def run(binary, docs, logs):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", URL], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    for index in (SRC, TARGET, RESTORED):
        call("DELETE", f"/{index}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-ebs-switch-")
    atexit.register(shutil.rmtree, root, True)
    members = {}
    atexit.register(lambda: [m.stop() for m in members.values()])

    def start(names):
        for name in names:
            port, zone = MEMBERS[name]
            members[name] = Member(binary, name, port, zone, root, logs)
        wait(f"{', '.join(names)} in _cat/nodes", lambda: all(n in nodes() for n in names), 90)
        gone = [n for n in names if members[n].proc.poll() is not None]
        if gone:
            fail(f"members exited (another process on their ports?): {gone}")

    start(["rust-1", "rust-2", "rust-3"])
    step("placement installed, members rust-1 (az1), rust-2 and rust-3 (az2) joined")
    make(SRC, {"number_of_routing_shards": 8, "analysis": ANALYSIS}, MAPPING, {
        "orders-w": {"is_write_index": True},
        "orders-f": {"filter": {"term": {"k": "even"}}},
        "orders-r": {"index_routing": "r1", "search_routing": "r1"},
    })
    load(docs)
    even = call("GET", "/orders-f/_count")["count"]
    step(f"{SRC}: {docs} documents, 2 shards, 8 routing shards, 3 aliases; filtered alias counts {even}")
    preflight(start)
    switched(even)
    writer_killed(members)
    restored_by_hand(logs)
    call("DELETE", f"/{TARGET}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=20000)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-ebs-switch-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
