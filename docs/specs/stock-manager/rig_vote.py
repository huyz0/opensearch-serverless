#!/usr/bin/env python3
"""A cluster-manager-eligible Rust member votes in the stock rig
(docs/specs/stock-manager, slice 3b-i, its acceptance run).

  rig_vote.py [--binary target/debug/oss-node]

Needs a fresh rig of 3 nodes that is up (`scripts/stock-rig/rig.py up
--nodes 3`) and the node binary built with the `stock` feature. It stops
two of the rig's Java nodes, so run `rig.py down` after it. It checks,
printing each step:

- the member joins announcing the `cluster_manager` role (`m`) and keeps
  its state in its directory;
- once a Java voter stops, the Java reconfigurator puts the member in the
  voting configuration;
- once the Java manager stops too, the last Java node is elected with the
  member's vote (two of three voters), in a later term;
- the member, restarted, opens that term again under the same node id and
  rejoins.
"""

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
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


def opened(log_path):
    """The term and version the member's last start opened."""
    found = None
    for line in Path(log_path).read_text().splitlines():
        if "stock cluster-manager state opened" in line:
            record = json.loads(line)
            found = (record["term"], record["version"])
    return found


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    work = Path(tempfile.mkdtemp(prefix="rig-vote-"))
    state_dir = work / "state"
    member = None
    try:
        step("the member joins as cluster-manager-eligible")
        with open(work / "first.log", "w") as log:
            member = start_member(args.binary, state_dir, TRANSPORT[0], log)
        rust = wait("the member in the cluster", lambda: nodes(HTTP[0]).get("rust-1"))
        if rust["node.role"] != "m":
            fail(f"the member's roles are {rust['node.role']}, not m")
        member_id = rust["id"]
        if not (state_dir / "manifest.st").exists():
            fail("no manifest in the member's state directory")
        before = coordination(HTTP[0])
        if member_id in before["last_committed_config"]:
            fail("the member is a voter beside three Java voters")
        print(f"   joined as {member_id}, term {before['term']}, not yet a voter")

        step("a Java voter stops: the member becomes a voter")
        manager = next(name for name, n in nodes(HTTP[0]).items() if n["master"] == "*")
        others = [i for i in range(3) if f"stock-{i}" != manager]
        stop_java(others[1])
        wait(
            "the member in the committed voting configuration",
            lambda: member_id in coordination(HTTP[others[0]])["last_committed_config"],
        )
        term = coordination(HTTP[others[0]])["term"]
        print(f"   voting configuration names the member at term {term}")

        step("the Java manager stops: the last Java node wins with the member's vote")
        stop_java(int(manager.split("-")[1]))
        last = HTTP[others[0]]
        elected = wait(
            "a manager elected in a later term",
            lambda: (lambda c, n: n.get(f"stock-{others[0]}", {}).get("master") == "*" and c["term"] > term and c)(
                coordination(last), nodes(last)
            ),
            seconds=90,
        )
        print(f"   stock-{others[0]} elected at term {elected['term']} with two of three voters")

        step("the member restarts: same id, the durable term")
        member.terminate()
        member.wait(timeout=30)
        with open(work / "second.log", "w") as log:
            member = start_member(args.binary, state_dir, TRANSPORT[others[0]], log)
        again = wait("the member back", lambda: nodes(last).get("rust-1"))
        if again["id"] != member_id:
            fail(f"the member came back as {again['id']}, not {member_id}")
        kept = wait("the member's log", lambda: opened(work / "second.log"))
        if kept[0] < elected["term"]:
            fail(f"the member opened term {kept[0]}, before {elected['term']}")
        print(f"   back as {member_id}, opened term {kept[0]} version {kept[1]}")
        print("PASS")
    finally:
        if member is not None:
            member.terminate()
            member.wait(timeout=30)
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
