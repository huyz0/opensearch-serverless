//! The holder's checksum scrub (docs/specs/ebs-scrub): a thread that ticks
//! once a second at the persisted rate, its cursor in a file beside the
//! local copies, written again when the thread stops.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::boot::BootError;
use crate::boot::renew::Renewal;
use std::collections::HashMap;

use crate::ebs_drain::{Commits as _, DrainCommits, Look};
use crate::local_copy::{LocalCopies, ScrubRun, ScrubSource, ScrubSources};
use oss_types::settings::{Live, Source};

/// How often the scrub thread ticks.
pub(super) const TICK: Duration = Duration::from_secs(1);
/// The cursor file, in the local copy directory.
pub(super) const CURSOR_FILE: &str = "scrub.cursor";

/// The scrub's rate in bytes a second; 0, the default, is off.
pub(super) fn rate(source: &dyn Source) -> u64 {
    use crate::copies_setting::SCRUB_BYTES_PER_SECOND;
    let rate = SCRUB_BYTES_PER_SECOND
        .get(source)
        .unwrap_or_else(|_| SCRUB_BYTES_PER_SECOND.default());
    rate.unsigned_abs()
}

/// Starts the scrub over `copies`, its cursor in `dir`, reading its rate
/// from `live` at each tick.
pub(super) fn start(
    copies: Arc<LocalCopies>,
    dir: &std::path::Path,
    live: Arc<Live>,
) -> Result<Renewal, BootError> {
    let run = Arc::new(Mutex::new(ScrubRun::new(Some(dir.join(CURSOR_FILE)))));
    let last = Arc::clone(&run);
    Renewal::spawn_closing(
        "ebs-scrub",
        TICK,
        move || {
            let rate = rate(&*live.current());
            let mut run = run.lock().unwrap_or_else(PoisonError::into_inner);
            copies.scrub_tick(&mut run, rate, TICK, Instant::now());
        },
        // The cursor written at stop, so a restart resumes there.
        move || {
            last.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .save(Instant::now());
        },
    )
    .map_err(|e| BootError::Cluster(format!("the ebs scrub thread: {e}")))
}

/// Indices whose storage mode the scrub remembers, at most; past it, the
/// memo starts again.
const MODES_KNOWN: usize = 4_096;

/// Has the scrub of `copies` copy a bad file of a shard on node disks from
/// the holders and writer its commit names (other than `node_id`); see
/// [`sources`].
pub(super) fn install_sources(copies: &LocalCopies, commits: DrainCommits, node_id: &str) {
    copies.set_scrub_sources(sources(commits, node_id));
}

/// Where a bad file is copied from, read through `commits` on corruption
/// only: the index's mode first (one descriptor read, remembered once
/// found, since a storage mode never changes), then, for an index on node
/// disks, its commit (a descriptor and a register read). A file of an index
/// in the object store is copied from there, as before; one of an index not
/// found, or not read, from nowhere until a retry.
fn sources(commits: DrainCommits, node_id: &str) -> ScrubSources {
    // ALLOC: once a node.
    let me = node_id.to_owned();
    let modes: Mutex<HashMap<(String, String), bool>> = Mutex::default();
    Box::new(move |(index, uuid, number)| {
        let Ok(number) = number.parse::<u32>() else {
            return ScrubSource::Unknown;
        };
        // ALLOC: one key a look-up, short.
        let key = (index.to_owned(), uuid.to_owned());
        let known = modes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .copied();
        let on_disks = match known {
            Some(on_disks) => on_disks,
            None => match commits.on_disks(index, uuid) {
                Ok(Some(on_disks)) => {
                    let mut modes = modes.lock().unwrap_or_else(PoisonError::into_inner);
                    if modes.len() >= MODES_KNOWN {
                        modes.clear();
                    }
                    // ALLOC: one entry an index scrubbed, at most MODES_KNOWN.
                    modes.insert(key, on_disks);
                    on_disks
                }
                Ok(None) | Err(_) => return ScrubSource::Unknown,
            },
        };
        if !on_disks {
            return ScrubSource::Store;
        }
        source(&commits.look(index, uuid, number), &me)
    })
}

/// Where a bad file of a shard of an index on node disks is copied from,
/// by what its look found: the nodes the commit names but `me`; nowhere
/// while the look waits or the index is gone.
fn source(look: &Look, me: &str) -> ScrubSource {
    match look {
        Look::Commit {
            on_disks: Some(named),
            ..
        } => ScrubSource::Peers(
            named
                .iter()
                .filter(|n| n.as_str() != me)
                // ALLOC: at most the manifest's holders and its writer.
                .cloned()
                .collect(),
        ),
        // The index was read on node disks: a look that says otherwise is
        // another index by that name.
        Look::Commit { on_disks: None, .. } | Look::Gone | Look::Wait(_) => ScrubSource::Unknown,
    }
}

#[cfg(test)]
#[path = "scrub_tests.rs"]
mod tests;
