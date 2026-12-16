//! The thread that sheds held shards past the high disk mark through the
//! drain's gates (docs/specs/ebs-accept, EA-vi design S): apart from the
//! settings poll, whose own shed makes no request, since a copy-first
//! shed reads registers and waits for other holders.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::boot::renew::Renewal;
use crate::ebs_drain::{Evacuation, ShedBackoff};
use crate::local_copy::LocalCopies;

/// How often the thread looks at the disk.
const TICK: Duration = Duration::from_secs(10);

/// Starts the thread over `copies` and the drain `evacuation` (filled once
/// the holder's record is reconciled), reading the shed's idle window from
/// `live`: past high, a tick sheds through [`Evacuation::shed_pass`],
/// waiting longer after each pass that let nothing go (up to
/// [`crate::ebs_drain::BACKOFF_MOST`]).
///
/// # Errors
///
/// The thread cannot start.
pub(super) fn start(
    evacuation: &Arc<OnceLock<Arc<Evacuation>>>,
    copies: &Arc<LocalCopies>,
    live: &Arc<oss_types::settings::Live>,
) -> std::io::Result<Renewal> {
    let (drain, held, settings) = (Arc::clone(evacuation), Arc::clone(copies), Arc::clone(live));
    let since = Instant::now();
    let backoff = Mutex::new(ShedBackoff::new(TICK));
    Renewal::spawn_named("ebs-shed", TICK, move || {
        let Some(drain) = drain.get() else {
            return;
        };
        let Some(idle) = crate::disk_class::shed::idle_after(&*settings.current()) else {
            return;
        };
        let mut backoff = backoff.lock().unwrap_or_else(PoisonError::into_inner);
        if !held.past_high() {
            backoff.under_high();
            return;
        }
        if !backoff.due(Instant::now()) {
            return;
        }
        let pass = drain.shed_pass(&*held, (idle, since), &Instant::now);
        backoff.after(&pass, Instant::now());
        if !pass.waiting.is_empty() || pass.touched > 0 {
            oss_obs::warn!(
                "ebs shed: past the high mark, kept",
                pass = &format!("{pass:?}")
            );
        }
    })
}
