# Verification

Compared local stock OpenSearch 3.9.0 on a temporary filesystem index
with the 3.10 FieldCapabilities and TermVectorsFilter sources. The
stock fixture included field aliases, configured routing, lowercase
normalizer detail, suppressed source, multi-search hints, term frequency
filters and all eight single-clause constant bool combinations.

The initial emulator regression run failed in all four integration targets
before the changes. Run cargo test -p oss-node --features reader,writer,coordinator
--lib --test it --test server --test explain_api --test termvectors_api
with the following filters after the test separator.

- AC-1: `field_caps_constant_filters_preserve_index_errors_and_warm_cost` covers mixed fields, missing targets and warm request counts.
- AC-2: `core_options_validate_modes` and `explain_answers_a_documents_explanation_on_its_shard` cover refusals and suppression.
- AC-3: `core_options_normalizer_detail` compares exact output including supplementary characters. `core_options_pattern_fingerprint` compares both preview paths and the 255/256 cutoff. setup_refuses checks the exact reservation limit and one byte below.
- AC-4: `core_options_top_terms`, `core_options_term_vector_filter` and a_call_on_an_open_shard exercise ties, limits, item errors and warm activity including membership traffic.
- AC-5: `core_options_msearch_hints` covers regular and template URLs and invalid request counters.
- AC-6: `core_options_metadata_fields` and metadata_selectors check one GET, reservation failure and wildcard output.
- AC-7: `scripts/tree-checks.sh` checks documentation references. [Delivery plan](../../core-rest-plan.md) records the remaining prerequisites.
