# Verified: knn half_float vectors

- AC-1: `a_half_float_field_is_accepted` in crates/doc/tests/it/knn_mapping.rs and `half_float_vectors_are_stored_as_half_floats_and_a_float_control_is_not` in crates/node/tests/server/boot_knn_half_float.rs
- AC-2: `half_float_vectors_are_stored_as_half_floats_and_a_float_control_is_not` in crates/node/tests/server/boot_knn_half_float.rs (seen red, 400 `knn_vector data_type [half_float]`)
- AC-3: `half_float_vectors_are_stored_as_half_floats_and_a_float_control_is_not` in crates/node/tests/server/boot_knn_half_float.rs
