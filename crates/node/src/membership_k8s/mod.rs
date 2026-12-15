//! Discovery from the platform: the endpoint slices of the node's headless
//! service, watched on a thread of its own and answered from memory.
//!
//! A hint only. The node reads the leases of whoever this names, through the
//! refresh it already has; an address listed here is never dialled.

mod api;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::provider::{Candidate, Candidates, MembershipProvider, ProviderError, Token};

use api::{Api, Listed, WatchEnd};

/// Where the service account's files are mounted in a pod.
pub const SERVICE_ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

/// The namespace the pod runs in, from the service account's mount.
///
/// # Errors
///
/// A message when the file cannot be read.
pub fn service_account_namespace() -> Result<String, String> {
    api::read_small(std::path::Path::new(&format!(
        "{SERVICE_ACCOUNT}/namespace"
    )))
    .map(|n| n.trim().to_owned())
}

/// What names the service and how to reach the API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The API server's base URL.
    pub api: String,
    /// The namespace of the node's service.
    pub namespace: String,
    /// The headless service whose slices list the fleet.
    pub service: String,
    /// The bearer token, read for each request.
    pub token_file: PathBuf,
    /// The cluster CA; none trusts the public roots.
    pub ca_file: Option<PathBuf>,
    /// The name of the transport port in a slice, else its first port.
    pub port_name: String,
    /// Whether a pod's name is its node id.
    pub pod_is_node_id: bool,
    /// More labels the slices must carry, `key=value` pairs comma separated.
    pub label_selector: Option<String>,
}

/// The clock of the thread.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// The fewest between two lists.
    pub gap: Duration,
    /// The first wait after a failure.
    pub backoff_min: Duration,
    /// The longest wait after failures.
    pub backoff_max: Duration,
    /// How long the server holds one watch.
    pub watch_seconds: u64,
    /// How often a node whose watch is refused lists.
    pub period: Duration,
}

impl Timing {
    /// The values the node runs with: a list a second at most, 1 s doubling
    /// to 60 s after failures, a watch of 300 s.
    pub fn production(period: Duration) -> Self {
        Self {
            gap: Duration::from_secs(1),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            watch_seconds: 300,
            period,
        }
    }
}

/// What the thread has found, and what `poll` hands out.
#[derive(Default)]
struct Shared {
    listed: Mutex<State>,
    stop: AtomicBool,
}

#[derive(Default)]
struct State {
    candidates: Vec<Candidate>,
    /// Counts the changes of the listed set.
    token: u64,
}

/// The Kubernetes provider.
pub struct KubernetesProvider {
    shared: Arc<Shared>,
    period: Duration,
}

impl KubernetesProvider {
    /// Starts the thread that lists and watches.
    ///
    /// # Errors
    ///
    /// A message when the client cannot be built or the thread cannot start.
    pub fn spawn(settings: Settings, timing: Timing) -> Result<Self, String> {
        let api = Api::new(settings, Duration::from_secs(timing.watch_seconds))?;
        let shared = Arc::new(Shared::default());
        let running = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("membership-k8s".to_owned())
            .spawn(move || run(&api, &running, timing))
            .map_err(|e| format!("membership-k8s thread: {e}"))?;
        Ok(Self {
            shared,
            period: timing.period,
        })
    }

    fn snapshot(&self) -> Candidates {
        let state = self
            .shared
            .listed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Candidates {
            token: Token(state.token),
            // ALLOC: the listed candidates, at most the service's pods.
            items: state.candidates.clone(),
        }
    }
}

impl Drop for KubernetesProvider {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }
}

impl MembershipProvider for KubernetesProvider {
    fn period(&self) -> Option<Duration> {
        Some(self.period)
    }

    fn start(&self, _me: &Candidate) -> Result<Candidates, ProviderError> {
        Ok(self.snapshot())
    }

    fn poll(&self, after: Token) -> Result<Option<Candidates>, ProviderError> {
        let now = self.snapshot();
        Ok((now.token != after).then_some(now))
    }

    fn stop(&self, _me: &Candidate) {}
}

fn run(api: &Api, shared: &Shared, timing: Timing) {
    let mut failures = 0_u32;
    let mut watching = true;
    while !shared.stop.load(Ordering::SeqCst) {
        let listed_at = Instant::now();
        let wait = match api.slices() {
            Ok(Listed {
                candidates,
                resource_version,
            }) => {
                publish(shared, candidates);
                if watching {
                    match api.watch(&resource_version, timing.watch_seconds) {
                        WatchEnd::Changed | WatchEnd::Closed => {
                            failures = 0;
                            wait_after_change(timing.gap, listed_at.elapsed())
                        }
                        WatchEnd::Refused => {
                            watching = false;
                            failures = 0;
                            timing.period
                        }
                        WatchEnd::Failed => backoff(&mut failures, timing),
                    }
                } else {
                    failures = 0;
                    timing.period.max(timing.gap)
                }
            }
            Err(_) => backoff(&mut failures, timing),
        };
        sleep(wait, shared);
    }
}

/// How long to wait before listing again after a watch ended: the gap counted
/// from the start of the last list, so a change after a quiet period is listed
/// at once and two lists are never closer than the gap.
fn wait_after_change(gap: Duration, since_list: Duration) -> Duration {
    gap.saturating_sub(since_list)
}

/// Publishes a list; the token moves only when the set does.
fn publish(shared: &Shared, mut candidates: Vec<Candidate>) {
    candidates.sort_by(|a, b| a.address.cmp(&b.address));
    let mut state = shared.listed.lock().unwrap_or_else(PoisonError::into_inner);
    if state.candidates != candidates {
        state.candidates = candidates;
        state.token = state.token.saturating_add(1);
    }
}

/// The wait after another failure: doubling from the first wait to the
/// longest, with up to half of it added from the clock so that nodes that
/// failed together do not come back together.
fn backoff(failures: &mut u32, timing: Timing) -> Duration {
    let doubled = timing
        .backoff_min
        .saturating_mul(1_u32.checked_shl(*failures).unwrap_or(u32::MAX));
    *failures = failures.saturating_add(1);
    let base = doubled.min(timing.backoff_max);
    let nanos = u64::from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos()),
    );
    let extra = u64::try_from(base.as_nanos()).unwrap_or(u64::MAX) / 2;
    base.saturating_add(Duration::from_nanos(
        nanos.checked_rem(extra.max(1)).unwrap_or(0),
    ))
}

fn sleep(total: Duration, shared: &Shared) {
    let end = Instant::now()
        .checked_add(total)
        .unwrap_or_else(Instant::now);
    while !shared.stop.load(Ordering::SeqCst) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}
