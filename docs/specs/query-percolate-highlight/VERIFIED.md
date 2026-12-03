# Verified: highlighting the given documents

- AC-1: `each_matched_slot_is_highlighted_with_the_hits_stored_query` (crates/node/tests/percolate_highlight.rs) percolates one document and gives the two hits msg highlighted with their own stored queries, brown and fox. It was seen red with the search's own highlight plan in place of the percolate one.
- AC-2: `each_matched_slot_is_highlighted_with_the_hits_stored_query` percolates three documents and checks 0_msg and 2_msg, and with two percolates a_msg, query_0_msg and query_2_msg. It was seen red with the slot left out of the name, and with the name's slot left out under a prefix. `a_field_is_named_by_its_slot_and_percolate_only_when_there_are_several` (crates/reader/src/percolate_highlight_tests.rs) checks all four names.
- AC-3: `each_matched_slot_is_highlighted_with_the_hits_stored_query` gives one hit its own msg highlight through a should clause: one given document's msg replaces it, and with several documents it is kept beside 0_msg and 2_msg. It was seen red with a name already there left unchanged.
- AC-4: `each_matched_slot_is_highlighted_with_the_hits_stored_query` runs every case on a one-shard index and on a two-shard index, whose hits the coordinator fetches.
- AC-5: `a_pinned_index_and_an_oversized_document_are_refused_before_the_response` (crates/reader/src/percolate_highlight_tests.rs) checks both refusals and the 1,000,000-byte edge. It was seen red with the pinned check removed and with the size bound made inclusive.

Run with `cargo test -p oss-reader --lib percolate_highlight` and `cargo test -p oss-node --all-features --test percolate_highlight` on 2026-12-03 (Linux cloud container).
