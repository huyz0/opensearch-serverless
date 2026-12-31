//! The loop on a simulated clock, with a fake provider and a fake view.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_cluster::provider::{Candidates, ProviderError, S3LeaseProvider};

use super::*;

struct Fake {
    period: Option<Duration>,
    answers: Mutex<Vec<Result<Option<Candidates>, ProviderError>>>,
    polls: AtomicUsize,
    stops: AtomicUsize,
}

impl Fake {
    fn new(period: Duration, answers: Vec<Result<Option<Candidates>, ProviderError>>) -> Arc<Self> {
        Arc::new(Self {
            period: Some(period),
            answers: Mutex::new(answers),
            polls: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
        })
    }
}

impl MembershipProvider for Fake {
    fn period(&self) -> Option<Duration> {
        self.period
    }
    fn start(&self, _: &Candidate) -> Result<Candidates, ProviderError> {
        Err(ProviderError::Unavailable("not yet".to_owned()))
    }
    fn poll(&self, _: Token) -> Result<Option<Candidates>, ProviderError> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        let mut answers = self.answers.lock().expect("lock");
        if answers.is_empty() {
            return Ok(None);
        }
        answers.remove(0)
    }
    fn stop(&self, _: &Candidate) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct View {
    live: Mutex<Vec<String>>,
    fails: bool,
    asked: Mutex<Vec<Vec<String>>>,
}

impl Target for View {
    fn refresh(&self, named: &[String]) -> Option<Vec<String>> {
        self.asked.lock().expect("lock").push(named.to_vec());
        (!self.fails).then(|| self.live.lock().expect("lock").clone())
    }
}

fn reads() -> Arc<ReadClock> {
    Arc::new(ReadClock::default())
}

fn me() -> Candidate {
    Candidate {
        node_id: Some("a".to_owned()),
        address: "10.0.0.1:9300".to_owned(),
    }
}

fn listing(ids: &[&str]) -> Candidates {
    Candidates {
        token: Token(1),
        items: ids
            .iter()
            .map(|id| Candidate {
                node_id: Some((*id).to_owned()),
                address: "10.0.0.9:9300".to_owned(),
            })
            .collect(),
    }
}

fn run(provider: Arc<Fake>, view: &Arc<View>) -> ProviderLoop {
    ProviderLoop::new(
        provider,
        Arc::clone(view) as Arc<dyn Target>,
        me(),
        512,
        reads(),
    )
    .expect("a loop")
}

#[test]
fn a_provider_with_no_period_gets_no_loop() {
    let view: Arc<dyn Target> = Arc::new(View::default());
    assert!(ProviderLoop::new(Arc::new(S3LeaseProvider), view, me(), 512, reads()).is_none());
}

#[test]
fn it_polls_once_a_period_and_clamps_the_period() {
    for (declared, clamped) in [
        (Duration::from_millis(100), 1_000_u64),
        (Duration::from_secs(2), 2_000),
        (Duration::from_secs(3_600), 30_000),
    ] {
        let provider = Fake::new(declared, vec![]);
        let view = Arc::new(View::default());
        let mut looping = run(Arc::clone(&provider), &view);
        for now in (0..=clamped * 10).step_by(100) {
            looping.step(now);
        }
        assert_eq!(provider.polls.load(Ordering::SeqCst), 10, "{declared:?}");
    }
}

#[test]
fn a_reported_change_refreshes_naming_the_candidate_then_leaves_it_be_once_found() {
    let provider = Fake::new(Duration::from_secs(2), vec![Ok(Some(listing(&["b"])))]);
    let view = Arc::new(View::default());
    view.live.lock().expect("lock").push("b".to_owned());
    let mut looping = run(provider, &view);
    for now in (0..=20_000).step_by(100) {
        looping.step(now);
    }
    let asked = view.asked.lock().expect("lock").clone();
    assert_eq!(asked, vec![vec!["b".to_owned()]], "one refresh, naming b");
}

#[test]
fn a_candidate_with_no_lease_is_retried_three_times_and_then_left_alone() {
    let provider = Fake::new(Duration::from_secs(2), vec![Ok(Some(listing(&["b"])))]);
    let view = Arc::new(View::default());
    let mut looping = run(provider, &view);
    for now in (0..=120_000).step_by(100) {
        looping.step(now);
    }
    let named = view
        .asked
        .lock()
        .expect("lock")
        .iter()
        .filter(|n| !n.is_empty())
        .count();
    assert_eq!(named, 4, "the first read and three retries");
}

#[test]
fn an_empty_list_refreshes_once_naming_no_one() {
    let provider = Fake::new(Duration::from_secs(2), vec![Ok(Some(listing(&[])))]);
    let view = Arc::new(View::default());
    let mut looping = run(provider, &view);
    for now in (0..=20_000).step_by(100) {
        looping.step(now);
    }
    assert_eq!(
        *view.asked.lock().expect("lock"),
        vec![Vec::<String>::new()]
    );
}

#[test]
fn a_poll_that_errors_changes_nothing_and_the_period_goes_on() {
    let boom = || Err(ProviderError::Unavailable("down".to_owned()));
    let provider = Fake::new(Duration::from_secs(2), vec![boom(), boom(), boom()]);
    let view = Arc::new(View::default());
    let mut looping = run(Arc::clone(&provider), &view);
    for now in (0..=20_000).step_by(100) {
        looping.step(now);
    }
    assert!(view.asked.lock().expect("lock").is_empty());
    assert!(provider.polls.load(Ordering::SeqCst) >= 9);
}

#[test]
fn a_failed_refresh_counts_as_a_miss_not_a_storm() {
    let provider = Fake::new(Duration::from_secs(2), vec![Ok(Some(listing(&["b"])))]);
    let view = Arc::new(View {
        fails: true,
        ..View::default()
    });
    let mut looping = run(provider, &view);
    for now in (0..=120_000).step_by(100) {
        looping.step(now);
    }
    assert_eq!(view.asked.lock().expect("lock").len(), 4);
}

#[test]
fn stop_reaches_the_provider() {
    let provider = Fake::new(Duration::from_secs(2), vec![]);
    let view = Arc::new(View::default());
    run(Arc::clone(&provider), &view).stop();
    assert_eq!(provider.stops.load(Ordering::SeqCst), 1);
}

mod hour {
    use super::*;
    use oss_blob::{BlobStore, Emulator};

    #[test]
    fn an_hour_of_polls_with_no_change_makes_no_blob_request() {
        let store = Arc::new(Emulator::new(1 << 20, 1));
        let blob: Arc<dyn BlobStore> = store.clone();
        let clock: Arc<dyn oss_cluster::LeaseClock> = Arc::new(oss_cluster::SystemClock);
        let config = oss_cluster::LeaseConfig {
            ttl_millis: 30_000,
            max_members: 16,
            conditional_deletes: false,
        };
        let membership = Arc::new(Membership::new(blob, "d/", clock, config).expect("membership"));
        let provider = Fake::new(Duration::from_secs(2), vec![]);
        let mut looping = ProviderLoop::new(
            Arc::clone(&provider) as Arc<dyn MembershipProvider>,
            membership as Arc<dyn Target>,
            me(),
            16,
            reads(),
        )
        .expect("a loop");
        let before = store.meter().total();
        for second in 0..3_600_u64 {
            looping.step(second * 1_000);
        }
        let polls = provider.polls.load(Ordering::SeqCst);
        assert_eq!(polls, 1_799, "polled every 2 s");
        assert_eq!(store.meter().total() - before, 0, "no blob request");
    }
}

#[cfg(not(feature = "kubernetes"))]
#[test]
fn the_kubernetes_provider_is_refused_in_a_build_without_it() {
    let lookup = |k: &str| match k {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some("/data".to_owned()),
        "OSS_MEMBERSHIP_PROVIDER" => Some("kubernetes".to_owned()),
        "OSS_MEMBERSHIP_K8S_SERVICE" => Some("oss".to_owned()),
        _ => None,
    };
    let config = NodeConfig::from_lookup(lookup).expect("valid");
    let err = build(&config, &crate::lifecycle_bus::Bus::default())
        .err()
        .expect("refused");
    assert!(err.to_string().contains("kubernetes"), "{err}");
}

#[test]
fn a_plugin_provider_with_no_plugin_system_is_none_and_not_an_error() {
    let lookup = |k: &str| match k {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some("/data".to_owned()),
        "OSS_MEMBERSHIP_PROVIDER" => Some("plugin:kube".to_owned()),
        _ => None,
    };
    let config = NodeConfig::from_lookup(lookup).expect("valid");
    let bus = crate::lifecycle_bus::Bus::default();
    assert!(build(&config, &bus).expect("not an error").is_none());
}

#[test]
fn a_read_an_announce_just_made_holds_the_provider_refresh() {
    let provider = Fake::new(Duration::from_secs(2), vec![Ok(Some(listing(&["b"])))]);
    let view = Arc::new(View::default());
    let shared = reads();
    let mut looping = ProviderLoop::new(
        provider as Arc<dyn MembershipProvider>,
        Arc::clone(&view) as Arc<dyn Target>,
        me(),
        512,
        Arc::clone(&shared),
    )
    .expect("a loop");
    looping.step(0);
    shared.stamp();
    looping.step(2_000);
    assert!(view.asked.lock().expect("lock").is_empty());
}

#[test]
fn a_refresh_the_provider_runs_stamps_the_shared_clock() {
    let provider = Fake::new(Duration::from_secs(2), vec![Ok(Some(listing(&["b"])))]);
    let view = Arc::new(View::default());
    let shared = reads();
    let mut looping = ProviderLoop::new(
        provider as Arc<dyn MembershipProvider>,
        Arc::clone(&view) as Arc<dyn Target>,
        me(),
        512,
        Arc::clone(&shared),
    )
    .expect("a loop");
    assert!(shared.since().is_none());
    looping.step(0);
    looping.step(2_000);
    assert_eq!(view.asked.lock().expect("lock").len(), 1);
    assert!(shared.since().is_some());
}

/// A provider whose start lists `ids`.
struct Starts(Vec<&'static str>);

impl MembershipProvider for Starts {
    fn period(&self) -> Option<Duration> {
        Some(Duration::from_secs(2))
    }
    fn start(&self, _: &Candidate) -> Result<Candidates, ProviderError> {
        Ok(listing(&self.0))
    }
    fn poll(&self, _: Token) -> Result<Option<Candidates>, ProviderError> {
        Ok(None)
    }
    fn stop(&self, _: &Candidate) {}
}

#[test]
fn a_provider_that_starts_with_a_listing_refreshes_naming_it_at_once() {
    let view = Arc::new(View::default());
    let mut looping = ProviderLoop::new(
        Arc::new(Starts(vec!["b", "c"])) as Arc<dyn MembershipProvider>,
        Arc::clone(&view) as Arc<dyn Target>,
        me(),
        512,
        reads(),
    )
    .expect("a loop");
    looping.step(0);
    let asked = view.asked.lock().expect("lock").clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let mut named = asked[0].clone();
    named.sort();
    assert_eq!(named, ["b", "c"]);
}

/// A lease view over an empty in-process store.
fn lease_view() -> Membership {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(oss_blob::Emulator::new(1 << 20, 1));
    let config = oss_cluster::lease::LeaseConfig {
        ttl_millis: 60_000,
        max_members: 8,
        conditional_deletes: false,
    };
    Membership::new(
        store,
        "d/",
        Arc::new(oss_cluster::lease::SystemClock),
        config,
    )
    .expect("made")
}

#[test]
fn the_lease_view_refreshes_and_names_its_live_nodes() {
    let membership = lease_view();
    let live = Target::refresh(&membership, &["b".to_owned()]).expect("a refresh");
    assert!(live.is_empty(), "no leases yet: {live:?}");
}

/// A config of a node on `provider`, with `more` keys.
fn config_with(provider: &str, more: &[(&str, &str)]) -> NodeConfig {
    let lookup = |k: &str| match k {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some("/data".to_owned()),
        "OSS_MEMBERSHIP_PROVIDER" => Some(provider.to_owned()),
        _ => more
            .iter()
            .find(|(key, _)| *key == k)
            .map(|(_, v)| (*v).to_owned()),
    };
    NodeConfig::from_lookup(lookup).expect("valid")
}

#[test]
fn a_provider_name_the_seam_does_not_know_is_a_boot_error() {
    let mut config = config_with("s3-lease", &[]);
    config.membership.provider = "nowhere".to_owned();
    let err = build(&config, &crate::lifecycle_bus::Bus::default())
        .err()
        .expect("refused");
    assert!(matches!(err, BootError::Cluster(_)), "{err}");
}

#[test]
fn the_lease_provider_starts_no_thread() {
    let config = config_with("s3-lease", &[]);
    let membership = Arc::new(lease_view());
    let bus = crate::lifecycle_bus::Bus::default();
    let started = start(&membership, &config, "127.0.0.1:9300", &bus, &reads()).expect("starts");
    assert!(started.is_none());
}

#[cfg(feature = "kubernetes")]
mod kubernetes {
    use super::*;

    const SERVICE: (&str, &str) = ("OSS_MEMBERSHIP_K8S_SERVICE", "oss");

    #[test]
    fn missing_kubernetes_settings_are_a_boot_error() {
        let mut config = config_with("kubernetes", &[SERVICE]);
        config.membership.kubernetes = None;
        let err = build(&config, &crate::lifecycle_bus::Bus::default())
            .err()
            .expect("refused");
        assert!(err.to_string().contains("kubernetes settings"), "{err}");
    }

    #[test]
    fn no_namespace_outside_a_pod_is_a_boot_error() {
        let config = config_with("kubernetes", &[SERVICE]);
        let err = build(&config, &crate::lifecycle_bus::Bus::default())
            .err()
            .expect("refused");
        assert!(err.to_string().contains("namespace"), "{err}");
    }

    #[test]
    fn the_kubernetes_provider_starts_a_thread_that_stops_when_dropped() {
        let config = config_with(
            "kubernetes",
            &[
                SERVICE,
                ("OSS_MEMBERSHIP_K8S_NAMESPACE", "ns"),
                ("OSS_MEMBERSHIP_K8S_API", "http://127.0.0.1:9"),
            ],
        );
        let membership = Arc::new(lease_view());
        let bus = crate::lifecycle_bus::Bus::default();
        let started = start(&membership, &config, "127.0.0.1:9300", &bus, &reads())
            .expect("starts")
            .expect("a thread");
        drop(started);
    }
}
