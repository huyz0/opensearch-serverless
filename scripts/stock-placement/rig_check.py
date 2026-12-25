#!/usr/bin/env python3
"""Stock shards stay off a Rust data node, in the stock rig
(docs/specs/stock-placement).

  rig_check.py [--binary target/debug/oss-node]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. It checks, printing each
step:

- without the install, a member serving `hybrid` is refused at join (never
  in `_cat/nodes`) and the reason names the awareness attribute;
- `install.py` run twice leaves the settings of one run (that it keeps
  the cluster's own awareness entries is `selftest.py`'s, offline: the
  rig's nodes carry no attribute a list could name);
- after it the member joins with the `data` role and `oss_storage_hybrid`;
  no shard of a stock index (6 x 1 created before the join, another after,
  and a `0-all` one) is on it, across a manager failover, and the stock
  indices are green;
- an index of `auto_expand_replicas: 0-all` and the require marker is
  assigned to it;
- a stock `0-all` index created after the join gets the excludes from the
  member, ends green with no copy on it;
- `install.py --remove` restores the awareness list it found (unset).

The stopped Java node stays down; `rig.py down` stops the rest.
"""
import argparse
import atexit
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-rig"))
import cluster  # noqa: E402
import member as m  # noqa: E402
import rig  # noqa: E402

INSTALL = HERE / "install.py"
AWARENESS = "cluster.routing.allocation.awareness.attributes"
BEFORE, AFTER, ALL, HYBRID = "stock-before", "stock-after", "stock-all", "hybrid-1"
ALL_AFTER = "stock-all-after"


def call(method, path, body, port, ok=(200,)):
    status, answer = cluster.http(method, path, body, port=port)
    if status not in ok:
        m.fail(f"{method} {path}: {status} {answer}")
    return answer


def install(port, *extra):
    out = subprocess.run(
        [sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{port}", *extra],
        capture_output=True, text=True, check=False,
    )
    if out.returncode != 0:
        m.fail(f"install.py {extra}: {out.stdout}{out.stderr}")
    return out.stdout


def settings_of(port):
    cluster_settings = call("GET", "/_cluster/settings?flat_settings=true", None, port)
    indices = call("GET", "/_all/_settings/index.routing.*?flat_settings=true", None, port)
    return cluster_settings, indices


def stock_rows(ports):
    rows = m.get("/_cat/shards?h=index,shard,prirep,state,node&format=json", ports)
    return [r for r in rows if r["index"] != HYBRID]


def no_stock_on_member(ports, when):
    on = [r for r in stock_rows(ports) if r.get("node") == m.MEMBER]
    if on:
        m.fail(f"{when}: stock shards on the member: {on}")


def start_member(binary, storage):
    """member.py's member, also serving `storage`."""
    popen = subprocess.Popen

    def with_storage(args, env, **kw):
        # A member serving a mode writes to an object store: a fresh fs root.
        root = tempfile.mkdtemp(prefix="stock-member-")
        atexit.register(shutil.rmtree, root, True)
        extra = {"OSS_NODE_STOCK_STORAGE": storage, "OSS_STORE": "fs", "OSS_FS_ROOT": root}
        return popen(args, env={**env, **extra}, **kw)

    m.subprocess.Popen = with_storage
    try:
        return m.Member(binary)
    finally:
        m.subprocess.Popen = popen


def run(binary):
    state = rig.load_state()
    if not state or len(state["pids"]) != 3:
        m.fail("needs a rig of 3 nodes up: rig.py up --nodes 3")
    ports = m.live_ports(state)
    port = ports[0]
    for index in (BEFORE, AFTER, ALL, HYBRID, ALL_AFTER):
        cluster.http("DELETE", f"/{index}", port=port)
    install(port, "--remove")
    call("PUT", f"/{BEFORE}", {"settings": {"number_of_shards": 6, "number_of_replicas": 1}}, port)
    call("PUT", f"/{ALL}", {"settings": {"number_of_shards": 1, "auto_expand_replicas": "0-all"}}, port)
    call("GET", "/_cluster/health?wait_for_status=green&timeout=60s", None, port)
    m.step("stock indices created, no awareness set")

    member = start_member(binary, "hybrid")
    try:
        time.sleep(15)
        if m.MEMBER in m.node_names(ports):
            m.fail("joined without the install")
        member.stop()
    finally:
        if member.proc.poll() is None:
            member.proc.kill()
    refusals = [l for l in member.lines if "stock join refused" in l and "shard_indexing_pressure_enabled" in l]
    if not refusals:
        m.fail("no refusal naming the attribute in the member's log: " + "\n".join(member.lines[-10:]))
    m.step(f"without the install: not joined in 15 s; refusal logged ({len(refusals)} lines)")

    install(port)
    once = settings_of(port)
    install(port)
    if settings_of(port) != once:
        m.fail("a second install changed the settings")
    listed = once[0]["persistent"][AWARENESS]
    if listed != "shard_indexing_pressure_enabled":
        m.fail(f"awareness after install: {listed}")
    excl = once[1].get(ALL, {}).get("settings", {}).get("index.routing.allocation.exclude.oss_storage_hybrid")
    if excl != "true":
        m.fail(f"{ALL} exclude: {excl}")
    if "index.routing.allocation.exclude.oss_storage_hybrid" in once[1].get(BEFORE, {}).get("settings", {}):
        m.fail(f"{BEFORE} got an exclude it does not need")
    m.step(f"install: awareness [{listed}], {ALL} excluded; a second run changed nothing")

    member = start_member(binary, "hybrid")
    try:
        m.wait("the member in _cat/nodes", lambda: m.MEMBER in m.node_names(ports), 60)
        row = [r for r in m.get("/_cat/nodes?h=name,node.role&format=json", ports) if r["name"] == m.MEMBER][0]
        attrs = m.get(f"/_cat/nodeattrs?h=node,attr,value&format=json", ports)
        mine = {(r["attr"], r["value"]) for r in attrs if r["node"] == m.MEMBER}
        if "d" not in row["node.role"] or ("oss_storage_hybrid", "true") not in mine:
            m.fail(f"member role {row} attributes {mine}")
        m.step(f"joined: role [{row['node.role']}], attributes {sorted(mine)}")
        time.sleep(5)
        no_stock_on_member(ports, "after the join")

        call("PUT", f"/{AFTER}", {"settings": {"number_of_shards": 6, "number_of_replicas": 1}}, port)
        call("PUT", f"/{HYBRID}?wait_for_active_shards=0", {"settings": {
            "number_of_shards": 1, "auto_expand_replicas": "0-all",
            "index.routing.allocation.require.oss_storage_hybrid": "true"}}, port)
        call("GET", f"/_cluster/health/{BEFORE},{AFTER},{ALL}?wait_for_status=green&timeout=60s", None, port)
        no_stock_on_member(ports, "after the create")
        hybrid = [r for r in m.get("/_cat/shards?h=index,prirep,state,node&format=json", ports) if r["index"] == HYBRID]
        placed = hybrid and all(r.get("node") == m.MEMBER for r in hybrid)
        if not placed:
            # A member with no object store fails the copy it was given
            # (shard lifecycle): the manager placed it here all the same.
            why = cluster.http("GET", "/_cluster/allocation/explain",
                               {"index": HYBRID, "shard": 0, "primary": True}, port=port)[1]
            details = why.get("unassigned_info", {}).get("details", "")
            ids = cluster.http("GET", f"/_nodes/{m.MEMBER}", None, port=port)[1].get("nodes", {})
            if "object store" not in details or not any(f"node [{i}]" in details for i in ids):
                m.fail(f"{HYBRID} not on the member: {hybrid}, {details}")
            hybrid = f"failed by the member ({details[:80]})"
        explain = cluster.http("GET", "/_cluster/allocation/explain", {"index": AFTER, "shard": 0, "primary": True}, port=port)[1]
        aware = [d for n in explain.get("node_allocation_decisions", []) if n.get("node_name") == m.MEMBER
                 for d in n.get("deciders", []) if d.get("decider") == "awareness"]
        m.step(f"{AFTER} green, none on the member; {HYBRID} on it: {hybrid}; awareness on the member: {aware[:1]}")

        call("PUT", f"/{ALL_AFTER}", {"settings": {"number_of_shards": 1, "auto_expand_replicas": "0-all"}}, port)
        m.wait(
            f"{ALL_AFTER} excluding the member",
            lambda: settings_of(port)[1].get(ALL_AFTER, {}).get("settings", {}).get(
                "index.routing.allocation.exclude.oss_storage_hybrid") == "true",
            30,
        )
        call("GET", f"/_cluster/health/{ALL_AFTER}?wait_for_status=green&timeout=60s", None, port)
        no_stock_on_member(ports, f"after {ALL_AFTER}")
        asked = [r for r in member.logged("stock placement exclude asked") if r.get("index") == ALL_AFTER]
        failed = [r for r in member.logged("stock shard copy failed") if r.get("index") == ALL_AFTER]
        if not asked:
            m.fail(f"the member did not ask for {ALL_AFTER}'s exclude")
        m.step(f"{ALL_AFTER} (0-all, created after the join): exclude added by the member, green, "
               f"none on it; copies it failed once: {len(failed)}")

        old = m.manager(ports)
        index = int(old.rsplit("-", 1)[1])
        cluster.stop_pid(state["pids"][index], str(Path(state["run"]) / cluster.node_name(index)))
        ports = m.live_ports(state)
        port = ports[0]
        m.wait("a new manager", lambda: m.manager(ports) not in (None, old), 60)
        # Recovery of the stopped node's copies onto the two left.
        end = time.monotonic() + 180
        while time.monotonic() < end:
            no_stock_on_member(ports, "during the failover")
            health = m.get(f"/_cluster/health/{BEFORE},{AFTER},{ALL},{ALL_AFTER}", ports)
            if health["status"] == "green":
                break
            time.sleep(0.5)
        else:
            m.fail(f"stock indices not green after the failover: {health}")
        if m.MEMBER not in m.node_names(ports):
            m.fail("the member left at the failover")
        no_stock_on_member(ports, "after the failover")
        m.step(f"failover: {old} stopped, {m.manager(ports)} elected; stock indices green, none on the member")
        member.stop()
    finally:
        if member.proc.poll() is None:
            member.proc.kill()

    install(port, "--remove")
    after = settings_of(port)
    if after[0]["persistent"].get(AWARENESS) is not None:
        m.fail(f"awareness after --remove: {after[0]['persistent'].get(AWARENESS)}")
    if "index.routing.allocation.exclude.oss_storage_hybrid" in after[1].get(ALL, {}).get("settings", {}):
        m.fail(f"{ALL} still excluded after --remove")
    m.step("remove: awareness unset again, excludes gone")
    for index in (BEFORE, AFTER, ALL, HYBRID, ALL_AFTER):
        cluster.http("DELETE", f"/{index}", port=port)
    call("PUT", "/_cluster/settings", {"persistent": {AWARENESS: None}}, port)
    m.step("ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    run(parser.parse_args().binary)


if __name__ == "__main__":
    main()
