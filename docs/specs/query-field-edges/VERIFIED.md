# Verified: query fields

- AC-1: `an_object_typed_explicitly_is_an_object_not_a_field` (crates/search/src/mapping_tests.rs) and `exists_on_an_object_of_no_fields_matches_nothing_in_every_mode` (crates/search/src/unmapped_tests.rs) check the three objects in each field mode; `exists_reads_typed_objects_and_source_is_not_searchable` (crates/node/tests/it/percolator.rs) stores exists queries on a typed object with a sub-field and on one without, and percolates a document holding the first. `an_object_typed_explicitly_is_an_object_not_a_field` also checks a mapping of one typed object is not empty, seen red while emptiness counted fields alone. They were seen red with the typed object read as a leaf, and with an object of no fields sent to the field mode.
- AC-2: `the_source_field_is_not_searchable` (crates/search/src/unmapped_tests.rs) checks the three queries in each field mode; `exists_reads_typed_objects_and_source_is_not_searchable` checks the refusal when stored and when searched. They were seen red with each of the three refusals removed.
- AC-3: `radial_knn_reads_a_missing_field_as_text_before_ignore_unmapped` (crates/search/src/unmapped_tests.rs). It was seen red with ignore_unmapped reading the mapping instead of the field mode.

Run with `cargo test -p oss-reader --lib` and `cargo test -p oss-node --all-features --test percolator` on 2026-12-03 (Linux cloud container).
