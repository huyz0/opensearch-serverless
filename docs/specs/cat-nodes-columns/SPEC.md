# `_cat/nodes` identity and process columns

Compat row S-31: `_cat/nodes` drew stock's eleven default columns only; `h` naming `id`, `pid`, `port`, `http_address`, `version`, `uptime` and the RAM and file descriptor columns drew nothing.

## Change

- The table has stock's columns in stock's order for what a lease or `/proc` can fill: `id` (`nodeId`), `pid` (`p`), `ip`, `port` (`po`), `http_address` (`http`), `version` (`v`), `type` (`t`), `build` (`b`), `jdk` (`j`), `heap.percent`, `heap.max`, `ram.current`, `ram.percent`, `ram.max`, `file_desc.current`, `file_desc.percent`, `file_desc.max`, `cpu`, `load_1m`, `load_5m`, `load_15m`, `uptime` (`u`), `node.role`, `node.roles`, `cluster_manager`, `name`. The default columns are the eleven as before.
- Every node's row: `id` (first four characters, the whole id with `full_id=true`), `ip`, `port` (from the lease address), `version` (stock's), roles and `name`.
- The asking node's row also: `pid`, `http_address` (its publish address), `uptime` (stock's time text), RAM from `/proc/meminfo` (used, share, total, sized by `bytes`), file descriptors, host CPU share and load averages. A peer's cells are `null`: a lease holds none and a node never asks a peer.
- `type`, `build`, `jdk`, `heap.percent` and `heap.max` are `null` everywhere: no JVM runs.
- **Differs:** stock's disk, per-index counter and merge columns (`disk.*`, `indexing.*`, `search.*`, `segments.*` and so on) are not columns; naming one in `h` is ignored as an unknown column.
- An unknown `bytes` unit is 400.

No store request; one read of four small `/proc` files per call, as `_nodes/stats`.

## Acceptance criteria

- AC-1: with two leases, `h=id` draws `n1` and `abcd` for `abcdefgh-long`, and the whole id with `full_id=true`.
- AC-2: `pid` and the measured columns are drawn for the asking node and `null` for a peer; `port` comes from each lease; `jdk` and `heap.max` are `null`.
- AC-3: the default columns and `_cat/nodes?v` are unchanged; `bytes` with an unknown unit is 400.
- AC-4: `uptime` prints stock's `TimeValue` text: `999ms`, `18.9s`, `1m`, `1.5h`, `1d`.

## S3 request budget

0 requests.
