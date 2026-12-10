# Verified: ingest `copy`, `sort` and `bytes`

- AC-1: `copy_copies_deeply_and_fails_as_java_does` in crates/coordinator/tests/it/ingest_shape.rs
- AC-2: `copy_refuses_a_template_path` in crates/coordinator/tests/it/ingest_shape.rs
- AC-3: `sort_orders_each_kind_both_ways` in crates/coordinator/tests/it/ingest_shape.rs
- AC-4: `sort_fails_what_java_cannot_compare` in crates/coordinator/tests/it/ingest_shape.rs
- AC-5: `bytes_reads_every_unit` in crates/coordinator/tests/it/ingest_shape.rs
- AC-6: `bytes_fails_as_byte_size_value_does` in crates/coordinator/tests/it/ingest_shape.rs
- AC-7: `a_pipeline_of_supported_processors_is_accepted` in crates/coordinator/tests/it/pipeline_admin.rs
