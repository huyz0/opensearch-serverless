# List shard pagination verification

A live OpenSearch 3.10.0 node supplied the inventory, column names, pagination errors and empty response. The earlier Rust revision returned its missing-handler error to `GET /_list`.

- AC-1: `list_discovery_returns_the_stock_route_inventory` checks the UTF-8 text, common response options and rejected help option. Discovery performs zero object-store requests.
- AC-2: `shard_list_validates_paging_and_renders_empty_targets_without_commit_reads` checks the page size bounds, malformed numbers, sorting, corrupt cursors, invalid decoded names and the missing-target response. It also checks that malformed local and time options make no store calls. `shard_list_accepts_an_index_query_selector_with_path_precedence` covers both selector spellings.
- AC-3: `shard_list_resumes_inside_an_index_and_bounds_store_requests` checks the selected stock header aliases in the JSON page. `shard_list_validates_paging_and_renders_empty_targets_without_commit_reads` checks the terminal text cursor.
- AC-4: `shard_list_resumes_inside_an_index_and_bounds_store_requests` resumes after the 2,000th shard and checks the terminal cursor. `shard_list_sorts_named_indices_by_creation_and_meters_the_store_column` checks both named index sort directions.
- AC-5: `shard_list_resumes_after_a_page_of_raw_keys_without_reading_alias_members` checks an empty page after 256 GETs and one LIST, followed by the concrete primary on a one-GET, one-LIST page. `shard_list_bounds_stale_alias_lookups_and_column_help_is_free` checks one descriptor GET and zero stale-member GETs for an oversized alias. The same test checks both help paths with zero requests. `shard_list_sorts_named_indices_by_creation_and_meters_the_store_column` covers optional commit reads and refusal before commit reads above the existing cap. `shard_list_reads_a_descriptor_above_the_legacy_cat_buffer` checks both selectors for a valid descriptor larger than the legacy CAT buffer.
- AC-6: `list_shards_and_discovery_require_all_access` checks denial and access in the assembled authenticated node for all three routes.

The eleven focused shard tests and the assembled authorization test passed on the in-process object-store emulator.
