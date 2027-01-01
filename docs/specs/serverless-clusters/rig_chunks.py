#!/usr/bin/env python3
"""AC-50: scripts/slot-move/move.py --chunk-slots over two serverless
clusters, each one oss-node on its own fs root. Slots 7000-12999 move from
a to b in chunks of 2,000 slots: acme (slot 7695) in the first chunk,
initech (11329) and globex (12846) in the third. An alias of acme's that
names globex's index reaches across two chunks, which the wide listing
cannot see: the run is refused before any freeze and every chunk is
called off, a keeping every index. With the alias gone the run moves the
span chunk by chunk, each chunk its own move with its own record; a run
stopped as its second chunk begins is gone on with by a second run, from
the chunks' records, and b serves every document a acknowledged.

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
        print("an alias across two chunks: refused, every chunk called off")

        must(a, "POST", "/_aliases", {"actions": [
            {"remove": {"index": "acme_x", "alias": "acme_all"}},
            {"remove": {"index": "globex_x", "alias": "acme_all"}}]})
        # A run stopped as its second chunk begins; a second run goes on
        # from the chunks' records.
        run = subprocess.Popen([sys.executable, str(TOOL), *clusters, *wide,
                                "--settle-seconds", "0.5"],
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        for line in run.stdout:
            print(line, end="")
            if line.startswith("chunk 2 of 3"):
                run.kill()
                break
        run.wait(timeout=30)
        print("stopped as chunk 2 began")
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
