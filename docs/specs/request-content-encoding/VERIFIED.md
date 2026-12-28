# Verified: compressed request bodies

- AC-1: `gzip_and_deflate_bodies_read_back_as_sent`, `a_chunked_gzip_body_reads_too` and `a_gzip_header_with_optional_fields_reads` in crates/rest/tests/it/content_encoding.rs
- AC-2: `an_inflated_body_is_bounded_by_the_content_length_limit` in crates/rest/tests/it/content_encoding.rs
- AC-3: `a_corrupt_or_cut_short_body_is_400_and_closes` in crates/rest/tests/it/content_encoding.rs
- AC-4: `other_codings_are_415` in crates/rest/tests/it/content_encoding.rs
- AC-5: `gzip_and_deflate_bodies_read_back_as_sent` in crates/rest/tests/it/content_encoding.rs
