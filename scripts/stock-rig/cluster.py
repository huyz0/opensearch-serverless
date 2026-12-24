"""Starting and stopping 1 to 3 stock nodes on loopback, without Docker.

Each node has its own directory under the rig root: `config/` (the home's
config with opensearch.yml and jvm.options rewritten), `data/`, `logs/` and its pid file. All nodes run
from one extracted OpenSearch home. Node i listens on HTTP 19200+i and transport
19300+i; when recording, it publishes transport port 19400+i instead, where the
recorder listens and forwards to 19300+i, so every node-to-node connection
passes through the recorder.

OpenSearch refuses to run as root, so under root the nodes run as `nobody`.
"""
import json
import os
import shutil
import signal
import subprocess
import time
import urllib.error
import urllib.request
from pathlib import Path

HTTP_BASE = 19200
TRANSPORT_BASE = 19300
RECORD_BASE = 19400
HEAP = "512m"
CLUSTER = "oss-stock-rig"


def node_name(i):
    return f"stock-{i}"


def publish_port(i, recording):
    return (RECORD_BASE if recording else TRANSPORT_BASE) + i


def opensearch_yml(i, nodes, node_dir, recording, bundle):
    seeds = ", ".join(f'"127.0.0.1:{publish_port(j, recording)}"' for j in range(nodes))
    managers = ", ".join(f'"{node_name(j)}"' for j in range(nodes))
    lines = [
        f"cluster.name: {CLUSTER}",
        f"node.name: {node_name(i)}",
        f"path.data: {node_dir / 'data'}",
        f"path.logs: {node_dir / 'logs'}",
        "network.host: 127.0.0.1",
        f"http.port: {HTTP_BASE + i}",
        f"transport.port: {TRANSPORT_BASE + i}",
        f"transport.publish_port: {publish_port(i, recording)}",
        f"discovery.seed_hosts: [{seeds}]",
        f"cluster.initial_cluster_manager_nodes: [{managers}]",
        # A sandbox disk is mostly full of build output; do not let the
        # watermark refuse replicas.
        "cluster.routing.allocation.disk.threshold_enabled: false",
    ]
    if bundle:
        # Transport TLS would make the recorded frames unreadable.
        lines.append("plugins.security.disabled: true")
    return "\n".join(lines) + "\n"


def jvm_options(home, node_dir):
    """The home's jvm.options with a smaller heap, and its GC log and error
    files in the node's own logs directory (the shipped paths are relative to
    the home, which the node may not write)."""
    out = []
    for line in (home / "config" / "jvm.options").read_text().splitlines():
        if line.strip() in ("-Xms1g", "-Xmx1g"):
            line = line.replace("1g", HEAP)
        line = line.replace("=logs/", f"={node_dir / 'logs'}/").replace(":logs/", f":{node_dir / 'logs'}/")
        out.append(line)
    return "\n".join(out) + "\n"


def write_node(home, root, i, nodes, recording, bundle):
    node_dir = root / node_name(i)
    if node_dir.exists():
        shutil.rmtree(node_dir)
    conf = node_dir / "config"
    node_dir.mkdir(parents=True)
    shutil.copytree(home / "config", conf)
    (node_dir / "data").mkdir()
    (node_dir / "logs").mkdir()
    (node_dir / "tmp").mkdir()
    (conf / "opensearch.yml").write_text(opensearch_yml(i, nodes, node_dir, recording, bundle))
    (conf / "jvm.options").write_text(jvm_options(home, node_dir))
    return node_dir


def chown_tree(path, uid, gid):
    for dirpath, _, files in os.walk(path):
        os.chown(dirpath, uid, gid)
        for f in files:
            os.chown(os.path.join(dirpath, f), uid, gid)


def start(home, root, nodes, recording, bundle):
    """Writes every node's directory and starts each node as a daemon."""
    as_root = os.geteuid() == 0
    for i in range(nodes):
        node_dir = write_node(home, root, i, nodes, recording, bundle)
        env = dict(os.environ)
        env["OPENSEARCH_PATH_CONF"] = str(node_dir / "config")
        env["OPENSEARCH_TMPDIR"] = str(node_dir / "tmp")
        cmd = [str(home / "bin" / "opensearch"), "-d", "-p", str(node_dir / "pid")]
        if as_root:
            chown_tree(node_dir, 65534, 65534)
            cmd = ["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups", *cmd]
        with open(node_dir / "start.log", "wb") as log:
            subprocess.run(cmd, cwd=node_dir, env=env, stdout=log, stderr=subprocess.STDOUT, check=True)


def http(method, path, body=None, port=HTTP_BASE, timeout=30):
    """(status, parsed JSON or text) of one REST call to node `port - 19200`."""
    data = None
    headers = {}
    if body is not None:
        if isinstance(body, str):
            data = body.encode()
            headers["Content-Type"] = "application/x-ndjson"
        else:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data, method=method, headers=headers)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(req, timeout=timeout) as resp:
            status, raw = resp.status, resp.read()
    except urllib.error.HTTPError as e:
        status, raw = e.code, e.read()
    try:
        return status, json.loads(raw)
    except ValueError:
        return status, raw.decode(errors="replace")


def wait_green(nodes, deadline_s=240):
    """Waits until every node has joined and the cluster is green."""
    end = time.monotonic() + deadline_s
    last = None
    while time.monotonic() < end:
        try:
            status, body = http("GET", f"/_cluster/health?wait_for_nodes={nodes}&wait_for_status=green&timeout=5s")
            last = body
            if status == 200 and not body.get("timed_out"):
                return body
        except OSError as e:
            last = str(e)
        time.sleep(2)
    raise TimeoutError(f"cluster not green with {nodes} nodes in {deadline_s}s: {last}")


def pid_of(path):
    try:
        return int(Path(path).read_text().strip())
    except (OSError, ValueError):
        return None


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def stop_pid(pid, grace_s=30):
    if pid is None or not alive(pid):
        return
    os.kill(pid, signal.SIGTERM)
    end = time.monotonic() + grace_s
    while time.monotonic() < end and alive(pid):
        time.sleep(0.5)
    if alive(pid):
        os.kill(pid, signal.SIGKILL)


def stop(root, nodes):
    for i in range(nodes):
        stop_pid(pid_of(root / node_name(i) / "pid"))
