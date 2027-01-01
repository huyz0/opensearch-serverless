#!/usr/bin/env python3
"""Two cluster-manager-eligible Rust members lead a stock cluster whose Java
manager-eligible nodes are all gone, and its Java data nodes keep serving and
recovering their shards (docs/specs/stock-leader, AC-27, its acceptance run).

  rig_lead.py [--binary target/debug/oss-node]

Needs a fresh rig of 3 nodes that is up (`scripts/stock-rig/rig.py up
--nodes 3`) and the node binary built with the `stock` feature. It adds three
Java data nodes to the rig and stops its Java manager-eligible nodes, so run
`rig.py down` after it. It checks, printing each step:

- three data nodes and two members join; an index is made with a replica on
  the data nodes, and a second with its replicas delayed;
- with two Java voters stopped, the voters are the Java manager and the two
  members; the manager is killed: a member stands, wins, finds no Java node
  to hand to and leads;
- the data nodes follow the member, the indices stay green;
- a Java node answers `_cluster/state`, `_cat/shards` and get mapping from
  its own state, the leader answering the term check; `_cluster/health`
  (green at the shards level, and a wait that times out), pending tasks,
  `_cat/indices` and get settings come from the leader; a create is
  refused by name; a document with new fields is indexed, the leader
  merging them into the mapping (`auto_put`);
- a Java node's `DELETE` of an index and of a wildcard is acknowledged by the
  leader, the data nodes drop the files, the graveyard keeps a tombstone each;
  a missing index, one with a read-only block and a second delete are refused;
- a data node holding a copy stops: the leader removes it and its copy waits
  out the delay; it starts again within the delay and takes its copy back;
- a data node stops for good: its copies are given to the other data node
  once the delay is over, not before.

Indices are made before the Java managers stop (a Rust leader does not create
them), and the cluster is not restarted whole (state recovery is not ported).
"""

import argparse
import json
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-manager"))
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))

import cluster  # noqa: E402
import rig  # noqa: E402
from rig_admit import MEMBERS, start  # noqa: E402
from rig_stand import HTTP, coordination, fail, get, kill_java, logged, nodes, step, stop_java, wait  # noqa: E402

DATA = [3, 4, 5]
DELAY_S = 40


def data_node(index):
    """Writes and starts the Java data node `stock-<index>` in the rig's run
    directory. A node that cannot be the manager takes no bootstrap list,
    and its seeds name the members: a data node keeps no node list on disk,
    so started again it finds a manager only through its seeds."""
    state = rig.load_state()
    home = rig.rig_home()
    os_home = rig.dist.install(state["dist"], home / "dist", home / "install")
    run = Path(state["run"])
    node_dir = cluster.write_node(os_home, run, index, 3, False, False, extra=["node.roles: [data, ingest]"])
    yml = node_dir / "config" / "opensearch.yml"
    seeds = ", ".join(f'"127.0.0.1:{p}"' for p in [*cluster_ports(), *(p for _, p in MEMBERS)])
    lines = [
        f"discovery.seed_hosts: [{seeds}]" if line.startswith("discovery.seed_hosts") else line
        for line in yml.read_text().splitlines()
        if not line.startswith("cluster.initial_cluster_manager_nodes")
    ]
    yml.write_text("\n".join(lines) + "\n")
    relaunch(index)


def cluster_ports():
    return [cluster.TRANSPORT_BASE + i for i in range(3)]


def relaunch(index):
    state = rig.load_state()
    home = rig.rig_home()
    os_home = rig.dist.install(state["dist"], home / "dist", home / "install")
    pid = cluster.launch(os_home, Path(state["run"]) / cluster.node_name(index))
    # `rig.py down` stops it with the rest.
    state["pids"].append(pid)
    rig.save_state(state)


def put(port, path, body):
    request = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json"},
        method="PUT",
    )
    with urllib.request.urlopen(request, timeout=90) as answer:
        return json.loads(answer.read())


def index(port, name, replicas, delay):
    put(port, f"/{name}?wait_for_active_shards=all&timeout=120s", {"settings": {
        "number_of_shards": 2,
        "number_of_replicas": replicas,
        "index.routing.allocation.include._name": ",".join(cluster.node_name(i) for i in DATA),
        "index.unassigned.node_left.delayed_timeout": delay,
    }})


def health(port, name):
    """The index's health as the node's own applied state shows it: a Java
    node forwards a health request to the manager, which a Rust leader does
    not serve."""
    return get(port, f"/_cluster/health/{name}?local=true")


def copies(port, name):
    """Each started copy's node name, by shard and primary or replica."""
    state = get(port, f"/_cluster/state/nodes,routing_table/{name}?local=true")
    names = {nid: n["name"] for nid, n in state["nodes"].items()}
    out = []
    for shard, entries in state["routing_table"]["indices"][name]["shards"].items():
        for entry in entries:
            if entry["state"] == "STARTED":
                out.append((int(shard), entry["primary"], names.get(entry["node"])))
    return sorted(out)


def names(port):
    """The node names in the node's own applied state."""
    state = get(port, "/_cluster/state/nodes?local=true")
    return {n["name"] for n in state["nodes"].values()}


def manager(port):
    return next((name for name, n in nodes(port).items() if n["master"] == "*"), None)


def local_manager(port):
    state = get(port, "/_cluster/state/nodes,master_node?local=true")
    found = state["nodes"].get(state.get("master_node") or "")
    return found and found["name"]


def unserved(logs):
    """The actions a member refused as not served, from its structured log."""
    names = set()
    for log in logs:
        for line in Path(log).read_text().splitlines():
            if "does not serve an action" in line:
                names.add(json.loads(line).get("action"))
    return names


def read(port, path):
    try:
        return get(port, path)
    except urllib.error.HTTPError as e:
        fail(f"GET {path}: {e.code} {e.read().decode()[:600]}")


def reads(port, leader):
    """The term check is served, so a Java node answers these reads itself;
    an action the leader does not serve is refused by name."""
    state = read(port, "/_cluster/state/nodes,metadata,master_node")
    if state["nodes"][state["master_node"]]["name"] != leader:
        fail(f"_cluster/state names another manager: {state['master_node']}")
    names = [i["index"] for i in read(port, "/_cat/shards?format=json&h=index")]
    if not {"kept", "moved"} <= set(names):
        fail(f"_cat/shards: {names}")
    if "kept" not in read(port, "/kept/_mapping"):
        fail("GET kept/_mapping")
    health = read(port, "/_cluster/health/kept,moved?level=shards&wait_for_status=green&timeout=20s")
    if health["timed_out"] or health["status"] != "green" or health["number_of_nodes"] != 5:
        fail(f"_cluster/health from the leader: {health}")
    if sorted(health["indices"]["kept"]["shards"]) != ["0", "1"]:
        fail(f"_cluster/health shards of kept: {health['indices']['kept']}")
    pending = read(port, "/_cluster/pending_tasks")
    keys = {"insert_order", "priority", "source", "executing", "time_in_queue_millis", "time_in_execution_millis"}
    if not isinstance(pending.get("tasks"), list) or any(keys - set(t) for t in pending["tasks"]):
        fail(f"_cluster/pending_tasks from the leader: {pending}")
    cat = {i["index"]: i for i in read(port, "/_cat/indices?format=json")}
    if not {"kept", "moved"} <= set(cat) or cat["kept"]["health"] != "green":
        fail(f"_cat/indices from the leader: {cat}")
    settings = read(port, "/kept/_settings/index.number_of_*")
    if settings.get("kept", {}).get("settings", {}).get("index", {}).get("number_of_shards") != "2":
        fail(f"GET kept/_settings from the leader: {settings}")
    try:
        late = get(port, "/_cluster/health?wait_for_nodes=9&timeout=1s")
        fail(f"a wait for nine nodes did not time out: {late}")
    except urllib.error.HTTPError as e:
        late = json.loads(e.read().decode())
        if e.code != 408 or not late["timed_out"]:
            fail(f"a wait for nine nodes: {e.code} {late}")
    try:
        put(port, "/made-under-rust", {"settings": {"number_of_shards": 1}})
        fail("an index was made while Rust leads")
    except urllib.error.HTTPError as e:
        body = e.read().decode()
        if "does not serve [indices:admin/create] yet" not in body:
            fail(f"create refused without the name: {e.code} {body[:300]}")
    print("   _cluster/state, _cat/shards, GET _mapping, _cluster/health, _cluster/pending_tasks, _cat/indices and GET _settings answered; create refused by name")
    # A document with a new field: its data node asks the leader to merge
    # the field (`indices:admin/mapping/auto_put`) before it indexes it.
    put(port, "/kept/_doc/under-rust?refresh=true", {"added_under_rust": 7, "note": "rust"})
    fields = read(port, "/kept/_mapping")["kept"]["mappings"]["properties"]
    if fields.get("added_under_rust", {}).get("type") != "long" or "note" not in fields:
        fail(f"the new fields are not in the mapping: {sorted(fields)}")
    print("   a document with new fields indexed; the leader merged them into the mapping")


def delete(port, path):
    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method="DELETE")
    try:
        with urllib.request.urlopen(request, timeout=90) as answer:
            return answer.status, json.loads(answer.read())
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read().decode())


def on_disk(uuid):
    """The data nodes' directories of the index `uuid`."""
    run = Path(rig.load_state()["run"])
    return [str(p) for i in DATA for p in (run / cluster.node_name(i)).glob(f"data/nodes/*/indices/{uuid}")]


def deletes(port):
    state = get(port, "/_cluster/state/metadata?local=true")["metadata"]["indices"]
    uuids = {n: state[n]["settings"]["index"]["uuid"] for n in ("dropped", "swept-1", "swept-2", "locked")}
    if any(not on_disk(u) for u in uuids.values()):
        fail(f"an index has no files before its delete: {uuids}")
    for path, names in (("/dropped", ["dropped"]), ("/swept-*", ["swept-1", "swept-2"])):
        code, body = delete(port, path)
        if code != 200 or body != {"acknowledged": True}:
            fail(f"DELETE {path}: {code} {body}")
        # Acknowledged: every node applied the state without it.
        for i in DATA:
            left = get(cluster.HTTP_BASE + i, "/_cluster/state/metadata,routing_table?local=true")
            held = set(left["metadata"]["indices"]) | set(left["routing_table"]["indices"])
            if held & set(names):
                fail(f"stock-{i} still holds {held & set(names)} once {path} was acknowledged")
        for name in names:
            wait(f"{name}'s files gone", lambda n=name: not on_disk(uuids[n]), seconds=60)
    stones = get(port, "/_cluster/state/metadata?local=true")["metadata"]["index-graveyard"]["tombstones"]
    buried = {(t["index"]["index_name"], t["index"]["index_uuid"]) for t in stones}
    gone = {(n, uuids[n]) for n in ("dropped", "swept-1", "swept-2")}
    if not gone <= buried:
        fail(f"no tombstone for {gone - buried}: {stones}")
    code, body = delete(port, "/dropped")
    error = body.get("error", {})
    if code != 404 or error.get("type") != "index_not_found_exception" or error.get("index") != "dropped":
        fail(f"a second DELETE dropped: {code} {body}")
    code, body = delete(port, "/locked")
    if code == 200 or "index read-only (api)" not in json.dumps(body) or not on_disk(uuids["locked"]):
        fail(f"DELETE of a read-only index: {code} {body}")
    code, body = delete(port, "/none-*")
    if code != 200 or not body["acknowledged"]:
        fail(f"DELETE of a wildcard matching nothing: {code} {body}")
    print("   one index and two by wildcard deleted, acknowledged, files gone, tombstones kept; missing and read-only refused")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    work = Path(tempfile.mkdtemp(prefix="rig-lead-"))
    logs = [work / f"{name}.log" for name, _ in MEMBERS]
    members = []
    watch = cluster.HTTP_BASE + DATA[0]
    try:
        step("three Java data nodes and two eligible members join")
        for i in DATA:
            data_node(i)
        for (name, port), log_path in zip(MEMBERS, logs):
            with open(log_path, "w") as log:
                members.append(start(args.binary, name, port, work / name, log))
        wanted = [cluster.node_name(i) for i in DATA] + [m for m, _ in MEMBERS]
        found = wait("every node in the cluster",
                     lambda: (lambda n: all(m in n for m in wanted) and n)(nodes(HTTP[0])), seconds=240)
        member_ids = {found[m]["id"] for m, _ in MEMBERS}
        java_manager = manager(HTTP[0])
        manager_index = int(java_manager.split("-")[1])
        manager_id = found[java_manager]["id"]
        others = [i for i in range(3) if i != manager_index]
        port = HTTP[manager_index]

        step("indices made on the data nodes while Java leads")
        index(port, "kept", 1, f"{DELAY_S}s")
        index(port, "moved", 1, f"{DELAY_S}s")
        for name in ("dropped", "swept-1", "swept-2", "locked"):
            index(port, name, 1, "60s")
        put(port, "/locked/_settings", {"index.blocks.read_only": True})
        for name in ("kept", "moved"):
            wait(f"{name} green", lambda n=name: health(watch, n)["status"] == "green", seconds=120)
        print(f"   kept: {copies(watch, 'kept')}")

        step("two Java voters stop; the manager is killed; a member leads")
        for i in others:
            stop_java(i)
        wait("the voters to be the manager and the two members",
             lambda: set(coordination(port)["last_committed_config"]) == member_ids | {manager_id},
             seconds=120)
        term = coordination(port)["term"]
        kill_java(manager_index)
        leading = wait("a member leading",
                       lambda: [log for log in logs if logged(log, "stock cluster-manager leads")], seconds=120)
        leader = leading[0].stem
        wait("the data nodes following it",
             lambda: all(local_manager(cluster.HTTP_BASE + i) == leader for i in DATA), seconds=120)
        for name in ("kept", "moved"):
            wait(f"{name} green under the Rust leader", lambda n=name: health(watch, n)["status"] == "green",
                 seconds=120)
        print(f"   {leader} leads after term {term}; the indices are green")

        step("Java nodes answer cluster-manager reads from their own state")
        reads(watch, leader)

        step("a Java node deletes indices through the Rust leader")
        deletes(watch)

        step("a data node stops and starts again within the delay")
        holder = next(n for _, primary, n in copies(watch, "kept") if not primary)
        holder_index = int(holder.split("-")[1])
        watch = cluster.HTTP_BASE + next(i for i in DATA if i != holder_index)
        stop_java(holder_index)
        wait(f"{holder} removed by the leader", lambda: holder not in names(watch), seconds=120)
        if health(watch, "kept")["status"] == "green":
            fail("kept is green with a data node gone")
        relaunch(holder_index)
        wait(f"{holder} back", lambda: holder in names(watch), seconds=240)
        wait("kept green again", lambda: health(watch, "kept")["status"] == "green", seconds=180)
        back = [n for _, _, n in copies(watch, "kept")]
        if holder not in back:
            fail(f"{holder} did not take a copy back: {back}")
        print(f"   kept: {copies(watch, 'kept')}")

        step("a data node stops for good; its copies move once the delay is over")
        gone = next(i for i in DATA if i != holder_index and cluster.HTTP_BASE + i != watch)
        gone_name = cluster.node_name(gone)
        stop_java(gone)
        wait(f"{gone_name} removed by the leader", lambda: gone_name not in names(watch), seconds=120)
        left = time.monotonic()
        green = wait("moved green on the other data nodes",
                     lambda: health(watch, "moved")["status"] == "green" and time.monotonic(), seconds=DELAY_S + 180)
        took = green - left
        placed = [n for _, _, n in copies(watch, "moved")]
        if gone_name in placed:
            fail(f"a copy is still on {gone_name}: {placed}")
        if took < DELAY_S - 5:
            fail(f"the copies moved after {took:.0f} s, before the {DELAY_S} s delay")
        print(f"   moved: {copies(watch, 'moved')}, {took:.0f} s after the node left (delay {DELAY_S} s)")
        if local_manager(watch) != leader:
            fail(f"{leader} no longer leads: {local_manager(watch)}")
        for text in ("stepped down", "could not lead"):
            if any(logged(log, text) for log in logs):
                fail(f"a member logged that it {text}")
        refused = unserved(logs) - {"indices:admin/create"}
        if refused:
            fail(f"the leader refused actions the run does not send on purpose: {sorted(refused)}")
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
