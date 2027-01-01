"""Aliases and data streams across a slot move (docs/specs/serverless-clusters
AC-43), for move.py: which a span may carry, and the target's copies."""

import fnmatch

import plan
from common import LONG, q, say


def carried(names):
    """The aliases and data streams among a listing's `(name, kind)`."""
    return [name for name, kind in names if kind in ("alias", "stream", "other")]


def check_span(move, source, names):
    """Refuses a span whose aliases reach outside it: an alias or data
    stream in the span naming a member outside it, or an index in the span
    named by an alias outside it. Either would split what a search through
    the alias returns."""
    src = move.clusters[source]
    inside = lambda name: move.lo <= plan.slot_of(name, move.separator) <= move.hi
    outside = []
    for name in carried(names):
        outside += [f"{m} (of {name})" for m in move.members.get(name, []) if not inside(m)]
    for name, kind in names:
        if kind != "index":
            continue
        answer = move.ask(src, "GET", f"/{q(name)}/_alias", ok=(200, 404))
        aliases = ((answer or {}).get(name) or {}).get("aliases") or {}
        outside += [f"{a} (naming {name})" for a in aliases if not inside(a)]
    if outside:
        raise plan.Refused(f"aliases reach outside slots {move.lo}-{move.hi}: {sorted(outside)}; "
                           "change them, or run again with --abort")


def check_templates(move, names):
    """Refuses a data stream the target has no data stream template for:
    its next rollover there would have none."""
    streams = [name for name, kind in names if kind == "stream"]
    if not streams:
        return
    answer = move.ask(move.clusters[move.to], "GET", "/_index_template")
    patterns = [p for t in (answer or {}).get("index_templates", [])
                if "data_stream" in t.get("index_template", {})
                for p in t["index_template"].get("index_patterns", [])]
    bare = [s for s in streams if not any(fnmatch.fnmatchcase(s, p) for p in patterns)]
    if bare:
        raise plan.Refused(f"[{move.to}] has no data stream template for {bare}: "
                           "add one there, or run again with --abort")


def carry(move, names):
    """Has the target copy each alias and data stream of the span, once
    every index landed and before the flip."""
    tgt = move.clusters[move.to]
    names = carried(names)
    for name in names:
        move.ask(tgt, "POST", f"/_serverless/slot_moves/_carry?name={q(name)}"
                              f"&remote={q(move.remote)}", timeout=LONG)
    if names:
        say(f"carried {len(names)} aliases and data streams")


def drop(move, names):
    """Deletes the target's copies of the span's aliases and data streams,
    before its copies of the indices they name."""
    tgt = move.clusters[move.to]
    for name in carried(names):
        move.ask(tgt, "POST", f"/_serverless/slot_moves/_carry?name={q(name)}&drop=true",
                 timeout=LONG)
