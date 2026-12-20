# Verification

- AC-1: `document_reads_require_routing_even_with_one_shard` passed for single reads, a mixed multi response and a valid routed read.
- AC-2: `term_vector_parameters_reject_invalid_booleans` passed for both endpoints and all eight spellings.
- AC-3: `a_call_on_an_open_shard_makes_no_store_request` and `a_multi_term_vectors_on_open_shards_makes_no_store_request` passed the existing emulator bounds including zero LISTs. The flag is read from the existing mapping parser.
- AC-4: `term_vector_statistics_accept_both_url_spellings` passed for single and multi responses.
- AC-5: `document_reads_require_routing_even_with_one_shard` passed for both alias paths.

The three new tests failed on the original implementation. The initial
one-shard explain returned a successful match without the required routing.
The comparison used the OpenSearch 3.10 Java handlers for
[explain](https://github.com/opensearch-project/OpenSearch/blob/3.10/server/src/main/java/org/opensearch/action/explain/TransportExplainAction.java),
[term vectors](https://github.com/opensearch-project/OpenSearch/blob/3.10/server/src/main/java/org/opensearch/rest/action/document/RestTermVectorsAction.java)
and [multi term vectors](https://github.com/opensearch-project/OpenSearch/blob/3.10/server/src/main/java/org/opensearch/action/termvectors/TransportMultiTermVectorsAction.java).
