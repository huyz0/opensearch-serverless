#!/usr/bin/env python3
"""Moving a stock index to `hybrid` through a snapshot, with
scripts/stock-switch/switch.py --via snapshot, in the stock rig
(docs/specs/stock-switch, slice 2's acceptance run).

  rig_snapshot.py [--binary target/debug/oss-node] [--docs 20000]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`,
which gives every Java node the shared `path.repo` run/repo) and the node
binary built with the `stock` feature. The member reads only run/repo/main.
It checks, printing each step:

- with --warm, a run killed once its restore started is rolled back (no
  target or warm snapshot, source writable); a run stopped before the flip
  keeps its warm snapshot, and once its source takes a write is resumed
  from a new snapshot that holds the write, reusing then dropping it;
- while a client writes through the write alias the whole time, the switch
  with --warm (a snapshot before the block) is killed once the restore
  started and resumed; then every acknowledged write is found through the
  alias, every refused one was refused by the write block, writes after the
  flip land in the target, and no warm snapshot is left;
- documents restored from the snapshot are updated and deleted through the
  alias; the filtered alias counts what it counted before, a routed
  document is found through the routing alias, the target keeps the
  routing shards, a term search through the alias reaches the target;
- with two members, the one a restored primary lands on is killed as soon
  as it is placed, and the other finishes the restore whole;
- a restore from a repository outside the member's roots, and one whose
  snapshot has a flipped byte, fail the copy, by name, and land nothing.

The member is stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-switch"))
from rig_switch import (ANALYSIS, MAPPING, SRC, TARGET, URL, Writer, load, make, missing,  # noqa: E402
                        switch)
from rig_lifecycle import INSTALL, Member, call, fail, nodes, step, wait  # noqa: E402,I100

RUN = ROOT / "target" / "stock-rig" / "run"
REPO, OUTSIDE = RUN / "repo" / "main", RUN / "repo" / "outside"


def register(name, path):
    path.mkdir(parents=True, exist_ok=True)
    shutil.chown(path.parent, 65534, 65534)
    shutil.chown(path, 65534, 65534)
    # verify=false: a member does not answer the repository verify action yet.
    call("PUT", f"/_snapshot/{name}?verify=false", {"type": "fs", "settings": {"location": str(path)}})


def snapshot(repo, index, name):
    call("DELETE", f"/_snapshot/{repo}/{name}", ok=(200, 404))
    answer = call("PUT", f"/_snapshot/{repo}/{name}?wait_for_completion=true",
                  {"indices": index, "include_global_state": False})["snapshot"]
    if answer["state"] != "SUCCESS":
        fail(f"snapshot {name}: {answer}")
    return answer["uuid"]


def restore(repo, name, index, target):
    call("DELETE", f"/{target}", ok=(200, 404))
    call("POST", f"/_snapshot/{repo}/{name}/_restore", {
        "indices": index, "rename_pattern": "(.+)", "rename_replacement": target,
        "include_aliases": False, "include_global_state": False,
        "ignore_index_settings": ["index.blocks.write"],
        "index_settings": {"index.routing.allocation.require.oss_storage_hybrid": "true",
                           "index.auto_expand_replicas": "0-all",
                           "index.unassigned.node_left.delayed_timeout": "0"}})


def green(index, timeout_s):
    def done():
        health = call("GET", f"/_cluster/health/{index}?timeout=1s", ok=(200, 408))
        return health.get("status") == "green" and not health.get("initializing_shards")
    wait(f"{index} green", done, timeout_s)


def failed_copy(index, logs, words):
    """Waits until a member's copy of `index` failed with `words` in its
    reason, and checks nothing of it started."""
    def seen():
        return any(json.loads(line).get("msg") == "stock restore copy failed" and index in line and words in line
                   for log in Path(logs).glob("rust-*.log")
                   for line in log.read_text().splitlines() if line.startswith("{"))
    wait(f"{index}'s copy failed with '{words}'", seen, 60)
    started = [r for r in call("GET", f"/_cat/shards/{index}?format=json") if r["state"] == "STARTED"]
    if started:
        fail(f"{index}: a copy started after its files failed: {started}")


def early_runs():
    """A run killed once its restore started is rolled back; a run stopped
    before the flip, whose source then takes a write, is resumed from a new
    snapshot."""
    make("early", {"analysis": ANALYSIS}, MAPPING, {"early-w": {"is_write_index": True}})
    call("DELETE", "/early-hybrid", ok=(200, 404))
    call("POST", "/early/_bulk?refresh=true", "".join(
        json.dumps({"index": {"_id": f"e-{i}"}}) + "\n" + json.dumps({"n": i, "k": "e", "t": "e"}) + "\n"
        for i in range(1000)))
    args = ("early", "--via", "snapshot", "--snapshot-repo", "rig", "--warm")

    def warm_left():
        return [s["snapshot"] for s in call("GET", "/_snapshot/rig/_all")["snapshots"]
                if s["snapshot"].startswith("switch-early-")
                and (s["snapshot"].endswith("-warm") or "-catchup-" in s["snapshot"])]
    code, out = switch(*args, kill_on="restore of")
    if "restore of" not in out:
        fail(f"early: the run did not reach the restore: {code} {out[-400:]}")
    code, out = switch(*args, "--rollback")
    if code != 0 or call("GET", "/early-hybrid", ok=(200, 404)).get("early-hybrid"):
        fail(f"early: rollback of an unrecorded target: {code} {out[-400:]}")
    if warm_left():
        fail(f"early: the rollback left the warm snapshot: {warm_left()}")
    call("PUT", "/early-w/_doc/after-rollback?refresh=true", {"n": -1, "k": "e", "t": "e"})
    step("a run killed once its restore started was rolled back: no target or warm snapshot, the source writable")

    code, out = switch(*args, "--stop-before-flip")
    if code != 0 or "stopped before the flip" not in out:
        fail(f"early: stop before the flip: {code} {out[-400:]}")
    if not warm_left():
        fail("early: a run stopped before the flip dropped its warm snapshot")
    call("PUT", "/early/_settings", {"index.blocks.write": None})
    call("PUT", "/early/_doc/late?refresh=true", {"n": -2, "k": "e", "t": "late"})
    code, out = switch(*args, "--resume")
    if code != 0 or "was writable since" not in out or "aliases moved" not in out:
        fail(f"early: resume after the source took a write: {code} {out[-600:]}")
    if "-warm of an earlier run reused" not in out or warm_left():
        fail(f"early: the resume did not reuse, then drop, the warm snapshot: {warm_left()} {out[-600:]}")
    if not call("GET", "/early-hybrid/_doc/late", ok=(200, 404)).get("found"):
        fail("early: the write made after the first snapshot is not in the target")
    step("a run stopped before the flip, then a write to the unblocked source: the resume took a new "
         "snapshot and the write is in the target")


def switched(member_log, docs):
    make(SRC, {"number_of_routing_shards": 8, "analysis": ANALYSIS}, MAPPING, {
        "orders-w": {"is_write_index": True},
        "orders-f": {"filter": {"term": {"k": "even"}}},
        "orders-r": {"index_routing": "r1", "search_routing": "r1"},
    })
    call("DELETE", f"/{TARGET}", ok=(200, 404))
    load(docs)
    even = call("GET", "/orders-f/_count")["count"]
    step(f"{SRC}: {docs} documents, 2 shards, 8 routing shards, 3 aliases; filtered alias counts {even}")

    writer = Writer()
    writer.start()
    time.sleep(1)
    code, out = switch(SRC, "--via", "snapshot", "--snapshot-repo", "rig", "--warm", kill_on="restore of")
    if "restore of" not in out:
        fail(f"the first run did not reach the restore: {code} {out[-400:]}")
    warm, block = out.find("-warm taken"), out.find("blocked, refreshed")
    if warm < 0 or block < warm:
        fail(f"--warm did not snapshot before the block: {out[-600:]}")
    caught = out.find("catch-up snapshots done")
    if caught < warm or block < caught:
        fail(f"--warm took no catch-up snapshot between the warm one and the block: {out[-600:]}")
    step("switch --warm snapshotted before the block, killed once the restore started")
    code, out = switch(SRC, "--via", "snapshot", "--snapshot-repo", "rig", "--warm", "--resume")
    if code != 0 or "aliases moved" not in out or "warm snapshot" not in out:
        fail(f"resumed switch: {code} {out[-600:]}")
    left = [s["snapshot"] for s in call("GET", "/_snapshot/rig/_all")["snapshots"]
            if s["snapshot"].endswith("-warm") or "-catchup-" in s["snapshot"]]
    if left:
        fail(f"warm or catch-up snapshots left after the switch: {left}")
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
    landed = [line for line in member_log.read_text().splitlines() if "stock restore copy landed" in line
              and f'"{TARGET}"' in line]
    if len(landed) < 2:
        fail(f"the member did not log both shards' copies: {landed}")
    step(f"writer: {len(writer.acked)} acknowledged (all found, {len(after)} after the flip), "
         f"{len(writer.blocked)} refused by the block, none failed otherwise; both shards copied by the member")

    call("PUT", "/orders-w/_doc/d-1", {"n": -1, "k": "updated", "t": "updated"})
    call("DELETE", "/orders-w/_doc/d-3")
    call("POST", f"/{TARGET}/_refresh")
    got = call("GET", f"/{TARGET}/_doc/d-1")
    gone = call("GET", f"/{TARGET}/_doc/d-3", ok=(200, 404))
    if got.get("_source", {}).get("k") != "updated" or gone.get("found"):
        fail(f"update or delete of restored documents: {got} {gone}")
    now = call("GET", "/orders-f/_count")["count"]
    if now != even:
        fail(f"filtered alias counts {now}, was {even}")
    routed = call("GET", "/orders-r/_doc/d-10")
    if not routed.get("found") or routed.get("_index") != TARGET:
        fail(f"routed get through the alias: {routed}")
    meta = call("GET", f"/_cluster/state/metadata/{TARGET}")["metadata"]["indices"][TARGET]
    if meta.get("routing_num_shards") != 8:
        fail(f"routing shards {meta.get('routing_num_shards')}")
    hits = call("POST", "/orders-w/_search", {"query": {"term": {"k": "even"}}, "size": 3,
                                              "track_total_hits": True})["hits"]
    if hits["total"]["value"] != even or hits["hits"][0]["_index"] != TARGET:
        fail(f"search through the alias: {json.dumps(hits)[:300]}")
    placed = call("GET", f"/_cat/shards/{TARGET}?h=prirep,node&format=json")
    if {r["node"] for r in placed} != {"rust-1"}:
        fail(f"target copies not on the member: {placed}")
    step(f"restored d-1 updated and d-3 deleted through the alias; filtered alias counts {now}, routed get "
         f"found, routing shards 8, term search through the alias reaches {TARGET} on rust-1")


def member_killed(start_member, logs):
    """A second member joins; the member the restored primary lands on is
    killed as soon as it is placed, and the other finishes the restore."""
    make("later", {"analysis": ANALYSIS}, MAPPING)
    for start in range(0, 20000, 2000):
        call("POST", "/later/_bulk", "".join(
            json.dumps({"index": {"_id": f"l-{i}"}}) + "\n" + json.dumps({"n": i, "k": "l", "t": f"l {i}"}) + "\n"
            for i in range(start, start + 2000)))
    call("POST", "/later/_refresh")
    snapshot("rig", "later", "later-1")
    members = {"rust-1": start_member("rust-1", 19310), "rust-2": start_member("rust-2", 19311)}
    restore("rig", "later-1", "later", "later-hybrid")

    def placed():
        rows = call("GET", "/_cat/shards/later-hybrid?format=json&h=shard,prirep,state,node")
        return next((r["node"] for r in rows if r["shard"] == "0" and r["prirep"] == "p" and r.get("node")), None)
    wait("later-hybrid's primary placed", placed, 30)
    first = placed()
    members.pop(first).kill()
    other = next(iter(members))
    wait(f"{first} gone", lambda: first not in nodes(), 60)
    green("later-hybrid", 120)
    count = call("GET", "/later-hybrid/_count")["count"]
    if count != 20000:
        fail(f"later-hybrid holds {count} documents, not 20000")
    landed = [json.loads(line) for line in (Path(logs) / f"{other}.log").read_text().splitlines()
              if "stock restore copy landed" in line and "later-hybrid" in line]
    step(f"{first}, holding later-hybrid's primary, killed as soon as it was placed; {other} finished the "
         f"restore whole (20,000 documents; its copies: "
         f"{', '.join(f'shard {e['shard']} copied={e['copied']}' for e in landed) or 'none needed'})")
    return members[other]


def refused_copies(logs):
    register("outside", OUTSIDE)
    snapshot("outside", "later", "later-out")
    restore("outside", "later-out", "later", "later-outside")
    failed_copy("later-outside", logs, "not under a root")
    call("DELETE", "/later-outside")

    uuid = snapshot("rig", "later", "later-bad")
    shard = next(p.parent for p in REPO.glob(f"indices/*/0/snap-{uuid}.dat"))
    data = max((p for p in shard.iterdir() if p.name.startswith("__")), key=lambda p: p.stat().st_size)
    raw = bytearray(data.read_bytes())
    raw[len(raw) // 2] ^= 1
    data.write_bytes(bytes(raw))
    restore("rig", "later-bad", "later", "later-bad")
    failed_copy("later-bad", logs, "does not match its listing")
    call("DELETE", "/later-bad")
    step("a repository outside the member's roots and a flipped byte each failed the copy by name, nothing started")


def run(binary, docs, logs):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", URL], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    for index in (SRC, TARGET, "early", "early-hybrid", "later", "later-hybrid", "later-outside", "later-bad"):
        call("DELETE", f"/{index}", ok=(200, 404))
    register("rig", REPO)
    root = tempfile.mkdtemp(prefix="stock-snapshot-")
    atexit.register(shutil.rmtree, root, True)
    log = Path(logs) / "rust-1.log"

    def start_member(name="rust-1", port=19310):
        member = Member(binary, name, port, root, logs, {"OSS_STOCK_REPO_ROOTS": str(REPO)})
        atexit.register(member.stop)
        wait(f"{name} in _cat/nodes", lambda: name in nodes(), 60)
        return member

    member = start_member()
    step("placement installed, repository rig registered, member rust-1 (hybrid) reading run/repo/main joined")
    early_runs()
    switched(log, docs)
    member.stop()
    wait("rust-1 gone", lambda: "rust-1" not in nodes(), 60)
    member = member_killed(start_member, logs)
    refused_copies(logs)
    member.stop()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=20000)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-snapshot-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
