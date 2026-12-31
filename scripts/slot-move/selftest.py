#!/usr/bin/env python3
"""Checks plan.py, the slot move's decisions, with no cluster."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import plan  # noqa: E402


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
    assert plan.abort_step(("owned", "a")) == "done"
    assert plan.abort_step(("frozen", "a", "b")) == "drop"

    # The newest map wins; clusters behind it are caught up.
    best, behind = plan.current({"a": "2;_;0-16383=a>b", "b": "1;_;0-16383=a", "c": None})
    assert best.epoch == 2 and behind == ["b", "c"], (best.text(), behind)
    assert refused(plan.current, {"a": "2;_;0-16383=a", "b": "2;_;0-16383=b"})
    assert refused(plan.current, {"a": None})
    assert plan.write_order({"a": 0, "b": 0, "c": 0, "d": 0}, "a", "c") == ["c", "a", "b", "d"]

    assert plan.kind_of("x", {"x": {}}) == "index"
    assert plan.kind_of("x", {"y": {}}) == "other"
    assert plan.kind_of("x", None) == "gone"
    assert plan.origin_ids("a=http://h:1,b=https://g") == {"a", "b"}
    assert plan.origin_ids("") == set()
    print("selftest: ok")


if __name__ == "__main__":
    main()
