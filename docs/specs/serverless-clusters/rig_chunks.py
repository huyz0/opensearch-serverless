#!/usr/bin/env python3
"""AC-50: scripts/slot-move/move.py --chunk-slots over two serverless
clusters, each one oss-node on its own fs root. Slots 7000-12999 move from
a to b in chunks of 2,000 slots: acme (slot 7695) in the first chunk,
initech (11329) and globex (12846) in the third. An alias of acme's that
names globex's index reaches across two chunks, which the wide listing
cannot see: the run is refused before any freeze and every chunk is
called off, a keeping every index. With the alias gone the run moves the
span chunk by chunk, each chunk its own move with its own record: a run
stopped as its second chunk begins and then called off leaves the first
chunk with b and the rest with a; run again, the rest moves in chunks
afresh, and a run stopped as its last chunk begins is gone on with from
that chunk's record; b serves every document a acknowledged.

  rig_chunks.py [--bin target/debug/oss-node]

Exits 0 with PASS, else names what failed.
"""

import argparse
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rig_move import TOOL, bulk, count, must, start, tool  # noqa: E402

NAMES = {"acme_x": 20, "initech_x": 5, "globex_x": 7}


def open_chunks(url):
    """Moves a's register holds that are not over."""
    return [(m["lo"], m["hi"], m["step"]) for m in
            must(url, "GET", "/_serverless/slot_moves/_record")["moves"]
            if m.get("step") not in ("flipped", "retired", "called_off")]


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--bin", default=str(Path(__file__).resolve().parents[3]
                                        / "target" / "debug" / "oss-node"))
    args = p.parse_args()
    work = Path(tempfile.mkdtemp(prefix="rig-chunks-"))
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
        for name, docs in NAMES.items():
            must(a, "PUT", f"/{name}", {"settings": {"number_of_shards": 1}})
            bulk(a, name, 0, docs)
        clusters = ["--cluster", f"a={a}", "--cluster", f"b={b}"]
        wide = ["--slots", "7000-12999", "--to", "b", "--remote", "src",
                "--chunk-slots", "2000", "--wait-seconds", "120"]

        must(a, "POST", "/_aliases", {"actions": [
            {"add": {"index": "acme_x", "alias": "acme_all"}},
            {"add": {"index": "globex_x", "alias": "acme_all"}}]})
        rc, err = tool(*clusters, *wide)
        if rc == 0 or "reach outside" not in err:
            raise SystemExit(f"FAIL: an alias across two chunks was not refused: {rc} {err}")
        slots = must(a, "GET", "/_cluster/settings?flat_settings=true")["persistent"]["serverless.clusters.slots"]
        if ">" in slots:
            raise SystemExit(f"FAIL: chunks still move after the refusal: {slots}")
        if open_chunks(a):
            raise SystemExit(f"FAIL: records left open after the refusal: {open_chunks(a)}")
        print("an alias across two chunks: refused, every chunk called off")

        must(a, "POST", "/_aliases", {"actions": [
            {"remove": {"index": "acme_x", "alias": "acme_all"}},
            {"remove": {"index": "globex_x", "alias": "acme_all"}}]})
        def stopped_at(prefix, then=None):
            """Runs the chunked move and kills it as a line starts `prefix`,
            or, given `then`, at the first line after it that `then` takes."""
            run = subprocess.Popen([sys.executable, str(TOOL), *clusters, *wide,
                                    "--settle-seconds", "0.5"],
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            seen = False
            for line in run.stdout:
                print(line, end="")
                seen = seen or line.startswith(prefix)
                if seen and (then is None or then(line)):
                    run.kill()
                    break
            run.wait(timeout=30)
            print(f"stopped at [{prefix}]")

        # Stopped as its second chunk begins, then called off: the first
        # chunk stays b's, the others go back to a.
        stopped_at("chunk 2 of 3")
        rc, err = tool(*clusters, *wide, "--abort")
        if rc != 0:
            raise SystemExit(f"FAIL: calling off a part-flipped chunked move: {err}")
        left = open_chunks(a)
        if left:
            raise SystemExit(f"FAIL: chunks left open after the call-off: {left}")
        # Run again: the span a still owns moves in chunks afresh; stopped
        # right after the last chunk's flip is written, before its record
        # says so, a third run finds that record on a (the map no longer
        # names a) and brings it.
        stopped_at("chunk 2 of 2", lambda line: line.startswith("epoch ") and ">" not in line)
        print(f"open on a after the stop: {open_chunks(a)}")
        rc, err = tool(*clusters, *wide)
        if rc != 0:
            raise SystemExit(f"FAIL: the chunked move resumed: {err}")
        slots = must(b, "GET", "/_cluster/settings?flat_settings=true")["persistent"]["serverless.clusters.slots"]
        owned = [r.split("=")[1].split("@")[0] for r in slots.split(";")[2:]
                 if 7000 <= int(r.split("-")[0]) <= 12999]
        if set(owned) != {"b"}:
            raise SystemExit(f"FAIL: b does not own the span: {slots}")
        spans = sorted((m["lo"], m["hi"]) for m in
                       must(a, "GET", "/_serverless/slot_moves/_record")["moves"]
                       if m.get("step") == "flipped")
        if spans != [(7000, 8999), (9000, 10999), (11000, 12999)]:
            raise SystemExit(f"FAIL: the chunks' records: {spans}")
        for name, docs in NAMES.items():
            if count(b, name) != docs:
                raise SystemExit(f"FAIL: b counts {count(b, name)} of {docs} in {name}")
        print("PASS")
    finally:
        for proc in procs:
            proc.terminate()
        for proc in procs:
            proc.wait(timeout=30)
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
