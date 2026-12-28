# Verified: k-NN default method

Fresh Faiss HNSW admission is superseded by [the truthful-admission contract](../knn-faiss-hnsw-admission/SPEC.md). Historical positive Faiss/flat checks now load stored descriptors; fresh requests are explicit refusals. Methodless mapping acceptance is retained. Current full qualification is recorded separately in that contract’s VERIFIED.md.


- AC-1: `methodless_mappings_remain_accepted_and_new_implicit_faiss_methods_refuse` and `the_shapes_this_writer_does_not_index_are_unsupported_not_invalid` in crates/doc/tests/it/knn_mapping.rs
- AC-2: `a_dimension_only_knn_vector_is_written_searched_and_echoed_as_written` in crates/node/tests/server/boot_knn_default_method.rs
- AC-3: `a_method_gives_the_graph_its_space_and_parameters` and `no_method_is_the_default_graph_in_the_fields_own_space` in crates/doc/tests/it/knn_graph_spec.rs
