//! The thread that runs the janitor pass.
//!
//! The shell's `BackgroundReconciler` runs its collector passes on a
//! schedule; this is that schedule for [`JanitorPass::run`].

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use oss_janitor::gc::Config;

use super::{JanitorPass, JanitorReport};

/// What a pass's sweeps are told, read at the start of each pass so a
/// dynamic setting takes effect without a restart.
pub type SweepConfig = Box<dyn Fn() -> Config + Send + Sync>;

/// Runs [`JanitorPass::run`] every interval until dropped.
pub struct JanitorTimer {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl JanitorTimer {
    /// Starts the thread: one pass every `every`, under the config `sweep`
    /// answers at that moment.
    pub fn spawn(pass: Arc<JanitorPass>, every: Duration, sweep: SweepConfig) -> Self {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("janitor-timer".to_owned())
            .spawn(move || {
                // What the last pass said needed attention: a repeat of it
                // is not printed again every interval.
                let mut last_logged: Option<String> = None;
                loop {
                    if wait_for_stop_or_tick(&signal, every) {
                        return;
                    }
                    let line = attention(&pass.run(sweep()));
                    if line != last_logged {
                        if let Some(line) = &line {
                            eprintln!("{line}");
                        }
                        last_logged = line;
                    }
                }
            })
            .ok();
        Self { stop, thread }
    }
}

fn wait_for_stop_or_tick(signal: &(Mutex<bool>, Condvar), every: Duration) -> bool {
    let (flag, wake) = signal;
    let stopped = flag.lock().unwrap_or_else(PoisonError::into_inner);
    if *stopped {
        return true;
    }
    // A wake that is not the drop's (spurious) runs the pass a
    // little early, which the pass does not mind.
    let (stopped, _) = wake
        .wait_timeout(stopped, every)
        .unwrap_or_else(PoisonError::into_inner);
    *stopped
}

/// What a pass reports that an operator should see: it swept nothing, or a
/// shard's sweep failed. `None` for a pass that did what it was asked.
fn attention(report: &JanitorReport) -> Option<String> {
    if let Some(why) = &report.skipped {
        return Some(format!("janitor pass swept nothing: {why}"));
    }
    if report.failed.is_empty() {
        return None;
    }
    Some(format!(
        "janitor pass: {} shard sweeps failed, first: {}",
        report.failed.len(),
        report.failed.first().map_or("", String::as_str)
    ))
}

impl Drop for JanitorTimer {
    fn drop(&mut self) {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            // A pass that panicked already ended the thread.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_sent_before_the_wait_does_not_wait_out_the_interval() {
        let signal = (Mutex::new(true), Condvar::new());
        let started = std::time::Instant::now();
        assert!(wait_for_stop_or_tick(&signal, Duration::from_secs(60)));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a stop already sent waited out the janitor interval"
        );
    }

    #[test]
    fn an_unstopped_timer_can_reach_its_next_tick() {
        let signal = (Mutex::new(false), Condvar::new());
        assert!(!wait_for_stop_or_tick(&signal, Duration::ZERO));
    }

    #[test]
    fn a_skipped_pass_names_its_reason() {
        let report = JanitorReport {
            skipped: Some("more points in time are live than the cap".to_owned()),
            ..JanitorReport::default()
        };
        let line = attention(&report).expect("said");
        assert!(line.contains("swept nothing") && line.contains("than the cap"));
    }

    #[test]
    fn failed_sweeps_are_counted_with_the_first() {
        let report = JanitorReport {
            failed: vec!["[a][0] x".to_owned(), "[b][1] y".to_owned()],
            ..JanitorReport::default()
        };
        let line = attention(&report).expect("said");
        assert!(line.contains("2 shard sweeps failed") && line.contains("[a][0] x"));
    }

    #[test]
    fn a_clean_pass_says_nothing() {
        assert_eq!(attention(&JanitorReport::default()), None);
    }
}
