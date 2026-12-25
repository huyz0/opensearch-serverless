"""Splitting an OpenSearch transport byte stream into whole frames.

Mirrors oss-transport's frame layout (`crates/transport/src/frame/header.rs`):
`ES`, an int32 length of what follows, then request id (int64), status (byte),
version (int32), variable-header length (int32), the variable header and the
message. A length of -1 is a keep-alive ping of six bytes. Only the variable
header is parsed here, to name a request's action; the message stays bytes.
"""
import struct

MARKER = b"ES"
PREFIX = 6
FIXED = 23
PING_LEN = -1

STATUS_RESPONSE = 0x01
STATUS_ERROR = 0x02
STATUS_COMPRESS = 0x04
STATUS_HANDSHAKE = 0x08

MAX_FRAME = 512 << 20
# OpenSearch writes a version id XOR this (`Version.MASK`).
VERSION_MASK = 0x08000000


class FrameError(Exception):
    """A stream that is not transport frames."""


class Splitter:
    """Collects bytes and yields each whole frame (pings included) as it completes."""

    def __init__(self):
        self.buf = bytearray()

    def feed(self, data):
        self.buf += data
        out = []
        while len(self.buf) >= PREFIX:
            if self.buf[:2] != MARKER:
                raise FrameError(f"stream does not start with ES: {bytes(self.buf[:8])!r}")
            (length,) = struct.unpack(">i", self.buf[2:6])
            if length == PING_LEN:
                out.append(bytes(self.buf[:PREFIX]))
                del self.buf[:PREFIX]
                continue
            if length < FIXED - PREFIX or length + PREFIX > MAX_FRAME:
                raise FrameError(f"frame length {length} out of range")
            whole = PREFIX + length
            if len(self.buf) < whole:
                break
            out.append(bytes(self.buf[:whole]))
            del self.buf[:whole]
        return out


class Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0

    def take(self, n):
        if self.pos + n > len(self.data):
            raise FrameError("variable header truncated")
        chunk = self.data[self.pos:self.pos + n]
        self.pos += n
        return chunk

    def vint(self):
        value = shift = 0
        while True:
            b = self.take(1)[0]
            value |= (b & 0x7F) << shift
            if b < 0x80:
                return value
            shift += 7
            if shift > 28:
                raise FrameError("vint too long")

    def string(self):
        chars = self.vint()
        out = []
        for _ in range(chars):
            b = self.take(1)[0]
            if b < 0x80:
                out.append(chr(b))
            elif b >> 5 == 0x6:
                b2 = self.take(1)[0]
                out.append(chr(((b & 0x1F) << 6) | (b2 & 0x3F)))
            else:
                b2, b3 = self.take(2)
                out.append(chr(((b & 0x0F) << 12) | ((b2 & 0x3F) << 6) | (b3 & 0x3F)))
        return "".join(out)


def header(frame):
    """(request_id, status, version_id, action or None) of a whole frame that
    is not a ping. The action is read only from a request's variable header."""
    request_id, status, version, var_len = struct.unpack(">qBIi", frame[PREFIX:FIXED])
    version ^= VERSION_MASK
    if var_len < 0 or FIXED + var_len > len(frame):
        raise FrameError(f"variable header of {var_len} bytes in a frame of {len(frame)}")
    action = None
    if not status & STATUS_RESPONSE:
        r = Reader(frame[FIXED:FIXED + var_len])
        for _ in range(r.vint()):  # request headers
            r.string()
            r.string()
        for _ in range(r.vint()):  # response headers
            r.string()
            for _ in range(r.vint()):
                r.string()
        for _ in range(r.vint()):  # features
            r.string()
        action = r.string()
    return request_id, status, version, action


def is_ping(frame):
    return len(frame) == PREFIX
