"""A wide slot move in chunks (docs/specs/serverless-clusters AC-50), for
move.py: the span is cut into sub-spans of whole slots, each its own move
with its own record and retire, so each tenant is frozen only while its
own chunk is sealed and landed, not the whole span.

A fresh run takes every chunk's record, writes one epoch in which every
chunk moves, lists the wide span's names once (one catalog walk) and
shares them out by slot, checks each chunk's aliases against the chunk
(an alias whose members fall in two chunks is invisible to the wide
listing), follows every index, then freezes, lands and flips the chunks
one after another, each reading only its own names again (no LIST). A
chunk refused before any freeze calls every chunk off. A run resumed
after any chunk moved on takes the chunks one at a time, each as a plain
move of its span (each listing the catalog again).
"""

import time

import carry
import plan
import record
from common import say

# Entries of a source's open-moves register (the node's MAX_OPEN), and
# those a chunked run leaves free for other moves.
MAX_OPEN = 32
SPARE_OPEN = 2


def spans(lo, hi, width):
    """lo..hi cut into sub-spans of `width` slots, the last shorter."""
    return [(a, min(a + width - 1, hi)) for a in range(lo, hi + 1, width)]


def width_for(lo, hi, asked, free):
    """The chunk width: `asked` slots, widened so the chunks fit in `free`
    open-move entries. Refused with no entry free."""
    if free < 1:
        raise plan.Refused(f"the source's register holds {MAX_OPEN - SPARE_OPEN - free} open "
                           "moves: none is left for a chunk; wait for their retires")
    slots = hi - lo + 1
    return max(asked, -(-slots // free))


def share(names, subs, separator):
    """`names` [(name, kind)] shared out to each sub-move by its slot."""
    out = {id(s): [] for s in subs}
    for name, kind in names:
        slot = plan.slot_of(name, separator)
        for s in subs:
            if s.lo <= slot <= s.hi:
                out[id(s)].append((name, kind))
                break
    return [out[id(s)] for s in subs]


def run(make, lo, hi, to, asked):
    """Moves lo..hi to `to` in chunks of `asked` slots; `make(lo, hi)`
    builds a plain move of a span."""
    wide = make(lo, hi)
    current = wide.read_won()
    try:
        where = plan.state(current, lo, hi)
    except plan.Refused:
        # Some chunk moved on while others did not: a run stopped midway.
        return resume(make, wide, lo, hi, to)
    if plan.step(where, to) != "start":
        return resume(make, wide, lo, hi, to)
    source = where[1]
    held = record.open_moves(wide, source)
    # A run stopped after taking its chunks and before the start: the same
    # chunks are taken again.
    taken = own_chunks(held, lo, hi, to)
    if taken:
        cuts = taken
    else:
        free = MAX_OPEN - SPARE_OPEN - len(held)
        cuts = spans(lo, hi, width_for(lo, hi, asked, free))
    subs = [make(a, b) for a, b in cuts]
    say(f"slots {lo}-{hi} move in {len(subs)} chunks")
    record.check_not_back(wide)
    for s in subs:
        record.take(s, source)
    start = current
    for s in subs:
        start = plan.with_span(start, s.lo, s.hi, source, to)
    start.epoch = current.epoch + 1
    wide.write(start, source)
    try:
        follow(wide, subs, source, start.epoch)
    except plan.Refused as e:
        say(f"refused before any freeze ({e}); calling every chunk off")
        for s in subs:
            s.abort()
        raise
    for n, s in enumerate(subs):
        say(f"chunk {n + 1} of {len(subs)}: slots {s.lo}-{s.hi}, {len(s.known)} names")
        s.settled = True
        began = time.monotonic()
        s.run()
        say(f"chunk {n + 1} moved in {time.monotonic() - began:.1f} s")


def follow(wide, subs, source, epoch):
    """Lists the wide span once, checks each chunk's aliases against the
    chunk, and follows every index: each chunk then knows its names."""
    names = wide.names(source, epoch)
    parts = share(names, subs, wide.separator)
    for s, part in zip(subs, parts):
        s.separator, s.pages = wide.separator, wide.pages
        s.known = [name for name, _ in part]
        if s.known:
            carry.check_span(s, s.kinds(source, epoch))
    wide.follow(source, epoch, names)
    for s, part in zip(subs, parts):
        s.followed = {name for name, kind in part if kind == "index"}


def own_chunks(held, lo, hi, to):
    """The spans of open moves to `to` inside lo..hi, in order, when they
    cut it whole; Refused when some do and they do not."""
    inside = sorted((m["lo"], m["hi"]) for m in held
                    if m.get("target") == to and lo <= m.get("lo", -1) and m.get("hi", -1) <= hi)
    if not inside:
        return []
    edges = [lo] + [b + 1 for _, b in inside]
    if [a for a, _ in inside] != edges[:-1] or inside[-1][1] != hi:
        raise plan.Refused(f"open moves {inside} cut slots {lo}-{hi} only in part: "
                           "go on with each as its own move")
    return inside


def abort(make, lo, hi, to):
    """Calls off every chunk of a chunked move still open, each by its
    record; chunks already flipped stay with the target."""
    wide = make(lo, hi)
    current = wide.read_won()
    sources = {r.owner for r in current.ranges
               if r.target == to and r.hi >= lo and r.lo <= hi}
    for source in sources:
        for a, b in sorted((m["lo"], m["hi"]) for m in record.open_moves(wide, source)
                           if m.get("target") == to and lo <= m.get("lo", -1)
                           and m.get("hi", -1) <= hi and m.get("step") not in record.PAST_FLIP):
            say(f"chunk {a}-{b}: calling it off")
            make(a, b).abort()


def resume(make, wide, lo, hi, to):
    """A chunked move some chunk of which moved on: each chunk not yet
    flipped, found from its record on the source, goes on as a plain move
    of its span, in order. The map keeps no chunk edges (ranges standing
    alike merge), the records do."""
    current = wide.read_won()
    sources = {r.owner for r in current.ranges
               if r.target == to and r.hi >= lo and r.lo <= hi}
    left = []
    for source in sources:
        left += [(m["lo"], m["hi"]) for m in record.open_moves(wide, source)
                 if m.get("target") == to and lo <= m.get("lo", -1) and m.get("hi", -1) <= hi
                 and m.get("step") not in record.PAST_FLIP]
    if not left and sources:
        raise plan.Refused(f"slots in {lo}-{hi} move to [{to}] with no open record of a chunk "
                           "inside the span: run each moving range as its own move")
    for a, b in sorted(left):
        say(f"chunk {a}-{b}: going on as a move of its own")
        make(a, b).run()
    done = plan.state(wide.read_won(), lo, hi)
    if plan.step(done, to) != "done":
        raise plan.Refused(f"slots {lo}-{hi} stand {done} after every open chunk went on")
