#!/usr/bin/env python3
"""Offline checks of the bench harness: the corpus is the same on every run,
percentiles are nearest-rank, answers compare on totals, sort values and
buckets only, a failing bulk, search or count skips its row and nothing else, the
table names every skipped row, the SigV4 signing key matches AWS's published
example, the S3 counting proxy counts each kind and relays
unchanged, a RustFS zip of another hash is refused before it is extracted, and
the data node bench (`datanode_selftest.py`) pins, alternates and judges as it says.

  selftest.py      exits 1 naming the first failed check
"""
import json
import socket
import sys
import tempfile
import threading
import types
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import bench  # noqa: E402
import corpus  # noqa: E402
import datanode_selftest  # noqa: E402
import dist  # noqa: E402
import report  # noqa: E402
import rustfs  # noqa: E402
import s3count  # noqa: E402

FAILED = []


def check(what, ok):
    if not ok:
        FAILED.append(what)


def corpus_checks():
    a = list(corpus.Corpus(2_500, seed=3).bulk_bodies("i", 1_000))
    b = list(corpus.Corpus(2_500, seed=3).bulk_bodies("i", 1_000))
    c = list(corpus.Corpus(2_500, seed=4).bulk_bodies("i", 1_000))
    check("same seed gives the same bulk bodies", a == b)
    check("another seed gives other bodies", a != c)
    check("bulks of at most the batch, every document once", [n for n, _ in a] == [1_000, 1_000, 500])
    lines = "".join(body for _, body in a).splitlines()
    ids = [json.loads(l)["index"]["_id"] for l in lines[0::2]]
    check("ids d0..dN-1 in order", ids == [f"d{i}" for i in range(2_500)])
    doc = json.loads(lines[1])
    check("documents carry every mapped field", set(doc) == set(corpus.MAPPING["properties"]))
    check("bodies end with a newline", all(body.endswith("\n") for _, body in a))
    q1, q2 = corpus.queries(30), corpus.queries(30)
    check("same queries on every run", q1 == q2)
    check("every template used", {t for t, _ in q1} == set(corpus.TEMPLATES))
    check("totals tracked exactly", all(body["track_total_hits"] is True for _, body in q1))
    check("the warm-up queries are not the measured ones", corpus.queries(30, seed=corpus.WARMUP_SEED) != q1)
    terms = [json.dumps(b, sort_keys=True) for t, b in corpus.queries(600) if t == "terms_agg"]
    check("terms_agg bodies mostly distinct", len(set(terms)) > len(terms) * 9 // 10)
    try:
        corpus.query("nope", None, [])
        check("an unknown template is refused", False)
    except ValueError:
        pass


def answer_checks():
    base = {
        "took": 3,
        "hits": {"total": {"value": 7, "relation": "eq"}, "hits": [{"_id": "a", "_score": 1.0}]},
        "aggregations": {"x": {"buckets": [{"key": "k", "doc_count": 7}]}},
    }
    other = json.loads(json.dumps(base))
    other["took"] = 99
    other["hits"]["hits"] = [{"_id": "b", "_score": 2.0}]
    check("timings and tied hits do not matter", corpus.answer_key(base) == corpus.answer_key(other))
    other["aggregations"]["x"]["buckets"][0]["doc_count"] = 6
    check("a bucket count matters", corpus.answer_key(base) != corpus.answer_key(other))
    other = json.loads(json.dumps(base))
    other["hits"]["total"]["value"] = 8
    check("the total matters", corpus.answer_key(base) != corpus.answer_key(other))
    check("an error is no answer", corpus.is_error(corpus.answer_key({"error": "x"})))
    partial = json.loads(json.dumps(base))
    partial["_shards"] = {"total": 3, "failed": 1}
    check("a shard failure is no answer", corpus.is_error(corpus.answer_key(partial)))
    partial = json.loads(json.dumps(base))
    partial["timed_out"] = True
    check("a timed-out search is no answer", corpus.is_error(corpus.answer_key(partial)))
    check("hits without a total do not raise", corpus.answer_key({"hits": {}})[0] is None)
    a = {"hits": {"total": {"value": 2}, "hits": [{"_id": "x", "sort": [9]}, {"_id": "y", "sort": [5]}]}}
    b = {"hits": {"total": {"value": 2}, "hits": [{"_id": "z", "sort": [9]}, {"_id": "y", "sort": [5]}]}}
    c = {"hits": {"total": {"value": 2}, "hits": [{"_id": "x", "sort": [9]}, {"_id": "y", "sort": [4]}]}}
    check("ids under sort ties do not matter", corpus.answer_key(a) == corpus.answer_key(b))
    check("a sort value matters", corpus.answer_key(a) != corpus.answer_key(c))


def compare_checks():
    ok, err = (1, (), ()), ("error", "x")
    check("the stock index through Java is the reference", bench.compare([ok], None, True) == "reference")
    check("no reference is not called one", bench.compare([ok], None, False) == "no reference")
    check("equal answers", bench.compare([ok, ok], [ok, ok], False) == "equal")
    check("a differing answer is counted", bench.compare([ok, err], [ok, ok], False) == "1 differ")
    failures = []

    def work(i):
        if i == 1:
            raise RuntimeError("boom")

    try:
        bench.run_threads(3, work)
        failures.append("no raise")
    except RuntimeError:
        pass
    check("a failed thread fails the phase", not failures)


class Stub(BaseHTTPRequestHandler):
    """A cluster that answers the bench's calls, failing as `mode` says."""

    mode = "ok"
    docs = 0

    def log_message(self, *_):
        pass

    def answer(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_DELETE(self):
        self.answer(200, {"acknowledged": True})

    def do_PUT(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.answer(200, {"acknowledged": True})

    def do_GET(self):
        if self.path.startswith("/_cluster/health"):
            red = Stub.mode == "red"
            self.answer(200, {"status": "red" if red else "green", "timed_out": red, "unassigned_shards": 1 if red else 0})
        elif self.path.endswith("/_stats/docs"):
            name = self.path.split("/")[1]
            count = Stub.docs + (1 if Stub.mode == "bad_count" else 0)
            self.answer(200, {"indices": {name: {"primaries": {"docs": {"count": count}}}}})
        elif self.path.endswith("/_count"):
            self.answer(200, {"count": Stub.docs + (1 if Stub.mode == "bad_count" else 0)})
        else:
            self.answer(404, {})

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path == "/_bulk":
            self.answer(200, {"errors": Stub.mode == "bulk_errors", "items": []})
        elif self.path.endswith("/_refresh"):
            self.answer(200, {})
        elif "/_search" in self.path:
            if Stub.mode == "search_500":
                self.answer(500, {"error": "boom"})
            else:
                self.answer(200, {"hits": {"total": {"value": 1}, "hits": []}, "_shards": {"failed": 0}})
        else:
            self.answer(404, {})


def row_checks():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Stub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    addr = f"127.0.0.1:{server.server_address[1]}"
    args = types.SimpleNamespace(shards=1, stock_replicas=0, ready_timeout=1, docs=50, batch=20, clients=2, keep=False)
    Stub.docs = args.docs
    bodies, warmup = corpus.queries(12), corpus.queries(2, seed=corpus.WARMUP_SEED)

    def run(mode, index, via, reference=None):
        Stub.mode = mode
        row = bench.report.Row(index, via)
        _, keys = bench.measure(row, addr, addr, args, bodies, warmup, reference)
        return row, keys

    try:
        row, reference = run("ok", "stock", "java")
        check("a served row is measured", row.skipped is None and row.docs == 50 and row.errors == 0)
        check("the stock row through Java is the reference", row.answers == "reference" and reference)
        row, _ = run("ok", "hybrid", "java", reference)
        check("equal answers are equal", row.answers == "equal")
        row, _ = run("bulk_errors", "hybrid", "java", reference)
        check("a bulk item error skips the row", row.skipped and "bulk" in row.skipped)
        row, _ = run("bad_count", "hybrid", "java", reference)
        check("a wrong count skips the row", row.skipped and "counts 51" in row.skipped)
        row, _ = run("search_500", "stock", "java")
        check("a reference with failed queries is refused", row.skipped and "failed on the reference" in row.skipped)
        row, _ = run("search_500", "hybrid", "java", reference)
        check(
            "failed queries are counted, not timed",
            row.skipped is None and row.errors == 12 and row.p50_ms is None and row.answers == "12 differ",
        )
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            closed = f"127.0.0.1:{s.getsockname()[1]}"
        row = bench.report.Row("hybrid", "rust")
        Stub.mode = "ok"
        bench.measure(row, closed, addr, args, bodies, warmup, reference)
        check("a refused connection skips only its row", row.skipped and "ConnectionRefused" in row.skipped)
    finally:
        server.shutdown()
        server.server_close()


def report_checks():
    check("p50 of 1..100 is 50", report.percentile(list(range(1, 101)), 50) == 50)
    check("p99 of 1..100 is 99", report.percentile(list(range(1, 101)), 99) == 99)
    check("p99 of 10 samples is the largest", report.percentile(list(range(10)), 99) == 9)
    check("p100 is the max", report.percentile([5, 1, 3], 100) == 5)
    check("p50 of one sample is it", report.percentile([4.5], 50) == 4.5)
    for bad in ([], 0, 101):
        try:
            report.percentile([] if bad == [] else [1], 50 if bad == [] else bad)
            check(f"percentile refuses {bad!r}", False)
        except ValueError:
            pass
    done = report.Row("stock", "java")
    done.docs, done.docs_per_s, done.p50_ms, done.p99_ms, done.qps, done.answers = 50_000, 12345.6, 1.24, 9.87, 400.2, "reference"
    done.errors = 0
    skipped = report.Row("hybrid", "rust").skip("no Rust REST (M2-E)")
    out = report.table([done, skipped], ["header"])
    lines = out.splitlines()
    check("header first", lines[0] == "header")
    check("measured numbers printed", "12,346" in out and "9.9" in out and "50,000" in out)
    check("skipped row has dashes and a reason", "hybrid via rust: not run: no Rust REST (M2-E)" in out)
    check("columns aligned", lines[1].index("via") == lines[3].index("java") and lines[1].index("qps") == lines[3].index("400"))


def sigv4_checks():
    # AWS's published SigV4 signing-key derivation example (secret, 20120215,
    # us-east-1, iam). RustFS accepting the bucket create checks the rest live.
    key = rustfs.signing_key("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", "20120215", "us-east-1", "iam")
    check(
        "the signing key equals AWS's example",
        key.hex() == "f4780e2d9f65fa895f9c67b32ce1baf0b0d8a43505a000a1a9e090d414db404d",
    )
    # The oss-blob signer's canonical request test (its distinct headers).
    canonical, signed = rustfs.canonical_request(
        "PUT", "/b/k", "", [("X-Amz-Date", "d"), ("host", "h"), ("content-length", "5"), ("if-none-match", "*")], "p"
    )
    check(
        "the canonical request equals oss-blob's",
        canonical == "PUT\n/b/k\n\ncontent-length:5\nhost:h\nif-none-match:*\nx-amz-date:d\n\n"
        "content-length;host;if-none-match;x-amz-date\np"
        and signed == "content-length;host;if-none-match;x-amz-date",
    )
    auth = rustfs.authorization(
        "PUT", "/b", "", [("X-Amz-Date", "20260101T000000Z"), ("Host", "h")], "p", "AK", "SK", "20260101T000000Z"
    )
    check(
        "headers signed by lowercase name, in order, under the date's scope",
        auth.startswith("AWS4-HMAC-SHA256 Credential=AK/20260101/us-east-1/s3/aws4_request, ")
        and "SignedHeaders=host;x-amz-date, Signature=" in auth
        and len(auth.rsplit("=", 1)[1]) == 64,
    )


def rustfs_hash_checks():
    with tempfile.TemporaryDirectory() as tmp:
        planted = Path(tmp) / rustfs.URL.rsplit("/", 1)[1]
        planted.write_bytes(b"not the vendor zip")
        try:
            rustfs.install(tmp, Path(tmp) / "run")
            check("a RustFS zip of another hash is refused", False)
        except dist.HashMismatch as e:
            check("the refusal names the expected hash", rustfs.SHA256 in str(e))
        except Exception as e:  # noqa: BLE001 - any other outcome is a failed check
            check(f"a RustFS zip of another hash is refused by its hash, not by {type(e).__name__}", False)
        check("nothing extracted from a refused zip", not (Path(tmp) / "run").exists())


def s3count_checks():
    k = s3count.kind
    check("a bucket GET is a list", k("GET", "/b?list-type=2&prefix=x", {}) == "list")
    check("a key GET is a get", k("GET", "/b/seg/1", {}) == "get")
    check("a ranged GET is a get_range", k("GET", "/b/seg/1", {"Range": "bytes=0-9"}) == "get_range")
    check("a conditional PUT is a put_if", k("PUT", "/b/log/1", {"If-None-Match": "*"}) == "put_if")
    check("a plain PUT is a put", k("PUT", "/b/seg/1", {}) == "put")
    check("a HEAD is a head", k("HEAD", "/b/seg/1", {}) == "head")
    check("a batch delete is a delete", k("POST", "/b?delete", {}) == "delete")
    seen = []

    class Upstream(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def _answer(self):
            n = int(self.headers.get("Content-Length") or 0)
            seen.append((self.command, self.path, self.headers.get("Host"), self.rfile.read(n)))
            body = b"0123456789"
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)

        do_GET = do_PUT = do_HEAD = _answer

    up = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
    threading.Thread(target=up.serve_forever, daemon=True).start()
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    proxy = s3count.Proxy(f"127.0.0.1:{up.server_address[1]}", port)
    try:
        import http.client
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        before = proxy.counts.snapshot()
        conn.request("PUT", "/b/log/1", body=b"abc", headers={"Host": "signed.example:9000", "If-None-Match": "*"})
        r = conn.getresponse()
        check("the proxy relays the answer body", r.read() == b"0123456789")
        conn.request("HEAD", "/b/log/1", headers={"Host": "signed.example:9000"})
        r = conn.getresponse()
        r.read()
        check("a HEAD answer keeps the upstream length", r.getheader("Content-Length") == "10")
        d = s3count.delta(proxy.counts.snapshot(), before)
        check("one put_if and one head are counted", d["put_if"] == 1 and d["head"] == 1 and sum(d[x] for x in s3count.KINDS) == 2)
        check("bytes up and down are counted", d["bytes_in"] == 3 and d["bytes_out"] == 10)
        check("the Host header and body reach the bucket unchanged", seen[0][2:] == ("signed.example:9000", b"abc"))
        check("describe names the total and kinds", s3count.describe(d).startswith("2 (head 1, put_if 1;"))
        check("requests are counted by kind and key area", proxy.counts.areas() == {"put_if log": 1, "head log": 1})
        check("a cluster key's area is its first two segments",
              s3count.area("/b/cluster/members/lease-n1?x=1") == "cluster/members")
        check("a bucket request has no area", s3count.area("/b?list-type=2") == "")
        check("an area is read from the unquoted key",
              s3count.area("/b/cluster%2Fmembers%2Flease") == "cluster/members")
    finally:
        proxy.stop()
        up.shutdown()
        up.server_close()


def rig_count_checks():
    """The rig comparison's budget checks (docs/specs/stock-shard-actions/rig_count.py)
    over planted phases: a correct run passes, each planted fault is named."""
    sys.path.insert(0, str(HERE.parents[2] / "docs" / "specs" / "stock-shard-actions"))
    import rig_count
    renewal = {"put_if cluster/members": 2, "get cluster/members": 3}
    good = [("idle 10 s", {}, 10), ("a next bulk", {"put_if nodelog": 1, "put_if packs": 1,
                                                     "put_if segments": 2, **renewal}, 1),
            ("gets and an mget", {}, 0.1), ("warm search a", {"get cluster/members": 1}, 0.1),
            ("refused searches", {}, 0), ("a refresh", {}, 0),
            ("index stats", {"get shards": 2}, 0), ("idle 25 s", dict(renewal), 25)]
    check("a run keeping the budget rows passes", rig_count.check(good, ["a"]) == [])

    def fails(what, name, areas, took=1, searches=("a",), drop=None):
        rows = [r for r in good if r[0] != drop]
        rows = [(n, areas, took) if n == name else (n, a, t) for n, a, t in rows]
        found = rig_count.check(rows, list(searches))
        check(what, len(found) == 1)

    fails("a second log PUT in a bulk is named", "a next bulk", {"put_if nodelog": 2})
    fails("a read in a bulk is named", "a next bulk", {"put_if nodelog": 1, "get_range packs": 1})
    fails("a publish past one pack is named", "a next bulk", {"put_if nodelog": 1, "put_if packs": 2})
    fails("a read in a warm search is named", "warm search a", {"get_range packs": 1})
    fails("a members LIST in a get phase is named", "gets and an mget", {"list cluster/members": 1})
    fails("more renewals than the phase's length allows are named", "idle 10 s",
          {"put_if cluster/members": 6}, took=10)
    fails("an index stats past its row is named", "index stats", {"get shards": 4})
    fails("a refresh that publishes is named", "a refresh", {"put_if packs": 1})
    fails("a warm search not run is named", "a next bulk", good[1][1], searches=("a", "b"))
    fails("a renamed phase is named", "x", {}, drop="gets and an mget")


def main():
    corpus_checks()
    answer_checks()
    compare_checks()
    row_checks()
    report_checks()
    sigv4_checks()
    rustfs_hash_checks()
    s3count_checks()
    rig_count_checks()
    datanode_selftest.run(check, Stub)
    if FAILED:
        for what in FAILED:
            print(f"bench selftest: FAILED: {what}")
        return 1
    print("bench selftest: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
