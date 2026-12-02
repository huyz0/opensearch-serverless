# Verified: `distance_feature`

- AC-1: `each_form_of_origin_and_the_standard_fields_are_read` and `what_the_constructing_parser_refuses_is_refused_with_its_message` in crates/reader/src/dsl/queries/distance_feature_tests.rs
- AC-2: `a_date_origin_is_read_as_the_field_reads_a_date_and_the_pivot_as_a_time` in crates/reader/src/dsl/queries/distance_feature_tests.rs
- AC-3: `a_geo_origin_and_pivot_are_read_as_the_geo_point_field_reads_them` in crates/reader/src/dsl/queries/distance_feature_tests.rs
- AC-4: `other_fields_are_refused_and_an_unmapped_one_matches_nothing` in crates/reader/src/dsl/queries/distance_feature_tests.rs
- AC-5: `a_search_ranks_every_geo_document_by_its_distance_from_the_origin` in crates/reader/src/dsl/queries/distance_feature_tests.rs
