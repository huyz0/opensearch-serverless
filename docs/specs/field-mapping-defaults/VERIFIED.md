# Verification

- AC-1: `field_defaults_expand_core_types_for_one_get` compares mixed field definitions with stock samples. `the_defaults_fill_what_the_mapping_leaves_out` checks explicit geometry parameters.
- AC-2: `field_defaults_expand_core_types_for_one_get` checks both analyzer inheritance paths, nested and separately selected keyword definitions, and a repeated sparse read.
- AC-3: `field_defaults_charge_each_multi_field_before_rendering` exercises the exact limit and one byte below. `field_defaults_expand_core_types_for_one_get` asserts each emulator operation count.
- AC-4: `field_defaults_refuse_mixed_vectors_without_a_partial_answer` checks the error, cost and ordinary read. `field_defaults_handle_specialized_types` checks the remaining mapper-specific cases.

Reference responses were obtained from a temporary filesystem-backed
OpenSearch 3.9.0 node. The 3.10 [keyword mapper](https://github.com/opensearch-project/OpenSearch/blob/3.10/server/src/main/java/org/opensearch/index/mapper/KeywordFieldMapper.java)
also declares `multi_value`. Its [serializer](https://github.com/opensearch-project/OpenSearch/blob/3.10/server/src/main/java/org/opensearch/index/mapper/ParametrizedFieldMapper.java)
omits the automatic mode even when defaults are requested.
