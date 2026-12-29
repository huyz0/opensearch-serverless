//! oss-transport's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 12 linked 12 times.

mod search_shard;
mod search_shard_aggs;
mod search_shard_geo_distance;
mod search_shard_histogram;
mod search_shard_knn;
mod search_shard_match;
mod search_shard_num_histogram;
mod search_shard_pipeline;
mod search_shard_range;
mod search_shard_rare_multi;
mod search_shard_terms;
mod search_shard_text;
mod wire;
