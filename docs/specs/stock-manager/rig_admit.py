#!/usr/bin/env python3
"""Two cluster-manager-eligible Rust members keep the stock rig's state when
every Java manager-eligible node is gone, and hand the role to a Java node
that comes back (docs/specs/stock-manager, slice 4b, its acceptance run).

  rig_admit.py [--binary target/debug/oss-node]

Needs a fresh rig of 3 nodes that is up (`scripts/stock-rig/rig.py up
--nodes 3`) and the node binary built with the `stock` feature. It stops
the rig's Java nodes, so run `rig.py down` after it. It checks, printing
each step:

- with two Java voters stopped, the voters are the Java manager and the
  two members;
- the manager is killed: a member stands, wins with the other's vote,
  commits, and finds no Java node to hand to (a caretaker never hands the
  role to another): it stays the manager;
- a stopped Java node starts again, behind the members: it finds the
  member leading, joins, is validated, taken in and handed the role, and
  is elected in a later term holding the index the old manager made.
"""

import argparse
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))

import cluster  # noqa: E402
import rig  # noqa: E402
from rig_stand import CLUSTER, HTTP, TRANSPORT, coordination, create, fail, get, kill_java, logged, nodes, step, stop_java, wait  # noqa: E402

MEMBERS = [("rust-1", 19310), ("rust-2", 19311)]


def start(binary, name, port, state_dir, log):
    env = dict(os.environ)
    env.update(
        OSS_NODE_COORDINATION="stock",
        OSS_CLUSTER=CLUSTER,
        OSS_NODE_ID=name,
        OSS_TRANSPORT_ADDR=f"127.0.0.1:{port}",
        OSS_DISCOVERY_SEED_HOSTS=",".join(f"127.0.0.1:{p}" for p in TRANSPORT),
        OSS_NODE_STOCK_CLUSTER_MANAGER="true",
        OSS_NODE_STOCK_STATE_DIR=str(state_dir),
    )
    return subprocess.Popen([binary], env=env, stdout=log, stderr=subprocess.STDOUT)


def relaunch(index):
    """Starts the rig's stopped Java node `stock-<index>` again, its data kept."""
    state = rig.load_state()
    home = rig.rig_home()
    os_home = rig.dist.install(state["dist"], home / "dist", home / "install")
    pid = cluster.launch(os_home, Path(state["run"]) / cluster.node_name(index))
    # `rig.py down` stops it with the rest.
    state["pids"].append(pid)
    rig.save_state(state)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    work = Path(tempfile.mkdtemp(prefix="rig-admit-"))
    logs = [work / f"{name}.log" for name, _ in MEMBERS]
    members = []
    try:
        step("two eligible members join; two Java voters stop")
        for (name, port), log_path in zip(MEMBERS, logs):
            with open(log_path, "w") as log:
                members.append(start(args.binary, name, port, work / name, log))
        found = wait("both members in the cluster",
                     lambda: (lambda n: all(m in n for m, _ in MEMBERS) and n)(nodes(HTTP[0])))
        member_ids = {found[m]["id"] for m, _ in MEMBERS}
        manager = next(name for name, n in found.items() if n["master"] == "*")
        manager_index = int(manager.split("-")[1])
        manager_id = found[manager]["id"]
        others = [i for i in range(3) if i != manager_index]
        port = HTTP[manager_index]
        create(port, "made-before")
        for i in others:
            stop_java(i)
        wait("the voters to be the manager and the two members",
             lambda: set(coordination(port)["last_committed_config"]) == member_ids | {manager_id},
             seconds=120)
        term = coordination(port)["term"]
        print(f"   voters: {manager} and both members, term {term}")

        step("the manager is killed; a member leads with no Java node to hand to")
        kill_java(manager_index)
        stayed = wait(
            "a member staying the manager",
            lambda: [log for log in logs if logged(log, "found no Java node to hand the role to")],
            seconds=120,
        )
        print(f"   stayed: {[p.stem for p in stayed]}")

        step(f"stock-{others[0]} starts again and is handed the role")
        back = others[0]
        relaunch(back)
        elected = wait(
            f"stock-{back} elected in a later term",
            lambda: (lambda c, n: n.get(f"stock-{back}", {}).get("master") == "*" and c["term"] > term and c)(
                coordination(HTTP[back]), nodes(HTTP[back])
            ),
            seconds=180,
        )
        if not any(logged(log, "took a Java node in to hand it the role") for log in logs):
            fail("no member took the Java node in")
        if not any(logged(log, "stock cluster-manager handed the role on") for log in logs):
            fail("no member handed the role on")
        indices = get(HTTP[back], "/_cat/indices/made-before?format=json&h=index")
        if [i["index"] for i in indices] != ["made-before"]:
            fail(f"the index is missing: {indices}")
        print(f"   stock-{back} elected at term {elected['term']}, holding the index")
        print("PASS")
    finally:
        for member in members:
            member.terminate()
            try:
                member.wait(timeout=30)
            except subprocess.TimeoutExpired:
                member.kill()
        print(f"   member logs: {work}")


if __name__ == "__main__":
    main()
