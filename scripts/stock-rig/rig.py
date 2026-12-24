#!/usr/bin/env python3
"""A stock OpenSearch 3.10.0 cluster on loopback, and a recorder of its transport.

  rig.py up [--nodes 3] [--dist min|bundle] [--record DIR]   start, wait for green
  rig.py status                                              health and nodes
  rig.py down                                                stop nodes and recorder
  rig.py record --out DIR [--nodes 3] [--dist min]           up --record, scenario, down
  rig.py selftest                                            hash refusal and frame split, offline

The tarball is downloaded once into the cache and checked against the SHA-256
in dist.py before every use; a wrong one is refused. Rig state lives under
STOCK_RIG_HOME (default target/stock-rig). See README.md.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import cluster  # noqa: E402
import dist  # noqa: E402
import scenario  # noqa: E402

REPO = HERE.parent.parent


def rig_home():
    return Path(os.environ.get("STOCK_RIG_HOME", REPO / "target" / "stock-rig")).resolve()


def state_path():
    return rig_home() / "state.json"


def load_state():
    try:
        return json.loads(state_path().read_text())
    except OSError:
        return None


def up(nodes, dist_name, record):
    if load_state():
        sys.exit("stock-rig: a rig is already up; run `rig.py down` first")
    if not 1 <= nodes <= 3:
        sys.exit("stock-rig: --nodes is 1 to 3")
    home = rig_home()
    os_home = dist.install(dist_name, home / "dist", home / "install")
    run_root = home / "run"
    if run_root.exists():
        shutil.rmtree(run_root)
    run_root.mkdir(parents=True)
    os.chmod(run_root, 0o755)
    state = {"nodes": nodes, "dist": dist_name, "home": str(os_home), "run": str(run_root), "recorder": None, "record": None}
    if record:
        out = Path(record).resolve()
        if out.exists():
            shutil.rmtree(out)
        routes = []
        for i in range(nodes):
            routes += ["--route", f"{cluster.RECORD_BASE + i}:{cluster.TRANSPORT_BASE + i}"]
        log = open(run_root / "recorder.log", "wb")
        proc = subprocess.Popen(
            [sys.executable, str(HERE / "recorder.py"), "--out", str(out), *routes],
            stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
        )
        state["recorder"], state["record"] = proc.pid, str(out)
        time.sleep(1)
    state_path().write_text(json.dumps(state))
    try:
        cluster.start(os_home, run_root, nodes, bool(record), dist_name == "bundle")
        health = cluster.wait_green(nodes)
    except BaseException:
        down()
        raise
    print(f"stock-rig: {health['number_of_nodes']} nodes up, {health['status']}; HTTP 127.0.0.1:{cluster.HTTP_BASE}")


def status():
    state = load_state()
    if not state:
        print("stock-rig: down")
        return 1
    _, health = cluster.http("GET", "/_cluster/health")
    _, nodes = cluster.http("GET", "/_cat/nodes?v&h=name,version,node.role,cluster_manager")
    print(json.dumps(health, indent=1))
    print(nodes)
    return 0


def down():
    state = load_state()
    if not state:
        print("stock-rig: already down")
        return
    cluster.stop(Path(state["run"]), state["nodes"])
    if state["recorder"]:
        cluster.stop_pid(state["recorder"], grace_s=10)
        print(f"stock-rig: recorded into {state['record']}")
    state_path().unlink()
    print("stock-rig: down")


def record(out, nodes, dist_name):
    up(nodes, dist_name, out)
    try:
        scenario.run(out, nodes)
    finally:
        down()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    u = sub.add_parser("up")
    u.add_argument("--nodes", type=int, default=3)
    u.add_argument("--dist", choices=sorted(dist.DISTS), default="min")
    u.add_argument("--record")
    sub.add_parser("status")
    sub.add_parser("down")
    r = sub.add_parser("record")
    r.add_argument("--out", required=True)
    r.add_argument("--nodes", type=int, default=3)
    r.add_argument("--dist", choices=sorted(dist.DISTS), default="min")
    sub.add_parser("selftest")
    a = p.parse_args()
    if a.cmd == "up":
        up(a.nodes, a.dist, a.record)
    elif a.cmd == "status":
        return status()
    elif a.cmd == "down":
        down()
    elif a.cmd == "record":
        record(a.out, a.nodes, a.dist)
    elif a.cmd == "selftest":
        import selftest
        return selftest.main()
    return 0


if __name__ == "__main__":
    sys.exit(main())
