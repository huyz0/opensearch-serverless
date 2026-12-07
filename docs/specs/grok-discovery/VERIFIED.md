# Verification

- AC-1: `grok_discovery_streams_the_whole_bank_in_default_and_sorted_order` checks both JSON response orders, all 312 entries and identical expressions. Loading the 20 pinned release resource files in the Java loader's order matched every name and value from both live stock responses.
- AC-2: `grok_discovery_validates_the_stock_sort_option` and `grok_discovery_requires_the_stock_ingest_action` check sort input errors, whitespace, strict authorization and the projected `patterns.WORD` value through the REST server.
- AC-3: `grok_discovery_streams_the_whole_bank_in_default_and_sorted_order` verifies the JSON media type and unchanged object-store counters across default, sorted and projected reads.
