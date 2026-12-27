"""A counting proxy between the Rust node and the bench's RustFS.

Every request the node sends its bucket passes through here and is counted
by kind (GET, ranged GET, HEAD, PUT, conditional PUT, LIST, DELETE, other)
before it is forwarded unchanged, the `Host` header included so SigV4
signatures still verify. The bench snapshots the counts around each phase, so
a row reports what the hybrid index cost in requests, counted where the bucket
sees them rather than by the node's own meter.

Loopback only; one thread per connection; bodies are read whole (the node's
segment and log PUTs are bounded) and forwarded with their length.
"""
import http.client
import http.server
import socketserver
import threading
from urllib.parse import parse_qs, unquote, urlsplit

KINDS = ("get", "get_range", "head", "put", "put_if", "list", "delete", "other")
# Headers http.client sets itself, or that must not be relayed hop to hop.
HOP = {"connection", "keep-alive", "transfer-encoding", "proxy-connection", "te", "upgrade"}


def kind(method, target, headers):
    """The request kind of one S3 call, from its method, target and headers."""
    query = parse_qs(urlsplit(target).query, keep_blank_values=True)
    lower = {k.lower() for k in headers}
    if method == "GET":
        path = urlsplit(target).path.strip("/")
        if "list-type" in query or "/" not in path:
            return "list"
        return "get_range" if "range" in lower else "get"
    if method == "HEAD":
        return "head"
    if method == "PUT":
        return "put_if" if ("if-none-match" in lower or "if-match" in lower) else "put"
    if method == "DELETE":
        return "delete"
    if method == "POST" and "delete" in query:
        return "delete"
    return "other"


class Counts:
    def __init__(self):
        self.lock = threading.Lock()
        self.by_kind = dict.fromkeys(KINDS, 0)
        self.bytes_in = 0
        self.bytes_out = 0
        self.by_area = {}

    def add(self, k, sent, got, area=""):
        with self.lock:
            self.by_kind[k] += 1
            self.bytes_in += sent
            self.bytes_out += got
            key = f"{k} {area}"
            self.by_area[key] = self.by_area.get(key, 0) + 1

    def both(self):
        """`snapshot()` and `areas()`, read together."""
        with self.lock:
            return (dict(self.by_kind, bytes_in=self.bytes_in, bytes_out=self.bytes_out),
                    dict(self.by_area))

    def areas(self):
        """Counts by `<kind> <area>`, the area being the key's first segment
        (`nodelog`, `packs`, `cluster/members`: two for `cluster/`)."""
        with self.lock:
            return dict(self.by_area)

    def snapshot(self):
        with self.lock:
            return dict(self.by_kind, bytes_in=self.bytes_in, bytes_out=self.bytes_out)


def area(target):
    """The first segment of the object key in a path-style `target`, two for
    `cluster/...` keys; empty for a request on the bucket itself."""
    parts = unquote(urlsplit(target).path).strip("/").split("/")[1:]
    return "/".join(parts[:2] if parts[:1] == ["cluster"] else parts[:1])


def delta(after, before):
    return {k: after[k] - before.get(k, 0) for k in after}


def describe(d):
    """`12,345 (get 1, put 2, ...)`: the total and the non-zero kinds."""
    total = sum(d[k] for k in KINDS)
    parts = [f"{k} {d[k]:,}" for k in KINDS if d[k]]
    return f"{total:,} ({', '.join(parts) or 'none'}; {d['bytes_in'] / 1e6:.1f} MB up, {d['bytes_out'] / 1e6:.1f} MB down)"


class Proxy:
    """Listens on `port` and forwards to `upstream` (host:port)."""

    def __init__(self, upstream, port):
        self.counts = Counts()
        up_host, up_port = upstream.rsplit(":", 1)
        counts = self.counts

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_):
                pass

            def _relay(self):
                if not hasattr(self, "_up"):
                    self._up = http.client.HTTPConnection(up_host, int(up_port), timeout=300)
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length) if length else None
                headers = {k: v for k, v in self.headers.items() if k.lower() not in HOP}
                try:
                    self._up.putrequest(self.command, self.path, skip_host=True, skip_accept_encoding=True)
                    for k, v in headers.items():
                        self._up.putheader(k, v)
                    self._up.endheaders(body)
                    resp = self._up.getresponse()
                    data = resp.read()
                except (OSError, http.client.HTTPException):
                    self._up.close()
                    del self._up
                    self.send_error(502)
                    return
                counts.add(kind(self.command, self.path, headers), length, len(data), area(self.path))
                self.send_response_only(resp.status, resp.reason)
                for k, v in resp.getheaders():
                    if k.lower() not in HOP and k.lower() != "content-length":
                        self.send_header(k, v)
                if self.command != "HEAD" or resp.getheader("Content-Length") is None:
                    self.send_header("Content-Length", str(len(data)))
                else:
                    self.send_header("Content-Length", resp.getheader("Content-Length"))
                self.end_headers()
                if self.command != "HEAD" and data:
                    self.wfile.write(data)

            do_GET = do_PUT = do_HEAD = do_DELETE = do_POST = _relay

        class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
            daemon_threads = True
            allow_reuse_address = True

        self.server = Server(("127.0.0.1", port), Handler)
        self.endpoint = f"http://127.0.0.1:{port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()
