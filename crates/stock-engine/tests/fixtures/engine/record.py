#!/usr/bin/env python3
"""Records the engine fixtures from stock OpenSearch 3.10.0 (recipe in README.md).

Runs ops.json against a one-node rig index of one shard (each operation its
own request, so each is synced: index.translog.durability is `request`),
saves every answer to java-results.json, kills the node with SIGKILL so the
operations after the flush stay in the translog only, copies the shard's
`index` and `translog` directories to java-written/, and dumps the index
with ShardDump (java-written.java.txt).

  python3 record.py            # rig up, record, rig down
  python3 record.py rust       # Rust writes ops.json, Java dumps it
  python3 record.py dump <index dir> <out>
"""
import json
import os
import shutil
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
RIG = ROOT / "scripts" / "stock-rig" / "rig.py"
OS_HOME = ROOT / "target" / "stock-rig" / "install" / "min-3.10.0"
URL = "http://127.0.0.1:19200"
MAPPING = {"properties": {"n": {"type": "integer"}}}


def call(method, path, body=None):
    data = None if body is None else body.encode()
    req = urllib.request.Request(URL + path, data=data, method=method,
                                 headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, json.loads(r.read() or b"{}")
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read() or b"{}")


def path_of(op):
    q = []
    for key in ("routing", "if_seq_no", "if_primary_term", "version", "version_type"):
        if key in op:
            q.append(f"{key}={op[key]}")
    if op.get("create"):
        q.append("op_type=create")
    return f"/s/_doc/{op['id']}" + ("?" + "&".join(q) if q else "")


def keep(status, body):
    """What a result is compared on: never ids that differ between runs."""
    if "result" not in body:
        return {"status": status, "error": body.get("error", {}).get("type")}
    return {"status": status, "result": body.get("result"), "_version": body.get("_version"),
            "_seq_no": body.get("_seq_no"), "_primary_term": body.get("_primary_term")}


def main():
    subprocess.run([sys.executable, str(RIG), "up", "--nodes", "1"], check=True)
    try:
        state = json.loads((ROOT / "target" / "stock-rig" / "state.json").read_text())
        status, body = call("PUT", "/s", json.dumps({
            "settings": {"number_of_shards": 1, "number_of_replicas": 0, "refresh_interval": -1},
            "mappings": MAPPING}))
        assert status == 200, body
        call("GET", "/_cluster/health/s?wait_for_status=green&timeout=60s")
        uuid = call("GET", "/s/_settings")[1]["s"]["settings"]["index"]["uuid"]
        results = []
        for op in json.loads((HERE / "ops.json").read_text()):
            if op["op"] == "flush":
                status, body = call("POST", "/s/_flush?force=true")
                results.append({"status": status})
            elif op["op"] == "index":
                results.append(keep(*call("PUT", path_of(op), op["source"])))
            else:
                results.append(keep(*call("DELETE", path_of(op))))
        (HERE / "java-results.json").write_text(json.dumps(results, indent=1) + "\n")
        for pid in state["pids"]:
            os.kill(pid, signal.SIGKILL)
        time.sleep(2)
        shard = Path(state["run"]) / "stock-0" / "data" / "nodes" / "0" / "indices" / uuid / "0"
        out = HERE / "java-written"
        shutil.rmtree(out, ignore_errors=True)
        for part in ("index", "translog"):
            shutil.copytree(shard / part, out / part)
        (out / "index" / "write.lock").unlink(missing_ok=True)
    finally:
        subprocess.run([sys.executable, str(RIG), "down"], check=False)
    dump(HERE / "java-written" / "index", HERE / "java-written.java.txt")


def dump(index_dir, out):
    classes = Path("/tmp/shard-dump-classes")
    cp = f"{OS_HOME}/lib/*"
    subprocess.run(["javac", "-proc:none", "-cp", cp, "-d", str(classes), str(HERE / "ShardDump.java")], check=True)
    text = subprocess.run(["java", "-cp", f"{classes}:{cp}", "org.opensearch.index.engine.ShardDump", str(index_dir)],
                          check=True, capture_output=True, text=True).stdout
    out.write_text(text)
    # CheckIndex takes the write lock, which leaves the file behind.
    (index_dir / "write.lock").unlink(missing_ok=True)


def metadata(index_dir, out):
    """StoreMetadata.java's listing of index_dir's last commit into out."""
    classes = Path("/tmp/store-metadata-classes")
    cp = f"{OS_HOME}/lib/*"
    subprocess.run(["javac", "-proc:none", "-cp", cp, "-d", str(classes), str(HERE / "StoreMetadata.java")], check=True)
    text = subprocess.run(["java", "-cp", f"{classes}:{cp}", "org.opensearch.index.store.StoreMetadata", str(index_dir)],
                          check=True, capture_output=True, text=True).stdout
    out.write_text(text)


def rust():
    """Rust writes ops.json (examples/write_shard.rs); Java dumps the result
    into rust-written.java.txt, which must equal java-written.java.txt."""
    out = Path("/tmp/engine-rust-written")
    shutil.rmtree(out, ignore_errors=True)
    subprocess.run(["cargo", "run", "-q", "-p", "oss-stock-engine", "--example", "write_shard", "--", str(out)],
                   cwd=ROOT, check=True)
    dump(out / "index", HERE / "rust-written.java.txt")
    if (HERE / "rust-written.java.txt").read_text() != (HERE / "java-written.java.txt").read_text():
        sys.exit("rust-written.java.txt differs from java-written.java.txt")


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "rust":
        rust()
    elif len(sys.argv) > 1 and sys.argv[1] == "metadata":
        metadata(HERE / "java-written" / "index", HERE / "store-metadata.txt")
    elif len(sys.argv) > 2 and sys.argv[1] == "dump":
        dump(Path(sys.argv[2]), Path(sys.argv[3]))
    else:
        main()
