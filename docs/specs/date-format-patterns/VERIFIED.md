# Verified: date field format patterns on the write side

- AC-1: `a_date_pattern_indexes_its_text_and_reports_a_day_the_month_lacks` in crates/doc/tests/it/document.rs
- AC-1: `a_date_and_time_pattern_reads_its_text` in crates/doc/src/mapping/date_pattern.rs
- AC-2: `a_named_format_reads_as_its_pattern` in crates/doc/src/mapping/date_pattern.rs
- AC-3: `text_the_pattern_does_not_match_is_not_read` in crates/doc/src/mapping/date_pattern.rs
- AC-3: `a_date_pattern_indexes_its_text_and_reports_a_day_the_month_lacks` in crates/doc/tests/it/document.rs
- AC-4: `a_pattern_with_an_unserved_letter_is_not_a_pattern` in crates/doc/src/mapping/date_pattern.rs
