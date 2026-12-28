#!/usr/bin/env python3
"""A release of a `hybrid` index from stock OpenSearch 3.10 into a serverless
cluster's catalog, end to end (docs/specs/unlisted-indices AC-13, AC-27).

  rig_release.py [--binary target/debug/oss-node] [--docs 2000]

Needs a rig of 3 nodes that is up (`scripts/stock-rig/rig.py up --nodes 3`)
and the node binary built with every feature. Two Rust members hold the
index's primaries under the store base `stock/`; one serverless route node,
its own cluster under `route/` in the same store, sends what Java holds to
Java. It checks, printing each step:

- through the route node, the index's count, a sorted search and a document
  read before the release;
- the release runs to Java's delete; Java no longer holds the index and its
  name is fenced: a write sent to Java itself, which would auto-create the
  name, is refused and the index it made holds no document;
- through the route node, the same answers as before, now served here, and
  a write that lands here;
- at the end the release answers `released`, the index the fence made is
  deleted, and the fence is gone.

The hold is the shortest the settings allow (about 17 minutes). The members
and the route node are stopped at the end; `rig.py down` stops the rest.
"""

import argparse
import atexit
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig"))
sys.path.insert(0, str(ROOT / "docs" / "specs" / "stock-shard-lifecycle"))

import cluster  # noqa: E402
from rig_lifecycle import INSTALL, JAVA, Member, call, fail, nodes, shards, step, wait  # noqa: E402,I100

INDEX = "released"
URL = f"http://127.0.0.1:{JAVA[0]}"
ROUTE_HTTP = 19420
ROUTE = f"http://127.0.0.1:{ROUTE_HTTP}"


def route(method, path, body=None, ok=(200, 201, 202)):
    """(status, answer) of one call to the route node, failing outside `ok`."""
    data, headers = None, {}
    if body is not None:
        data = body.encode() if isinstance(body, str) else json.dumps(body).encode()
        headers["Content-Type"] = "application/x-ndjson" if isinstance(body, str) else "application/json"
    req = urllib.request.Request(ROUTE + path, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            status, raw = resp.status, resp.read()
    except urllib.error.HTTPError as e:
        status, raw = e.code, e.read()
    except OSError as e:
        status, raw = 0, str(e).encode()
    try:
        answer = json.loads(raw) if raw else {}
    except ValueError:
        answer = raw.decode(errors="replace")
    if ok and status not in ok:
        fail(f"route node {method} {path}: {status} {answer}")
    return status, answer


class RouteNode:
    def __init__(self, binary, root, log_dir):
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "OSS_NODE_ID": "route-1",
            "OSS_CLUSTER": "route",
            "OSS_STORE": "fs",
            "OSS_FS_ROOT": root,
            "OSS_BASE": "route/",
            "OSS_HTTP_ADDR": f"127.0.0.1:{ROUTE_HTTP}",
            "OSS_TRANSPORT_ADDR": "127.0.0.1:19430",
            "OSS_CLUSTER_SETTINGS_POLL_MS": "500",
        }
        self.log = open(Path(log_dir) / "route-1.log", "a")
        self.proc = subprocess.Popen([binary], env=env, stdout=subprocess.DEVNULL, stderr=self.log)

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()


def answers():
    """What the route node answers of the index: count, a sorted page, one
    document."""
    _, count = route("GET", f"/{INDEX}/_count")
    _, page = route("POST", f"/{INDEX}/_search", {"size": 5, "sort": [{"n": "desc"}], "query": {"range": {"n": {"gte": 10}}}})
    _, doc = route("GET", f"/{INDEX}/_doc/d-7")
    return {
        "count": count.get("count"),
        "page": [(h["_id"], h["_source"]) for h in page.get("hits", {}).get("hits", [])],
        "doc": (doc.get("found"), doc.get("_source")),
    }


def counted():
    """The index's count through the route node, or None."""
    answer = route("GET", f"/{INDEX}/_count", ok=None)[1]
    return answer.get("count") if isinstance(answer, dict) else None


def java_holds(name):
    status, _ = cluster.http("HEAD", f"/{name}", port=JAVA[0])
    return status == 200


def release_state():
    _, got = route("GET", f"/{INDEX}/_serverless/release", ok=(200, 404))
    return got if isinstance(got, dict) else {}


def run(binary, docs, logs):
    out = subprocess.run([sys.executable, str(INSTALL), "--url", URL], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        fail(f"install.py: {out.stdout} {out.stderr}")
    call("DELETE", f"/{INDEX}", ok=(200, 404))
    root = tempfile.mkdtemp(prefix="stock-release-")
    atexit.register(shutil.rmtree, root, True)

    members = []
    for name, port in (("rust-1", 19310), ("rust-2", 19311)):
        member = Member(binary, name, port, root, logs, {"OSS_BASE": "stock/"})
        atexit.register(member.stop)
        members.append(member)
        wait(f"{name} in _cat/nodes", lambda name=name: name in nodes(), 60)
    call("PUT", f"/{INDEX}", {
        "settings": {
            "number_of_shards": 2,
            "auto_expand_replicas": "0-all",
            "index.routing.allocation.require.oss_storage_hybrid": "true",
        },
        "mappings": {"properties": {"n": {"type": "long"}, "k": {"type": "keyword"}}},
    })
    wait("both primaries started on the members",
         lambda: len([r for r in shards(INDEX) if r["state"] == "STARTED"]) == 2, 60)
    for start_at in range(0, docs, 1000):
        call("POST", f"/{INDEX}/_bulk", "".join(
            json.dumps({"index": {"_id": f"d-{i}"}}) + "\n" + json.dumps({"n": i, "k": f"k-{i % 7}"}) + "\n"
            for i in range(start_at, min(docs, start_at + 1000))))
    call("POST", f"/{INDEX}/_refresh")
    call("POST", f"/{INDEX}/_flush")
    step(f"members rust-1 and rust-2 hold {INDEX} (2 primaries) with {docs} documents, flushed")

    node = RouteNode(binary, root, logs)
    atexit.register(node.stop)
    wait("route node answers", lambda: route("GET", "/", ok=None)[0] == 200, 120)
    route("PUT", "/_cluster/settings", {"persistent": {
        "serverless.stock.upstream": URL,
        "serverless.stock.base": "stock/",
        "serverless.stock.forward_write_seconds": 1,
        "serverless.stock.release_fence_hold_seconds": 960,
    }})
    wait("route node sends the index's reads to Java", lambda: counted() == docs, 60)
    before = answers()
    step(f"through the route node before: {json.dumps(before)[:300]}")

    status, started = route("POST", f"/{INDEX}/_serverless/release")
    step(f"release started: {status} {json.dumps(started)[:300]}")
    wait("Java's index deleted by the release", lambda: not java_holds(INDEX), 600)
    state = release_state()
    step(f"Java holds no [{INDEX}]; release at {json.dumps(state)[:300]}")

    template = call("GET", "/_index_template/oss-release-*", ok=(200,))
    fences = [t["name"] for t in template.get("index_templates", [])]
    if len(fences) != 1:
        fail(f"fences: {fences}")
    status, late = cluster.http("PUT", f"/{INDEX}/_doc/late", {"n": -1}, port=JAVA[0])
    if status != 403 or "cluster_block_exception" not in json.dumps(late):
        fail(f"a late write to Java under the fence: {status} {late}")
    made = call("GET", f"/{INDEX}/_settings?flat_settings=true")
    blocked = next(iter(made.values()))["settings"].get("index.blocks.write")
    if blocked != "true":
        fail(f"the index Java made under the fence: {made}")
    call("POST", f"/{INDEX}/_refresh")
    count = call("GET", f"/{INDEX}/_count")["count"]
    if count != 0:
        fail(f"the index Java made under the fence holds {count} documents")
    step(f"fence {fences[0]}: a write to Java itself refused {status} cluster_block_exception; "
         f"the index it made is write-blocked and empty")

    wait("this cluster's write block lifted", lambda: route("PUT", f"/{INDEX}/_doc/new-0", {"n": -5}, ok=None)[0] in (200, 201), 120)
    route("POST", f"/{INDEX}/_refresh")
    route("DELETE", f"/{INDEX}/_doc/new-0")
    route("POST", f"/{INDEX}/_refresh")
    after = answers()
    if after != before:
        fail(f"through the route node after differs:\n before {before}\n after  {after}")
    step("through the route node after: the same count, sorted page and document, served here; a write landed")

    hold_until = time.monotonic() + 1500
    while time.monotonic() < hold_until:
        state = release_state()
        if state.get("ended"):
            break
        time.sleep(15)
    if state.get("ended") != "released":
        fail(f"the release ended {state}")
    if java_holds(INDEX):
        fail("the index Java made under the fence is still there")
    leftover = call("GET", "/_index_template/oss-release-*", ok=(200, 404))
    if leftover.get("index_templates"):
        fail(f"fence left: {leftover}")
    step(f"release ended {json.dumps(state)[:300]}; the empty index the fence made is deleted; no fence is left")
    node.stop()
    for member in members:
        member.stop()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--docs", type=int, default=2000)
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-release-logs-"))
    args = parser.parse_args()
    print(f"logs in {args.logs}", flush=True)
    run(args.binary, args.docs, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
