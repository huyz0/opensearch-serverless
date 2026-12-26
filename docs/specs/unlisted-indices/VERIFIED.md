# Verified: unlisted indices

Slice 1 is being built. A criterion is unproven until its evidence is written here.

- AC-1: NOT-RUN: the route-node divert is not wired yet. The `oss-rest` divert seam it needs is built: `tests/divert.rs` `without_a_divert_the_same_requests_are_routed_as_before`.
- AC-2: PARTIAL: the seam passes a claimed request through as sent, with any media type, its body unread, its answer unfiltered and its headers seen by the divert (`a_diverted_request_skips_the_route_and_its_checks`). The test was seen failing to build before the seam existed. A claimed request skips the route node's guard (`a_diverted_request_never_meets_the_guard`), and that test was seen failing with the guard left in place.
- AC-3: NOT-RUN: route-node divert not wired yet.
- AC-4: NOT-RUN: route-node divert not wired yet.
- AC-5: NOT-RUN: negative cache not built yet.
- AC-6: NOT-RUN: write gate not built yet.
- AC-7: NOT-RUN: route-node relay not built yet.
- AC-8: NOT-RUN: route-node relay not built yet.
- AC-9: NOT-RUN: upstream setting not built yet.
- AC-10: NOT-RUN: slice 2.
- AC-11: NOT-RUN: slice 2.
- AC-12: NOT-RUN: slice 3.
- AC-13: NOT-RUN: slice 3.
- AC-14: NOT-RUN: slice 4.
- AC-15: NOT-RUN: slice 3.
