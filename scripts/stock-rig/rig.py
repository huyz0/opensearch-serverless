#!/usr/bin/env python3
"""A stock OpenSearch 3.10.0 cluster on loopback, and a recorder of its transport.

  rig.py up [--nodes 3] [--dist min|bundle] [--record DIR] [--security [--placement]]
                                                             start, wait for green; --security
                                                             (bundle only) turns on the security
                                                             plugin's transport TLS (security.py);
                                                             --placement then installs stock placement
                                                             with the admin certificate over HTTPS on
                                                             the last node, which restarts on plain HTTP
  rig.py status                                              health and nodes
  rig.py down                                                stop nodes and recorder
  rig.py record --out DIR [--nodes 3] [--dist min]           up --record, scenario, down
  rig.py selftest                                            hash refusal, frame split, pairing; offline

The tarball is downloaded once into the cache and checked against the SHA-256
in dist.py before every use; a wrong one is refused. A recording is written
beside DIR and moves into DIR only when it completed. Rig state lives under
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
RECORDER = str(HERE / "recorder.py")


def rig_home():
    return Path(os.environ.get("STOCK_RIG_HOME", REPO / "target" / "stock-rig")).resolve()


def state_path():
    return rig_home() / "state.json"


def load_state():
    """The running rig's state; on an HTTPS rig, `cluster.http` then trusts its CA."""
    try:
        state = json.loads(state_path().read_text())
        if state.get("https") and state.get("certs"):
            cluster.HTTPS_CA = Path(state["certs"]) / "root-ca.pem"
        return state
    except FileNotFoundError:
        return None
    except (OSError, ValueError) as e:
        sys.exit(f"stock-rig: {state_path()} unreadable ({e}); stop the nodes by hand and delete it")


def save_state(state):
    state_path().parent.mkdir(parents=True, exist_ok=True)
    state_path().write_text(json.dumps(state))


def record_target(record):
    """The directory a recording ends in, refused when replacing it could lose
    anything but an earlier recording."""
    out = Path(record).resolve()
    if out == Path(out.anchor) or out in (REPO, Path.home()) or out in REPO.parents:
        sys.exit(f"stock-rig: refusing to record into {out}")
    if out.exists() and any(out.iterdir()) and not (out / "manifest.tsv").exists():
        sys.exit(f"stock-rig: {out} holds files and no earlier recording; refusing to replace it")
    return out


def start_recorder(state, run_root, out, nodes):
    tmp = out.parent / f".{out.name}.recording"
    if tmp.exists():
        shutil.rmtree(tmp)
    routes = []
    for i in range(nodes):
        routes += ["--route", f"{cluster.RECORD_BASE + i}:{cluster.TRANSPORT_BASE + i}"]
    with open(run_root / "recorder.log", "wb") as log:
        proc = subprocess.Popen(
            [sys.executable, RECORDER, "--out", str(tmp), *routes],
            stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True,
        )
    state.update(recorder=proc.pid, record=str(out), record_tmp=str(tmp))
    save_state(state)
    end = time.monotonic() + 15
    while not all(cluster.listening(cluster.RECORD_BASE + i) for i in range(nodes)):
        if proc.poll() is not None or time.monotonic() > end:
            raise RuntimeError(f"recorder did not start; see {run_root / 'recorder.log'}")
        time.sleep(0.2)


def up(nodes, dist_name, record, secure=False, placement=False, terse=False, https_all=False):
    if load_state():
        sys.exit("stock-rig: a rig is already up; run `rig.py down` first")
    if not 1 <= nodes <= 3:
        sys.exit("stock-rig: --nodes is 1 to 3")
    if secure and (dist_name != "bundle" or record):
        sys.exit("stock-rig: --security needs --dist bundle (the plugin) and no --record (TLS frames are unreadable)")
    out = record_target(record) if record else None
    busy = cluster.busy_ports(nodes)
    if busy:
        sys.exit(f"stock-rig: ports {busy} already listen; a leftover node or recorder would answer for this rig")
    home = rig_home()
    os_home = dist.install(dist_name, home / "dist", home / "install")
    run_root = home / "run"
    if run_root.exists():
        shutil.rmtree(run_root)
    run_root.mkdir(parents=True)
    os.chmod(run_root, 0o755)
    certs = None
    if secure:
        import security
        certs = security.make_certs(run_root / "certs", [cluster.node_name(i) for i in range(nodes)]
                                    + security.MEMBERS + [security.ADMIN])
    extra = ["http.detailed_errors.enabled: false"] if terse else []
    state = {"nodes": nodes, "dist": dist_name, "run": str(run_root), "pids": [], "recorder": None,
             "certs": str(certs) if certs else None, "extra": extra, "https": https_all}
    save_state(state)
    try:
        if out:
            start_recorder(state, run_root, out, nodes)
        try:
            https = tuple(range(nodes)) if https_all else (nodes - 1,) if placement else ()
            if https_all:
                cluster.HTTPS_CA = certs / "root-ca.pem"
            cluster.start(os_home, run_root, nodes, bool(out), dist_name == "bundle", state["pids"], certs, https,
                          extra)
        finally:
            save_state(state)
        health = cluster.wait_green(nodes)
        if placement:
            install_placement(os_home, run_root, nodes, state, certs, restart=not https_all)
            health = cluster.wait_green(nodes)
    except BaseException:
        down(keep=False)
        raise
    print(f"stock-rig: {health['number_of_nodes']} nodes up, {health['status']}; HTTP 127.0.0.1:{cluster.HTTP_BASE}")


def install_placement(os_home, run_root, nodes, state, certs, restart=True):
    """Stock placement (scripts/stock-placement/install.py), the security index's settings
    included, which only the admin certificate may change and only over HTTPS; then the HTTPS
    node serves plain HTTP again, so a Rust member can forward to every node."""
    last = nodes - 1
    install = HERE.parent / "stock-placement" / "install.py"
    out = subprocess.run([sys.executable, str(install), "--url", f"https://127.0.0.1:{cluster.HTTP_BASE + last}",
                          "--cert", str(certs / "admin.pem"), "--key", str(certs / "admin-key.pem"),
                          "--cacert", str(certs / "root-ca.pem")], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        raise RuntimeError(f"install.py: {out.stdout} {out.stderr}")
    print(out.stdout.strip())
    if not restart:
        return
    cluster.restart_plain(os_home, run_root, last, nodes, state["pids"], certs, state.get("extra", ()))
    save_state(state)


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


def down(keep=True):
    """Stops the nodes, then the recorder. The recording moves into place
    when `keep` and the recorder saw no error; otherwise it stays beside it.
    Returns False when a recording failed."""
    state = load_state()
    if not state:
        print("stock-rig: already down")
        return True
    cluster.stop(Path(state["run"]), state.get("pids", []))
    ok = True
    if state.get("recorder"):
        cluster.stop_pid(state["recorder"], RECORDER, grace_s=10)
        tmp, out = Path(state["record_tmp"]), Path(state["record"])
        failed = (tmp / "FAILED").exists() or not (tmp / "manifest.tsv").exists()
        if keep and not failed:
            if out.exists():
                shutil.rmtree(out)
            os.replace(tmp, out)
            print(f"stock-rig: recorded into {out}")
        else:
            ok = not failed
            print(f"stock-rig: recording not kept; partial output in {tmp}" + (" (recorder FAILED)" if failed else ""))
    state_path().unlink()
    print("stock-rig: down")
    return ok


def record(out, nodes, dist_name):
    up(nodes, dist_name, out)
    try:
        scenario.run(Path(load_state()["record_tmp"]), nodes)
    except BaseException:
        down(keep=False)
        raise
    if not down():
        sys.exit("stock-rig: the recorder failed; nothing replaced")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    u = sub.add_parser("up")
    u.add_argument("--nodes", type=int, default=3)
    u.add_argument("--dist", choices=sorted(dist.DISTS), default="min")
    u.add_argument("--record")
    u.add_argument("--security", action="store_true")
    u.add_argument("--placement", action="store_true")
    u.add_argument("--https", action="store_true",
                   help="every node serves HTTPS (needs --placement); the rig's CA is in its certs")
    u.add_argument("--no-detailed-errors", action="store_true",
                   help="http.detailed_errors.enabled: false on every node")
    sub.add_parser("status")
    sub.add_parser("down")
    r = sub.add_parser("record")
    r.add_argument("--out", required=True)
    r.add_argument("--nodes", type=int, default=3)
    r.add_argument("--dist", choices=sorted(dist.DISTS), default="min")
    sub.add_parser("selftest")
    a = p.parse_args()
    if a.cmd == "up":
        if a.placement and not a.security:
            sys.exit("stock-rig: --placement needs --security (without it, run install.py over plain HTTP)")
        if a.https and not a.placement:
            sys.exit("stock-rig: --https needs --placement (its admin installs placement over HTTPS)")
        up(a.nodes, a.dist, a.record, a.security, a.placement, a.no_detailed_errors, a.https)
    elif a.cmd == "status":
        return status()
    elif a.cmd == "down":
        return 0 if down() else 1
    elif a.cmd == "record":
        record(a.out, a.nodes, a.dist)
    elif a.cmd == "selftest":
        import selftest
        return selftest.main()
    return 0


if __name__ == "__main__":
    sys.exit(main())
