//! A live member's own quorum log: the closed epochs an earlier process of
//! the member left are forgotten once every record they hold is published
//! (docs/specs/stock-log-upkeep, own quorum log).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use oss_blob::Emulator;
use oss_format::ShardKey;
use oss_janitor::JanitorError;
use oss_janitor::node_log::{Commits, Committed, FencedLog};
use oss_stock_cluster_state::ClusterState;

use super::super::super::engine::Engine;
use super::super::super::own_quorum::{OwnQuorum, Unread, crowded};
use super::super::super::support::without_logs;
use super::super::tests::{copy, found, write};
use super::{Member, announce, ebs_on, member, member_as, refreshed};

/// The coverage of `m`'s own quorum log under `state`.
fn cover(m: &Member, state: &oss_stock_cluster_state::ClusterState) -> OwnQuorum {
    let state = Some(Arc::new(state.clone()));
    OwnQuorum::over(
        &m.bucket,
        m.writers.ebs().unwrap(),
        Arc::new(AtomicBool::new(true)),
        Arc::new(move || state.clone()),
    )
}

/// Ten minutes and a moment, the coverage's first wait.
const WAIT: i64 = 600_001;

#[test]
fn an_earlier_processs_closed_epoch_goes_once_its_records_are_published() {
    let store = Arc::new(Emulator::new(1 << 30, 13));
    let one = member(&store, "member-1", "az1");
    let two = member(&store, "member-2", "az2");
    let three = member(&store, "member-3", "az3");
    let four = member(&store, "member-4", "az3");
    let five = member(&store, "member-5", "az2");
    announce(&[&one, &two, &three, &four, &five]);
    let state = ebs_on(&["member-1", "member-2", "member-3", "member-4", "member-5"]);
    one.writers.open(&state, &copy(&state, true)).unwrap();
    for m in [&two, &three, &four, &five] {
        m.writers.open(&state, &copy(&state, false)).unwrap();
    }
    assert!(write(&one.writers, "a").failure.is_none());
    assert!(write(&one.writers, "b").failure.is_none());
    refreshed(&one.writers, &state);
    // The process stops with everything published and its head given back.
    one.writers.close(&copy(&state, true).shard);
    // member-1 comes back as another process, is promoted again and
    // writes on in an epoch of its own.
    drop(one);
    let back = member_as(&store, "member-1", "az1", "member-1-second");
    // The state names the new process.
    let mut again = state.clone();
    let mut node = again.nodes.nodes.get("member-1").unwrap().clone();
    node.ephemeral_id = "member-1-second".to_owned();
    again.nodes.nodes.insert("member-1".to_owned(), node);
    // The others let go of the earlier process's lease as a member's lease
    // tick does once the applied state names the new process.
    for m in [&two, &three, &four, &five] {
        m.bucket.membership.forget_held_copy("member-1-ephemeral");
    }
    announce(&[&back, &two, &three, &four, &five]);
    back.writers.open(&again, &copy(&again, false)).unwrap();
    // The holders read the new process's lease before they confirm.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while let Err(e) = back.writers.promote(&again, &copy(&again, true)) {
        assert!(std::time::Instant::now() < deadline, "never promoted: {e}");
        std::thread::sleep(std::time::Duration::from_millis(200));
        for m in [&back, &two, &three, &four, &five] {
            m.bucket.membership.refresh().unwrap();
        }
    }
    assert!(write(&back.writers, "c").failure.is_none());
    assert!(found(&back.writers, "b"), "b read back");
    refreshed(&back.writers, &again);
    let role = &back.writers.ebs().unwrap().role;
    assert!(role.quorum_settling().is_some(), "the earlier epoch stays");

    // A member whose fence is not held, or with no state applied, looks
    // at nothing.
    let listed = Some(Arc::new(again.clone()));
    let fenced_out = OwnQuorum::over(
        &back.bucket,
        back.writers.ebs().unwrap(),
        Arc::new(AtomicBool::new(false)),
        Arc::new(move || listed.clone()),
    );
    let unapplied = OwnQuorum::over(
        &back.bucket,
        back.writers.ebs().unwrap(),
        Arc::new(AtomicBool::new(true)),
        Arc::new(|| None),
    );
    let now = back.bucket.clock.now_millis();
    for idle in [&fenced_out, &unapplied] {
        assert!(idle.tick_at(now).is_none());
        assert!(idle.tick_at(now + WAIT).is_none(), "never due");
    }
    let own = cover(&back, &again);
    assert!(own.tick_at(now).is_none(), "the wait begins");
    assert!(own.tick_at(now + 60_000).is_none(), "not yet due");
    let report = own.tick_at(now + WAIT).expect("due");
    assert!(report.published && report.forgotten, "{report:?}");
    assert_eq!(report.taken, 0, "nothing taken");
    assert!(role.quorum_settling().is_none(), "the register forgot it");
    assert!(write(&back.writers, "d").failure.is_none(), "writes on");
    refreshed(&back.writers, &again);
}

/// A fenced log holding records of the index's shard 0 up to `held`.
struct Held(ShardKey, i64);

impl FencedLog for Held {
    fn named(&self) -> Result<Vec<ShardKey>, JanitorError> {
        Ok(vec![self.0.clone()])
    }

    fn max_seq_no_of(&self, _: &ShardKey) -> Result<i64, JanitorError> {
        Ok(self.1)
    }

    fn ends(&self) -> Result<BTreeMap<u64, u64>, JanitorError> {
        Ok(BTreeMap::from([(1, 1)]))
    }
}

/// Commits answering one way, or failing.
struct Answer(Option<Committed>);

impl Commits for Answer {
    fn committed(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: u32,
    ) -> Result<Committed, JanitorError> {
        self.0
            .ok_or_else(|| JanitorError::Log("reading the commit: no such key".into()))
    }
}

fn uuid_of(state: &ClusterState) -> String {
    let index = state.metadata.indices.get("logs").unwrap();
    index.settings.get("index.uuid").unwrap().to_owned()
}

#[test]
fn a_record_past_the_commit_is_kept_until_its_index_is_proven_gone() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let one = member(&store, "member-1", "az1");
    let two = member(&store, "member-2", "az2");
    announce(&[&one, &two]);
    let listed = ebs_on(&["member-1", "member-2"]);
    let uuid = uuid_of(&listed);
    let tombstoned = without_logs(listed.clone(), 30, true);
    let key = ShardKey {
        index_uuid: uuid.as_str().into(),
        shard: 0,
        index_name: Some("logs".into()),
    };
    let log = Held(key, 5);
    let own = |commits: Option<Committed>| cover(&one, &listed).reading(Box::new(Answer(commits)));
    // Published past the log: settled whatever else holds.
    assert!(
        own(Some(Committed::Commit(Some(5))))
            .settled(&log, &listed)
            .unwrap()
    );
    // Behind it, with no head: only a tombstone settles it.
    let behind = own(Some(Committed::Commit(Some(4))));
    assert!(
        !behind.settled(&log, &listed).unwrap(),
        "no proof of deletion"
    );
    assert!(behind.settled(&log, &tombstoned).unwrap());
    let absent = own(Some(Committed::Absent));
    assert!(!absent.settled(&log, &listed).unwrap());
    assert!(absent.settled(&log, &tombstoned).unwrap());
    // A head an earlier process of this member holds waits, tombstoned or
    // not; one this process or another member holds does not.
    let heads = &one.bucket.heads;
    heads
        .acquire("logs", 0, "member-1", "member-1-earlier", Some(&uuid))
        .unwrap();
    assert!(!behind.settled(&log, &listed).unwrap());
    assert!(
        !behind.settled(&log, &tombstoned).unwrap(),
        "waits for the take"
    );
    heads
        .acquire("logs", 0, "member-1", "member-1-ephemeral", Some(&uuid))
        .unwrap();
    assert!(!behind.settled(&log, &listed).unwrap());
    assert!(behind.settled(&log, &tombstoned).unwrap(), "this process's");
    heads
        .acquire("logs", 0, "member-2", "member-2-ephemeral", Some(&uuid))
        .unwrap();
    assert!(!behind.settled(&log, &listed).unwrap());
    assert!(behind.settled(&log, &tombstoned).unwrap());
    // A commit no holder serves is absent, not a failed judgment.
    let unread = Unread(Answer(None));
    assert_eq!(
        unread.committed("logs", &uuid, None, 0).unwrap(),
        Committed::Absent
    );
    let _ = two;
}

#[test]
fn a_kept_log_is_warned_of_from_three_quarters_of_the_register() {
    assert!(!crowded(47));
    assert!(crowded(48));
    assert!(crowded(64));
}
