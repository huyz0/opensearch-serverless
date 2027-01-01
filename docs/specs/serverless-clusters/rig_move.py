#!/usr/bin/env python3
"""AC-35: scripts/slot-move/move.py over two serverless clusters, each one
oss-node on its own fs root. A move of slots 0-5000 from a to b carries
tenant-42's index with every document a acknowledged, stopped before
its flip and resumed by a second run, writes acknowledged by the source
while it follows reaching the target; then a move of tenant-7's slots is called off after its
land and a, the owner, takes writes again with b holding no copy; and a
move of a span whose alias reaches outside it is refused and called off,
then moved with that alias gone, carrying the alias inside it (AC-43); last, a
retires its sealed copy of tenant-42's index once the hold passed (AC-37,
about 6 minutes).

  rig_move.py [--bin target/debug/oss-node]

Exits 0 with PASS, else names what failed.
"""

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TOOL = ROOT / "scripts" / "slot-move" / "move.py"


def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call(url, method, path, body=None):
    data = None if body is None else (body if isinstance(body, str) else json.dumps(body)).encode()
    req = urllib.request.Request(url + path, data=data, method=method,
                                 headers={"Content-Type": "application/json"})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(req, timeout=60) as resp:
            return resp.status, json.loads(resp.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read() or b"null")


def must(url, method, path, body=None, ok=(200, 201)):
    status, answer = call(url, method, path, body)
    if status not in ok:
        raise SystemExit(f"FAIL: {method} {url}{path} answered {status}: {answer}")
    return answer


def start(binary, node, root, extra):
    http = f"127.0.0.1:{port()}"
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "OSS_NODE_ID": node,
           "OSS_STORE": "fs", "OSS_FS_ROOT": str(root), "OSS_HTTP_ADDR": http,
           "OSS_TRANSPORT_ADDR": f"127.0.0.1:{port()}"} | extra
    log = open(root.parent / f"{node}.log", "w")
    proc = subprocess.Popen([binary], env=env, stdout=log, stderr=subprocess.STDOUT)
    url = f"http://{http}"
    for _ in range(300):
        try:
            if call(url, "GET", "/")[0] == 200:
                return proc, url
        except OSError:
            pass
        time.sleep(0.1)
    raise SystemExit(f"FAIL: {node} did not start; see {log.name}")


def bulk(url, index, start_at, end_at):
    lines = "".join(
        f'{{"index":{{"_index":"{index}","_id":"d{n}"}}}}\n{{"n":{n}}}\n'
        for n in range(start_at, end_at))
    answer = must(url, "POST", "/_bulk?refresh=true", lines)
    if answer["errors"]:
        raise SystemExit(f"FAIL: bulk into {index}: {answer}")


def count(url, index):
    return must(url, "GET", f"/{index}/_count")["count"]


def tool(*args):
    args = (*args, "--settle-seconds", "0.5")
    done = subprocess.run([sys.executable, str(TOOL), *args], capture_output=True, text=True)
    print(done.stdout, end="")
    return done.returncode, done.stderr


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--bin", default=str(ROOT / "target" / "debug" / "oss-node"))
    args = p.parse_args()
    work = Path(tempfile.mkdtemp(prefix="rig-move-"))
    procs = []
    try:
        (work / "a").mkdir(), (work / "b").mkdir()
        pa, a = start(args.bin, "na", work / "a", {})
        procs.append(pa)
        pb, b = start(args.bin, "nb", work / "b",
                      {"OSS_REPLICATION_REMOTE_ROOTS": str(work / "a")})
        procs.append(pb)
        must(b, "PUT", "/_cluster/settings", {"persistent": {
            "cluster.remote.src.store.type": "fs",
            "cluster.remote.src.store.root": str(work / "a")}})
        origins = f"a={a},b={b}"
        for url, this in ((a, "a"), (b, "b")):
            must(url, "PUT", "/_cluster/settings", {"persistent": {
                "serverless.clusters.origins": origins, "serverless.clusters.self": this,
                "serverless.clusters.slots": "1;_;0-16383=a"}})
        must(a, "PUT", "/tenant-42_x", {"settings": {"number_of_shards": 2}})
        bulk(a, "tenant-42_x", 0, 50)
        must(a, "PUT", "/tenant-7_y", {"settings": {"number_of_shards": 1}})
        bulk(a, "tenant-7_y", 0, 5)
        clusters = ["--cluster", f"a={a}", "--cluster", f"b={b}"]

        # tenant-42 is slot 3554: move 0-5000 up to its flip, then resume
        # the move in a second run.
        bulk(a, "tenant-42_x", 50, 60)
        # Writes go on through the source while the move follows; what it
        # acknowledges must reach the target.
        acked, stop = set(), threading.Event()

        def writer():
            n = 0
            while not stop.is_set():
                body = "".join(f'{{"index":{{"_id":"w{n + i}"}}}}\n{{"n":{n + i}}}\n'
                               for i in range(5))
                status, answer = call(a, "POST", "/tenant-42_x/_bulk", body)
                if status == 200:
                    acked.update(item["index"]["_id"] for item in answer["items"]
                                 if item["index"]["status"] in (200, 201))
                n += 5
                time.sleep(0.05)
        thread = threading.Thread(target=writer)
        thread.start()
        try:
            rc, err = tool(*clusters, "--slots", "0-5000", "--to", "b", "--remote", "src",
                           "--stop-before-flip", "--wait-seconds", "120")
        finally:
            stop.set()
            thread.join()
        if rc != 0:
            raise SystemExit(f"FAIL: move up to its flip: {err}")
        held = must(a, "GET", "/_cluster/settings?flat_settings=true")["persistent"]
        if held["serverless.clusters.slots"].split(";")[2] != "0-5000=a>b!":
            raise SystemExit(f"FAIL: stopped before the flip, the map reads {held}")
        print(f"writes acknowledged while moving: {len(acked)}")
        rc, err = tool(*clusters, "--slots", "0-5000", "--to", "b", "--remote", "src",
                       "--wait-seconds", "120")
        if rc != 0:
            raise SystemExit(f"FAIL: move: {err}")
        must(b, "POST", "/tenant-42_x/_refresh")
        want = 60 + len(acked)
        for url in (a, b):
            if count(url, "tenant-42_x") != want:
                raise SystemExit(f"FAIL: {url} counts {count(url, 'tenant-42_x')} of {want}")
        # A request naming the index in its path, sent to a, goes to b.
        must(a, "PUT", "/tenant-42_x/_doc/late?refresh=true", {"n": 60})
        if count(b, "tenant-42_x") != want + 1:
            raise SystemExit("FAIL: a write after the flip did not reach b")
        rc, _ = tool(*clusters, "--slots", "0-5000", "--to", "b", "--remote", "src")
        if rc != 0:
            raise SystemExit("FAIL: a finished move run again is not done")
        # AC-39: a's record holds the move flipped, and a move of a slot of
        # it back to a is refused until a retired its copies.
        moves = must(a, "GET", "/_serverless/slot_moves/_record")["moves"]
        if [(m["lo"], m["hi"], m["target"], m["step"]) for m in moves] != [(0, 5000, "b", "flipped")]:
            raise SystemExit(f"FAIL: a's open moves after the flip: {moves}")
        moved_id = moves[0]["id"]
        rc, err = tool(*clusters, "--slots", "0-100", "--to", "a", "--remote", "src",
                       "--wait-seconds", "10")
        if rc == 0 or "before moving slots back" not in err:
            raise SystemExit(f"FAIL: a move back before the retire went on: {rc} {err}")

        # tenant-7 is slot 15037: its move lands, stops before its flip, and
        # is called off.
        slot = must(a, "GET", "/_cluster/settings?flat_settings=true")
        print("map:", slot["persistent"]["serverless.clusters.slots"])
        span = "15000-16383"
        rc, err = tool(*clusters, "--slots", span, "--to", "b", "--remote", "src",
                       "--stop-before-flip", "--wait-seconds", "120")
        if rc != 0:
            raise SystemExit(f"FAIL: second move up to its flip: {err}")
        if call(a, "POST", "/tenant-7_y/_doc", {"n": 0})[0] != 503:
            raise SystemExit("FAIL: a frozen slot took a write")
        rc, err = tool(*clusters, "--slots", span, "--to", "b", "--abort", "--wait-seconds", "120")
        if rc != 0:
            raise SystemExit(f"FAIL: abort: {err}")
        bulk(a, "tenant-7_y", 5, 8)
        if count(a, "tenant-7_y") != 8 or count(b, "tenant-7_y") != 8:
            raise SystemExit("FAIL: the owner does not take writes after the abort")
        listed = must(b, "GET", "/_cat/indices?format=json")
        if any(i["index"] == "tenant-7_y" for i in listed):
            raise SystemExit(f"FAIL: b keeps a copy after the abort: {listed}")
        # tenant-8 is slot 8512, with an alias inside the span and one
        # outside it (tenant-1 is slot 12427): the move refuses it at its
        # follow, and is called off.
        must(a, "PUT", "/tenant-8_z", {"settings": {"number_of_shards": 1},
                                       "aliases": {"tenant-8_all": {"is_write_index": True},
                                                   "tenant-1_cross": {}}})
        rc, err = tool(*clusters, "--slots", "8000-9000", "--to", "b", "--remote", "src",
                       "--wait-seconds", "120")
        if rc == 0 or "reach outside" not in err:
            raise SystemExit(f"FAIL: a move with an alias reaching out went on: {rc} {err}")
        rc, err = tool(*clusters, "--slots", "8000-9000", "--to", "b", "--abort",
                       "--wait-seconds", "120")
        if rc != 0:
            raise SystemExit(f"FAIL: abort with an alias: {err}")
        must(a, "PUT", "/tenant-8_z/_doc/1?refresh=true", {"n": 1})
        # Both called-off moves ended: only the flipped one is open.
        moves = must(a, "GET", "/_serverless/slot_moves/_record")["moves"]
        if [m["id"] for m in moves] != [moved_id]:
            raise SystemExit(f"FAIL: a's open moves after the aborts: {moves}")
        # AC-43: with the alias outside the span gone, the move carries
        # the one inside it, and b serves it after the flip.
        must(a, "DELETE", "/tenant-8_z/_alias/tenant-1_cross")
        rc, err = tool(*clusters, "--slots", "8000-9000", "--to", "b", "--remote", "src",
                       "--wait-seconds", "120")
        if rc != 0:
            raise SystemExit(f"FAIL: the move with an alias: {rc} {err}")
        must(b, "POST", "/tenant-8_all/_doc/2?refresh=true", {"n": 2})
        for url in (a, b):
            if count(url, "tenant-8_all") != 2:
                raise SystemExit(f"FAIL: {url} counts {count(url, 'tenant-8_all')} through "
                                 "the carried alias, not 2")
        print("map:", must(a, "GET", "/_cluster/settings?flat_settings=true")
              ["persistent"]["serverless.clusters.slots"])
        # AC-37: a retires its sealed copy of tenant-42's index once the
        # hold passed (the setting's minimum, 390 s).
        must(a, "PUT", "/_cluster/settings", {"persistent": {
            "serverless.clusters.retire_hold_seconds": 390}})
        began = time.monotonic()
        rc, err = tool(*clusters, "--slots", "0-5000", "--to", "b", "--retire", "--from", "a",
                       "--wait-seconds", "120")
        if rc != 0:
            raise SystemExit(f"FAIL: retire: {err}")
        print(f"retired after {time.monotonic() - began:.0f} s")
        if any(i["index"] == "tenant-42_x" for i in must(a, "GET", "/_cat/indices?format=json")):
            raise SystemExit("FAIL: a keeps its copy after the retire")
        for url in (a, b):
            if count(url, "tenant-42_x") != want + 1:
                raise SystemExit(f"FAIL: after the retire {url} counts "
                                 f"{count(url, 'tenant-42_x')} of {want + 1}")
        rc, err = tool(*clusters, "--slots", "0-5000", "--to", "b", "--retire", "--from", "a")
        if rc != 0:
            raise SystemExit(f"FAIL: a retire run again: {err}")
        # The alias's move stays open: its retire is not the tool's.
        if any(m["id"] == moved_id
               for m in must(a, "GET", "/_serverless/slot_moves/_record")["moves"]):
            raise SystemExit("FAIL: the retired move is still open")
        ended = must(a, "GET", f"/_serverless/slot_moves/_record?id={moved_id}")
        if ended["step"] != "retired" or "flip_epoch" not in ended:
            raise SystemExit(f"FAIL: the retired move's record: {ended}")
        print("PASS")
    finally:
        for proc in procs:
            proc.terminate()
        for proc in procs:
            proc.wait(timeout=30)
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
