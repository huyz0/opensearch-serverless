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
import socket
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


def opensearch_yml(i, nodes, node_dir, recording, bundle, certs=None, https=False, extra=()):
    seeds = ", ".join(f'"127.0.0.1:{publish_port(j, recording)}"' for j in range(nodes))
    managers = ", ".join(f'"{node_name(j)}"' for j in range(nodes))
    lines = [
        f"cluster.name: {CLUSTER}",
        f"node.name: {node_name(i)}",
        f"path.data: {node_dir / 'data'}",
        f"path.logs: {node_dir / 'logs'}",
        # One shared snapshot directory, so a snapshot taken on any node
        # restores on any other, Rust members included.
        f"path.repo: [\"{node_dir.parent / 'repo'}\"]",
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
    if certs:
        import security
        lines += security.node_yml(node_name(i), https)
    elif bundle:
        # Transport TLS would make the recorded frames unreadable.
        lines.append("plugins.security.disabled: true")
    lines += extra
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


def write_node(home, root, i, nodes, recording, bundle, certs=None, https=False, extra=()):
    node_dir = root / node_name(i)
    if node_dir.exists():
        shutil.rmtree(node_dir)
    conf = node_dir / "config"
    node_dir.mkdir(parents=True)
    shutil.copytree(home / "config", conf)
    (node_dir / "data").mkdir()
    (node_dir / "logs").mkdir()
    (node_dir / "tmp").mkdir()
    (conf / "opensearch.yml").write_text(opensearch_yml(i, nodes, node_dir, recording, bundle, certs, https, extra))
    if certs:
        import security
        security.configure_node(certs, conf, node_name(i), home)
    (conf / "jvm.options").write_text(jvm_options(home, node_dir))
    return node_dir


def chown_tree(path, uid, gid):
    for dirpath, _, files in os.walk(path):
        os.chown(dirpath, uid, gid)
        for f in files:
            os.chown(os.path.join(dirpath, f), uid, gid)


def ports(nodes):
    return [base + i for base in (HTTP_BASE, TRANSPORT_BASE, RECORD_BASE) for i in range(nodes)]


def listening(port):
    with socket.socket() as s:
        s.settimeout(0.5)
        return s.connect_ex(("127.0.0.1", port)) == 0


def busy_ports(nodes):
    """The rig's ports something already listens on: a leftover node or
    recorder would otherwise answer for the new cluster."""
    return [p for p in ports(nodes) if listening(p)]


def start(home, root, nodes, recording, bundle, pids, certs=None, https=(), extra=()):
    """Writes every node's directory and starts each node in a session of its
    own, appending each pid to `pids` as soon as it runs: `bin/opensearch`
    execs the JVM, so the pid is the node's, known before it writes a pid file.
    The nodes in `https` serve HTTPS (security only); `extra` lines end every
    node's opensearch.yml."""
    repo = root / "repo"
    repo.mkdir(exist_ok=True)
    if os.geteuid() == 0:
        os.chown(repo, 65534, 65534)
    for i in range(nodes):
        node_dir = write_node(home, root, i, nodes, recording, bundle, certs, i in https, extra)
        pids.append(launch(home, node_dir))


def launch(home, node_dir):
    """Starts the node written in `node_dir`; returns its pid."""
    env = dict(os.environ)
    env["OPENSEARCH_PATH_CONF"] = str(node_dir / "config")
    env["OPENSEARCH_TMPDIR"] = str(node_dir / "tmp")
    # The k-NN plugin's native libraries load each other from its lib
    # directory, which a tarball install puts on the library path itself.
    knn_lib = home / "plugins" / "opensearch-knn" / "lib"
    if knn_lib.is_dir():
        env["LD_LIBRARY_PATH"] = os.pathsep.join(filter(None, [str(knn_lib), env.get("LD_LIBRARY_PATH")]))
    cmd = [str(home / "bin" / "opensearch")]
    if os.geteuid() == 0:
        chown_tree(node_dir, 65534, 65534)
        cmd = ["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups", *cmd]
    with open(node_dir / "start.log", "ab") as log:
        proc = subprocess.Popen(cmd, cwd=node_dir, env=env, stdout=log, stderr=subprocess.STDOUT,
                                stdin=subprocess.DEVNULL, start_new_session=True)
    return proc.pid


def restart_plain(home, root, i, nodes, pids, certs, extra=()):
    """Stops node `i`, rewrites its opensearch.yml to serve plain HTTP, its data kept, and starts it again."""
    node_dir = root / node_name(i)
    stop_pid(pids[i], str(node_dir))
    (node_dir / "config" / "opensearch.yml").write_text(opensearch_yml(i, nodes, node_dir, False, True, certs, extra=extra))
    pids[i] = launch(home, node_dir)
    # The manager may still count the stopped node, so a health wait alone can pass before it
    # is back: wait for the node itself to answer first.
    end = time.monotonic() + 240
    while time.monotonic() < end:
        try:
            if http("GET", "/_cluster/health?local=true", port=HTTP_BASE + i, timeout=5)[0] == 200:
                return
        except OSError:
            pass
        time.sleep(2)
    raise TimeoutError(f"{node_name(i)} did not answer over plain HTTP after its restart")


# The CA bundle the Java nodes' HTTPS certificates chain to, once a rig serves HTTPS on every
# node (`rig.py up --https`); `None` while they serve plain HTTP.
HTTPS_CA = None


# The HTTP ports the rig scripts give Rust members: on an HTTPS rig they serve HTTPS too.
MEMBER_HTTP_BASE = 19210


def base(port):
    """The origin of `port`: a Java node's or a member's is `https://` on an HTTPS rig, anything
    else's `http://`."""
    secured = HTTP_BASE <= port < HTTP_BASE + 3 or MEMBER_HTTP_BASE <= port < MEMBER_HTTP_BASE + 3
    return f"{'https' if HTTPS_CA and secured else 'http'}://127.0.0.1:{port}"


def opener():
    """A urllib opener with no proxy, trusting the rig's CA when it serves HTTPS."""
    handlers = [urllib.request.ProxyHandler({})]
    if HTTPS_CA:
        import ssl
        handlers.append(urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=str(HTTPS_CA))))
    return urllib.request.build_opener(*handlers)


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
    req = urllib.request.Request(f"{base(port)}{path}", data=data, method=method, headers=headers)
    try:
        with opener().open(req, timeout=timeout) as resp:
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


def alive(pid):
    """Whether `pid` runs; a child of this process that has exited is reaped,
    so it does not linger as a zombie that still answers signal 0."""
    try:
        if os.waitpid(pid, os.WNOHANG)[0] == pid:
            return False
    except ChildProcessError:
        pass
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def is_ours(pid, marker):
    """Whether `pid`'s command line holds `marker` (the node's directory, or
    the recorder's script), so a pid reused since the rig started is never
    signalled."""
    try:
        return marker.encode() in Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return False


def stop_pid(pid, marker, grace_s=30):
    if pid is None or not alive(pid) or not is_ours(pid, marker):
        return
    try:
        os.kill(pid, signal.SIGTERM)
        end = time.monotonic() + grace_s
        while time.monotonic() < end and alive(pid):
            time.sleep(0.5)
        if alive(pid):
            os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def stop(root, pids):
    for i, pid in enumerate(pids):
        stop_pid(pid, str(root / node_name(i)))
