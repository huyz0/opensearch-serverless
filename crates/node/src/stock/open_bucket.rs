//! Opening a member's bucket: the serverless writers as the data plane's
//! engine, its reclaim and upkeep, and the lease renewed while it is held.

use std::sync::Arc;

use oss_transport::server::Server;

use super::{MemberConfig, committed, data_plane, placement, shard_actions, stock_shards};

/// Opens the bucket of a member serving a storage mode, sets the serverless
/// writers as the data plane's engine, and starts renewing its lease while
/// the member is held: the lease names the stock ephemeral id and the
/// address the transport listens on.
pub(super) fn open_bucket(
    config: &MemberConfig,
    (data, store): (&Arc<crate::boot::NodeConfig>, Arc<dyn oss_blob::BlobStore>),
    (server, signing): (
        &Server,
        Option<(&data_plane::Signed, &Arc<oss_transport::client::Client>)>,
    ),
    (committed, later, stock): (
        &Arc<committed::Committed>,
        &data_plane::Later,
        Option<&Arc<stock_shards::StockShards>>,
    ),
) -> Result<(data_plane::Fence, data_plane::Bucket), String> {
    let advertise = server.address().to_string();
    let bucket = data_plane::Bucket::over(Arc::clone(data), store, (&config.ephemeral, &advertise))
        .map_err(|e| format!("the bucket: {e}"))?;
    let holding = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate = shard_actions::cluster_growth::gate(committed);
    let writers = data_plane::Writers::over(&bucket, (Arc::clone(&holding), Some(gate)), signing)
        .map_err(|e| format!("the writers: {e}"))?;
    // The stock copies search in the writers' query pool: one pool a node.
    // Their merges too: one gate a node.
    if let Some(stock) = stock {
        stock.share_budget(writers.budget().clone());
        if let Some(merging) = writers.role.merging_shared() {
            stock.share_merging(merging);
        }
    }
    let mut lease = bucket.lease(writers.releaser(), Arc::clone(&holding));
    if let Some((signed, _)) = signing {
        let committer = writers.ebs().map(|ebs| Arc::clone(&ebs.committer));
        signed.keep(data, (&bucket.registers, &bucket.store), committer)?;
        lease = lease.advertising(Arc::clone(&signed.replica));
    }
    let applied = Arc::clone(committed);
    let applied: data_plane::Applied = Arc::new(move || applied.get());
    data_plane::start_upkeep(
        &bucket,
        writers.budget(),
        (&holding, &applied),
        writers.ebs(),
    );
    let snapshots = &data.snapshots;
    let sources = data_plane::Sources {
        roots: oss_blob::SourceRoots::parse(&snapshots.stock_fs_roots, &snapshots.stock_s3_roots),
        s3: crate::boot::config::snapshots::source_s3(&data.store)
            .map(|s3| (s3, data.base.clone())),
    };
    let restorer = bucket
        .registers
        .snapshot_restorer(Arc::clone(&bucket.store), &data.base);
    let applied = Arc::clone(committed);
    let still_there: data_plane::StillThere = Arc::new(move |uuid: &str| {
        applied.get().is_none_or(|state| {
            state
                .metadata
                .indices
                .iter()
                .any(|(_, index)| index.settings.get("index.uuid") == Some(uuid))
        })
    });
    let heads: Arc<dyn data_plane::DeltaHeads> = Arc::new(data_plane::MemberHeads {
        heads: Arc::clone(&bucket.heads),
        node: bucket.config.node_id.clone(),
        ephemeral: bucket.ephemeral.clone(),
    });
    let applied = Arc::clone(committed);
    let closing = data_plane::Closing::over(writers, Arc::new(move || applied.get()));
    let restoring =
        data_plane::Restoring::new(Arc::new(closing), restorer, sources, (still_there, heads));
    let applied = Arc::clone(committed);
    let applied = Arc::new(move || applied.get());
    let engine = data_plane::reclaiming(Arc::new(restoring), &bucket, &config.id, applied)?;
    later.set(Arc::new(engine));
    let listed = Arc::clone(committed);
    let lease = lease.watching(Box::new(move || {
        listed.get().map_or_else(Vec::new, |state| {
            state
                .nodes
                .nodes
                .iter()
                .map(|(_, n)| n)
                .filter(|n| {
                    n.attributes
                        .iter()
                        .any(|(key, _)| key.starts_with(placement::STORAGE_PREFIX))
                })
                // ALLOC: the members listed, once a tick.
                .map(|n| (n.name.clone(), n.ephemeral_id.clone()))
                .collect()
        })
    }));
    let tick = lease.tick();
    let fence = data_plane::Fence::start(
        config.id.clone(),
        Arc::clone(committed),
        Arc::new(lease),
        tick,
    )
    .map_err(|e| format!("the lease thread: {e}"))?;
    Ok((fence, bucket))
}
