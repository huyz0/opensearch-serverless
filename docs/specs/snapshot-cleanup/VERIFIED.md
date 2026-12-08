# Verification

The positive and read-only cases were compared with a stock OpenSearch 3.10.0 filesystem repository. The Rust proof used sockets, the in-process emulator and the current Lucene pin.

- AC-1: `cleanup_validates_time_options_before_repository_lookup` verifies parameter order, the nested numeric cause, the deprecated timeout conflict and the missing repository response. `readonly_and_stock_repository_refusals_do_not_list` checks the stock read-only error.
- AC-2: `cleanup_removes_only_proven_obsolete_generations` checks a released generation and one replaced by an active generation. It keeps the active, unknown, malformed, legacy and other-repository markers.
- AC-3: `cleanup_removes_only_proven_obsolete_generations` verifies both nonzero counters, an ignored JSON body and an empty repeat. `cleanup_refuses_an_overfull_marker_page_before_reading_or_deleting_markers` checks refusal before any delete.
- AC-4: `repository_cleanup_has_its_stock_action` checks the action. The socket cases meter one LIST, candidate register reads, the batch delete and zero PUTs. They also verify zero LIST and DELETE for read-only and external stock-format repositories.
