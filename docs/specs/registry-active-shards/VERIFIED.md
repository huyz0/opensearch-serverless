# Verified: registry-active-shards

Over the emulator, the file store and the in-memory store (the three backends of the descriptor tests); counts are exact.

- AC-1: `without_the_bitmap_a_scheduler_visits_every_shard` in crates/meta/tests/it/descriptors/alert_registry.rs.
- AC-2: `a_visit_reads_the_bitmap_and_only_the_shards_it_names` in the same file: 1 request (row `alerting.visit_empty.requests`).
- AC-3: `a_visit_reads_the_bitmap_and_only_the_shards_it_names` in the same file: 1 request, the two tenants' shards named (row `alerting.visit_two_tenants.requests`).
- AC-4: `a_tenant_registered_without_a_bit_is_found_by_the_repair_scan` in the same file: found on the 11th visit after the seed visit.
- Seen red first: the methods did not exist, so the tests did not compile.

Not covered here: the live re-measure on three nodes over RustFS (reported in the thread), a deployment of mixed builds.
