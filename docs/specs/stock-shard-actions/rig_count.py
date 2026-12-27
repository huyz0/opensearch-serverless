"""The member's store requests, counted per phase of `rig_compare.py --count`.

The member's bucket is a RustFS bucket behind the bench's counting proxy
(scripts/stock-rig/bench: `rustfs.py`, `s3count.py`), so every request it
sends its store is counted by kind where the bucket sees it. `Meter.phase`
snapshots the counts around one phase of the comparison; `Meter.idle`
counts a quiet window of the same length so a phase's count can be read
net of the member's own background requests.
"""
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


def total(d):
    return sum(d[k] for k in s3count.KINDS)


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
        before, areas, start = counts.snapshot(), counts.areas(), time.monotonic()
        yield
        took = time.monotonic() - start
        self.rows.append((name, s3count.delta(counts.snapshot(), before),
                          s3count.delta(counts.areas(), areas), took))

    def settle(self, quiet_s=5, deadline_s=180):
        """Waits until the member sends nothing for `quiet_s`: its start's own
        reads (an ebs-capable node reads its holdings record, one GET a chunk)
        end before any phase is counted."""
        end = time.monotonic() + deadline_s
        while time.monotonic() < end:
            before = total(self.proxy.counts.snapshot())
            time.sleep(quiet_s)
            if total(self.proxy.counts.snapshot()) == before:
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

    def check(self):
        """Each phase against the serverless budget rows (docs/request-budgets.md),
        the lease renewals of `cluster/members` (once a node every 20 s, in
        whatever phase they fall) set apart. Returns what differs."""
        wrong = []
        for name, _, areas, _ in self.rows:
            own = {k: v for k, v in areas.items() if v and not k.endswith(" cluster/members")}
            if name == "a next bulk":
                # write.next.requests: one log PUT; the refresh timer's publish
                # of the written shards (the shared pack and each manifest) may
                # fall inside the phase.
                logs = own.pop("put_if nodelog", 0)
                rest = {k: v for k, v in own.items() if k.split(" ")[1] not in ("packs", "segments")}
                if logs != 1 or rest:
                    wrong.append(f"{name}: {logs} log PUTs, other {rest} (write.next.requests: 1)")
            elif name.startswith(("idle", "gets", "warm search")) and own:
                # search.warm.requests (a search run again), and
                # search.shard_action.requests: none; a get is answered from
                # the writer's memory; idle: none. A search's first run reads
                # the files of the fields it touches, as on a serverless
                # reader, and is reported, not checked.
                wrong.append(f"{name}: {own} (none expected)")
        return wrong

    def stop(self):
        self.proxy.stop()
        self.store.stop()
