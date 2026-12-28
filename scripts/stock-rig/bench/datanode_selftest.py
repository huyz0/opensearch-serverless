"""Offline checks of `datanode.py`, run by `selftest.py`: each side's index is
an ordinary stock index pinned to its data node, the sides alternate, warm-up
rounds are not counted, the Java side's first counted answers are the
reference, the verdict needs both medians and equal answers, the Rust
opt-in comes from the node's own setting names, and a side that fails says
why and leaves the other running.
"""
import tempfile
import threading
import types
from http.server import ThreadingHTTPServer
from pathlib import Path

import corpus
import datanode
import rust_node


def result(side, round_no, docs_per_s, p99, answers="equal", errors=0):
    r = datanode.Result(side, round_no)
    r.docs_per_s, r.p50_ms, r.p99_ms, r.qps, r.errors, r.answers = docs_per_s, p99 / 2, p99, 100.0, errors, answers
    return r


def setting_checks(check):
    java, rust = datanode.index_settings("java", 3), datanode.index_settings("rust", 3)
    check("the Java side is pinned to stock-1", java["index.routing.allocation.require._name"] == "stock-1")
    check("the Rust side is pinned to the Rust member", rust["index.routing.allocation.require._name"] == "rust-bench-1")
    check("no replicas, so one data node holds the index", java["number_of_replicas"] == 0 == rust["number_of_replicas"])
    check(
        "an ordinary stock index: no serverless marker",
        not any("oss_storage" in k or "serverless" in k for k in list(java) + list(rust)),
    )
    check("the query cache is off", java["index.queries.cache.enabled"] is False)
    check("the sides alternate", datanode.order(0) == ("java", "rust") and datanode.order(1) == ("rust", "java"))
    a = datanode.fingerprint(300, 100, corpus.queries(6))
    check("the fingerprint is stable", a == datanode.fingerprint(300, 100, corpus.queries(6)))
    check("the fingerprint sees the corpus", a[0] != datanode.fingerprint(301, 100, corpus.queries(6))[0])
    check("the fingerprint sees the queries", a[1] != datanode.fingerprint(300, 100, corpus.queries(7))[1])
    with tempfile.TemporaryDirectory() as d:
        tsv = Path(d) / "names.tsv"
        tsv.write_text("# header\tserverless.node.stock_shards\nOSS_NODE_STOCK_STORAGE\tserverless.node.stock_storage\n")
        check("no opt-in before the node has the setting", rust_node.stock_shards_env(tsv) == {})
        tsv.write_text(tsv.read_text() + "OSS_NODE_STOCK_SHARDS\tserverless.node.stock_shards\n")
        check("the opt-in once the node has it", rust_node.stock_shards_env(tsv) == {"OSS_NODE_STOCK_SHARDS": "true"})
        check("a missing names file is no opt-in", rust_node.stock_shards_env(Path(d) / "none.tsv") == {})
    env = rust_node.environment("e", "b", "a", "s", "r", 3, 0, {"OSS_NODE_STOCK_SHARDS": "true", "OSS_NODE_ID": "x"})
    check("extra values reach the member", env.get("OSS_NODE_STOCK_SHARDS") == "true")
    check("extra values never replace the bench's own", env["OSS_NODE_ID"] == rust_node.NODE_ID)


def verdict_checks(check):
    def v(results):
        return datanode.verdict(results)[0]

    java = [result("java", 0, 100, 20), result("java", 1, 800, 10), result("java", 2, 300, 60)]
    check("medians, not means", datanode.medians(java, "java") == (300, 20))
    check("undecided without Rust rounds", v(java) is None)
    check("undecided without Java rounds", v([result("rust", 0, 1, 1)]) is None)
    check("Rust at least Java holds", v(java + [result("rust", 0, 300, 20)]) is True)
    check("fewer docs/s does not hold", v(java + [result("rust", 0, 299, 10)]) is False)
    check("a higher p99 does not hold", v(java + [result("rust", 0, 500, 20.1)]) is False)
    check("a differing answer does not hold", v(java + [result("rust", 0, 500, 1, answers="1 differ")]) is False)
    check("failed queries do not hold", v(java + [result("rust", 0, 500, 1, errors=2)]) is False)
    skipped = datanode.Result("rust", 1).skip("down")
    check("a skipped Rust round does not hold", v(java + [result("rust", 0, 500, 1), skipped]) is False)
    why = datanode.verdict(java + [result("rust", 0, 150, 25)])[1]
    check("the verdict names both failures", "indexing 150" in why and "p99 25.0" in why)
    out = datanode.table(java + [skipped], ["h"])
    check("the table has medians and skip reasons", "median" in out and "round 1 rust: not run: down" in out)


def rounds_checks(check, stub):
    server = ThreadingHTTPServer(("127.0.0.1", 0), stub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    addr = f"127.0.0.1:{server.server_address[1]}"
    args = types.SimpleNamespace(
        shards=1, ready_timeout=1, docs=40, batch=20, clients=2, keep=False, rounds=2, warm_rounds=1
    )
    stub.docs, stub.mode = args.docs, "ok"
    bodies, warmup = corpus.queries(6), corpus.queries(2, seed=corpus.WARMUP_SEED)
    quiet = lambda *_, **__: None  # noqa: E731
    try:
        results = datanode.run_rounds(addr, None, args, bodies, warmup, quiet)
        check("warm-up rounds are not counted", [r.round_no for r in results] == [0, 0, 1, 1])
        check("rounds alternate sides", [r.side for r in results] == ["java", "rust", "rust", "java"])
        check(
            "the first counted Java answers are the reference",
            [r.answers for r in results] == ["reference", "equal", "equal", "equal"],
        )
        check("both sides measured", datanode.verdict(results)[0] is not None)
        results = datanode.run_rounds(addr, "no binary", args, bodies, warmup, quiet)
        check(
            "a Rust side that cannot start skips with its reason, Java still runs",
            [r.skipped for r in results if r.side == "rust"] == ["no binary", "no binary"]
            and all(r.skipped is None for r in results if r.side == "java"),
        )
        check("undecided without the Rust side", datanode.verdict(results)[0] is None)
        stub.mode = "bulk_errors"
        r, _ = datanode.measure("rust", 0, addr, args, bodies, warmup, None)
        check("a failing load skips only its side, with the reason", r.skipped and "bulk" in r.skipped)
        stub.mode = "search_500"
        r, _ = datanode.measure("java", 0, addr, args, bodies, warmup, None)
        check("a Java reference with failed queries is refused", r.skipped and "reference" in r.skipped)
    finally:
        server.shutdown()
        server.server_close()


def run(check, stub):
    setting_checks(check)
    verdict_checks(check)
    rounds_checks(check, stub)
