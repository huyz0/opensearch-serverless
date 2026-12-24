# Stock rig: verified

2026-12-24, on the branch of this slice's PR, in the cloud sandbox (4 cores, 15 GB).

- AC-1: `scripts/stock-rig/rig.py record --out /tmp/rec2 --nodes 3` brought 3 min-distribution nodes to green, ran the scenario and took them down; `scripts/stock-rig/rig.py up --dist bundle --nodes 3` reached green in 75 s with 26 bundled plugins listed by `_cat/plugins`, then `scripts/stock-rig/rig.py down`. Both tarballs' SHA-512 matched the `.sha512` files artifacts.opensearch.org publishes before their SHA-256 was recorded.
- AC-2: `scripts/stock-rig/selftest.py` passes, and its wrong-tarball case is part of `scripts/tree-checks.sh`.
- AC-3: `every_recorded_stock_frame_decodes_and_re_encodes` passes over the 426 frames of `fixtures/stock-3.10.0/three-nodes`. It first failed: a TCP handshake response carries 2.19.0, the minimum compatible version, as its request does, not 3.10.0.
- AC-4: `a_malformed_manifest_names_its_line`, `a_frame_of_another_length_than_the_manifest_is_refused`, `reads_rows_and_pairs_a_response_with_its_request`, `the_committed_recording_opens_and_every_frame_reads`.
- AC-5: `scripts/stock-rig/selftest.py`.
