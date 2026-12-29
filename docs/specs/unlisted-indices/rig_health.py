#!/usr/bin/env python3
"""The route cluster's health check against stock OpenSearch 3.10
(docs/specs/unlisted-indices AC-14, AC-28).

  rig_health.py [--binary target/debug/oss-node]

Needs a rig that is up (`scripts/stock-rig/rig.py up --nodes 3`) and the
node binary built with every feature. No member is needed: the check reads
only Java's index settings and templates. One serverless route node, its own
cluster under `route/`, checks the stock cluster every second (in practice
every 15 s tick). It checks, printing each step:

- with no fence in Java, Java's answer to `GET /_index_template/oss-release-*`
  (404 or an empty list) and the route node reading it without failing;
- a name both clusters hold is reported `shadowed` once two checks found it;
- a hybrid index listed in Java past `serverless.stock.placeholder_warn_seconds`
  (60 s) is reported a placeholder;
- a fence template no release holds is reported in `leftover_fences`, and a
  stock index carrying a release mark no release set in `stale_release_marks`;
- `_nodes/stats` shows the check's counters, owned by the route node;
- once Java drops them, every warning clears and `serverless_warnings` is
  gone, with `status` unchanged throughout.

The route node is stopped at the end; `rig.py down` stops the rest.
"""

import argparse
import atexit
import json
import shutil
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import rig_release  # noqa: E402
from rig_release import JAVA, ROOT, URL, RouteNode, call, fail, route, step, wait  # noqa: E402

FENCE = "oss-release-gone-r1"
NAMES = ("shadowed", "hybrid-old", "marked", "gone")


def warnings():
    """The route node's `serverless_warnings`, or None, and its status."""
    _, health = route("GET", "/_cluster/health")
    return health.get("serverless_warnings"), health.get("status")


def names_of(kind):
    shown = warnings()[0] or {}
    return (shown.get(kind) or {}).get("names", [])


def clean():
    for name in NAMES:
        call("DELETE", f"/{name}", ok=(200, 404))
    call("DELETE", f"/_index_template/{FENCE}", ok=(200, 404))


def run(binary, logs):
    clean()
    status, answer = rig_release.cluster.http("GET", "/_index_template/oss-release-*?local=true", port=JAVA[0])
    if status not in (200, 404) or (status == 200 and answer.get("index_templates")):
        fail(f"no fence yet, but Java answered {status} {answer}")
    step(f"no fence: Java answers GET _index_template/oss-release-*?local=true with {status} {json.dumps(answer)[:120]}")

    root = tempfile.mkdtemp(prefix="stock-health-")
    atexit.register(shutil.rmtree, root, True)
    node = RouteNode(binary, root, logs)
    atexit.register(node.stop)
    wait("route node answers", lambda: route("GET", "/", ok=None)[0] == 200, 120)
    # Made here before the upstream is set, so no create check asks Java.
    route("PUT", "/shadowed", {"settings": {"number_of_shards": 1}})
    route("PUT", "/_cluster/settings", {"persistent": {
        "serverless.stock.upstream": URL,
        "serverless.stock.health_check_seconds": 1,
        "serverless.stock.placeholder_warn_seconds": 60,
    }})
    wait("the check runs and finds nothing", lambda: stats().get("checks", 0) >= 2 and warnings()[0] is None, 90)
    step(f"route node checks with nothing to warn of: {json.dumps(stats())}")

    call("PUT", "/shadowed?wait_for_active_shards=0", {"settings": {"number_of_shards": 1}})
    call("PUT", "/hybrid-old?wait_for_active_shards=0", {"settings": {
        "number_of_shards": 1, "index.routing.allocation.require.oss_storage_hybrid": "true"}})
    call("PUT", "/marked?wait_for_active_shards=0", {"settings": {
        "number_of_shards": 1, "index.routing.allocation.exclude.oss_release": "U-none:r9"}})
    call("PUT", f"/_index_template/{FENCE}", {
        "index_patterns": ["gone"], "priority": 1000,
        "template": {"settings": {"index.blocks.write": True}},
        "_meta": {"release": "r1", "uuid": "U-gone"},
    })
    step("Java holds shadowed, hybrid-old, marked (a mark of no release) and the fence of no release")

    wait("shadowed reported", lambda: names_of("shadowed") == ["shadowed"], 120)
    wait("leftover fence reported", lambda: names_of("leftover_fences") == [FENCE], 120)
    wait("stale mark reported", lambda: names_of("stale_release_marks") == ["marked"], 120)
    wait("placeholder reported past 60 s", lambda: names_of("placeholders") == ["hybrid-old"], 180)
    shown, status = warnings()
    if "failed" in shown or names_of("stuck_releases"):
        fail(f"unexpected warnings: {shown}")
    step(f"route node health ({status}): {json.dumps(shown)}")
    counters = stats()
    if not counters.get("owning") or counters.get("register_writes", 0) < 1:
        fail(f"counters: {counters}")
    step(f"route node _nodes/stats serverless_unlisted: {json.dumps(counters)}")

    clean()
    wait("every warning cleared", lambda: warnings()[0] is None, 120)
    shown, after = warnings()
    if after != status:
        fail(f"status moved from {status} to {after}")
    step(f"Java dropped them: no serverless_warnings, status {after}; {json.dumps(stats())}")
    route("DELETE", "/shadowed")
    node.stop()


def stats():
    _, answer = route("GET", "/_nodes/_local/stats/serverless_unlisted")
    nodes = answer.get("nodes", {}) if isinstance(answer, dict) else {}
    return next(iter(nodes.values()), {}).get("serverless_unlisted", {})


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(ROOT / "target" / "debug" / "oss-node"))
    parser.add_argument("--logs", default=tempfile.mkdtemp(prefix="stock-health-logs-"))
    args = parser.parse_args()
    print(f"logs in {args.logs}", flush=True)
    run(args.binary, args.logs)
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
