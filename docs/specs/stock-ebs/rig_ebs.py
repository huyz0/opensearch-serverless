#!/usr/bin/env python3
"""An `ebs` index on Rust members, in the stock rig (docs/specs/stock-ebs,
the milestone's acceptance run).

  rig_ebs.py [--binary target/debug/oss-node] [--docs 200]

Needs a rig of 3 Java nodes that is up (`scripts/stock-rig/rig.py up
--nodes 3`) and the node binary built with the `stock` feature. Five members
serve `ebs` over one fs object store, in zones az1, az2, az2, az3, az3: once
a writer's zone is lost, a degraded epoch keeps both its peers in one other
zone, so whichever member is promoted writes on. It checks, printing each
step:

- an `ebs` index created through a Java node (one shard, `0-all`,
  `delayed_timeout: 0`, refreshed only by the rig) goes green with every
  copy on the members;
- writes acknowledged through a Java node are all found by get and counted
  by a search through a Java node;
- the member holding the primary is killed (SIGKILL) after writes it
  acknowledged and, as the count shows, never published: Java promotes
  another member, which takes writes within 15 s, and every acknowledged
  write is found and counted;
- the killed member, started again on the same disk and name, rejoins and
  gets its copy back (the index goes green);
- the member then holding the primary is killed, which may promote the
  restarted member: the same checks; it is started again;
- the member then holding the primary is stopped (SIGTERM) right after
  writes it has not published, and started again: the same checks;
- a member holding a replica is killed, in a zone that keeps another live
  member: the same checks;
- every member but the writer is killed: a write through a Java node is
  refused as unavailable (503, `unavailable_shards_exception`), never as a
  bad request; every member started again, the refused ids (their outcome
  unknown) are sent again, writes go on and every acknowledged write is
  counted.

Writes refused are sent again (the ids are fixed, so a resend overwrites,
and only acknowledged ids are checked); each phase prints how long its
writes took and how many were refused.

On a pass the index is deleted (on a failure it is left to look at); the
members are stopped at the end either way, and `rig.py down` stops the rest.
"""
import argparse
import atexit
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
import cluster  # noqa: E402

INSTALL = ROOT / "scripts" / "stock-placement" / "install.py"
INDEX = "ebs-rig"
MEMBERS = {
    "rust-1": (19310, "az1"),
    "rust-2": (19311, "az2"),
    "rust-3": (19312, "az2"),
    "rust-4": (19313, "az3"),
    "rust-5": (19314, "az3"),
}
JAVA = [cluster.HTTP_BASE + i for i in range(3)]
# The longest writes may be refused after a promotion or a holder's loss.
PROMOTED_S = 15


def fail(why):
    print(f"FAIL: {why}", flush=True)
    sys.exit(1)


def step(what):
    print(f"ok: {what}", flush=True)


def call(method, path, body=None, ok=(200, 201)):
    """Asks the Java nodes in turn until one answers; resending a bulk to the
    next is safe, since every write names its id."""
    for p in JAVA:
        try:
            status, answer = cluster.http(method, path, body, port=p)
        except OSError:
            continue
        if status in ok:
            return answer
        fail(f"{method} {path}: {status} {answer}")
    fail(f"{method} {path}: no Java node answers")
    return None


def wait(what, check, deadline_s):
    end = time.monotonic() + deadline_s
    while True:
        got = check()
        if got:
            return got
        if time.monotonic() > end:
            fail(f"{what} not within {deadline_s} s")
        time.sleep(0.5)


class Member:
    """A member process; its copies, journal and name survive a restart."""

    def __init__(self, binary, name, port, zone, root, log_dir):
        self.copies = tempfile.mkdtemp(prefix=f"stock-ebs-copies-{name}-")
        atexit.register(shutil.rmtree, self.copies, True)
        self.env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "OSS_NODE_COORDINATION": "stock",
            "OSS_CLUSTER": cluster.CLUSTER,
            "OSS_NODE_ID": name,
            "OSS_TRANSPORT_ADDR": f"127.0.0.1:{port}",
            "OSS_DISCOVERY_SEED_HOSTS": ",".join(
                f"127.0.0.1:{cluster.TRANSPORT_BASE + i}" for i in range(3)
            ),
            "OSS_NODE_STOCK_STORAGE": "ebs",
            "OSS_NODE_ATTRIBUTES": f"zone:{zone}",
            "OSS_STORE": "fs",
            "OSS_FS_ROOT": root,
            "OSS_LOCAL_COPY_DIR": self.copies,
            "OSS_LOCAL_COPY_BYTES": str(1 << 30),
        }
        self.binary = binary
        self.name = name
        self.log = open(Path(log_dir) / f"{name}.log", "a")
        self.start()

    def start(self):
        self.proc = subprocess.Popen(
            [self.binary], env=self.env, stdout=subprocess.DEVNULL, stderr=self.log
        )

    def kill(self):
        self.proc.send_signal(signal.SIGKILL)
        self.proc.wait()

    def stop(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.proc.kill()


def nodes():
    return {r["name"]: r for r in call("GET", "/_cat/nodes?h=name,node.role&format=json")}


def shards():
    rows = call("GET", f"/_cat/shards/{INDEX}?h=index,shard,prirep,state,node,unassigned.reason&format=json")
    return rows or []


def green(timeout_s):
    """The index's health once green, or as it stands after `timeout_s`."""
    end = time.monotonic() + timeout_s
    while True:
        status = call("GET", f"/_cluster/health/{INDEX}?wait_for_status=green&timeout=20s", ok=(200, 408))["status"]
        if status == "green" or time.monotonic() > end:
            return status


def explain():
    why = call("GET", "/_cluster/allocation/explain", {"index": INDEX, "shard": 0, "primary": True}, ok=(200, 400))
    return json.dumps(why)[:1200]


def write(n0, n):
    """(acknowledged ids, failed items) of one bulk through a Java node."""
    lines = []
    for i in range(n0, n0 + n):
        lines.append(json.dumps({"index": {"_index": INDEX, "_id": str(i)}}))
        lines.append(json.dumps({"n": i, "k": f"doc-{i}"}))
    answer = call("POST", "/_bulk", "\n".join(lines) + "\n")
    acked = [it["index"]["_id"] for it in answer["items"] if it["index"].get("status") in (200, 201)]
    failed = [it["index"] for it in answer["items"] if it["index"].get("status") not in (200, 201)]
    return acked, failed


def write_all(n0, n, bound_s):
    """Writes ids n0..n0+n, sending the ones refused again (a promotion may
    still be settling; the ids are fixed, so a resend overwrites) until every
    one is acknowledged, and fails past `bound_s`. Only acknowledged ids are
    returned, so a resend never hides a lost write."""
    todo = list(range(n0, n0 + n))
    acked, began, refused = [], time.monotonic(), 0
    while todo:
        lines = []
        for i in todo:
            lines.append(json.dumps({"index": {"_index": INDEX, "_id": str(i)}}))
            lines.append(json.dumps({"n": i, "k": f"doc-{i}"}))
        answer = call("POST", "/_bulk", "\n".join(lines) + "\n")
        done = {it["index"]["_id"] for it in answer["items"] if it["index"].get("status") in (200, 201)}
        acked += sorted(done, key=int)
        failed = [it["index"] for it in answer["items"] if it["index"]["_id"] not in done]
        todo = [i for i in todo if str(i) not in done]
        refused += len(todo)
        if todo and time.monotonic() - began > bound_s:
            fail(f"writes still refused after {bound_s} s: {len(todo)}, {failed[:2]}")
        if todo:
            time.sleep(1)
    took = time.monotonic() - began
    print(f"   {n} writes acknowledged in {took:.1f} s ({refused} refused and sent again)", flush=True)
    return acked


def read(ids):
    missing, failed = [], []
    for chunk in range(0, len(ids), 100):
        answer = call("POST", f"/{INDEX}/_mget", {"ids": ids[chunk:chunk + 100]})
        for d in answer["docs"]:
            if "error" in d:
                failed.append((d["_id"], d["error"].get("reason")))
            elif not d.get("found"):
                missing.append(d["_id"])
    return missing, failed


def found(ids, deadline_s=60):
    """The ids not found, once every read answers."""
    end = time.monotonic() + deadline_s
    while True:
        missing, failed = read(ids)
        if not failed:
            return missing
        if time.monotonic() > end:
            fail(f"reads still failing after {deadline_s} s: {len(failed)}, {failed[:3]}")
        time.sleep(0.5)


def counted(expected, deadline_s=60):
    """The search count through a Java node, refreshed until it is
    `expected`: a refresh publishes only once holders keep the commit."""
    seen = []

    def check():
        call("POST", f"/{INDEX}/_refresh", ok=(200, 500, 503))
        count = call("GET", f"/{INDEX}/_count", ok=(200, 503)).get("count")
        seen.append(count)
        return count if count == expected else None

    end = time.monotonic() + deadline_s
    while True:
        got = check()
        if got is not None:
            return got
        if time.monotonic() > end:
            fail(f"count never {expected}: last {seen[-5:]}")
        time.sleep(1)


def on_writer(writer):
    """The count the writer's own copy answers, unrefreshed: what it has
    published."""
    return call("GET", f"/{INDEX}/_count?preference=_only_nodes:{writer}")["count"]


def primary():
    rows = shards()
    p = [r for r in rows if r["prirep"] == "p" and r["state"] == "STARTED"]
    return p[0]["node"] if p else None


def check_all(acked, what):
    missing = found(acked)
    if missing:
        fail(f"acknowledged writes lost {what}: {len(missing)}, {missing[:10]}")
    count = counted(len(acked))
    step(f"all {len(acked)} acknowledged writes found {what}; count {count}")


def run(binary, docs, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA[0]}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    step("placement installed")
    call("DELETE", f"/{INDEX}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-ebs-")
    atexit.register(shutil.rmtree, root, True)
    members = {n: Member(binary, n, p, z, root, log_dir) for n, (p, z) in MEMBERS.items()}
    atexit.register(lambda: [m.stop() for m in members.values()])
    wait("every member in _cat/nodes", lambda: all(n in nodes() for n in MEMBERS), 90)
    gone = [n for n, m in members.items() if m.proc.poll() is not None]
    if gone:
        fail(f"members exited (another process on their ports?): {gone}")
    step(f"{len(MEMBERS)} members joined in zones {sorted({z for _, z in MEMBERS.values()})}")
    ids = call("GET", "/_cat/nodes?h=id,name&full_id=true&format=json")
    print(f"   node ids: {dict((r['id'], r['name']) for r in ids)}", flush=True)

    call("PUT", f"/{INDEX}?wait_for_active_shards=0", {
        "settings": {
            "number_of_shards": 1, "auto_expand_replicas": "0-all",
            "index.unassigned.node_left.delayed_timeout": "0",
            "index.routing.allocation.require.oss_storage_ebs": "true",
            # Published only by the rig's refreshes, so writes acknowledged
            # and never published can be shown before the writer's kill.
            "index.refresh_interval": "-1",
        },
        "mappings": {"properties": {"n": {"type": "long"}, "k": {"type": "keyword"}}},
    })
    if green(120) != "green":
        fail(f"{INDEX} not green: {shards()} {explain()}")
    placed = shards()
    if sorted(r["node"] for r in placed) != sorted(MEMBERS):
        fail(f"copies not on the members: {placed}")
    step(f"{INDEX} green on the members: {[(r['prirep'], r['node']) for r in placed]}")

    # Members started together refuse writes until each has read the
    # others' leases (spec, gaps): up to a refresh period.
    acked = write_all(0, docs, 60)
    check_all(acked, "through a Java node")

    writer = primary()
    published = counted(len(acked))
    more, failed = write(docs, docs // 2)
    if failed:
        fail(f"writes before the kill failed: {failed[:3]}")
    unrefreshed = on_writer(writer)
    if unrefreshed != published:
        fail(f"the last writes were published before the kill: count {unrefreshed}, not {published}")
    acked += more
    members[writer].kill()
    killed_at = time.monotonic()
    step(f"killed the writer {writer} after {len(acked)} acknowledged writes, "
         f"the last {len(more)} unpublished (count {unrefreshed})")
    promoted = wait("a promoted primary", lambda: (p := primary()) and p != writer and p, 120)
    step(f"{promoted} holds the primary {time.monotonic() - killed_at:.1f} s after the kill")
    acked += write_all(10 * docs, docs // 2, PROMOTED_S)
    check_all(acked, "after the writer's kill")

    members[writer].start()
    wait(f"{writer} back in _cat/nodes", lambda: writer in nodes(), 90)
    if green(180) != "green":
        fail(f"not green after {writer} restarted: {shards()} {explain()}")
    step(f"{writer} restarted on its disk and holds a copy again: "
         f"{[(r['prirep'], r['node']) for r in shards()]}")
    check_all(acked, f"after {writer} restarted")

    # The restarted member may be the one promoted now: it must know its
    # peers from its start.
    restarted, writer = writer, primary()
    members[writer].kill()
    killed_at = time.monotonic()
    promoted = wait("a promoted primary", lambda: (p := primary()) and p != writer and p, 120)
    step(f"killed the writer {writer}; {promoted} holds the primary {time.monotonic() - killed_at:.1f} s after"
         + (" (the restarted member)" if promoted == restarted else ""))
    acked += write_all(20 * docs, docs // 2, PROMOTED_S)
    check_all(acked, f"after the writer {writer} was killed")
    # Started again, so the stop below leaves every zone a live member
    # whichever member it stops.
    members[writer].start()
    wait(f"{writer} back in _cat/nodes", lambda: writer in nodes(), 90)
    if green(180) != "green":
        fail(f"not green after {writer} restarted: {shards()} {explain()}")

    # A graceful stop (SIGTERM) of the writer: it closes its copy while its
    # transport still serves, and holders keep its last commit.
    writer = primary()
    published = counted(len(acked))
    more, failed = write(22 * docs, docs // 2)
    if failed:
        fail(f"writes before the stop failed: {failed[:3]}")
    unrefreshed = on_writer(writer)
    if unrefreshed != published:
        fail(f"the last writes were published before the stop: count {unrefreshed}, not {published}")
    acked += more
    began = time.monotonic()
    members[writer].stop()
    stopped = time.monotonic() - began
    promoted = wait("a primary after the stop", lambda: (p := primary()) and p != writer and p, 120)
    step(f"stopped the writer {writer} (SIGTERM) in {stopped:.1f} s, its last {len(more)} writes "
         f"unpublished (count {unrefreshed}); {promoted} holds the primary")
    acked += write_all(25 * docs, docs // 2, PROMOTED_S)
    check_all(acked, f"after the writer {writer} was stopped")
    members[writer].start()
    wait(f"{writer} back in _cat/nodes", lambda: writer in nodes(), 90)
    if green(180) != "green":
        fail(f"not green after {writer} started again: {shards()} {explain()}")
    step(f"{writer} started again and holds a copy")

    # A holder in a zone that keeps another live member, so every zone
    # still has one.
    alive = [n for n, m in members.items() if m.proc.poll() is None]
    zone = {n: MEMBERS[n][1] for n in alive}
    holders = [r["node"] for r in shards() if r["prirep"] == "r" and r["node"] in alive
               and sum(zone[o] == zone[r["node"]] for o in alive) > 1]
    if not holders:
        fail(f"no holder to kill that keeps every zone: {shards()}")
    members[holders[0]].kill()
    step(f"killed the holder {holders[0]}")
    acked += write_all(30 * docs, docs // 2, PROMOTED_S)
    check_all(acked, f"after the holder {holders[0]} was killed")

    # Too few zones: the writer is left alone, which no epoch accepts (an
    # open epoch's appends reach no quorum; a new one finds no peers).
    writer = primary()
    alive = [n for n, m in members.items() if m.proc.poll() is None]
    down = [n for n in alive if n != writer]
    for n in down:
        members[n].kill()
    step(f"killed {down}: the writer {writer} left alone")
    began = time.monotonic()
    _, refused = write(40 * docs, 10)
    took = time.monotonic() - began
    kinds = sorted({(f.get("status"), (f.get("error") or {}).get("type")) for f in refused})
    if len(refused) != 10 or kinds != [(503, "unavailable_shards_exception")]:
        fail(f"writes with too few zones not refused as unavailable: {kinds}, {refused[:2]}")
    step(f"writes with too few zones refused as unavailable in {took:.1f} s: "
         f"{(refused[0].get('error') or {}).get('reason')}")
    down = [n for n, m in members.items() if m.proc.poll() is not None]
    for n in down:
        members[n].start()
    wait("the killed members back in _cat/nodes", lambda: all(n in nodes() for n in down), 90)
    # A write refused so has an unknown outcome (the writer may have logged
    # it): its ids are sent again before the count.
    acked += write_all(40 * docs, 10, 60)
    acked += write_all(41 * docs, docs // 2, 60)
    check_all(acked, "after the zones came back")
    call("DELETE", f"/{INDEX}", ok=(200, 404))

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=200)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-ebs-logs-"))
    args = parser.parse_args()
    Path(args.logs).mkdir(parents=True, exist_ok=True)
    print(f"member logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
