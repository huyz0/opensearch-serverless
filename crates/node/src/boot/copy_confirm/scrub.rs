//! The holder's checksum scrub (docs/specs/ebs-scrub): a thread that ticks
//! once a second at the persisted rate, its cursor in a file beside the
//! local copies, written again when the thread stops.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::boot::BootError;
use crate::boot::renew::Renewal;
use crate::local_copy::{LocalCopies, ScrubRun};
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
