# Verified: sampler aggregation

- AC-1: `a_sampler_body_takes_a_shard_size_and_defaults_to_a_hundred` (`crates/reader/src/aggs/bucket/sampler_tests.rs`)
- AC-2: `the_sub_aggregations_see_only_the_top_scored_documents`
- AC-3: `a_sampler_beneath_another_aggregation_is_refused`

Seen red: with the sample's resolve step disabled, AC-2 counted all 200 documents where 10 were sampled, and AC-3 was answered instead of refused.
