#!/usr/bin/env python3
"""Deleting a `hybrid` index through Java reclaims its bucket storage, in
the stock rig (docs/specs/stock-index-delete, AC-2 and AC-3).

  rig_delete.py [--binary target/debug/oss-node] [--docs 200]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. Two members share one
fs bucket. It checks, printing each step:

- two hybrid indices written through Java leave shard storage in the bucket;
- deleting one through Java files exactly one reclaim intent;
- once the intent falls due (the follower lag and publication timeouts are
  set short for the run, and put back after), the deleted index's shard
  storage and the intent are gone, and the kept index's storage and
  documents are untouched;
- an index deleted while both members are stopped is reclaimed after they
  start again (the designated member's walk past the watermark).

The members are stopped at the end; `rig.py down` stops the rest.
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
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))
from rig_lifecycle import INSTALL, JAVA, MEMBERS, Member, call, fail, health, nodes, shards, step, wait  # noqa: E402

GONE, KEPT, MISSED = "reclaim-gone", "reclaim-kept", "reclaim-missed"
SHORT = {"cluster.follower_lag.timeout": "5s", "cluster.publish.timeout": "5s"}


def make(index, docs):
    call("PUT", f"/{index}?wait_for_active_shards=0", {
        "settings": {
            "number_of_shards": 2, "auto_expand_replicas": "0-all",
            "index.unassigned.node_left.delayed_timeout": "0",
            "index.routing.allocation.require.oss_storage_hybrid": "true",
        },
        "mappings": {"properties": {"n": {"type": "long"}}},
    })
    status, _ = health(index, "green", 60)
    if status != "green":
        fail(f"{index} {status}: {shards(index)}")
    lines = []
    for i in range(docs):
        lines.append(json.dumps({"index": {"_index": index, "_id": str(i)}}))
        lines.append(json.dumps({"n": i}))
    answer = call("POST", "/_bulk?refresh=true", "\n".join(lines) + "\n")
    if answer.get("errors"):
        fail(f"{index} writes failed")
    return call("GET", f"/{index}/_settings")[index]["settings"]["index"]["uuid"]


LOCKS = ".opensearch-register-locks#"


def files(root, marker):
    """The blobs under `root` whose key names `marker`: the fs store's own
    register lock files are not blobs, and no listing sees them."""
    out = []
    for dirpath, dirs, names in os.walk(root):
        dirs[:] = [d for d in dirs if d != LOCKS]
        out += [os.path.join(dirpath, n) for n in names if marker in os.path.join(dirpath, n)]
    return out


def run(binary, docs, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    for index in (GONE, KEPT, MISSED):
        call("DELETE", f"/{index}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-delete-")
    atexit.register(shutil.rmtree, root, True)
    members = {name: Member(binary, name, p, root, log_dir) for name, p in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("both members in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 60)
    call("PUT", "/_cluster/settings", {"transient": SHORT})
    atexit.register(lambda: call("PUT", "/_cluster/settings",
                                 {"transient": {k: None for k in SHORT}}))
    step(f"members joined; {SHORT} for the run")

    gone, kept = make(GONE, docs), make(KEPT, docs)
    call("POST", f"/{GONE},{KEPT}/_flush")
    gone_files = wait(f"{GONE}'s storage in the bucket", lambda: files(root, f"{GONE}#{gone}#"), 30)
    kept_files = wait(f"{KEPT}'s storage in the bucket", lambda: files(root, f"{KEPT}#{kept}#"), 30)
    step(f"{docs} documents each; {GONE}'s blobs {[os.path.relpath(f, root) for f in gone_files]}, "
         f"{len(kept_files)} of {KEPT}")

    call("DELETE", f"/{GONE}")
    intents = wait("one reclaim intent", lambda: files(root, f"stock-reclaim/"), 30)
    if len(intents) != 1 or gone not in intents[0]:
        fail(f"intents: {intents}")
    due_ms = int(Path(intents[0]).parent.name)
    step(f"deleted {GONE}; one intent, due {due_ms}")

    end = time.monotonic() + 240
    while files(root, f"{GONE}#{gone}#") or files(root, "stock-reclaim/"):
        if time.monotonic() > end:
            fail(f"{GONE}'s storage not reclaimed: {files(root, gone)[:10]} "
                 f"{files(root, 'stock-reclaim/')}")
        time.sleep(1)
    left = files(root, f"{KEPT}#{kept}#")
    if not left:
        fail(f"{KEPT}'s storage went too")
    count = call("GET", f"/{KEPT}/_count")["count"]
    if count != docs:
        fail(f"{KEPT} counts {count}, not {docs}")
    step(f"{GONE}'s storage and its intent are gone; {KEPT} keeps {len(left)} files and counts {count}")

    missed = make(MISSED, docs)
    call("POST", f"/{MISSED}/_flush")
    wait(f"{MISSED}'s storage in the bucket", lambda: files(root, f"{MISSED}#{missed}#"), 30)
    for m in members.values():
        m.stop()
    wait("both members gone", lambda: not any(n in nodes() for n in MEMBERS), 60)
    call("DELETE", f"/{MISSED}")
    step(f"deleted {MISSED} with both members stopped")
    for name, p in MEMBERS.items():
        members[name] = Member(binary, name, p, root, log_dir)
    wait("both members back", lambda: all(n in nodes() for n in MEMBERS), 60)
    end = time.monotonic() + 240
    while files(root, f"{MISSED}#{missed}#") or files(root, "stock-reclaim/"):
        if time.monotonic() > end:
            fail(f"{MISSED}'s storage not reclaimed: {files(root, missed)[:10]} "
                 f"{files(root, 'stock-reclaim/')}")
        time.sleep(1)
    if not files(root, f"{KEPT}#{kept}#"):
        fail(f"{KEPT}'s storage went too")
    step(f"{MISSED}, deleted while no member ran, reclaimed after they started; {KEPT} kept")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=200)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-delete-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
