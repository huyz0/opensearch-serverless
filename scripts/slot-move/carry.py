"""Aliases and data streams across a slot move (docs/specs/serverless-clusters
AC-43), for move.py: which a span may carry, and the target's copies."""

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

    def named_by(name):
        answer = move.ask(src, "GET", f"/{q(name)}/_alias", ok=(200, 404))
        aliases = ((answer or {}).get(name) or {}).get("aliases") or {}
        return [f"{a} (naming {name})" for a in aliases if not inside(a)]
    for found in move.each([name for name, kind in names if kind == "index"], named_by):
        outside += found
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
    templates = [t.get("index_template", {}) for t in (answer or {}).get("index_templates", [])]
    bare = [s for s in streams if not streams_template(s, templates)]
    if bare:
        raise plan.Refused(f"[{move.to}] has no data stream template for {bare}: "
                           "add one there, or run again with --abort")


def simple_match(pattern, name):
    """OpenSearch's simple match: `*` matches any run, nothing else is
    special."""
    parts = pattern.split("*")
    if len(parts) == 1:
        return name == pattern
    if not (name.startswith(parts[0]) and name.endswith(parts[-1])
            and len(name) >= len(parts[0]) + len(parts[-1])):
        return False
    at = len(parts[0])
    end = len(name) - len(parts[-1])
    for part in parts[1:-1]:
        found = name.find(part, at, end)
        if found < 0:
            return False
        at = found + len(part)
    return True


def streams_template(name, templates):
    """Whether the template a create of `name` would take, the matching one
    of highest priority, makes a data stream."""
    matching = [t for t in templates
                if any(simple_match(p, name) for p in t.get("index_patterns", []))]
    if not matching:
        return False
    best = max(matching, key=lambda t: t.get("priority") or 0)
    return "data_stream" in best


def carry(move, names):
    """Has the target copy each alias and data stream of the span, once
    every index landed and before the flip."""
    tgt = move.clusters[move.to]
    streams = {name for name, kind in names if kind == "stream"}
    names = carried(names)
    left = []
    for name in names:
        answer = move.ask(tgt, "POST", f"/_serverless/slot_moves/_carry?name={q(name)}"
                                       f"&remote={q(move.remote)}", timeout=LONG)
        if not answer.get("carried"):
            if name in streams:
                # Its backing indices would land with no stream naming them.
                raise plan.Refused(f"data stream [{name}] was not carried; "
                                   "call the move off with --abort")
            left.append(name)
    if names:
        say(f"carried {len(names) - len(left)} aliases and data streams")
    if left:
        # Never published, or naming only deleted indices.
        say(f"not carried, standing for nothing at the source: {left}")


def drop(move, names):
    """Deletes the target's copies of the span's aliases and data streams,
    before its copies of the indices they name."""
    tgt = move.clusters[move.to]
    for name in carried(names):
        move.ask(tgt, "POST", f"/_serverless/slot_moves/_carry?name={q(name)}&drop=true",
                 timeout=LONG)
