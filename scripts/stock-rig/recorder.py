#!/usr/bin/env python3
"""Records the transport traffic between stock nodes as named frame fixtures.

Each stock node publishes a transport port this recorder listens on, so every
connection a node opens to another passes through it unchanged. The recorder
splits both directions into whole frames (frames.py), names each request by its
action and each response by the action of the request it answers, and writes:

  OUT/frames/<seq>-<kind>-<action>.bin   one whole frame, header included
  OUT/manifest.tsv                       one row per saved frame

Pings are not saved. At most --per-action (100) requests of one action are saved, and
a response only when its request was, so a long run stays small.

A stream the recorder cannot split, or a frame it cannot write, never cuts the
connection: the bytes keep flowing unsplit, and at shutdown the recorder writes
OUT/FAILED with the reason and exits 1, so the recording is not kept.

  recorder.py --out DIR --route 19400:19300 --route 19401:19301 ...
"""
import argparse
import asyncio
import re
import signal
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import frames  # noqa: E402

COLUMNS = (
    "seq", "conn", "to_node", "direction", "kind", "action", "request_id",
    "version", "status", "compressed", "bytes", "file",
)
SAFE = re.compile(r"[^A-Za-z0-9_.-]+")


def file_name(seq, kind, action):
    return f"{seq:06d}-{kind}-{SAFE.sub('_', action).strip('_')}.bin"


class Recorder:
    def __init__(self, out, per_action):
        self.out = Path(out)
        (self.out / "frames").mkdir(parents=True, exist_ok=True)
        self.per_action = per_action
        self.seq = 0
        self.conns = 0
        self.kept = {}  # action -> requests saved
        self.pending = {}  # (conn, sender direction, request id) -> action, for saved requests
        self.failures = []
        self.manifest = open(self.out / "manifest.tsv", "w", encoding="utf-8")
        self.manifest.write("\t".join(COLUMNS) + "\n")
        self.manifest.flush()

    def frame(self, conn, to_node, direction, frame):
        if frames.is_ping(frame):
            return
        request_id, status, version, action = frames.header(frame)
        if action is not None:
            n = self.kept.get(action, 0)
            if n >= self.per_action:
                return
            self.kept[action] = n + 1
            self.pending[(conn, direction, request_id)] = action
            kind = "request"
        else:
            sender = "in" if direction == "out" else "out"
            action = self.pending.pop((conn, sender, request_id), None)
            if action is None:
                return
            kind = "error" if status & frames.STATUS_ERROR else "response"
        self.seq += 1
        name = file_name(self.seq, kind, action)
        (self.out / "frames" / name).write_bytes(frame)
        row = (
            self.seq, conn, to_node, direction, kind, action, request_id, version,
            status, int(bool(status & frames.STATUS_COMPRESS)), len(frame), f"frames/{name}",
        )
        self.manifest.write("\t".join(str(v) for v in row) + "\n")
        self.manifest.flush()

    def record(self, splitter, data, conn, to_node, direction):
        """Splits and saves `data`; returns the splitter, or None once this
        stream cannot be recorded any more."""
        try:
            for f in splitter.feed(data):
                self.frame(conn, to_node, direction, f)
            return splitter
        except (frames.FrameError, OSError) as e:
            self.failures.append(f"conn {conn} {direction}: {e}")
            print(f"recorder: conn {conn} {direction}: {e}; forwarding unrecorded", file=sys.stderr, flush=True)
            return None

    async def pump(self, reader, writer, conn, to_node, direction):
        splitter = frames.Splitter()
        try:
            while True:
                data = await reader.read(1 << 16)
                if not data:
                    break
                writer.write(data)
                if splitter is not None:
                    splitter = self.record(splitter, data, conn, to_node, direction)
                await writer.drain()
        except ConnectionError:
            pass
        finally:
            writer.close()

    def close(self):
        """Closes the manifest; writes FAILED and returns 1 when anything went
        unrecorded."""
        self.manifest.close()
        if self.failures:
            (self.out / "FAILED").write_text("\n".join(self.failures) + "\n")
            return 1
        return 0

    def route(self, to_node, target_port):
        async def handle(client_r, client_w):
            self.conns += 1
            conn = self.conns
            try:
                node_r, node_w = await asyncio.open_connection("127.0.0.1", target_port)
            except OSError:
                client_w.close()
                return
            await asyncio.gather(
                self.pump(client_r, node_w, conn, to_node, "out"),
                self.pump(node_r, client_w, conn, to_node, "in"),
            )
        return handle


async def serve(args):
    rec = Recorder(args.out, args.per_action)
    servers = []
    for i, route in enumerate(args.route):
        listen, target = (int(p) for p in route.split(":"))
        servers.append(await asyncio.start_server(rec.route(i, target), "127.0.0.1", listen))
    stop = asyncio.Event()
    loop = asyncio.get_running_loop()
    for sig in (signal.SIGTERM, signal.SIGINT):
        loop.add_signal_handler(sig, stop.set)
    print("recorder: listening", flush=True)
    await stop.wait()
    for s in servers:
        s.close()
    return rec.close()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--out", required=True)
    p.add_argument("--route", action="append", required=True, help="LISTEN:TARGET, one per node in node order")
    p.add_argument("--per-action", type=int, default=100)
    return asyncio.run(serve(p.parse_args()))


if __name__ == "__main__":
    sys.exit(main())
