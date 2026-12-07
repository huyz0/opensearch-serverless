# Verification

- AC-1: `alias_write_identifiers_can_come_from_the_body_or_query` checks the route spellings, acknowledgements, saved aliases and identifier precedence, including null body fields retaining path defaults.
- AC-2: `alias_write_identifiers_refuse_missing_names_and_unknown_body_fields_before_store_access` checks the exact errors and verifies that they perform zero object-store operations.
- AC-3: `alias_write_identifiers_can_come_from_the_body_or_query` compares metered operations against the original route. `alias_write_identifiers_preserve_the_all_access_rule` checks restricted and administrative callers.
