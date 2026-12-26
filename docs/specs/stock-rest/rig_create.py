#!/usr/bin/env python3
"""AC-7 rig check: index create through a Rust member (step 3).

  rig_create.py [--binary target/debug/oss-node]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with the `stock` feature. It installs placement,
starts two members serving `hybrid,ebs` over one fs object store (the first
serving HTTP on 127.0.0.1:19210), and checks:

- a `hybrid` create through the member answers as Java's create does, its
  settings record is in the store, and `GET <index>/_settings` through a
  Java node equals that of an index created through Java with the marker,
  `auto_expand_replicas: 0-all` and `delayed_timeout: 0` (uuid, creation
  date, provided name and the record id aside);
- the index goes green with its copies on the members, and documents
  written through the member are found;
- another `index.serverless.*` setting, an unknown mode and an `ebs` create
  with members in fewer than three zones are refused by name, with nothing
  created and no record written.

The members are stopped at the end; `rig.py down` stops the rest.
"""
import argparse
import atexit
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
import cluster  # noqa: E402

INSTALL = ROOT / "scripts" / "stock-placement" / "install.py"
MEMBERS = {"rust-1": 19310, "rust-2": 19311}
MEMBER_HTTP = 19210
JAVA = cluster.HTTP_BASE
RUST_INDEX, JAVA_INDEX = "create-rust", "create-java"
RECORD_KEY = "index.routing.allocation.exclude.oss_settings_record"


def fail(why):
    print(f"FAIL: {why}", flush=True)
    sys.exit(1)


def step(what):
    print(f"ok: {what}", flush=True)


def http(method, path, body=None, port=JAVA):
    return cluster.http(method, path, body, port=port)


def wait(what, check, deadline_s):
    end = time.monotonic() + deadline_s
    while True:
        got = check()
        if got:
            return got
        if time.monotonic() > end:
            fail(f"{what} not within {deadline_s} s")
        time.sleep(0.5)


def member(binary, name, port, root, log_dir, http_port=None, args=()):
    # A member serving ebs keeps its copies on its own disk.
    copies = tempfile.mkdtemp(prefix=f"stock-copies-{name}-")
    atexit.register(shutil.rmtree, copies, True)
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "OSS_NODE_COORDINATION": "stock",
        "OSS_CLUSTER": cluster.CLUSTER,
        "OSS_NODE_ID": name,
        "OSS_TRANSPORT_ADDR": f"127.0.0.1:{port}",
        "OSS_DISCOVERY_SEED_HOSTS": ",".join(
            f"127.0.0.1:{cluster.TRANSPORT_BASE + i}" for i in range(3)
        ),
        "OSS_NODE_STOCK_STORAGE": "hybrid,ebs",
        "OSS_STORE": "fs",
        "OSS_FS_ROOT": root,
        "OSS_LOCAL_COPY_DIR": copies,
        "OSS_LOCAL_COPY_BYTES": str(1 << 30),
    }
    if http_port:
        env["OSS_HTTP_ADDR"] = f"127.0.0.1:{http_port}"
    log = open(Path(log_dir) / f"{name}.log", "w")
    proc = subprocess.Popen([binary, *args], env=env, stdout=subprocess.DEVNULL, stderr=log)

    def stop():
        if proc.poll() is None:
            proc.send_signal(signal.SIGTERM)
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
    atexit.register(stop)


def settings_of(index):
    status, answer = http("GET", f"/{index}/_settings?flat_settings=true")
    if status != 200:
        fail(f"GET {index}/_settings: {status} {answer}")
    flat = dict(answer[index]["settings"])
    for key in ("index.uuid", "index.creation_date", "index.provided_name", RECORD_KEY):
        flat.pop(key, None)
    return flat


def records(root):
    return sorted(p.name for p in Path(root).rglob("*")
                  if p.parent.name == "stock-index-settings" and not p.name.startswith("."))


def run(binary, log_dir):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", f"http://127.0.0.1:{JAVA}"],
                         capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    for index in (RUST_INDEX, JAVA_INDEX, "create-ebs", "create-other", "create-cold"):
        http("DELETE", f"/{index}")
    root = tempfile.mkdtemp(prefix="stock-create-")
    atexit.register(shutil.rmtree, root, True)
    for i, (name, port) in enumerate(MEMBERS.items()):
        member(binary, name, port, root, log_dir, MEMBER_HTTP if i == 0 else None)

    def joined():
        status, rows = http("GET", "/_cat/nodes?h=name&format=json")
        return status == 200 and all(n in [r["name"] for r in rows] for n in MEMBERS)
    wait("both members in _cat/nodes", joined, 60)
    wait("the member's HTTP", lambda: http("GET", "/_cluster/health", port=MEMBER_HTTP)[0] == 200, 60)
    step("placement installed, members joined, the member serves HTTP")

    body = {
        "settings": {"index.serverless.storage.mode": "hybrid", "number_of_shards": 1,
                     "refresh_interval": "1s"},
        "mappings": {"properties": {"n": {"type": "long"}}},
    }
    status, answer = http("PUT", f"/{RUST_INDEX}", body, port=MEMBER_HTTP)
    if status != 200 or answer.get("acknowledged") is not True or answer.get("index") != RUST_INDEX:
        fail(f"create through the member: {status} {answer}")
    written = records(root)
    if len(written) != 1:
        fail(f"records in the store: {written}")
    step(f"created {RUST_INDEX} through the member: {answer}; record {written[0]} written")

    status, answer = http("PUT", f"/{JAVA_INDEX}", {
        "settings": {"number_of_shards": 1, "refresh_interval": "1s",
                     "index.routing.allocation.require.oss_storage_hybrid": "true",
                     "auto_expand_replicas": "0-all",
                     "index.unassigned.node_left.delayed_timeout": "0"},
        "mappings": body["mappings"],
    })
    if status != 200:
        fail(f"create through Java: {status} {answer}")
    rust, java = settings_of(RUST_INDEX), settings_of(JAVA_INDEX)
    if rust != java:
        fail(f"settings differ: member {rust} | java {java}")
    status, answer = http("GET", f"/{RUST_INDEX}/_settings?flat_settings=true")
    record = answer[RUST_INDEX]["settings"].get(RECORD_KEY)
    if record != written[0]:
        fail(f"{RECORD_KEY} is {record}, the record written is {written[0]}")
    step(f"GET _settings equal to Java's create ({len(rust)} settings); {RECORD_KEY} names the record")

    status, answer = http("GET", f"/_cluster/health/{RUST_INDEX}?wait_for_status=green&timeout=60s")
    if answer.get("status") != "green":
        fail(f"{RUST_INDEX} not green: {answer}")
    status, rows = http("GET", f"/_cat/shards/{RUST_INDEX}?h=prirep,node&format=json")
    if sorted(r["node"] for r in rows) != sorted(MEMBERS):
        fail(f"copies not on the members: {rows}")
    lines = "".join(json.dumps({"index": {"_index": RUST_INDEX, "_id": str(i)}}) + "\n"
                    + json.dumps({"n": i}) + "\n" for i in range(50))
    status, answer = cluster.http("POST", "/_bulk", lines, port=MEMBER_HTTP)
    if status != 200 or answer.get("errors"):
        fail(f"bulk through the member: {status} {json.dumps(answer)[:400]}")

    def found():
        status, answer = http("POST", f"/{RUST_INDEX}/_mget", {"ids": [str(i) for i in range(50)]},
                              port=MEMBER_HTTP)
        return status == 200 and all(d.get("found") for d in answer["docs"])
    wait("all 50 documents found", found, 30)
    step(f"{RUST_INDEX} green on the members; 50 documents written and found through the member")

    for index, settings, says in [
        ("create-other", {"index.serverless.storage.mode": "hybrid", "index.serverless.refresh": "1s"},
         "[index.serverless.refresh] cannot be set"),
        ("create-cold", {"index.serverless.storage.mode": "cold"}, "is [cold]"),
        ("create-ebs", {"index.serverless.storage.mode": "ebs"}, "at least 3 zones"),
    ]:
        status, answer = http("PUT", f"/{index}", {"settings": settings}, port=MEMBER_HTTP)
        if status != 400 or says not in json.dumps(answer):
            fail(f"{index}: {status} {answer}")
        if http("HEAD", f"/{index}")[0] != 404:
            fail(f"{index} was created")
        step(f"{index} refused: {answer['error']['reason'][:160]}")
    if records(root) != written:
        fail(f"records written by refused creates: {records(root)}")
    step("no record written by a refused create")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    args = parser.parse_args()
    log_dir = tempfile.mkdtemp(prefix="stock-create-logs-")
    print(f"member logs in {log_dir}", flush=True)
    run(args.binary, log_dir)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
