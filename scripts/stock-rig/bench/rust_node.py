"""The Rust stock member the bench starts beside the rig's Java nodes.

It joins the rig like `member.py`'s member, with its bucket on the bench's
RustFS and an HTTP address for the REST coordinator. Every value is a
bootstrap or node-local one (the `OSS_*` names the node's
`boot/persisted/node_settings/names.tsv` lists); nothing operational is set by
environment.
"""
import json
import os
import signal
import subprocess
import sys
import threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import cluster  # noqa: E402

NODE_ID = "rust-bench-1"
TRANSPORT_PORT = 19310
HTTP_PORT = 19210


def node_id(member):
    """The node name of member `member`: `rust-bench-1` first."""
    return NODE_ID if member == 0 else f"rust-bench-{member + 1}"


def environment(rustfs_endpoint, bucket, access, secret, region, nodes, member=0):
    """The environment of member `member` (0 first): stock coordination, the
    rig's seeds, the bucket, and the hybrid storage mode it holds shards of.
    Member i listens on the base ports plus i."""
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "OSS_NODE_COORDINATION": "stock",
        "OSS_CLUSTER": cluster.CLUSTER,
        "OSS_NODE_ID": node_id(member),
        "OSS_TRANSPORT_ADDR": f"127.0.0.1:{TRANSPORT_PORT + member}",
        "OSS_HTTP_ADDR": f"127.0.0.1:{HTTP_PORT + member}",
        "OSS_DISCOVERY_SEED_HOSTS": ",".join(
            f"127.0.0.1:{cluster.TRANSPORT_BASE + i}" for i in range(nodes)
        ),
        "OSS_NODE_STOCK_STORAGE": "hybrid",
        "OSS_STORE": "s3",
        "OSS_S3_ENDPOINT": rustfs_endpoint,
        "OSS_S3_BUCKET": bucket,
        "OSS_S3_ACCESS_KEY": access,
        "OSS_S3_SECRET_KEY": secret,
        "OSS_S3_REGION": region,
    }


class RustNode:
    """The member process; its JSON log lines are kept for warnings."""

    def __init__(self, binary, env):
        self.proc = subprocess.Popen(
            [str(binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True
        )
        self.lines = []
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.proc.stderr:
            self.lines.append(line.rstrip("\n"))

    def running(self):
        return self.proc.poll() is None

    def problems(self):
        out = []
        for line in list(self.lines):
            try:
                level = json.loads(line).get("level")
            except ValueError:
                continue
            if level in ("WARN", "ERROR"):
                out.append(line)
        return out

    def stop(self, deadline_s=15):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=deadline_s)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        return self.proc.returncode
