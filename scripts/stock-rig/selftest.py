#!/usr/bin/env python3
"""Offline self-test of the stock rig: a wrong tarball is refused, and a
transport stream splits into the frames written into it. Needs no network and
no Java; scripts/tree-checks.sh runs it.
"""
import struct
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import dist  # noqa: E402
import frames  # noqa: E402


def vstr(s):
    b = s.encode()
    return bytes([len(s)]) + b


def frame(request_id, status, action=None, message=b"m"):
    var = b"\x00\x00"  # no request headers, no response headers
    if action is not None:
        var += b"\x01" + vstr("f") + vstr(action)
    version = 3_100_099 ^ frames.VERSION_MASK
    rest = struct.pack(">qBIi", request_id, status, version, len(var)) + var + message
    return b"ES" + struct.pack(">i", len(rest)) + rest


def check(cond, what, failures):
    if not cond:
        failures.append(what)


def main():
    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        # A cached tarball with the right name and the wrong bytes is refused,
        # without a download.
        url = dist.DISTS["min"][0]
        bad = Path(tmp) / url.rsplit("/", 1)[1]
        bad.write_bytes(b"not opensearch")
        try:
            dist.fetch("min", tmp)
            failures.append("a tarball with the wrong SHA-256 was accepted")
        except dist.HashMismatch as e:
            check(dist.DISTS["min"][1] in str(e), "the refusal names the expected hash", failures)
        # The right hash passes.
        good = Path(tmp) / "good"
        good.write_bytes(b"abc")
        dist.verify(good, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        try:
            dist.install("min", tmp, Path(tmp) / "install")
            failures.append("install extracted a tarball with the wrong SHA-256")
        except dist.HashMismatch:
            check(not (Path(tmp) / "install").exists(), "nothing extracted after a refusal", failures)

    req = frame(7, 0x00, "indices:data/write/bulk[s]")
    resp = frame(7, frames.STATUS_RESPONSE)
    ping = b"ES\xff\xff\xff\xff"
    stream = ping + req + resp
    s = frames.Splitter()
    got = []
    for i in range(0, len(stream), 5):  # chunk boundaries inside every frame
        got += s.feed(stream[i:i + 5])
    check(got == [ping, req, resp], "the stream splits into ping, request, response", failures)
    check(frames.header(req) == (7, 0, 3_100_099, "indices:data/write/bulk[s]"), "a request names its action and version", failures)
    check(frames.header(resp)[3] is None, "a response carries no action", failures)
    try:
        frames.Splitter().feed(b"XX\x00\x00\x00\x20" + b"\x00" * 32)
        failures.append("a stream without the ES marker was accepted")
    except frames.FrameError:
        pass

    for f in failures:
        print(f"stock-rig selftest: FAIL {f}")
    if not failures:
        print("stock-rig selftest: ok")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
