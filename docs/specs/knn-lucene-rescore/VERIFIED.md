# Verification

- AC-1: `rescoring_uses_the_stock_first_pass_bounds` checks dimension boundaries, fractional rounding, and the stock lower and upper limits. `rescore_is_a_bool_or_an_object_with_an_oversample_factor` distinguishes boolean true, false, an empty object, an explicit factor, and invalid inputs. OpenSearch 3.10.0 with k-NN 3.10.0.0 supplies the parsing and first-pass rules.
- AC-2: `inline_vector_refusals_precede_warming_and_valid_filters_still_search` compares a rescore request with explicit width 100. It measured the same reservation and three final hits. A warm rescore replay transferred zero bytes in zero S3 emulator requests. Insufficient request memory and a 96 KiB pager each returned 429 before traversal. A wrong-dimension request returned 400 under a budget below the wider reservation. The rejected searches transferred zero bytes.
- AC-3: `rescore_follows_the_stored_method_and_scroll_policy` covers legacy v1 scrolls, disabled rescore, stored plain Lucene HNSW, and legacy and encoded mappings. Both controls ship together with scroll token version 2.

The reader unit tests and node fixture ran on Linux against Lucene-Rust `33d52ed0d59cd27ff70d93b0672bb0bedf3bb5e2`. The node fixture used the S3 emulator and kernel demand paging.
