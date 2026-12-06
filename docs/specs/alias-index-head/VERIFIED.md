# Verified unnamed index alias existence

- AC-1: `unnamed_index_alias_head_does_not_read_alias_records` in the node's alias route tests checks status and raw body bytes for existing concrete indices and a missing index.
- AC-2: `unnamed_index_alias_head_does_not_read_alias_records` checks one descriptor GET and zero other operations on routed requests, including an index with two alias hints, and zero operations on an unknown query parameter.
- AC-3: The node test checks both framing headers on success. `a_head_with_unknown_length_omits_framing_headers` and `a_non_head_response_cannot_use_the_unknown_length_head_path` check the response API. `a_local_head_can_omit_the_representation_length` checks the allowlisted in-process entry point.

A stock 3.10.0 node returned 200 for the concrete index and 404 for a missing index, with zero response bytes in both cases. The stock 200 carries the listing length. The Rust 200 intentionally omits it. The old Rust route returned 405, and an initial response-framing stub failed both unit regressions. The local HEAD regression initially returned 500. The Linux `oss-rest` package suites passed after the fixes. The node regression also passed through the isolated Windows HTTP test compilation over the in-process emulator.
