# Verified

- AC-1: `a_search_over_another_kind_of_shard_answers_as_the_bucket_shard_does`
- AC-2: `a_shard_of_another_kind_reads_its_settings_through_the_seam` (seen red: with the setting read under another key the window stayed at the ceiling)
- AC-3: `scripts/gate.sh` (stage 1)
- AC-3 (stage 3): `cargo test -p oss-search -p oss-reader --all-features`: 1,755 + 65 unit tests, the 1,820 the reader ran before the move, and every reader integration target passes; the request-counting tests run in `oss-reader`'s `bucket_rounds_tests`.
- AC-4: `scripts/check-layering.py` (seen red: with `oss-format` added to `oss-search`'s dependencies it refused "oss-search (core) depends on oss-format (serverless)")
