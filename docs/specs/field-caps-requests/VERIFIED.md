# Verification

- AC-1: `field_caps_rejects_bad_selectors_and_options_before_lookup` and `field_caps_honors_blank_flags_and_unique_selectors` cover missing, empty and repeated selectors.
- AC-2: `field_caps_rejects_bad_selectors_and_options_before_lookup` checks stock errors and the meter. `field_caps_honors_blank_flags_and_unique_selectors` exercises blanks and valid wildcard modes.
- AC-3: `field_caps_constant_filters_preserve_index_errors_and_warm_cost` checks GET and POST, missing targets and both constant predicates. `field_caps_checks_decoded_content_for_empty_chunked_requests` distinguishes an empty request from invalid whitespace.
- AC-4: `field_caps_refuses_unsupported_filters_before_storage` asserts zero operations on invalid requests. `field_caps_constant_filters_preserve_index_errors_and_warm_cost` compares cold and warm counters.

Five HTTP assertions failed on the prior implementation. Review identified
an additional zero-length chunked request that initially returned 400.
