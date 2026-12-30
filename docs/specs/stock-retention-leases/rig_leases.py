"""A stock replica's retention leases on a Rust member, on the stock rig (docs/specs/stock-retention-leases).

With `rig.py up --nodes 2` running, starts a Rust member holding stock shards
beside the Java nodes. A Java primary with a replica on the member syncs its
leases: the member must persist them under the copy's `_state` as
`retention-leases-<n>.st`, naming every lease the Java primary holds. The
Java primary's copy is then cancelled, so the member's replica is promoted
and the Java copy recovers from it: the operations it sends carry the
leases the replica took, so the Java copy holds the Java primary's leases
rather than an empty set. Then a primary on the member, its lease period
set short, renews and syncs its leases every thirty seconds: the Java
replica's set moves to newer versions with no write; the set names the
Java replica's own peer-recovery lease, which the Rust primary made when
it recovered it.

Exits 1 on any failure.

    python3 docs/specs/stock-retention-leases/rig_leases.py [--binary target/debug/oss-node]
"""
import argparse
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "stock-recovery-source"))
import rig_replicas as rig  # noqa: E402

INDEX = "rig-leases"
RUST_INDEX = "rig-leases-rust"


def leases_on(node, index=INDEX):
    """The retention leases the copy on `node` reports: (term, version, ids)."""
    nodes = rig.call("GET", "/_nodes")["nodes"]
    names = {k: v["name"] for k, v in nodes.items()}
    stats = rig.call("GET", f"/{index}/_stats?level=shards")["indices"][index]["shards"]["0"]
    for s in stats:
        if names.get(s["routing"]["node"]) == node:
            held = s.get("retention_leases") or {}
            return held.get("primary_term"), held.get("version"), sorted(l["id"] for l in held.get("leases", []))
    return None


def lease_files(root):
    """The lease files under the member's copies of the index."""
    uuid = rig.call("GET", f"/{INDEX}/_settings")[INDEX]["settings"]["index"]["uuid"]
    states = root / "copies" / "stock" / uuid / "0" / "_state"
    return sorted(states.glob("retention-leases-*.st")) if states.exists() else []


def run(root):
    rig.create(INDEX, rig.JAVA_NODE)
    rig.load(INDEX, 0, 500)
    rig.add_replica(INDEX, rig.JAVA_NODE, rig.RUST)
    rig.load(INDEX, 500, 500)
    rig.settled(INDEX, 1000, True)
    held = {}

    def persisted():
        # The Java primary's leases, every id of which the member's newest
        # file names (SMILE keeps strings as they are).
        term, version, ids = leases_on(rig.JAVA_NODE)
        files = lease_files(root)
        if len(ids) < 2 or not files:
            return False
        newest = files[-1].read_bytes()
        held.update(term=term, version=version, ids=ids, file=files[-1].name)
        return all(i.encode() in newest for i in ids)
    rig.wait("the member's replica to persist the primary's leases", persisted, 120)
    if len(lease_files(root)) != 1:
        raise RuntimeError(f"older lease files stay: {lease_files(root)}")

    rig.call("POST", "/_cluster/reroute", {
        "commands": [{"cancel": {"index": INDEX, "shard": 0, "node": rig.JAVA_NODE, "allow_primary": True}}],
    })
    want = sorted([(rig.RUST, True, "STARTED"), (rig.JAVA_NODE, False, "STARTED")], key=str)
    rig.wait(f"{INDEX} promoted on {rig.RUST}", lambda: sorted(rig.copies(INDEX), key=str) == want, 300)
    rig.load(INDEX, 1000, 200)
    rig.settled(INDEX, 1200, False)
    term, version, ids = leases_on(rig.JAVA_NODE)
    missing = [i for i in held["ids"] if i not in ids]
    if missing:
        raise RuntimeError(f"the Java copy recovered from the promoted member holds {ids} (term {term}, version {version}), missing {missing}")
    return (f"the member persisted the Java primary's leases {held['ids']} (term {held['term']}, version {held['version']}) "
            f"as {held['file']}; promoted, it handed them to the Java copy it recovered (term {term}, version {version})")


def rust_primary():
    """A Rust primary renews its copies' leases and syncs them: with a
    short lease period every pass renews, so the Java replica's set moves
    to newer versions with no write."""
    rig.create(RUST_INDEX, rig.RUST)
    rig.call("PUT", f"/{RUST_INDEX}/_settings", {"index.soft_deletes.retention_lease.period": "10s"})
    rig.load(RUST_INDEX, 0, 300)
    rig.add_replica(RUST_INDEX, rig.RUST, rig.JAVA_NODE)
    rig.settled(RUST_INDEX, 300, False)
    _, first, ids = leases_on(rig.JAVA_NODE, RUST_INDEX)
    seen = {}

    def renewed():
        _, version, now = leases_on(rig.JAVA_NODE, RUST_INDEX)
        seen.update(version=version, ids=now)
        return version is not None and first is not None and version >= first + 2
    rig.wait("the Java replica to take two renewals from the Rust primary", renewed, 120)
    return (f"the Java replica of a Rust primary went from lease version {first} to {seen['version']} "
            f"with no write, holding {seen['ids']}")


def rust_source():
    """The Rust primary that recovered the Java replica gave it a
    peer-recovery lease of its own: the set both copies hold names both
    nodes. Runs after `rust_primary`, on its index."""
    nodes = {k: v["name"] for k, v in rig.call("GET", "/_nodes")["nodes"].items()}
    java_id = next(k for k, v in nodes.items() if v == rig.JAVA_NODE)
    want = f"peer_recovery/{java_id}"
    seen = {}

    def leased():
        _, version, ids = leases_on(rig.JAVA_NODE, RUST_INDEX) or (None, None, None)
        seen.update(version=version, ids=ids)
        return ids is not None and want in ids and len(ids) == 2
    rig.wait(f"the Java replica's set to hold {want}", leased, 60)
    return f"the Java replica recovered from the Rust primary holds its own lease: {seen['ids']}"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", default=str(rig.REPO / "target" / "debug" / "oss-node"))
    args = p.parse_args()
    rig.call("PUT", "/_cluster/settings", {"persistent": {"cluster.routing.rebalance.enable": "none"}})
    root = Path(tempfile.mkdtemp(prefix="rig-leases-"))
    proc, lines = rig.member(args.binary, root)
    failed = False
    try:
        rig.wait("the Rust member to join", lambda: rig.RUST in {n["name"] for n in rig.call("GET", "/_nodes")["nodes"].values()}, 120)
        cases = (("leases", lambda: run(root)), ("rust-primary", rust_primary), ("rust-source", rust_source))
        for name, case in cases:
            try:
                print(f"PASS {name}:", case(), flush=True)
            except (RuntimeError, AssertionError) as e:
                failed = True
                print(f"FAIL {name}:", e, flush=True)
    finally:
        for index in (INDEX, RUST_INDEX):
            try:
                rig.call("DELETE", f"/{index}")
            except RuntimeError:
                pass
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(30)
        except subprocess.TimeoutExpired:
            proc.kill()
        (root / "member.log").write_text("\n".join(lines))
        print("member log:", root / "member.log")
        if not failed:
            shutil.rmtree(root, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
