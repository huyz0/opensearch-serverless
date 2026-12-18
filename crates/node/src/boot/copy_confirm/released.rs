//! How the writer looks at a shard it let go of whose log runs wait
//! (docs/specs/ebs-accept, EA-vi design G): its index's descriptor and its
//! commit register, through the drain's reads.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;

use super::ebs_drain::deleted_check;
use crate::boot::BootError;
use crate::boot::config::NodeConfig;
use crate::boot::renew::Renewal;
use crate::ebs_drain::{Commits, DrainCommits, Look};
use crate::writer::{Fate, WriterRole};

/// How often the thread looks at a few due released shards.
const TICK: Duration = Duration::from_secs(5);

/// Installs the look on `role` and starts the thread that runs its passes,
/// apart from the lease renewal so a slow store never delays a renewal; a
/// node whose descriptor store cannot be built tracks nothing (its
/// released runs wait for the process to end).
///
/// # Errors
///
/// The thread cannot start.
pub(super) fn wire(
    role: &Arc<WriterRole>,
    config: &NodeConfig,
    store: (&crate::meta_registers::MetaRegisters, &Arc<dyn BlobStore>),
) -> Result<Option<Renewal>, BootError> {
    let commits = match deleted_check(config, store) {
        Ok(commits) => commits,
        Err(e) => {
            oss_obs::warn!("released log runs: not looked at", why = &e.to_string());
            return Ok(None);
        }
    };
    role.set_released_look(Box::new(move |name, uuid, shard, term| {
        fate(&commits, (name, uuid, shard), term)
    }));
    let passing = Arc::clone(role);
    Renewal::spawn_named("released-runs", TICK, move || {
        passing.released_pass();
    })
    .map(Some)
    .map_err(|e| BootError::Cluster(format!("the released log runs thread: {e}")))
}

/// What `commits` says of shard `shard` of index `name` (uuid `uuid`)
/// whose records this node wrote under `term`.
fn fate(commits: &DrainCommits, (name, uuid, shard): (&str, &str, u32), term: i64) -> Fate {
    match commits.look(name, uuid, shard) {
        Look::Commit { term: newest, .. } if i64::try_from(newest).unwrap_or(i64::MAX) > term => {
            Fate::Done
        }
        // Gone is also a shard the index's layout lacks: only a descriptor
        // gone, or of another index, ends the runs (one more descriptor
        // read); a shard the layout lacks waits, up to the look bound.
        Look::Gone => match commits.on_disks(name, uuid) {
            Ok(None) => Fate::Done,
            _ => Fate::Wait,
        },
        _ => Fate::Wait,
    }
}

#[cfg(test)]
#[path = "released_tests.rs"]
mod tests;
