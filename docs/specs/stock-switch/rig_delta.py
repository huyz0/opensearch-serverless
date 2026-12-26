#!/usr/bin/env python3
"""Moving a stock index to `hybrid` with switch.py --via snapshot --delta in
the stock rig (docs/specs/stock-switch, AC-14).

  rig_delta.py [--binary target/debug/oss-node] [--docs 20000]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. It checks, printing
each step:

- while a client writes through the write alias the whole time, the switch
  restores a warm snapshot as the target before the block, and is killed
  once the restore into the closed target started and resumed; the member
  lands both shards as deltas, keeping the warm landing's files Java did
  not merge away, every
  acknowledged write is found through the alias, every refused one was
  refused by the block, and no warm or catch-up snapshot is left;
- a warm target whose warm snapshot was deleted before the delta cannot
  take it: the member refuses it by name, and the switch restores the
  snapshot whole into a new target that holds every document of the
  source.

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
from rig_snapshot import REPO, register  # noqa: E402
from rig_switch import ANALYSIS, MAPPING, SRC, TARGET, URL, Writer, load, make, missing, switch  # noqa: E402
from rig_lifecycle import INSTALL, Member, call, fail, nodes, step, wait  # noqa: E402,I100

ARGS = ("--via", "snapshot", "--snapshot-repo", "rig", "--delta")


def landed(log, index):
    """The member's `stock restore copy landed` lines for `index`."""
    return [json.loads(line) for line in log.read_text().splitlines()
            if line.startswith("{") and "stock restore copy landed" in line and f'"{index}"' in line]


def warm_left(src):
    return [s["snapshot"] for s in call("GET", "/_snapshot/rig/_all")["snapshots"]
            if s["snapshot"].startswith(f"switch-{src}-")
            and (s["snapshot"].endswith("-warm") or "-catchup-" in s["snapshot"])]


def delta(log, docs):
    make(SRC, {"number_of_routing_shards": 8, "analysis": ANALYSIS}, MAPPING, {"orders-w": {"is_write_index": True}})
    call("DELETE", f"/{TARGET}", ok=(200, 404))
    load(docs)
    writer = Writer()
    writer.start()
    time.sleep(1)
    code, out = switch(SRC, *ARGS, kill_on="into the closed")
    if "into the closed" not in out:
        fail(f"the first run did not reach the delta restore: {code} {out[-600:]}")
    warm, block = out.find("restored from the warm snapshot before the block"), out.find("blocked, refreshed")
    if warm < 0 or block < warm:
        fail(f"--delta did not restore the warm target before the block: {out[-600:]}")
    caught = out.find("catch-up snapshots done")
    if caught < warm or block < caught:
        fail(f"--delta took no catch-up snapshot between the warm target and the block: {out[-600:]}")
    step("switch --delta restored the warm target before the block, killed once the delta restore started")
    code, out = switch(SRC, *ARGS, "--resume")
    if code != 0 or "aliases moved" not in out or "started by an earlier run" not in out:
        fail(f"resumed switch: {code} {out[-600:]}")
    time.sleep(3)
    writer.stop = True
    writer.join()
    if warm_left(SRC):
        fail(f"warm snapshots left after the switch: {warm_left(SRC)}")
    if writer.other:
        fail(f"writes failed other than by the block: {writer.other[:3]}")
    after = [d for d, index in writer.acked if index == TARGET]
    if not writer.blocked or not after:
        fail(f"ledger: {len(writer.blocked)} blocked, {len(after)} written to the target")
    lost = missing([d for d, _ in writer.acked])
    if lost:
        fail(f"acknowledged writes not found: {len(lost)}, {lost[:5]}")
    copies = landed(log, TARGET)
    deltas = {e["shard"] for e in copies if e.get("delta")}
    # A shard Java merged whole between the two snapshots keeps nothing; one
    # that kept nothing anywhere would mean no landed file is ever kept.
    if deltas != {0, 1} or not any(e.get("kept", 0) > 0 for e in copies if e.get("delta")):
        fail(f"the member did not land both shards as deltas, keeping files: {copies}")
    count = call("GET", f"/{TARGET}/_count")["count"]
    kept = ", ".join(f"shard {e['shard']} kept {e['kept']}" for e in copies if e.get("delta"))
    step(f"both shards landed as deltas ({kept} files); writer: {len(writer.acked)} acknowledged (all found, {len(after)} after "
         f"the flip), {len(writer.blocked)} refused by the block; {TARGET} counts {count}; no warm snapshot left")


def fallback(log):
    src, target = "fall", "fall-hybrid"
    make(src, {"analysis": ANALYSIS}, MAPPING, {"fall-w": {"is_write_index": True}})
    call("DELETE", f"/{target}", ok=(200, 404))
    call("POST", f"/{src}/_bulk?refresh=true", "".join(
        json.dumps({"index": {"_id": f"f-{i}"}}) + "\n" + json.dumps({"n": i, "k": "f", "t": "f"}) + "\n"
        for i in range(1000)))
    # More than one catch-up: two names in turn, every one dropped by the end.
    code, out = switch(src, *ARGS, "--catch-up-seconds", "0", "--catch-up-rounds", "3", kill_on="blocked, refreshed")
    if out.count("-catchup-") < 2:
        fail(f"fall: fewer than two catch-up snapshots: {out[-600:]}")
    if "restored from the warm snapshot" not in out:
        fail(f"fall: no warm target before the block: {code} {out[-600:]}")
    if "closed until the delta" not in out:
        fail(f"fall: the warm target was not closed before the block: {out[-600:]}")
    for left in warm_left(src):
        call("DELETE", f"/_snapshot/rig/{left}")
    call("PUT", f"/{src}/_settings", {"index.blocks.write": None})
    call("PUT", f"/{src}/_doc/late?refresh=true", {"n": -2, "k": "f", "t": "late"})
    call("PUT", f"/{src}/_block/write")
    code, out = switch(src, *ARGS, "--resume")
    if code != 0 or "delta refused by a member" not in out or "aliases moved" not in out:
        fail(f"fall: the refused delta was not restored whole: {code} {out[-800:]}")
    if "cannot take this snapshot as a delta" not in out:
        fail(f"fall: the refusal was not named: {out[-800:]}")
    count = call("GET", f"/{target}/_count")["count"]
    if count != 1001:
        fail(f"fall: {target} counts {count}, not 1001")
    whole = [e for e in landed(log, target) if e.get("copied")]
    if len(whole) < 2:
        fail(f"fall: the member did not copy both shards whole after the refusal: {landed(log, target)}")
    step("a warm target whose warm snapshot was deleted refused the delta by name; the switch restored the snapshot whole "
         f"into a new {target}: 1,001 documents")


def run(binary, docs, logs):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", URL], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    for index in (SRC, TARGET, "fall", "fall-hybrid"):
        call("DELETE", f"/{index}", ok=(200, 404))
    register("rig", REPO)
    for left in warm_left(SRC) + warm_left("fall"):
        call("DELETE", f"/_snapshot/rig/{left}")
    root = tempfile.mkdtemp(prefix="stock-delta-")
    atexit.register(shutil.rmtree, root, True)
    member = Member(binary, "rust-1", 19310, root, logs, {"OSS_STOCK_REPO_ROOTS": str(REPO)})
    atexit.register(member.stop)
    wait("rust-1 in _cat/nodes", lambda: "rust-1" in nodes(), 60)
    step("placement installed, repository rig registered, member rust-1 (hybrid) joined")
    log = Path(logs) / "rust-1.log"
    delta(log, docs)
    fallback(log)
    member.stop()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=20000)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-delta-logs-"))
    args = parser.parse_args()
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
