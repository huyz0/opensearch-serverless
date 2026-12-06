# Verification

- AC-1: `alias_head_expands_a_concrete_alias_selector_without_listing` tests named and unnamed HEAD on an alias, including overlapping members, a distinct member and a missing alias. Disposable 3.10.0 indices and aliases confirmed the expected statuses.
- AC-2: `alias_head_expands_a_concrete_alias_selector_without_listing` checks that HEAD sends an empty body. Existing route method and authorization fixtures passed with the selector.
- AC-3: `alias_head_expands_a_concrete_alias_selector_without_listing` checks exact GET counts and zero other operations. `alias_head_rejects_wide_membership_before_reading_any_member` checks 429 before member reads on a 65-member record. The `alias_head_selector_fits_the_default_request_body_pool` regression uses the production size for both register buffers and a member at the 8 MiB mapping limit. Admission bounds each field before the decoder constructs it.
