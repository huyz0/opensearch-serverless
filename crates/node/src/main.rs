//! Entry point. Kept to wiring only; logic lives in the library so it can be
//! tested.

#[cfg(all(feature = "reader", feature = "writer"))]
use oss_node::boot::persisted::node_settings::NodeSettings;

#[cfg(all(feature = "reader", feature = "writer"))]
fn main() -> std::process::ExitCode {
    if std::env::args().nth(1).as_deref() == Some("branch") {
        return match oss_node::boot::branch::command(std::env::args().skip(2), |key| {
            std::env::var(key).ok()
        }) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("branch: {error}");
                std::process::ExitCode::from(2)
            }
        };
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let settings = match NodeSettings::from_process(&args) {
        Ok(settings) => settings,
        Err(why) => {
            eprintln!("opensearch-serverless node: {why}");
            return std::process::ExitCode::from(2);
        }
    };
    match oss_node::profile::run(&settings, serverless) {
        Ok(status) => status,
        Err(why) => {
            for warning in settings.warnings() {
                eprintln!("opensearch-serverless node: {warning}");
            }
            eprintln!("opensearch-serverless node: {why}");
            std::process::ExitCode::from(2)
        }
    }
}

/// The serverless node: its configuration, start, stop and retirement.
#[cfg(all(feature = "reader", feature = "writer"))]
fn serverless(settings: &NodeSettings) -> std::process::ExitCode {
    let config = match oss_node::boot::persisted::node_config(|key| settings.get(key)) {
        Ok((config, warnings)) => {
            for warning in settings.warnings().iter().chain(&warnings) {
                eprintln!("opensearch-serverless node: {warning}");
            }
            for key in settings.unread() {
                eprintln!("opensearch-serverless node: [{key}] is set but nothing read it");
            }
            config
        }
        Err(why) => {
            eprintln!("opensearch-serverless node: {why}");
            return std::process::ExitCode::from(2);
        }
    };
    oss_obs::log::set_node(&config.node_id.to_string());
    #[cfg(not(feature = "extensions"))]
    if std::env::var("OSS_EXTENSIONS_PERCENT").is_ok_and(|v| v.trim() != "0") {
        eprintln!(
            "opensearch-serverless node: OSS_EXTENSIONS_PERCENT is ignored: built without the `extensions` feature"
        );
    }
    let node = match oss_node::boot::start(&config) {
        Ok(node) => node,
        Err(why) => {
            eprintln!("opensearch-serverless node: {why}");
            return if oss_node::plugins::stuck_exit_requested() {
                std::process::ExitCode::from(oss_node::plugins::STUCK_EXIT_STATUS)
            } else {
                std::process::ExitCode::FAILURE
            };
        }
    };
    for line in oss_node::boot::seams::lines(&config) {
        eprintln!("opensearch-serverless node: {line}");
    }
    // The handlers are in place before the listening line, so a supervisor
    // that signals as soon as it reads the line is heard.
    let stop = match listen_for_stop() {
        Ok(stop) => stop,
        Err(why) => {
            eprintln!("opensearch-serverless node: {why}");
            return std::process::ExitCode::FAILURE;
        }
    };
    println!(
        "opensearch-serverless node {} listening on {}",
        config.node_id,
        node.addr()
    );
    match stop.recv().map_err(|e| format!("signal thread ended: {e}")) {
        // A supervisor's stop drains first; Ctrl-C at a terminal does not.
        Ok(Stop::Terminate) => {
            node.drain_for_stop(config.stop_drain_millis);
        }
        Ok(Stop::Interrupt) => {}
        Err(why) => {
            eprintln!("opensearch-serverless node: {why}");
            return std::process::ExitCode::FAILURE;
        }
    }
    let kept_cache = node.kept_cache();
    let retired = oss_node::boot::retire_within(node, config.retire_timeout_millis);
    // A stop we were asked for is not a crash: the native plugins active in
    // this run are not counted against them at the next start.
    #[cfg(feature = "plugins-native")]
    oss_node::plugins::release_crash_markers();
    let report = match retired {
        oss_node::boot::Retired::Done(report) => {
            // After the lease is released: the save's syncs hold nothing.
            if let Some(cache) = kept_cache {
                cache.save();
            }
            report
        }
        oss_node::boot::Retired::Overran => {
            eprintln!(
                "opensearch-serverless node: retiring outlasted its limit; leaving the shards to the lease"
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    println!(
        "opensearch-serverless node {} retired: {} shards slept, {} heads given back, {} busy, {} failed, {} unfinished",
        config.node_id,
        report.hibernated,
        report.given_back,
        report.busy,
        report.failed.len(),
        report.unfinished
    );
    for failed in &report.failed {
        eprintln!("opensearch-serverless node: not published: {failed}");
    }
    // 0: retired, or left to the lease (busy shards, a timeout of 0); 1: a
    // shard failed to publish or the deadline passed first.
    if oss_node::plugins::stuck_exit_requested() {
        // A native plugin's stuck calls ended the node: a status of its own
        // tells the supervisor why it restarts.
        return std::process::ExitCode::from(oss_node::plugins::STUCK_EXIT_STATUS);
    }
    if report.failed.is_empty() && report.unfinished == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

/// How the process was told to stop.
#[cfg(all(feature = "reader", feature = "writer"))]
#[cfg_attr(not(unix), allow(dead_code))]
enum Stop {
    /// `SIGTERM`, a supervisor's stop.
    Terminate,
    /// `SIGINT`, Ctrl-C.
    Interrupt,
}

/// Installs the stop handlers (`SIGTERM`, `SIGINT`) and answers the first
/// signal on the returned channel; a second signal while the node drains or
/// retires ends the process at once with status 130, and a killed process
/// leaves its lease to lapse in one lifetime.
#[cfg(all(unix, feature = "reader", feature = "writer"))]
fn listen_for_stop() -> Result<std::sync::mpsc::Receiver<Stop>, String> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT])
        .map_err(|e| format!("no signal handler: {e}"))?;
    let (first, wait) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut seen = 0usize;
        for signal in signals.forever() {
            seen = seen.saturating_add(1);
            if seen == 1 {
                let _ = first.try_send(if signal == SIGINT {
                    Stop::Interrupt
                } else {
                    Stop::Terminate
                });
            } else {
                std::process::exit(130);
            }
        }
    });
    Ok(wait)
}

/// Without signals to wait for, runs until the process is killed: the
/// sender is kept alive, so the channel never answers.
#[cfg(all(not(unix), feature = "reader", feature = "writer"))]
fn listen_for_stop() -> Result<std::sync::mpsc::Receiver<Stop>, String> {
    let (send, wait) = std::sync::mpsc::sync_channel(1);
    std::mem::forget(send);
    Ok(wait)
}

#[cfg(not(all(feature = "reader", feature = "writer")))]
fn main() {
    let roles: Vec<&str> = oss_node::enabled_roles()
        .into_iter()
        .map(oss_node::Role::name)
        .collect();
    println!("opensearch-serverless node, roles: {}", roles.join(", "));
}
