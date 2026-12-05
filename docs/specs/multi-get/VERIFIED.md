# `_mget`: verified

Run on 2026-12-02 in a Linux sandbox, emulator numbers provisional: `cargo test -p oss-node --features reader,writer,coordinator --test server get_route` and `cargo test -p oss-node --features reader,writer,coordinator --lib mget_route security_authz`.

- AC-1: `a_multi_get_answers_each_document_as_a_get_and_a_failure_in_its_place`.
- AC-2: `a_multi_get_answers_each_document_as_a_get_and_a_failure_in_its_place`, `docs_and_ids_are_read_as_stock_reads_them`.
- AC-3: `a_body_that_names_nothing_or_misses_a_name_is_refused`, and the refusals in `a_multi_get_answers_each_document_as_a_get_and_a_failure_in_its_place`.
- AC-4: `a_limited_multi_get_reader_keeps_order_missing_documents_and_source_selection` passed on 2026-12-05; [security-multi-get evidence](../security-multi-get/VERIFIED.md) supersedes the former all_access rule. The historical run above checked that former rule only.
- AC-5: `a_multi_get_with_refresh_refreshes_each_shard_once` in crates/node/tests/server/get_route.rs (4 refreshes before, 1 after)
