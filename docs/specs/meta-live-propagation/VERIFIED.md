# Verified: meta-live-propagation

Emulator with the rig's latency (divisor 10), nodes in one process, 4-core cloud sandbox, probe 1 s, unreachable node polls every 4 s, lease refresh 500 ms. Provisional. S3 request and CPU columns count the whole process for the window and include lease renewals and the settings reads, so they are an upper bound on propagation, not its cost.

- AC-1: `a_settings_change_reaches_every_node_by_hint_digest_and_poll` in crates/node/tests/it/meta_live.rs. Hint relay, first to last node: 4 nodes 19 to 29 ms; 10 nodes 20 to 40 ms; 22 nodes 25 to 52 ms.
- AC-2: `a_settings_change_reaches_every_node_by_hint_digest_and_poll` again. With one unreachable node: its read came 985 to 994 ms after the change (inside its 4 s poll); the others 26 to 217 ms.
- AC-3: `a_settings_change_reaches_every_node_by_hint_digest_and_poll` again. Hints lost, digest only: 4 nodes 996 to 1,482 ms; 10 nodes 996 to 3,722 ms; 22 nodes 981 to 3,397 ms (probe 1 s, so 1 to 4 rounds).
- AC-4: `a_settings_change_reaches_every_node_by_hint_digest_and_poll` with `META_LIVE_NODES=12` and `24`. S3 requests over each window (whole process): relay 8, 17, 30 requests at 4, 10, 22 nodes; unreachable node 29, 49, 87; digest only 32, 155, 272 over 1.5 to 3.7 s. CPU 20 to 130 ms (relay), 80 to 380 (unreachable), 100 to 750 (digest).

Not covered here: RustFS. The repo keeps RustFS to S3-compatibility checks (scripts/rustfs-scope.txt), and the sandbox classifier refused to run the vendor build (SHA-256 c90a40ba..., approved 2026-11-26, but the recipe file still lists a4d109a0...), so timing runs on the emulator; none of the propagation uses an S3 feature the emulator lacks (register GET and CAS).
