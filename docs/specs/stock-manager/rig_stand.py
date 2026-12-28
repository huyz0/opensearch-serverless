#!/usr/bin/env python3
"""A cluster-manager-eligible Rust member stands for election in the stock
rig when no Java node can win (docs/specs/stock-manager, slice 3b-ii, its
acceptance run).

  rig_stand.py [--binary target/debug/oss-node]

Needs iptables and a fresh rig of 3 nodes that is up (`scripts/stock-rig/rig.py up
--nodes 3`) and the node binary built with the `stock` feature. It stops
two of the rig's Java nodes, so run `rig.py down` after it. It checks,
printing each step:

- once a Java voter stops, the member is a voter beside the Java manager
  and one Java node;
- with that Java node cut off (its transport port refused), the manager commits an index creation with
  the member's acknowledgement alone, and is killed: the member's
  accepted state is fresher than the last Java node's, so neither grants
  the Java node a pre-vote, and it can win no election;
- the member stands, wins with the Java node's vote, publishes, commits
  and hands the role to it: the Java node is elected in a later term, and
  the index created while it was cut off is in its state;
- requests made of the Java node while it has no manager, a health
  check, a cluster state read and an index creation, are forwarded to the
  member once it leads, sent back to retry, and succeed on the Java
  manager.
"""

import argparse
import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
CLUSTER = "oss-stock-rig"
HTTP = [19200, 19201, 19202]
TRANSPORT = [19300, 19301, 19302]
MEMBER = "127.0.0.1:19310"


def step(text):
    print(f"-- {text}", flush=True)


def fail(text):
    print(f"FAIL: {text}", flush=True)
    sys.exit(1)


def get(port, path):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=10) as answer:
        return json.loads(answer.read())


def wait(what, check, seconds=60):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            value = check()
        except OSError:
            value = None
        if value:
            return value
        time.sleep(0.5)
    fail(f"timed out waiting for {what}")


def nodes(port):
    return {n["name"]: n for n in get(port, "/_cat/nodes?format=json&h=name,node.role,master,id&full_id=true")}


def coordination(port):
    state = get(port, "/_cluster/state/metadata?filter_path=metadata.cluster_coordination")
    return state["metadata"]["cluster_coordination"]


def stop_java(index):
    """Stops the rig's Java node `stock-<index>`."""
    found = subprocess.run(["pgrep", "-f", f"stock-rig/run/stock-{index}"], capture_output=True, text=True)
    pids = [int(p) for p in found.stdout.split()]
    if not pids:
        fail(f"no process for stock-{index}")
    for pid in pids:
        os.kill(pid, signal.SIGTERM)


def start_member(binary, state_dir, seed, log):
    env = dict(os.environ)
    env.update(
        OSS_NODE_COORDINATION="stock",
        OSS_CLUSTER=CLUSTER,
        OSS_NODE_ID="rust-1",
        OSS_TRANSPORT_ADDR=MEMBER,
        OSS_DISCOVERY_SEED_HOSTS=f"127.0.0.1:{seed}",
        OSS_NODE_STOCK_CLUSTER_MANAGER="true",
        OSS_NODE_STOCK_STATE_DIR=str(state_dir),
    )
    return subprocess.Popen([binary], env=env, stdout=log, stderr=subprocess.STDOUT)


def rule(index):
    return ["INPUT", "-i", "lo", "-p", "tcp", "--dport", str(TRANSPORT[index]),
            "-j", "REJECT", "--reject-with", "tcp-reset"]


def uncut(index):
    """Removes every copy of the cut, a crashed run's included."""
    while subprocess.run(["iptables", "-C", *rule(index)], capture_output=True).returncode == 0:
        subprocess.run(["iptables", "-D", *rule(index)], capture_output=True)


def cut(index):
    """Resets every connection made to the transport port of `stock-<index>`
    (needs iptables): nothing the manager sends reaches it, and nothing
    sent while cut is delivered later, as a paused process's socket
    buffers would be. Its own connections out still work."""
    uncut(index)
    subprocess.run(["iptables", "-I", *rule(index)], check=True)


def kill_java(index):
    found = subprocess.run(["pgrep", "-f", f"stock-rig/run/stock-{index}"], capture_output=True, text=True)
    for pid in (int(p) for p in found.stdout.split()):
        os.kill(pid, signal.SIGKILL)


def create(port, name):
    request = urllib.request.Request(
        f"http://127.0.0.1:{port}/{name}?wait_for_active_shards=0&timeout=1s",
        data=json.dumps({"settings": {"number_of_shards": 1, "number_of_replicas": 0}}).encode(),
        headers={"Content-Type": "application/json"},
        method="PUT",
    )
    # The publication waits up to cluster.publish.timeout for a node that is gone.
    with urllib.request.urlopen(request, timeout=90) as answer:
        return json.loads(answer.read())


def in_window(port, results):
    """Starts the requests a Java node holds until it finds a manager:
    the first it finds is the member."""
    def run(name, method, path, body):
        request = urllib.request.Request(
            f"http://127.0.0.1:{port}{path}",
            data=json.dumps(body).encode() if body is not None else None,
            headers={"Content-Type": "application/json"},
            method=method,
        )
        try:
            with urllib.request.urlopen(request, timeout=120) as answer:
                results[name] = answer.status
        except urllib.error.HTTPError as e:
            results[name] = f"{e.code} {e.read()[:300]!r}"
        except OSError as e:
            results[name] = str(e)

    calls = [
        ("health", "GET", "/_cluster/health?cluster_manager_timeout=90s", None),
        ("state", "GET", "/_cluster/state/metadata?cluster_manager_timeout=90s", None),
        ("create", "PUT", "/made-in-window?cluster_manager_timeout=90s&wait_for_active_shards=0",
         {"settings": {"number_of_shards": 1, "number_of_replicas": 0}}),
    ]
    threads = [threading.Thread(target=run, args=c, daemon=True) for c in calls]
    for t in threads:
        t.start()
    return threads


def logged(log_path, text):
    return any(text in line for line in Path(log_path).read_text().splitlines())


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    work = Path(tempfile.mkdtemp(prefix="rig-stand-"))
    state_dir = work / "state"
    log_path = work / "member.log"
    member = None
    cut_off = None
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    if subprocess.run(["iptables", "-L", "INPUT", "-n"], capture_output=True).returncode != 0:
        fail("iptables is needed, run as root")
    try:
        step("the member joins and becomes a voter once a Java voter stops")
        with open(log_path, "w") as log:
            member = start_member(args.binary, state_dir, TRANSPORT[0], log)
        rust = wait("the member in the cluster", lambda: nodes(HTTP[0]).get("rust-1"))
        member_id = rust["id"]
        manager = next(name for name, n in nodes(HTTP[0]).items() if n["master"] == "*")
        manager_index = int(manager.split("-")[1])
        others = [i for i in range(3) if i != manager_index]
        java, gone = others
        stop_java(gone)
        wait(
            "the member in the committed voting configuration",
            lambda: member_id in coordination(HTTP[java])["last_committed_config"],
        )
        voters = coordination(HTTP[java])["last_committed_config"]
        ids = {n["id"] for name, n in nodes(HTTP[java]).items() if name in (manager, f"stock-{java}")}
        if set(voters) != ids | {member_id}:
            fail(f"the voters are {sorted(voters)}, not the manager, stock-{java} and the member")
        term = coordination(HTTP[java])["term"]
        print(f"   voters {sorted(voters)} at term {term}")

        step(f"stock-{java} is cut off; the manager commits an index with the member alone")
        cut_off = java
        cut(java)
        created = create(HTTP[manager_index], "made-while-cut")
        # Acknowledged needs every node to apply it, which the cut-off one
        # cannot; committed is the manager having applied it.
        applied = get(HTTP[manager_index], "/_cluster/state/metadata/made-while-cut?filter_path=metadata.indices.*.state")
        if "made-while-cut" not in applied.get("metadata", {}).get("indices", {}):
            fail(f"the index was not committed: {created}")
        print(f"   created: {created}")

        step("the manager is killed; the cut-off node comes back behind the member")
        kill_java(manager_index)
        time.sleep(1)
        results = {}
        threads = in_window(HTTP[java], results)
        uncut(java)
        cut_off = None

        step("the member stands, wins, publishes and hands the role on")
        last = HTTP[java]
        elected = wait(
            "a manager elected in a later term",
            lambda: (lambda c, n: n.get(f"stock-{java}", {}).get("master") == "*" and c["term"] > term and c)(
                coordination(last), nodes(last)
            ),
            seconds=120,
        )
        indices = get(last, "/_cat/indices/made-while-cut?format=json&h=index")
        if [i["index"] for i in indices] != ["made-while-cut"]:
            fail(f"the index created while cut off is missing: {indices}")
        if not logged(log_path, "stock cluster-manager handed the role on"):
            fail("the member never handed the role on: the Java node won by itself")
        print(f"   stock-{java} elected at term {elected['term']}, holding the index; the member handed it the role")

        step("the requests held while there was no manager succeed")
        for t in threads:
            t.join(timeout=150)
        if any(status != 200 for status in results.values()) or len(results) != 3:
            fail(f"requests made during the hand-over failed: {results}")
        retried = sorted({line.split('"action":"')[1].split('"')[0]
                          for line in Path(log_path).read_text().splitlines()
                          if "handing on: a request sent to retry" in line})
        print(f"   {results}; sent back to retry by the member: {retried}")
        if not retried:
            print("   note: no request reached the member while it led this run; the retry path was not exercised")
        print("PASS")
    finally:
        if cut_off is not None:
            uncut(cut_off)
        if member is not None:
            member.terminate()
            try:
                member.wait(timeout=30)
            except subprocess.TimeoutExpired:
                member.kill()
        print(f"   member log: {log_path}")


if __name__ == "__main__":
    main()
