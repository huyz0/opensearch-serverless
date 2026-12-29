//! What a member waits on before it stops: a stop signal.

/// Waits for `SIGTERM` or `SIGINT`; without signals, until killed.
///
/// # Errors
///
/// No signal handler could be installed.
#[cfg(unix)]
pub(super) fn wait_for_stop() -> Result<(), String> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let mut signals =
        signal_hook::iterator::Signals::new([SIGTERM, SIGINT]).map_err(|e| e.to_string())?;
    let _ = signals.forever().next();
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn wait_for_stop() -> Result<(), String> {
    loop {
        std::thread::park();
    }
}
