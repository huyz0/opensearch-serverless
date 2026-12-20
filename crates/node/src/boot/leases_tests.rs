use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oss_blob::state::{MemState, StateStore};
use oss_blob::{BlobError, BlobResult, BlobStore, Emulator, ListPage, RegisterRead, SwapOutcome};
use oss_cluster::{LeaseClock, SystemClock};
use oss_format::{NodeLease, NodeLogEpoch, lease_key};

use super::{enrol, epochs, membership, refuse_duplicate, refuse_slow_group};
use crate::boot::NodeConfig;
use crate::meta_registers::MetaRegisters;

fn config() -> NodeConfig {
    NodeConfig::from_lookup(|key| match key {
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" => Some(".".into()),
        "OSS_NODE_ID" => Some("n1".into()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
        _ => None,
    })
    .unwrap()
}

/// The lease an earlier process of `n1` left, naming epoch 7.
fn earlier() -> Vec<u8> {
    let mut lease = NodeLease::new("n1", "old", "a", 0);
    lease.node_log.push(NodeLogEpoch {
        epoch: 7,
        trim: 0,
        landed: 0,
    });
    let mut buf = vec![0u8; 1 << 16];
    let len = lease.write(&mut buf).unwrap();
    buf.truncate(len);
    buf
}

#[test]
fn a_restarted_node_finds_its_epochs_where_its_leases_are_kept() {
    let config = config();
    let key = lease_key(&config.base, "n1").unwrap();
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(16 << 20, 3));
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    state.create(&key, &earlier()).unwrap();
    let registers = MetaRegisters::held_in(Arc::clone(&state));

    let made = membership((&config, &registers), &blob, &clock, 4).unwrap();
    let inherited = epochs(&config, &made, Duration::ZERO).unwrap();
    assert_eq!(inherited.iter().map(|e| e.epoch).collect::<Vec<_>>(), [7]);
    assert!(Arc::ptr_eq(made.state(), &state));

    // Over the bucket the same node finds none: the lease is not there.
    let bucket = membership((&config, &MetaRegisters::default()), &blob, &clock, 4).unwrap();
    assert!(epochs(&config, &bucket, Duration::ZERO).unwrap().is_empty());
}

/// A store whose first `failing` reads fail, as a group with no leader yet.
struct Electing {
    inner: MemState,
    failing: AtomicUsize,
}

impl Electing {
    /// Fails while the group has not elected yet.
    fn electing(&self) -> BlobResult<()> {
        let left = self.failing.load(Ordering::Relaxed);
        if left > 0 {
            self.failing
                .store(left.saturating_sub(1), Ordering::Relaxed);
            return Err(BlobError::Unavailable);
        }
        Ok(())
    }
}

impl StateStore for Electing {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.electing()?;
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.electing()?;
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.electing()?;
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete(key, expected)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: a test double's pass-through.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}

fn electing(failing: usize) -> (NodeConfig, Arc<oss_cluster::Membership>) {
    let config = config();
    let inner = MemState::new(1 << 20);
    inner
        .create(&lease_key(&config.base, "n1").unwrap(), &earlier())
        .unwrap();
    let state: Arc<dyn StateStore> = Arc::new(Electing {
        inner,
        failing: AtomicUsize::new(failing),
    });
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(16 << 20, 3));
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let made = membership((&config, &MetaRegisters::held_in(state)), &blob, &clock, 4).unwrap();
    (config, made)
}

#[test]
fn the_epochs_are_read_again_while_the_group_elects_and_never_taken_as_none() {
    let (config, made) = electing(3);
    let found = epochs(&config, &made, Duration::from_secs(30)).unwrap();
    assert_eq!(found.iter().map(|e| e.epoch).collect::<Vec<_>>(), [7]);

    // With no patience, or past it, the start is refused, not begun empty.
    let (config, made) = electing(1);
    assert!(epochs(&config, &made, Duration::ZERO).is_err());
    let (config, made) = electing(usize::MAX);
    let refused = epochs(&config, &made, Duration::from_millis(300)).unwrap_err();
    assert!(
        refused.to_string().contains("could not be read"),
        "{refused}"
    );
}

#[test]
fn a_fresh_voter_is_refused_beside_a_live_process_holding_its_lease_elsewhere() {
    let config = config();
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(16 << 20, 3));
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let made = membership(
        (&config, &MetaRegisters::held_in(Arc::clone(&state))),
        &blob,
        &clock,
        4,
    )
    .unwrap();
    made.set_takeover_probe(false);
    // No lease: nothing to refuse.
    refuse_duplicate(&made, "n1", "10.0.0.2:9300").unwrap();

    // ARITH: a test lease one minute ahead of now.
    let live = NodeLease::new("n1", "other", "10.0.0.1:9300", clock.now_millis() + 60_000);
    let mut buf = vec![0u8; 1 << 16];
    let len = live.write(&mut buf).unwrap();
    let key = lease_key(&config.base, "n1").unwrap();
    state.create(&key, &buf[..len]).unwrap();

    let refused = refuse_duplicate(&made, "n1", "10.0.0.2:9300").unwrap_err();
    assert!(refused.to_string().contains("other"), "{refused}");
    // The same address is this process's own earlier lease, not a duplicate.
    refuse_duplicate(&made, "n1", "10.0.0.1:9300").unwrap();
}

#[test]
fn a_group_that_cannot_answer_lets_a_fresh_voter_start() {
    let (_, made) = electing(usize::MAX);
    refuse_duplicate(&made, "n1", "10.0.0.2:9300").unwrap();
}

#[test]
fn over_the_bucket_the_membership_costs_nothing_and_the_epochs_one_get() {
    let config = config();
    let emulator = Arc::new(Emulator::new(16 << 20, 3));
    emulator
        .create_register(&lease_key(&config.base, "n1").unwrap(), &earlier())
        .unwrap();
    let blob: Arc<dyn BlobStore> = Arc::clone(&emulator) as _;
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let before = emulator.meter().total();
    let made = membership((&config, &MetaRegisters::default()), &blob, &clock, 4).unwrap();
    assert_eq!(emulator.meter().total(), before, "built with no request");
    let found = epochs(&config, &made, Duration::ZERO).unwrap();
    assert_eq!(found.iter().map(|e| e.epoch).collect::<Vec<_>>(), [7]);
    // ARITH: a test's count.
    assert_eq!(emulator.meter().total(), before + 1);
    assert_eq!(emulator.meter().count(oss_blob::S3Op::Get), 1);
}

#[test]
fn enrolment_is_retried_while_the_group_elects() {
    let lease = NodeLease::new("n1", "now", "10.0.0.2:9300", 0);
    let (_, made) = electing(3);
    enrol(&made, &lease, Duration::from_secs(30)).unwrap();
    assert!(
        made.read("n1")
            .unwrap()
            .is_some_and(|l| l.ephemeral_id == "now")
    );
    let (_, made) = electing(1);
    assert!(enrol(&made, &lease, Duration::ZERO).is_err());
}

fn voter(ttl: &'static str, members: &'static str) -> NodeConfig {
    NodeConfig::from_lookup(move |key| match key {
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" | "serverless.state.dir" => Some(".".into()),
        "OSS_NODE_ID" => Some("n1".into()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
        "OSS_LEASE_TTL_MS" => Some(ttl.into()),
        "serverless.state.enabled" => Some("true".into()),
        "serverless.state.voters" => Some("1=n1@127.0.0.1:9300".into()),
        "serverless.state.backend" | "serverless.state.metadata.backend" => Some("group".into()),
        "serverless.state.membership.backend" => Some(members.into()),
        _ => None,
    })
    .unwrap()
}

#[test]
fn a_group_too_slow_for_the_renewal_period_is_refused_with_leases_on_it() {
    // An election (1 s) and a client deadline (5 s) against a 4 s renewal.
    let refused = refuse_slow_group(&voter("12000", "group")).unwrap_err();
    assert!(refused.to_string().contains("election_ticks"), "{refused}");
    // Within the period but over half of it (6 s against 10 s).
    assert!(refuse_slow_group(&voter("30000", "group")).is_err());
    // A 20 s renewal has room, and leases in the bucket do not wait on it.
    refuse_slow_group(&voter("60000", "group")).unwrap();
    refuse_slow_group(&voter("12000", "blob")).unwrap();
}

#[test]
fn the_grace_after_an_outage_is_on_with_the_leases_on_the_group_only() {
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(16 << 20, 3));
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    for (members, on) in [("group", true), ("blob", false)] {
        let made = membership(
            (
                &voter("60000", members),
                &MetaRegisters::held_in(Arc::clone(&state)),
            ),
            &blob,
            &clock,
            4,
        )
        .unwrap();
        made.renew(&NodeLease::new("n1", members, "10.0.0.2:9300", 0))
            .unwrap();
        assert_eq!(made.in_outage_grace_now(), on, "{members}");
    }
}
