"""The member's store requests, counted per phase of `rig_compare.py --count`.

The member's bucket is a RustFS bucket behind the bench's counting proxy
(scripts/stock-rig/bench: `rustfs.py`, `s3count.py`), so every request it
sends its store is counted by kind where the bucket sees it. `Meter.phase`
snapshots the counts around one phase of the comparison; `Meter.idle`
counts a quiet window of the same length so a phase's count can be read
net of the member's own background requests.
"""
import math
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "stock-rig" / "bench"))
import rustfs  # noqa: E402
import s3count  # noqa: E402

BUCKET = "oss-stock-compare"


def own(areas):
    """The requests of `areas` but the lease renewals'."""
    return sum(n for key, n in areas.items() if not key.endswith(" cluster/members"))


class Meter:
    """RustFS and the counting proxy in front of it, for one member."""

    def __init__(self, cache_dir):
        run = Path(tempfile.mkdtemp(prefix="stock-count-"))
        self.store = rustfs.RustFs(rustfs.install(cache_dir, run), run / "rustfs-data")
        self.store.create_bucket(BUCKET)
        self.proxy = s3count.Proxy(self.store.host, rustfs.PORT + 1)
        self.rows = []

    def env(self):
        """The member's store settings: its bucket, reached through the proxy."""
        return {
            "OSS_STORE": "s3",
            "OSS_S3_ENDPOINT": self.proxy.endpoint,
            "OSS_S3_BUCKET": BUCKET,
            "OSS_S3_ACCESS_KEY": rustfs.ACCESS,
            "OSS_S3_SECRET_KEY": rustfs.SECRET,
            "OSS_S3_REGION": rustfs.REGION,
        }

    @contextmanager
    def phase(self, name):
        counts = self.proxy.counts
        (before, areas), start = counts.both(), time.monotonic()
        try:
            yield
        finally:
            took = time.monotonic() - start
            after, after_areas = counts.both()
            self.rows.append((name, s3count.delta(after, before),
                              s3count.delta(after_areas, areas), took))

    def settle(self, quiet_s=5, deadline_s=180):
        """Waits until the member sends nothing but its lease renewals for
        `quiet_s`: its start's own reads (an ebs-capable node reads its
        holdings record, one GET a chunk) and the passes after a write (the
        shared packs' collector, a slept shard's head given back) end before
        a phase is counted."""
        end = time.monotonic() + deadline_s
        while time.monotonic() < end:
            before = own(self.proxy.counts.areas())
            time.sleep(quiet_s)
            if own(self.proxy.counts.areas()) == before:
                return
        raise RuntimeError(f"the member's store requests did not stop within {deadline_s} s")

    def idle(self, seconds):
        with self.phase(f"idle {seconds:.0f} s"):
            time.sleep(seconds)

    def report(self):
        for name, d, areas, took in self.rows:
            by_area = ", ".join(f"{k} {v}" for k, v in sorted(areas.items()) if v)
            print(f"store requests, {name} ({took:.1f} s): {s3count.describe(d)} [{by_area}]",
                  flush=True)

    def check(self, searches):
        """What differs from the serverless budget rows; see `check`."""
        return check([(name, areas, took) for name, _, areas, took in self.rows], searches)

    def stop(self):
        self.proxy.stop()
        self.store.stop()


# The serverless budget rows (docs/request-budgets.md) each checked phase is
# held to. The member's lease renewal (`cluster/members`: the lease swap, the
# members index, the lease, the digest read and swap; one a node every 20 s)
# is set apart, up to one renewal a started 20 s of the phase.
RENEWAL = {"put_if": 2, "get": 3}
RENEW_S = 20
WRITTEN_SHARDS = 2
NONE_PHASES = ("idle", "gets and an mget", "refused searches", "a refresh")
STATS_ROW = 3  # index.stats.requests: the descriptor and a commit register a shard


def renewals(areas, took):
    """`areas` less the lease renewals a phase of `took` seconds may hold, and
    what of `cluster/members` is past them."""
    allowed = math.ceil(took / RENEW_S) + 1
    own, past = {}, {}
    for key, n in areas.items():
        kind, _, area = key.partition(" ")
        if not n:
            continue
        if area == "cluster/members":
            extra = n - RENEWAL.get(kind, 0) * allowed
            if extra > 0:
                past[key] = extra
        else:
            own[key] = n
    return own, past


def check(rows, searches):
    """Each phase of `rows` (name, counts by `<kind> <area>`, seconds) against
    the budget rows; what differs, as sentences. Every checked phase must be
    there, so a renamed phase cannot turn its check off."""
    wrong = []
    names = [name for name, _, _ in rows]
    needed = ["a next bulk", "gets and an mget", "refused searches", "a refresh", "index stats"]
    needed += [f"warm search {s}" for s in searches]
    missing = [n for n in needed if n not in names]
    if sum(n.startswith("idle") for n in names) < 2:
        missing.append("an idle window before the writes and one after")
    if missing:
        wrong.append(f"phases not run: {missing}")
    for name, areas, took in rows:
        own, past = renewals(areas, took)
        if past:
            wrong.append(f"{name}: {past} past the lease renewals")
        if name == "a next bulk":
            # write.next.requests: one log PUT. The bulk waits for its refresh
            # (refresh=wait_for), so the publish of the written shards falls
            # inside: one shared-pack PUT and a manifest PUT a shard.
            limits = {"put_if nodelog": 1, "put_if packs": 1, "put_if segments": WRITTEN_SHARDS}
            over = {k: v for k, v in own.items() if v > limits.get(k, 0)}
            if own.get("put_if nodelog", 0) != 1 or over:
                wrong.append(f"{name}: {own} (write.next.requests: one log PUT, then "
                             f"its publish: {limits})")
        elif name.startswith(NONE_PHASES + ("warm search",)) and own:
            # search.warm.requests: a search run again, none; a get is answered
            # from the writer's memory; a refused search reads nothing; a
            # refresh after the bulk's own finds nothing to publish; an idle
            # member, before and after its index is written, none.
            wrong.append(f"{name}: {own} (none expected)")
        elif name == "index stats" and sum(own.values()) > STATS_ROW:
            wrong.append(f"{name}: {own} (index.stats.requests: at most {STATS_ROW})")
    return wrong
