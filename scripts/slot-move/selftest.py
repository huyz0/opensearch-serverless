#!/usr/bin/env python3
"""Checks plan.py, the slot move's decisions, with no cluster."""

import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import carry  # noqa: E402
import move  # noqa: E402
import plan  # noqa: E402
import record  # noqa: E402


class FakeCluster:
    """A cluster whose map register judges as the server's does: the same
    text stands, a new one only at a higher epoch."""

    def __init__(self, cid, ids, text):
        self.id, self.text = cid, text
        self.origins = ",".join(f"{c}=http://{c}" for c in ids)

    def settings(self):
        return {move.SELF_KEY: self.id, move.ORIGINS_KEY: self.origins,
                move.SLOTS_KEY: self.text}, 0

    def call(self, method, path, body=None, timeout=120):
        assert (method, path) == ("PUT", "/_cluster/settings"), (method, path)
        text = body["persistent"][move.SLOTS_KEY]
        if text != self.text and self.text and plan.parse(text).epoch <= plan.parse(self.text).epoch:
            return 400, {"error": "the epoch must rise"}
        self.text = text
        return 200, {}


def racing_runs_leave_one_map_an_epoch():
    """Run one stopped after writing its epoch to the designated cluster
    alone; a second run over another span loses there and writes nowhere,
    then goes on from the first run's map."""
    ids = ("a", "b", "c")
    start = "1;_;0-16383=a"
    clusters = {c: FakeCluster(c, ids, start) for c in ids}
    first = move.Move(clusters, 0, 99, "b", "r", 10, settle=0)
    second = move.Move(clusters, 200, 299, "c", "r", 10, settle=0)
    old = first.read()
    assert second.read().text() == old.text()
    mine = plan.with_span(old, 0, 99, "a", "b")
    first.put_map("a", mine)
    theirs = plan.with_span(old, 200, 299, "a", "c")
    try:
        second.write(theirs, "a")
        raise AssertionError("the second run's write stood")
    except move.Lost:
        pass
    assert [clusters[c].text for c in ids] == [mine.text(), start, start], \
        [clusters[c].text for c in ids]
    # Read again, every cluster holds the first run's map, and the second
    # run's next epoch is built on it.
    now = second.read()
    assert now.text() == mine.text() and {c.text for c in clusters.values()} == {mine.text()}
    second.write(plan.with_span(now, 200, 299, "a", "c"), "a")
    texts = {c.text for c in clusters.values()}
    assert texts == {"3;_;0-99=a>b;100-199=a;200-299=a>c;300-16383=a"}, texts
    # A write stalled past a later epoch that went through the designated
    # cluster is lost on any cluster, not refused.
    try:
        first.put_map("b", mine)
        raise AssertionError("a stale epoch stood")
    except move.Lost:
        pass


def a_lost_step_is_asked_again_unless_the_span_went_back():
    """`run` reads again after a loss, forgets its freeze time, and ends
    refused when another run sent the span back."""
    ids = ("a", "b")
    clusters = {c: FakeCluster(c, ids, "1;_;0-16383=a") for c in ids}
    run = move.Move(clusters, 0, 99, "b", "r", 10, settle=0)
    move.POLL = 0
    seen = []

    def once():
        seen.append(run.frozen_at)
        if len(seen) == 1:
            run.frozen_at = 5
            raise move.Lost("another run")
        return True
    run.run_once = once
    run.run()
    assert seen == [None, None] and run.losses == 1, (seen, run.losses)
    # Frozen in this run, then found moving again: called off meanwhile.
    run.reached = plan.progress(("frozen", "a", "b"), "b")
    clusters["a"].text = clusters["b"].text = "2;_;0-99=a>b;100-16383=a"
    try:
        move.Move.run_once(run)
        raise AssertionError("a span sent back was moved again")
    except plan.Refused as e:
        assert "went back" in str(e), e


def workers_keep_order_and_stop_at_a_refusal():
    run = move.Move({}, 0, 99, "b", "r", 10, settle=0, workers=4)
    assert run.each(range(20), lambda n: n * n) == [n * n for n in range(20)]
    started = []

    def work(n):
        started.append(n)
        if n == 3:
            raise plan.Refused("three")
        time.sleep(0.01)
        return n
    assert refused(run.each, range(200), work)
    # Calls not yet started when the refusal came are never asked.
    assert len(started) < 200, len(started)
    one = move.Move({}, 0, 99, "b", "r", 10, settle=0, workers=1)
    assert one.each([2, 1], str) == ["2", "1"]


def a_busy_node_is_asked_again_after_a_growing_wait():
    run = move.Move({}, 0, 99, "b", "r", 10, settle=0)
    waits, answers = [], [(None, (429, "busy"))] * 3 + [("ok", None)]
    run.stopping.wait = lambda seconds: waits.append(seconds) or False
    real = move.random.uniform
    move.random.uniform = lambda lo, hi: hi
    try:
        assert run.retry("x", lambda: answers.pop(0)) == "ok"
    finally:
        move.random.uniform = real
    first = move.BUSY_FIRST_WAIT
    assert waits == [first, first * 2, first * 4], waits
    # A refusal no retry can admit ends the call at once.
    whole = (None, (429, {"error": {"durability": "PERMANENT"}}))
    assert refused(run.retry, "x", lambda: whole)
    # A worker refused stops the others waiting to ask again.
    stopped = move.Move({}, 0, 99, "b", "r", 10, settle=0)
    stopped.stopping.set()
    began = time.monotonic()
    assert refused(stopped.retry, "x", lambda: (None, (503, "later")))
    assert time.monotonic() - began < 1


def refused(fn, *args):
    try:
        fn(*args)
    except plan.Refused:
        return True
    return False


def main():
    m = plan.parse("3;_;0-5000=a@17;5001-16383=b")
    assert m.text() == "3;_;0-5000=a@17;5001-16383=b", m.text()
    assert plan.parse("4;-;0-16383=a>b!").ranges[0].frozen
    assert plan.parse("4;-;0-16383=a>b").ranges[0].target == "b"
    for bad in ("x;_;0-1=a", "1;_", "1;_;0-1", "1;_;0-1=a@x", "1;_;0-1=a>", "1;_;a-1=a"):
        assert refused(plan.parse, bad), bad

    assert plan.span("0-16383") == (0, 16383)
    for bad in ("5-4", "0-16384", "1", "a-b"):
        assert refused(plan.span, bad), bad

    # A span inside one range is split out; the owner's gained time stays.
    moving = plan.with_span(m, 100, 200, "a", "b")
    assert moving.text() == "4;_;0-99=a@17;100-200=a>b@17;201-5000=a@17;5001-16383=b", moving.text()
    assert plan.state(moving, 100, 200) == ("moving", "a", "b")
    assert plan.step(plan.state(moving, 100, 200), "b") == "follow"
    frozen = plan.with_span(moving, 100, 200, "a", "b", True)
    assert plan.state(frozen, 100, 200) == ("frozen", "a", "b")
    assert plan.step(plan.state(frozen, 100, 200), "b") == "land"
    flipped = plan.with_span(frozen, 100, 200, "b", gained=99)
    assert flipped.text() == "6;_;0-99=a@17;100-200=b@99;201-5000=a@17;5001-16383=b", flipped.text()
    assert plan.step(plan.state(flipped, 100, 200), "b") == "done"
    assert plan.latest_gained(flipped) == 99
    # Called off, the span goes back and merges with its neighbours.
    back = plan.with_span(moving, 100, 200, "a")
    assert back.text() == "5;_;0-5000=a@17;5001-16383=b", back.text()
    # A span crossing two ranges placed differently stands no single way.
    assert refused(plan.state, m, 4000, 6000)
    assert refused(plan.state, plan.parse("1;_;0-10=a"), 0, 20)
    # A span moving elsewhere is not this move's.
    assert refused(plan.step, ("moving", "a", "c"), "b")
    assert plan.step(("owned", "a"), "b") == "start"
    # Each step raises how far a move, or calling it off, stands.
    ranks = [plan.progress(w, "b") for w in
             (("owned", "a"), ("moving", "a", "b"), ("frozen", "a", "b"), ("owned", "b"))]
    assert ranks == [0, 1, 2, 3], ranks
    ranks = [plan.abort_progress(w) for w in
             (("frozen", "a", "b"), ("moving", "a", "b"), ("owned", "a"))]
    assert ranks == [0, 1, 2], ranks
    assert plan.abort_step(("owned", "a")) == "done"
    assert plan.abort_step(("frozen", "a", "b")) == "drop"

    # The newest map wins; clusters behind it are caught up.
    best, behind = plan.current({"a": "2;_;0-16383=a>b", "b": "1;_;0-16383=a", "c": None})
    assert best.epoch == 2 and behind == ["b", "c"], (best.text(), behind)
    # The designated cluster, the lowest id, is caught up first.
    best, behind = plan.current({"a": None, "b": "2;_;0-16383=b", "c": "1;_;0-16383=b"})
    assert behind == ["a", "c"], behind
    assert refused(plan.current, {"a": "2;_;0-16383=a", "b": "2;_;0-16383=b"})
    assert refused(plan.current, {"a": None})
    # The designated cluster first, then the target, the source, the rest.
    assert plan.write_order({"a": 0, "b": 0, "c": 0, "d": 0}, "a", "c") == ["a", "c", "b", "d"]
    assert plan.write_order({"a": 0, "b": 0, "c": 0, "d": 0}, "b", "d") == ["a", "d", "b", "c"]
    assert plan.write_order({"a": 0, "b": 0, "c": 0}, "b", "a") == ["a", "b", "c"]
    assert plan.designated({"b": 0, "a": 0}) == "a"

    # The server's slot of a name, a backing index with its stream's.
    assert plan.slot_of("tenant-42_x", "_") == 3554
    assert plan.slot_of(".ds-tenant-42_logs-000001", "_") == 3554
    assert plan.tenant_key(".ds-logs-x", "_") == ".ds-logs-x"
    assert plan.tenant_key("acme", "_") == "acme"
    assert plan.tenant_key("_x", "_") == "_x"
    # Chunks: whole slots, widened to fit the free register entries.
    import chunks
    assert chunks.spans(0, 9, 4) == [(0, 3), (4, 7), (8, 9)]
    assert chunks.width_for(0, 99, 10, 30) == 10
    assert chunks.width_for(0, 99, 1, 30) == 4
    try:
        chunks.width_for(0, 9, 1, 0)
        raise AssertionError("no free entry refused")
    except plan.Refused:
        pass
    class Sub:
        def __init__(self, lo, hi):
            self.lo, self.hi = lo, hi
    subs = [Sub(7000, 8999), Sub(9000, 12999)]
    assert chunks.share([("acme_x", "index"), ("globex_x", "index"), ("acme_all", "alias")],
                        subs, "_") == [[("acme_x", "index"), ("acme_all", "alias")],
                                       [("globex_x", "index")]]
    found = [("a", {"lo": 0, "hi": 4, "target": "b", "step": "moving"}),
             ("a", {"lo": 5, "hi": 9, "target": "b", "step": "moving"})]
    assert chunks.own_chunks(found, 0, 9) == [(0, 4), (5, 9)]
    # A chunk on its way elsewhere is not one this run takes again.
    assert chunks.own_chunks([("a", dict(found[0][1], step="calling_off"))], 0, 9) == []
    assert chunks.own_chunks([], 0, 9) == []
    try:
        chunks.own_chunks(found[:1], 0, 9)
        raise AssertionError("a part cut refused")
    except plan.Refused:
        pass
    # The wait after a map covers the age bound, or twice a slow poll.
    assert move.fence_seconds(10, 30) == 30
    assert move.fence_seconds(60, 30) == 125
    # The span check refuses what the listing shows outside the span.
    span = move.Move({}, 0, 99, "b", "r", 10, settle=0)
    span.outside = {"t_all": [], "t_x": ["u_alias"], "t_logs": ["u_x"]}
    listed = [("t_all", "alias"), ("t_x", "index"), ("t_logs", "stream")]
    assert carry.carried(listed + [("t_gone", "gone")]) == ["t_all", "t_logs"]
    try:
        carry.check_span(span, listed)
        raise AssertionError("a span reaching outside was moved")
    except plan.Refused as e:
        assert "u_alias (naming t_x)" in str(e) and "u_x (of t_logs)" in str(e), e
    carry.check_span(span, [("t_all", "alias")])
    assert carry.simple_match("logs-*", "logs-a") and not carry.simple_match("logs-?", "logs-a")
    assert carry.simple_match("*-a*b", "x-ayb") and not carry.simple_match("a*a", "a")
    low = {"index_patterns": ["t-*"], "priority": 1, "data_stream": {}}
    high = {"index_patterns": ["t-1*"], "priority": 9}
    assert carry.streams_template("t-2", [low, high])
    assert not carry.streams_template("t-1", [low, high])
    assert not carry.streams_template("u", [low])
    assert plan.origin_ids("a=http://h:1,b=https://g") == {"a", "b"}
    assert plan.origin_ids("") == set()
    # A record left behind by a stopped run follows the map to its end.
    assert record.rest_of("moving", "flipped") == ["frozen", "flipped"]
    assert record.rest_of("calling_off", "flipped") == ["flipped"]
    assert record.rest_of("retiring", "flipped") == []
    assert record.rest_of("frozen", "called_off") == ["calling_off", "called_off"]
    assert record.rest_of("flipped", "called_off") == []
    workers_keep_order_and_stop_at_a_refusal()
    a_busy_node_is_asked_again_after_a_growing_wait()
    racing_runs_leave_one_map_an_epoch()
    a_lost_step_is_asked_again_unless_the_span_went_back()
    print("selftest: ok")


if __name__ == "__main__":
    main()
