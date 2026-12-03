# Verified: geo_shape

- AC-1: `each_shape_type_builds_its_geometry`, `coordinates_are_read_from_jackson_s_token_stream`, `orientation_and_coerce_shape_the_rings`, `z_values_follow_ignore_z_value`, `malformed_coordinates_fail_as_parse_coordinates_fails`, `a_shape_of_the_wrong_depth_is_refused`, `values_of_the_wrong_kind_are_refused_by_the_object_parser`, `a_collection_member_fails_inside_its_field` and `the_last_constructor_argument_builds_the_geometry_at_once` in crates/doc/tests/geometry_geojson.rs and crates/doc/tests/geometry_geojson_refusals.rs
- AC-2: `wkt_reads_as_the_java_reads_it` in crates/doc/tests/geometry_wkt.rs and `hexadecimal_doubles_parse_as_the_java_parses_them` in crates/doc/tests/java_double_hex.rs
- AC-3: `a_line_needs_matched_arrays_of_two_points_or_more` and `has_z_is_the_first_member_s` in crates/doc/tests/geometry_model.rs, and `wkt_reads_as_the_java_reads_it` in crates/doc/tests/geometry_wkt.rs
- AC-4: `geometries_are_prepared_as_the_java_prepares_them` in crates/doc/tests/geometry_prepare.rs; the line bound of its Differs entry by `lines_wrapping_without_bound_are_refused` in the same file
