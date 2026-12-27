#!/usr/bin/env python3
"""A bulk cut short runs nothing on stock OpenSearch 3.10 (spec AC-17).

A route node that refuses a forwarded bulk's line drops the connection to
Java before the body ends: a Content-Length body arrives short, a chunked
one without its terminator. This sends Java exactly that, over a raw
socket, and checks that no index was created and no document written; a
whole body sent the same way, the control, does create its index.

Run against the rig: `python3 scripts/stock-rig/rig.py up --nodes 1`, then
`python3 docs/specs/unlisted-indices/rig_truncated.py [--http 127.0.0.1:19200]`.
"""

import argparse
import json
import socket
import sys
import time
import urllib.error
import urllib.request


def items(index_in_path, names):
    """Two bulk items for each name, each item naming its index when the
    path names none."""
    lines = []
    for n, name in enumerate(names):
        meta = {} if index_in_path else {"_index": name}
        meta["_id"] = str(n)
        lines.append(json.dumps({"index": meta}))
        lines.append(json.dumps({"n": n}))
    return ("\n".join(lines) + "\n").encode()


def send_raw(addr, head, parts, close_after):
    """Sends `head` then `parts`, then closes without reading, as the
    relay drops its connection."""
    host, port = addr.split(":")
    s = socket.create_connection((host, int(port)), timeout=10)
    s.sendall(head)
    for p in parts:
        s.sendall(p)
        time.sleep(0.05)
    if close_after:
        s.close()
        return None
    s.settimeout(30)
    got = b""
    while True:
        chunk = s.recv(65536)
        if not chunk:
            break
        got += chunk
    s.close()
    return got


def exists(addr, index):
    req = urllib.request.Request(f"http://{addr}/{index}", method="HEAD")
    try:
        urllib.request.urlopen(req, timeout=10)
        return True
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return False
        raise


def length_head(path, body_len):
    return (
        f"POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-ndjson\r\n"
        f"Content-Length: {body_len}\r\n\r\n"
    ).encode()


def chunked_head(path, close):
    extra = "Connection: close\r\n" if close else ""
    return (
        f"POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-ndjson\r\n"
        f"Transfer-Encoding: chunked\r\n{extra}\r\n"
    ).encode()


def chunk(data):
    return f"{len(data):x}\r\n".encode() + data + b"\r\n"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--http", default="127.0.0.1:19200")
    a = ap.parse_args()
    addr = a.http
    stamp = str(int(time.time()))
    checks = []

    def check(name, ok):
        checks.append((name, ok))
        print(("PASS " if ok else "FAIL ") + name)

    # Content-Length, cut after whole lines: path index and item indices.
    idx = f"cut-length-{stamp}"
    body = items(True, [idx, idx])
    first = body[: body.index(b"\n", body.index(b"\n") + 1) + 1]
    send_raw(addr, length_head(f"/{idx}/_bulk", len(body)), [first], True)
    other = f"cut-item-{stamp}"
    body2 = items(False, [other, other])
    first2 = body2[: body2.index(b"\n", body2.index(b"\n") + 1) + 1]
    send_raw(addr, length_head(f"/{idx}/_bulk", len(body2)), [first2], True)

    # Chunked, cut before the terminator.
    cidx = f"cut-chunked-{stamp}"
    cbody = items(True, [cidx, cidx])
    send_raw(addr, chunked_head(f"/{cidx}/_bulk", False), [chunk(cbody)], True)

    time.sleep(3)
    check("a Content-Length bulk cut short creates no path index", not exists(addr, idx))
    check("a Content-Length bulk cut short creates no item index", not exists(addr, other))
    check("a chunked bulk without its terminator creates nothing", not exists(addr, cidx))

    # Controls: the same requests whole do run.
    ctl = f"cut-control-{stamp}"
    cb = items(True, [ctl])
    answer = send_raw(
        addr,
        length_head(f"/{ctl}/_bulk", len(cb)).replace(b"\r\n\r\n", b"\r\nConnection: close\r\n\r\n"),
        [cb],
        False,
    )
    check("control: a whole Content-Length bulk runs", b" 200 " in answer.split(b"\r\n")[0] and exists(addr, ctl))
    cctl = f"cut-control-chunked-{stamp}"
    cb2 = items(True, [cctl])
    answer = send_raw(addr, chunked_head(f"/{cctl}/_bulk", True), [chunk(cb2), b"0\r\n\r\n"], False)
    check("control: a whole chunked bulk runs", b" 200 " in answer.split(b"\r\n")[0] and exists(addr, cctl))

    failed = [n for n, ok in checks if not ok]
    print(f"{len(checks) - len(failed)}/{len(checks)} passed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
