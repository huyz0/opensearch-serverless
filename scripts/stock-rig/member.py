#!/usr/bin/env python3
"""A Rust stock member's run against the rig: join, publications, a manager
failover, leave (docs/specs/stock-member AC-6).

  member.py [--publications 1000] [--binary target/debug/oss-node] [--intruder]

Needs a rig that is up (`rig.py up --nodes 3`, `--dist bundle` for k-NN and
ISM) and the node binary built with the `stock` feature:
`cargo build -p oss-node --all-features --bin oss-node`. It starts the member
on transport port 19310, and checks, printing each step:

- the Java nodes' `_cat/nodes` lists the member once it joined, and their
  `_nodes/<member>/http` names its HTTP listener (127.0.0.1:19210);
- the manager publishes at least `--publications` states while it is a member
  (one persistent cluster setting flipped per publication, then removed);
- the manager is stopped, another is elected, and the member follows it;
- an index of 6 shards with a replica each, created while the member is in,
  never places a shard on it;
- once publications stop, the member's applied state version and UUID equal
  the manager's (read from the member's stop log);
- after `SIGTERM` the member exits 0 and leaves `_cat/nodes` within 15 s.

With a rig up with `--security`, the member runs transport TLS with the rig's
certificate for `rust-1`; `--intruder` instead starts a member the nodes do not
list and checks it never joins and logs the refusal.

The stopped Java node stays down; `rig.py down` stops the rest. Exits 1 on the
first failed check.
"""
import argparse
import json
import os
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import cluster  # noqa: E402
import rig  # noqa: E402

MEMBER = "rust-1"
MEMBER_PORT = 19310
MEMBER_HTTP_PORT = 19210
SETTING = "cluster.routing.allocation.cluster_concurrent_rebalance"
INDEX = "member-run"
LEAVE_BOUND_S = 15


def fail(why):
    print(f"member-run: FAILED: {why}", flush=True)
    sys.exit(1)


def step(what):
    print(f"member-run: {what}", flush=True)


def live_ports(state):
    """HTTP ports of the Java nodes still running."""
    run = Path(state["run"])
    return [
        cluster.HTTP_BASE + i
        for i, pid in enumerate(state["pids"])
        if cluster.alive(pid) and cluster.is_ours(pid, str(run / cluster.node_name(i)))
    ]


def get(path, ports):
    """The first answer of the live nodes, in order."""
    last = None
    for port in ports:
        try:
            status, body = cluster.http("GET", path, port=port, timeout=10)
        except OSError as e:
            last = e
            continue
        if status == 200:
            return body
        last = (status, body)
    fail(f"GET {path}: {last}")
    return None


def node_names(ports):
    return {row["name"] for row in get("/_cat/nodes?h=name&format=json", ports)}


def manager(ports):
    rows = get("/_cat/cluster_manager?format=json", ports)
    return rows[0]["node"] if rows else None


def state_version(ports):
    body = get("/_cluster/state/version", ports)
    return body["version"], body["state_uuid"]


def shards_on_member(ports):
    rows = get("/_cat/shards?h=index,shard,prirep,node&format=json", ports)
    return [r for r in rows if r.get("node") == MEMBER]


def wait(what, check, deadline_s):
    end = time.monotonic() + deadline_s
    while time.monotonic() < end:
        if check():
            return time.monotonic()
        time.sleep(0.2)
    fail(f"{what} not within {deadline_s} s")
    return None


class Member:
    """The member process and the lines it logs."""

    def __init__(self, binary, name=MEMBER, certs=None):
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "OSS_NODE_COORDINATION": "stock",
            "OSS_CLUSTER": cluster.CLUSTER,
            "OSS_NODE_ID": name,
            "OSS_TRANSPORT_ADDR": f"127.0.0.1:{MEMBER_PORT}",
            "OSS_HTTP_ADDR": f"127.0.0.1:{MEMBER_HTTP_PORT}",
            "OSS_DISCOVERY_SEED_HOSTS": ",".join(
                f"127.0.0.1:{cluster.TRANSPORT_BASE + i}" for i in range(3)
            ),
        }
        tls = []
        if certs:
            import security
            tls = security.member_args(certs, name)
        self.proc = subprocess.Popen(
            [binary, *tls], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True
        )
        self.lines = []
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        for line in self.proc.stderr:
            self.lines.append(line.rstrip("\n"))

    def logged(self, msg):
        out = []
        for line in list(self.lines):
            try:
                record = json.loads(line)
            except ValueError:
                continue
            if record.get("msg") == msg:
                out.append(record)
        return out

    def problems(self):
        return [l for l in list(self.lines) if '"level":"ERROR"' in l or '"level":"WARN"' in l]

    def stop(self, deadline_s=10):
        self.proc.send_signal(signal.SIGTERM)
        try:
            return self.proc.wait(timeout=deadline_s)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            fail(f"the member still runs {deadline_s} s after SIGTERM")
        return None


def flip_setting(ports, i):
    value = 2 + i % 2
    status, body = cluster.http(
        "PUT", "/_cluster/settings", {"persistent": {SETTING: value}}, port=ports[0]
    )
    if status != 200 or not body.get("acknowledged"):
        fail(f"setting update {i}: {status} {body}")


def run(publications, binary):
    state = rig.load_state()
    if not state or len(state["pids"]) != 3:
        fail("needs a rig of 3 nodes up: rig.py up --nodes 3")
    ports = live_ports(state)
    if len(ports) != 3:
        fail(f"only {len(ports)} Java nodes run")
    if not Path(binary).is_file():
        fail(f"no node binary at {binary}")
    member = Member(binary, certs=state.get("certs"))
    if state.get("certs"):
        step("transport TLS on: the member holds CN=rust-1 from the rig's CA")
    try:
        started = time.monotonic()
        wait("the member in _cat/nodes", lambda: MEMBER in node_names(ports), 60)
        step(f"joined: listed by _cat/nodes after {time.monotonic() - started:.1f} s")
        want = f"127.0.0.1:{MEMBER_HTTP_PORT}"

        def http_published():
            nodes = get(f"/_nodes/{MEMBER}/http", ports).get("nodes", {})
            return any(n.get("http", {}).get("publish_address") == want for n in nodes.values())

        wait("the member's http address in _nodes/http", http_published, 30)
        step(f"http: _nodes/{MEMBER}/http on a Java node publishes {want}")

        cluster.http("DELETE", f"/{INDEX}", port=ports[0])
        status, body = cluster.http(
            "PUT",
            f"/{INDEX}",
            {"settings": {"number_of_shards": 6, "number_of_replicas": 1}},
            port=ports[0],
        )
        if status != 200:
            fail(f"create {INDEX}: {status} {body}")
        cluster.http("GET", f"/_cluster/health/{INDEX}?wait_for_status=green&timeout=60s", port=ports[0])

        first, _ = state_version(ports)
        began = time.monotonic()
        for i in range(publications):
            flip_setting(ports, i)
            if i % 100 == 99:
                if shards_on_member(ports):
                    fail(f"shards on the member: {shards_on_member(ports)}")
                if MEMBER not in node_names(ports):
                    fail(f"the member left during publication {i + 1}")
        last, _ = state_version(ports)
        step(
            f"publications: versions {first} to {last} ({last - first} states) "
            f"in {time.monotonic() - began:.1f} s, the member listed throughout"
        )
        if last - first < publications:
            fail(f"only {last - first} publications")

        old = manager(ports)
        index = int(old.rsplit("-", 1)[1])
        run_root = Path(state["run"])
        stopped = time.monotonic()
        cluster.stop_pid(state["pids"][index], str(run_root / cluster.node_name(index)))
        ports = live_ports(state)
        wait("a new manager", lambda: manager(ports) not in (None, old), 60)
        new = manager(ports)
        step(f"failover: {old} stopped, {new} elected {time.monotonic() - stopped:.1f} s after its stop began")
        wait(
            "the member following the new manager",
            lambda: any(r.get("leader") == new for r in member.logged("stock coordination mode")),
            60,
        )
        for i in range(10):
            flip_setting(ports, i)
        cluster.http("PUT", "/_cluster/settings", {"persistent": {SETTING: None}}, port=ports[0])
        if shards_on_member(ports):
            fail(f"shards on the member: {shards_on_member(ports)}")
        if MEMBER not in node_names(ports):
            fail("the member is not listed after the failover")
        step("followed: listed by the new manager, no shard on it")

        time.sleep(3)
        version, uuid = state_version(ports)
        code = member.stop()
        stop_at = time.monotonic()
        if code != 0:
            fail(f"the member exited {code}")
        stopping = member.logged("stock member stopping")
        if not stopping:
            fail("no stop line in the member's log")
        seen = (stopping[-1].get("applied_version"), stopping[-1].get("state_uuid"))
        if seen != (version, uuid):
            fail(f"the member applied {seen}, the manager is at {(version, uuid)}")
        step(f"applied state: version {version}, UUID {uuid}, equal to the manager's")
        left = wait("the member gone from _cat/nodes", lambda: MEMBER not in node_names(ports), LEAVE_BOUND_S)
        step(f"left: gone from _cat/nodes {left - stop_at:.1f} s after its stop")
        cluster.http("DELETE", f"/{INDEX}", port=ports[0])
        problems = member.problems()
        step(f"member warnings and errors: {len(problems)}")
        for line in problems[:20]:
            print(f"  {line}")
        step("ok")
    finally:
        if member.proc.poll() is None:
            member.proc.kill()


def intruder(binary, watch_s=20):
    """A member whose certificate the nodes' `nodes_dn` does not list never joins, and its
    log names the refusal the nodes sent (docs/specs/stock-transport-tls AC-6)."""
    state = rig.load_state()
    if not state or not state.get("certs"):
        fail("needs a rig up with --security")
    ports = live_ports(state)
    member = Member(binary, name="intruder", certs=state["certs"])
    try:
        end = time.monotonic() + watch_s
        while time.monotonic() < end:
            if "intruder" in node_names(ports):
                fail("the intruder joined")
            time.sleep(0.5)
        refusal = [l for l in list(member.lines) if "nodes_dn" in l]
        if not refusal:
            fail("the intruder's log names no nodes_dn refusal: " + "\n".join(member.lines[-10:]))
        step(f"the intruder stayed out for {watch_s} s; its log: {refusal[0][:300]}")
        member.stop()
        step("ok")
    finally:
        if member.proc.poll() is None:
            member.proc.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--publications", type=int, default=1000)
    parser.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    parser.add_argument("--intruder", action="store_true",
                        help="with --security: a member outside nodes_dn is refused, and says so")
    args = parser.parse_args()
    if args.intruder:
        intruder(args.binary)
    else:
        run(args.publications, args.binary)


if __name__ == "__main__":
    main()
