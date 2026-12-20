//! The holder's GC thread: it asks the per-node GC whether a pass is due,
//! and, dropped with the node, stops the node's drain.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::boot::renew::Renewal;
use crate::lifecycle::Readiness;
use crate::node_gc::Watch;

/// How often the GC thread asks whether a pass is due.
const GC_TICK: Duration = Duration::from_secs(10);

/// Starts the thread over `gc` (filled once the holder's record is
/// reconciled), reading the GC interval from `live`; its close stops the
/// drain `readiness` names.
///
/// # Errors
///
/// The thread cannot start.
pub(super) fn start(
    gc: &Arc<OnceLock<Arc<Watch>>>,
    live: &Arc<oss_types::settings::Live>,
    readiness: &Arc<Readiness>,
) -> std::io::Result<Renewal> {
    let (watching, settings, stopping) = (Arc::clone(gc), Arc::clone(live), Arc::clone(readiness));
    Renewal::spawn_closing(
        "ebs-gc",
        GC_TICK,
        // A panicking pass must not end the thread whose close stops the
        // drain.
        move || {
            let pass = std::panic::AssertUnwindSafe(|| {
                if let Some(watch) = watching.get() {
                    let every = crate::node_gc::interval(&*settings.current());
                    watch.tick(every, std::time::Instant::now());
                }
            });
            if std::panic::catch_unwind(pass).is_err() {
                oss_obs::error!("ebs gc: a pass panicked; the next tick tries again");
            }
        },
        move || {
            if let Some(drain) = stopping.evacuation() {
                drain.stop();
            }
        },
    )
}
