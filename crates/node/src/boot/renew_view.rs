//! How the lease thread reads the fleet's leases: from a peer's view or
//! the store, and at the digest pace the cluster settings name.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// With `serverless.lease.peer_view` on or the `seeds` membership provider,
/// where a refresh asks a peer for its view first (with `seeds`, a seed when
/// the node knows no peer), and the oldest view it takes (the refresh
/// period); and the cluster settings, for the digest's pace.
pub(crate) fn view_source(
    config: &super::super::NodeConfig,
    (client, auth): (
        &Arc<oss_transport::client::Client>,
        &Arc<oss_transport::auth::Authenticator>,
    ),
    membership: &Arc<oss_cluster::lease::Membership>,
    settings: Arc<oss_types::settings::Live>,
) -> ViewPlan {
    let seeded = config.membership.provider == oss_cluster::provider::SEEDS;
    if seeded && config.membership.seeds.is_empty() {
        oss_obs::warn!(
            "the seeds membership provider has no discovery.seed_hosts; the node takes views from the peers it reads"
        );
    }
    let source = (config.lease_peer_view || seeded).then(|| {
        crate::lease_view::TransportViewSource::new(
            Arc::clone(client),
            Arc::clone(auth),
            Arc::clone(membership),
            &config.node_id,
            config.renew_every().checked_div(8).unwrap_or_default(),
        )
        .with_seeds(
            seeded
                .then(|| {
                    crate::lease_view::Seeds::new(
                        config.membership.seeds.clone(),
                        crate::lease_view::roll(),
                    )
                })
                .flatten(),
        )
    });
    let max_age = i64::try_from(config.refresh_every().as_millis()).unwrap_or(i64::MAX);
    (source, max_age, settings)
}

/// The longest the lease thread waits between ticks, in millis.
const MAX_TICK_MILLIS: i64 = super::MAX_TICK.as_millis() as i64;

/// Where a refresh takes a peer's view from, the oldest it takes, and the
/// cluster settings in force.
pub(crate) type ViewPlan = (
    Option<crate::lease_view::TransportViewSource>,
    i64,
    Arc<oss_types::settings::Live>,
);

/// One refresh of the fleet's leases: from a peer's view when a source is set
/// and one is young enough, else from the store; `None` when it failed. Also
/// made between refresh periods when this node writes the digest and its
/// next write is due (`serverless.lease.digest.fast_min_members`).
pub(crate) fn refresh(
    membership: &oss_cluster::lease::Membership,
    (source, max_age_millis, settings): &ViewPlan,
    due: bool,
) -> Option<oss_cluster::lease::Refreshed> {
    pace(membership, &*settings.current());
    // A peer's dead notice asks for a refresh before the period is up, and
    // the digest writer refreshes when its next digest is due.
    if !(due || membership.take_refresh_request() || membership.digest_due()) {
        return None;
    }
    match source {
        Some(source) => membership
            .refresh_from_peer(
                source,
                *max_age_millis,
                next_refresh_millis(*max_age_millis),
            )
            .ok()
            .map(|(refreshed, _)| refreshed),
        None => membership.refresh().ok(),
    }
}

/// Puts the digest pace the cluster settings name in force; a value the
/// setting refuses keeps the pace in force and is logged once until a
/// value is taken again.
pub(crate) fn pace(
    membership: &oss_cluster::lease::Membership,
    source: &dyn oss_types::settings::Source,
) {
    // Once per refused stretch, not every tick: the tick runs every few
    // seconds while the value stands.
    static REFUSED: AtomicBool = AtomicBool::new(false);
    match oss_cluster::lease::DIGEST_FAST_MIN_MEMBERS.get(source) {
        Ok(min) => {
            REFUSED.store(false, Ordering::Relaxed);
            membership.set_digest_fast_min_members(usize::try_from(min).unwrap_or(0));
        }
        Err(why) => {
            if !REFUSED.swap(true, Ordering::Relaxed) {
                oss_obs::warn!(
                    "cluster setting refused, the lease digest pace in force is kept",
                    why = &why.message
                );
            }
        }
    }
}

/// The longest until a node refreshes again after a refresh with a period of
/// `max_age_millis`: the next comes a period later, at the latest a tick
/// after, and a tick is never longer than the period.
pub(crate) fn next_refresh_millis(max_age_millis: i64) -> i64 {
    max_age_millis.saturating_add(max_age_millis.min(MAX_TICK_MILLIS))
}
