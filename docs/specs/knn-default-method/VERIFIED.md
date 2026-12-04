# Verified: k-NN default method

- AC-1: `a_field_with_no_method_or_no_engine_is_the_default_faiss_hnsw` and `the_shapes_this_writer_does_not_index_are_unsupported_not_invalid` in crates/doc/tests/knn_mapping.rs
- AC-2: `a_dimension_only_knn_vector_is_written_searched_and_echoed_as_written` in crates/node/tests/server/boot_knn_default_method.rs
- AC-3: `a_method_gives_the_graph_its_space_and_parameters` and `no_method_is_the_default_graph_in_the_fields_own_space` in crates/doc/tests/knn_graph_spec.rs
