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
from common import Lost, say
from record import RECORD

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
    while True:
        try:
            return run_once(make, wide, lo, hi, to, asked)
        except Lost as e:
            # Another run's map stands: read again; the chunks this run
            # took are taken again from their records.
            try:
                wide.lost(e)
            except plan.Refused:
                taken = [(m["lo"], m["hi"]) for _, m in records(wide, lo, hi, to)
                         if m.get("step") == "moving"]
                call_off(make, taken, "the map kept changing")
                raise


def run_once(make, wide, lo, hi, to, asked):
    current = wide.read_won()
    try:
        where = plan.state(current, lo, hi)
    except plan.Refused:
        # Some chunk moved on while others did not: a run stopped midway.
        return resume(make, wide, lo, hi, to, asked)
    if plan.step(where, to) != "start":
        return resume(make, wide, lo, hi, to, asked)
    source = where[1]
    found = records(wide, lo, hi, to)
    if any(m.get("step") not in ("moving", *record.PAST_FLIP) for _, m in found):
        # A chunk being called off, or frozen by a run stopped midway.
        return resume(make, wide, lo, hi, to, asked)
    # A run stopped after taking its chunks and before the start: the same
    # chunks are taken again.
    cuts = own_chunks(found, lo, hi)
    if not cuts:
        free = MAX_OPEN - SPARE_OPEN - held(wide, source)
        cuts = spans(lo, hi, width_for(lo, hi, asked, free))
    subs = [make(a, b) for a, b in cuts]
    say(f"slots {lo}-{hi} move in {len(subs)} chunks")
    record.check_not_back(wide)
    try:
        for s in subs:
            record.take(s, source)
        start = plan.with_span(current, lo, hi, source, to)
        wide.write(start, source)
    except plan.Refused as e:
        call_off(make, cuts, f"refused before the start ({e})")
        raise
    try:
        follow(wide, subs, source, start.epoch)
    except plan.Refused as e:
        call_off(make, cuts, f"refused before any freeze ({e})")
        raise
    for n, s in enumerate(subs):
        say(f"chunk {n + 1} of {len(subs)}: slots {s.lo}-{s.hi}, {len(s.known)} names")
        s.settled = True
        began = time.monotonic()
        s.run()
        say(f"chunk {n + 1} moved in {time.monotonic() - began:.1f} s")


def call_off(make, cuts, why):
    """Calls off each chunk, each by a run of its own that takes its
    record; a chunk that cannot be is named, and the rest still go."""
    say(f"{why}; calling every chunk off")
    for a, b in cuts:
        try:
            make(a, b).abort()
        except (plan.Refused, Lost) as e:
            say(f"chunk {a}-{b} not called off ({e}): run again with --abort")


def held(wide, source):
    """Entries the source's open-moves register holds, as the node counts
    them: ended moves kept until acknowledged count too."""
    def read():
        status, answer = wide.clusters[source].call("GET", RECORD)
        if status == 200:
            return len((answer or {}).get("moves", [])), None
        return None, (status, answer)
    return wide.retry(f"[{source}] GET {RECORD}", read)


def records(wide, lo, hi, to):
    """[(cluster, entry)] of the open moves to `to` inside lo..hi, looked
    for on every cluster but the target (the map keeps no chunk edges, and
    no longer names the source of a chunk flipped last)."""
    out = []
    for cid in sorted(wide.clusters):
        if cid == to:
            continue
        out += [(cid, m) for m in record.open_moves(wide, cid)
                if m.get("target") == to and lo <= m.get("lo", -1) and m.get("hi", -1) <= hi]
    return out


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


def own_chunks(found, lo, hi):
    """The spans of moves taken and not yet started ("moving" records)
    inside lo..hi, in order, when they cut it whole; Refused when some do
    and they do not."""
    inside = sorted((m["lo"], m["hi"]) for _, m in found if m.get("step") == "moving")
    if not inside:
        return []
    edges = [lo] + [b + 1 for _, b in inside]
    if [a for a, _ in inside] != edges[:-1] or inside[-1][1] != hi:
        raise plan.Refused(f"open moves {inside} cut slots {lo}-{hi} only in part: "
                           "go on with each as its own move, or --abort")
    return inside


def abort(make, lo, hi, to):
    """Calls off every chunk of a chunked move still open, each by its
    record; chunks already flipped stay with the target."""
    wide = make(lo, hi)
    open_ = [(m["lo"], m["hi"]) for _, m in records(wide, lo, hi, to)
             if m.get("step") not in record.PAST_FLIP]
    call_off(make, sorted(open_), f"slots {lo}-{hi} called off")


def resume(make, wide, lo, hi, to, asked):
    """A chunked move stopped midway: each chunk still open, found from its
    record, goes on as a plain move of its span (one being called off is
    called off, and the run then stops, as a plain move refuses one); then
    any range of the span its owner still holds, no move open on it, is
    moved in chunks afresh."""
    called = False
    for _, m in sorted(records(wide, lo, hi, to), key=lambda e: e[1]["lo"]):
        a, b = m["lo"], m["hi"]
        if m.get("step") in record.PAST_FLIP:
            continue
        elif m.get("step") == "calling_off":
            say(f"chunk {a}-{b}: calling it off, as a run before began to")
            make(a, b).abort()
            called = True
        else:
            say(f"chunk {a}-{b}: going on as a move of its own")
            make(a, b).run()
    if called:
        raise plan.Refused("chunks a run began to call off are called off: run again to move")
    current = wide.read_won()
    for r in current.ranges:
        if r.hi < lo or r.lo > hi or r.owner == to:
            continue
        if r.target is not None:
            raise plan.Refused(f"slots {max(r.lo, lo)}-{min(r.hi, hi)} move to [{r.target}] "
                               "with no open record of this run's: go on with it as its own move")
        run(make, max(r.lo, lo), min(r.hi, hi), to, asked)
