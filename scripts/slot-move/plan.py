"""The decisions of a slot move (docs/specs/serverless-clusters AC-35):
slot map text in and out, which step a move is at, and the next map.
Pure: no calls. move.py makes the calls.

A map reads `<epoch>;<separator>;<range>;...`, each range
`<lo>-<hi>=<owner>[><target>[!]][@<gained millis>]`.
"""

SLOTS = 16384


class Refused(Exception):
    """A move that cannot go on as asked, in words."""


class Range:
    __slots__ = ("lo", "hi", "owner", "target", "frozen", "gained")

    def __init__(self, lo, hi, owner, target=None, frozen=False, gained=None):
        self.lo, self.hi = lo, hi
        self.owner, self.target, self.frozen, self.gained = owner, target, frozen, gained

    def place(self):
        return (self.owner, self.target, self.frozen, self.gained)

    def text(self):
        out = f"{self.lo}-{self.hi}={self.owner}"
        if self.target is not None:
            out += f">{self.target}" + ("!" if self.frozen else "")
        if self.gained is not None:
            out += f"@{self.gained}"
        return out


class Map:
    __slots__ = ("epoch", "separator", "ranges")

    def __init__(self, epoch, separator, ranges):
        self.epoch, self.separator, self.ranges = epoch, separator, ranges

    def text(self):
        return ";".join([str(self.epoch), self.separator] + [r.text() for r in self.ranges])


def parse(text):
    """The map `text` holds; Refused when it does not read."""
    parts = text.split(";")
    if len(parts) < 3 or not parts[0].isdigit():
        raise Refused(f"slot map [{text}] does not read")
    ranges = []
    for part in parts[2:]:
        span, eq, place = part.partition("=")
        lo, dash, hi = span.partition("-")
        if not (eq and dash and lo.isdigit() and hi.isdigit()):
            raise Refused(f"range [{part}] does not read")
        place, at, gained = place.partition("@")
        if at and not gained.isdigit():
            raise Refused(f"range [{part}] has a gained time that does not read")
        owner, gt, target = place.partition(">")
        frozen = gt and target.endswith("!")
        target = target[:-1] if frozen else target
        if not owner or (gt and not target):
            raise Refused(f"range [{part}] does not read")
        ranges.append(Range(int(lo), int(hi), owner, target if gt else None,
                            bool(frozen), int(gained) if at else None))
    return Map(int(parts[0]), parts[1], ranges)


def span(text):
    """`lo-hi` as a pair of slots."""
    lo, dash, hi = text.partition("-")
    if not (dash and lo.isdigit() and hi.isdigit()) or int(lo) > int(hi) or int(hi) >= SLOTS:
        raise Refused(f"--slots [{text}] must read lo-hi, lo <= hi < {SLOTS}")
    return int(lo), int(hi)


def state(slot_map, lo, hi):
    """Where the slots lo..hi stand: one of ("owned", owner),
    ("moving", owner, target), ("frozen", owner, target); Refused when the
    span's slots do not all stand the same way."""
    seen = set()
    covered = 0
    for r in slot_map.ranges:
        if r.hi < lo or r.lo > hi:
            continue
        covered += min(r.hi, hi) - max(r.lo, lo) + 1
        if r.target is None:
            seen.add(("owned", r.owner))
        else:
            seen.add(("frozen" if r.frozen else "moving", r.owner, r.target))
    if covered != hi - lo + 1:
        raise Refused(f"the map does not place every slot of {lo}-{hi}")
    if len(seen) != 1:
        raise Refused(f"slots {lo}-{hi} do not all stand the same way: {sorted(seen)}")
    return seen.pop()


def with_span(slot_map, lo, hi, owner, target=None, frozen=False, gained=None):
    """The next map: the epoch one up, slots lo..hi placed as given and
    every other slot as it was, gained times kept outside the span and
    inside it while the owner stays; adjacent ranges placed alike merged."""
    out = []
    for r in slot_map.ranges:
        if r.hi < lo or r.lo > hi:
            out.append(Range(r.lo, r.hi, *r.place()))
            continue
        if r.lo < lo:
            out.append(Range(r.lo, lo - 1, *r.place()))
        keep = r.gained if (r.owner == owner and gained is None) else gained
        out.append(Range(max(r.lo, lo), min(r.hi, hi), owner, target, frozen, keep))
        if r.hi > hi:
            out.append(Range(hi + 1, r.hi, *r.place()))
    out.sort(key=lambda r: r.lo)
    merged = []
    for r in out:
        if merged and merged[-1].hi + 1 == r.lo and merged[-1].place() == r.place():
            merged[-1].hi = r.hi
        else:
            merged.append(r)
    return Map(slot_map.epoch + 1, slot_map.separator, merged)


def latest_gained(slot_map):
    return max((r.gained for r in slot_map.ranges if r.gained is not None), default=0)


def designated(clusters):
    """The cluster every new epoch is written to first: the lowest id
    `--cluster` names, compared as text (each run checks the clusters'
    origins name the same ids).
    Its judge lets one map stand at an epoch, so a run that writes there
    first never leaves two maps at one epoch across the clusters."""
    return min(clusters)


def current(texts):
    """The map a move goes on from, among each cluster's `texts`
    ({cluster: text or None}): the one with the highest epoch, and the
    clusters that hold an older one, the designated cluster first. Refused
    when no cluster holds a map or two hold different maps at one epoch."""
    held = {c: parse(t) for c, t in texts.items() if t}
    if not held:
        raise Refused("no cluster holds a slot map")
    top = max(m.epoch for m in held.values())
    tops = {held[c].text() for c in held if held[c].epoch == top}
    if len(tops) != 1:
        raise Refused(f"clusters hold different maps at epoch {top}: {sorted(tops)}")
    best = parse(tops.pop())
    first = designated(texts)
    behind = sorted((c for c in texts if c not in held or held[c].epoch < top),
                    key=lambda c: (c != first, c))
    return best, behind


def write_order(clusters, source, target):
    """The order a new epoch is written: the designated cluster, the
    target, the source, the rest."""
    first = designated(clusters)
    then = [c for c in (target, source) if c != first]
    rest = sorted(c for c in clusters if c not in (first, source, target))
    return [first] + then + rest


def step(where, to):
    """What a move of a span standing `where` to cluster `to` does next:
    "start", "follow", "land" or "done"; Refused for a span moving
    elsewhere or already owned by `to` mid-move."""
    if where[0] == "owned":
        return "done" if where[1] == to else "start"
    if where[2] != to:
        raise Refused(f"the slots move to [{where[2]}], not [{to}]: call that move off first")
    return "follow" if where[0] == "moving" else "land"


def progress(where, to):
    """How far a move to `to` stands, rising with each step: 0 owned
    elsewhere, 1 moving, 2 frozen, 3 owned by `to`."""
    if where[0] == "owned":
        return 3 if where[1] == to else 0
    return 1 if where[0] == "moving" else 2


def abort_progress(where):
    """How far calling a move off stands, rising with each step: 0 frozen,
    1 moving, 2 owned."""
    return {"frozen": 0, "moving": 1, "owned": 2}[where[0]]


def abort_step(where):
    """What calling a move off does next from `where`: "drop" (copies on
    the target, then seals lifted and the map thawed when frozen) or
    "done" for a span no move holds."""
    return "done" if where[0] == "owned" else "drop"


def origin_ids(text):
    """The cluster ids `serverless.clusters.origins` names (`id=origin,...`)."""
    return {part.partition("=")[0] for part in text.split(",") if part}


BACKING_PREFIX = ".ds-"


def tenant_key(name, separator):
    """A name's tenant key, as the server's `tenant_key`: a data stream's
    backing index `.ds-<stream>-<digits>` takes its stream's, then the
    prefix before `separator` (the whole name without one)."""
    if name.startswith(BACKING_PREFIX):
        stream, _, generation = name[len(BACKING_PREFIX):].rpartition("-")
        if stream and generation.isdigit() and generation.isascii():
            name = stream
    if not separator:
        return name
    key, found, _ = name.partition(separator)
    return key if found and key else name


def slot_of(name, separator):
    """A name's slot: FNV-1a (64 bits) of its tenant key, modulo 16,384."""
    h = 0xcbf29ce484222325
    for b in tenant_key(name, separator).encode():
        h = ((h ^ b) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return h & 16383


def kind_of(name, settings_answer):
    """What a listed name is, from the source's `GET /<name>/_settings`
    answer (None for 404): "index", "other" when it names other indices,
    or "gone"; the caller asks whether a gone name is an alias or a data
    stream."""
    if settings_answer is None:
        return "gone"
    return "index" if list(settings_answer) == [name] else "other"
