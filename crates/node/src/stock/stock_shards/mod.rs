//! Stock shard copies held by this member, when it holds them
//! (`serverless.node.stock_shards`; spec `docs/specs/stock-shards-on-rust`).

mod shards;
pub(crate) mod slot;
mod split;

use std::sync::Arc;

use super::committed::Committed;
use super::config::MemberConfig;
use super::data_plane::Engine;
use super::shard_actions::cluster_growth::gate;

pub(crate) use shards::StockShards;
pub(crate) use split::Split;

/// `engine`, or, on a member holding stock shards, `engine` for the copies
/// of marked indices and the stock engine for every other.
pub(crate) fn over(
    config: &MemberConfig,
    engine: Arc<dyn Engine>,
    committed: &Arc<Committed>,
) -> Arc<dyn Engine> {
    let Some(root) = &config.stock_dir else {
        return engine;
    };
    let stock = StockShards::new(root.clone(), config.id.clone(), gate(committed));
    Arc::new(Split {
        marked: engine,
        stock: Arc::new(stock),
    })
}

#[cfg(test)]
mod tests;
