# oss-stock-cluster-state: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Sans-IO: no clock, thread, file or socket. Bytes in, values out, values in, bytes out.
- Every reader is total: malformed or truncated input is a `StateError`, never a panic. Counts go through `Input::count`, and vectors are reserved through `wire::vec_for`, which caps the room reserved before items arrive: nested values each check their count against the same remaining bytes.
- A value read and written again gives the same bytes. Keep wire order (maps are `Map`, which compares order-free but writes in the order it read) and any tag the Java chose (a generic map's 9 or 10).
- The codec speaks one wire version, 3.10.0 (`WireVersion::SHELL`). A new version is a new fixture set, not an `if` per field without one.
- Customs are not decoded here: `src/customs/` (owned by the customs slice) fills the `CustomRegistry`. An unknown custom is refused by name; it has no length prefix, so it cannot be skipped.
- Port map rows name the 3.10.0 Java source of each file.
