# Verification

The live OpenSearch 3.10.0 comparison sent HTTP/1.1 requests to all four method and path combinations. The Rust socket tests used the assembled Bulk service and in-process object-store emulator.

- AC-1: `streaming_bulk_checks_all_four_methods_and_paths_without_applying_writes` checks the stock status, validation words and typed error for POST and PUT on both paths.
- AC-2: `streaming_bulk_validates_options_before_refusing_the_transport` checks invalid booleans, time and integer causes, batch bounds and unknown query options against the live comparison.
- AC-3: `streaming_bulk_checks_all_four_methods_and_paths_without_applying_writes` sends a valid item and checks unchanged request counters. The route entries reuse the existing authorization rule for ordinary bulk writes.

The focused socket run passed on the pre-ANN dependency pin. Full qualification of this change on the current pin is pending.
