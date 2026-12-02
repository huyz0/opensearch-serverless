//! Starts the commit push at boot.

use std::sync::Arc;

use oss_cluster::lease::Membership;

use super::BootError;
use super::NodeConfig;
use super::support::Held;

/// Starts the commit push: this node's writer tells its own reader of each
/// commit it publishes, and the readers of the shard through the transport.
pub(super) fn wire_commit_push(
    assembled: &crate::assemble::Assembled,
    client: &Arc<oss_transport::client::Client>,
    auth: &Arc<oss_transport::auth::Authenticator>,
    membership: &Arc<Membership>,
    config: &NodeConfig,
    departed: &Arc<crate::departed::Departed>,
) -> Result<(), BootError> {
    use crate::push_link::{PlacementTargets, TransportPushLink};
    use crate::push_sender::PushSender;
    /// Readers a commit is pushed to besides the owner.
    const READERS: usize = 2;
    let targets = PlacementTargets::new(Held(Arc::clone(membership)), &config.node_id, READERS)
        .with_departed(Arc::clone(departed));
    let link = TransportPushLink::new(
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
    );
    let sink = crate::commit_push::CommitPush::start(
        PushSender::new(targets, link, true),
        Arc::clone(&assembled.search) as Arc<dyn crate::commit_push::LocalTake>,
        config.commit_push,
    )
    .map_err(|e| BootError::Cluster(format!("commit push thread: {e}")))?;
    assembled.role.set_commit_sink(sink);
    Ok(())
}
