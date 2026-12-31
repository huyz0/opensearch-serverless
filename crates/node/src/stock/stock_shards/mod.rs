//! Stock shard copies held by this member, when it holds them
//! (`serverless.node.stock_shards`; spec `docs/specs/stock-shards-on-rust`).

mod gcp_sync;
mod handoff;
mod lease_state;
mod lease_sync;
mod lost;
mod merge_runs;
mod merging;
mod on_disk;
mod peers;
mod permits;
mod primary_broadcast;
mod primary_bulk;
mod primary_group;
mod primary_source;
mod primary_writes;
mod promotion;
mod read_ahead;
mod recovery;
mod recovery_after;
mod relocation_source;
mod replica_permit;
mod replica_retry;
mod replica_syncs;
mod replica_writes;
mod replicas;
mod schema;
mod search;
mod shard_state;
mod shards;
pub(crate) mod slot;
mod split;
mod state_file;
mod target_actions;
mod translog_wire;
mod upkeep;

use std::sync::Arc;

use oss_transport::client::Client;
use oss_transport::server::Handlers;

use super::committed::Committed;
use super::config::MemberConfig;
use super::data_plane::Engine;
use super::shard_actions::cluster_growth::gate;
use super::shard_actions::replicate::Replicate;
use super::shard_actions::{Member, Shards};

pub(crate) use merging::StockMerging;
pub(crate) use shards::StockShards;
pub(crate) use split::Split;

/// `engine`, or, on a member holding stock shards, `engine` for the copies
/// of marked indices and the stock engine for every other, which a
/// replica's recovery asks of its primary over `client`; with the stock
/// engine, for its handlers.
pub(crate) fn over(
    config: &MemberConfig,
    engine: Arc<dyn Engine>,
    (committed, client): (&Arc<Committed>, &Arc<Client>),
) -> (Arc<dyn Engine>, Option<Arc<StockShards>>) {
    let Some(root) = &config.stock_dir else {
        return (engine, None);
    };
    let merging = StockMerging::of(&config.stock_merge, committed);
    let recoveries = Arc::new(
        recovery::Recoveries::new(
            Arc::clone(committed),
            config.id.clone(),
            (
                Arc::new(recovery::OverClient(Arc::clone(client))),
                Arc::new(peers::OverClient(Arc::clone(client))),
            ),
        )
        .merging(merging.clone()),
    );
    let stock = Arc::new(
        StockShards::new(root.clone(), config.id.clone(), gate(committed), recoveries)
            .searching(config.stock_query_bytes)
            .merging(merging),
    );
    upkeep::start(&stock);
    let split = Arc::new(Split {
        marked: engine,
        stock: Arc::clone(&stock),
    });
    (split, Some(stock))
}

/// Adds the actions a stock replica held here takes from its primary: the
/// recovery's target actions and the replica phases of syncs, writes,
/// refreshes, flushes and resyncs, the bulk's in place of the shard
/// actions' refusal, so after them; and the recovery a stock primary held
/// here is the source of, which the data plane then leaves in place. A
/// member holding no stock shards adds none.
pub(crate) fn add_handlers(handlers: &mut Handlers, stock: Option<&Arc<StockShards>>) {
    if let Some(stock) = stock {
        target_actions::add(handlers, stock);
        replica_syncs::add(handlers, stock);
        replica_writes::add(handlers, stock);
        primary_source::add(handlers, stock);
    }
}

/// Adds the shard actions' handlers over `shards` with what `member`
/// gives them, then, on a member holding stock shards, the stock
/// replica's, whose bulk replica phase takes the place of theirs; a stock
/// primary's bulks are then sent to its copies.
pub(crate) fn add_with_shard_actions(
    handlers: &mut Handlers,
    shards: Arc<dyn Shards>,
    member: Member,
    stock: Option<&Arc<StockShards>>,
) {
    let data_path = stock.map(|s| {
        let s = Arc::clone(s);
        Arc::new(move |shard: &oss_stock_wire::shard::ShardId| {
            // ALLOC: the directory's name, once a copy's statistics.
            s.slot(shard).map(|_| s.root.display().to_string())
        }) as super::shard_actions::DataPath
    });
    let member = Member {
        replicate: stock.map(|s| Arc::clone(s) as Arc<dyn Replicate>),
        data_path,
        ..member
    };
    super::shard_actions::add(handlers, shards, member);
    add_handlers(handlers, stock);
}

#[cfg(test)]
mod lease_sync_tests;
#[cfg(test)]
mod lease_tests;
#[cfg(test)]
mod merge_runs_tests;
#[cfg(test)]
mod over_client_tests;
#[cfg(test)]
mod primary_broadcast_tests;
#[cfg(test)]
mod primary_bulk_tests;
#[cfg(test)]
mod primary_source_tests;
#[cfg(test)]
mod primary_writes_tests;
#[cfg(test)]
mod promotion_tests;
#[cfg(test)]
mod recovery_support;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod relocation_source_tests;
#[cfg(test)]
mod relocation_tests;
#[cfg(test)]
mod replica_follow_tests;
#[cfg(test)]
mod replica_retry_tests;
#[cfg(test)]
mod replica_support;
#[cfg(test)]
mod replica_writes_tests;
#[cfg(test)]
mod search_budget_tests;
#[cfg(test)]
mod search_refresh_tests;
#[cfg(test)]
mod source_leases_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod upkeep_tests;
