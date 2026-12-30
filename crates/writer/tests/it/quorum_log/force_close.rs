//! Closing an epoch that lost its seal quorum, on request
//! (docs/specs/ebs-quorum-force-close): only once no write quorum of the
//! epoch can form again, proven by the writer's own copy answering the
//! seal, or by every other missing replica answering with another
//! incarnation or being named lost; silence alone never counts.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_testkit::TempDir;
use oss_writer::log::quorum::{
    Appended, CloseConfig, CloseError, Closed, Force, LogPeer, QuorumLog, close_epoch,
    force_close_epoch,
};

use super::rig::*;

const QUICK: CloseConfig = CloseConfig {
    seal_timeout: Duration::from_millis(300),
};

fn register(r: &Rig) -> Ensembles<'_> {
    Ensembles::new(r.state.as_ref(), "t/", "w").unwrap()
}

fn link(r: &Rig) -> Arc<dyn LogPeer> {
    Arc::clone(&r.link) as Arc<dyn LogPeer>
}

fn force(r: &Rig, epoch: u64, lost: &[&str]) -> Result<Closed, CloseError> {
    force_within(r, epoch, lost, QUICK)
}

fn force_within(
    r: &Rig,
    epoch: u64,
    lost: &[&str],
    config: CloseConfig,
) -> Result<Closed, CloseError> {
    let lost = lost.iter().map(|n| (*n).to_owned()).collect();
    force_close_epoch(
        &register(r),
        &link(r),
        ("w", epoch),
        config,
        &Force { lost, own: None },
    )
}

fn state_of(r: &Rig, epoch: u64) -> Option<EnsembleState> {
    register(r).read().unwrap().epoch(epoch).map(|e| e.state)
}

/// An epoch of `w` holding entries 0 to 2 on all three replicas, and its
/// peers, the zone-b one first.
fn written(r: &Rig) -> (u64, Vec<String>) {
    let epoch = r.log.open_epoch().unwrap();
    for n in 0..3 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
        // An append returns at its quorum, and a replica still busy with
        // one run is skipped by the next append: wait for every run, so all
        // three replicas hold every entry before a test cuts one.
        settle(|| r.log.stats());
    }
    let mut peers = peers_of(r, epoch);
    peers.retain(|p| p != "w");
    assert_eq!(peers.len(), 2);
    peers.sort_by_key(|p| !p.starts_with('b'));
    (epoch, peers)
}

/// A later process of `w` on a new disk, as the retire tests make one.
fn on_a_new_disk(r: &Rig, dir: &TempDir) -> QuorumLog {
    let fresh = r.link.replace("w", dir.path());
    *r.own.lock().unwrap() = Some(fresh);
    QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&r.state) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        link(r),
        Box::new(Own(Arc::clone(&r.own))),
        config(),
    )
}

// docs/specs/ebs-quorum-force-close AC-1, AC-6
#[test]
fn a_crash_and_two_lost_disks_close_on_request_once_the_silent_peer_is_named_lost() {
    let r = rig(config());
    let (epoch, peers) = written(&r);
    // The writer crashed; its disk was rebuilt and the zone-b peer's disk
    // is gone for good.
    let dir = TempDir::new("force-close");
    let again = on_a_new_disk(&r, &dir);
    r.link.set(&peers[0], Mode::Down);
    let Err(CloseError::NoSealQuorum { answered: 1 }) =
        close_epoch(&register(&r), &link(&r), "w", epoch, QUICK)
    else {
        panic!("one replica answers with the fragment's incarnation");
    };
    let Err(CloseError::Refused(why)) = force(&r, epoch, &[]) else {
        panic!("silence alone is no proof");
    };
    assert!(why.contains(&peers[0]), "{why}");
    assert_eq!(
        state_of(&r, epoch),
        Some(EnsembleState::Open),
        "nothing written"
    );

    let closed = force(&r, epoch, &[&peers[0]]).expect("closes");
    assert_eq!(closed.last, Some(2), "the survivor's last entry");
    assert!(closed.forced);
    assert!(!closed.own_copy);
    assert_eq!((closed.answered, closed.wrong_incarnation), (1, 1));
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(2))));
    // The node name writes again.
    let next = again.open_epoch().expect("nothing left open");
    assert_eq!(again.append(next, 0, 0, &frame(0)), Appended::Landed);
}

// docs/specs/ebs-quorum-force-close AC-7
#[test]
fn with_the_writers_own_copy_answering_nothing_acked_is_lost_and_the_writer_is_fenced() {
    let r = rig(config());
    let (epoch, peers) = written(&r);
    for p in &peers {
        r.link.set(p, Mode::Down);
    }
    let closed = force(&r, epoch, &[]).expect("the own copy is proof enough");
    assert_eq!(closed.last, Some(2), "every entry the writer acked");
    assert!(closed.forced && closed.own_copy);
    for p in &peers {
        r.link.set(p, Mode::Up);
    }
    assert_ne!(
        r.log.append(epoch, 3, 0, &frame(3)),
        Appended::Landed,
        "a zombie of the writer lands nothing more"
    );
}

// docs/specs/ebs-quorum-force-close AC-3
#[test]
fn a_replica_named_lost_that_answers_refuses_the_close() {
    let r = rig(config());
    let (epoch, peers) = written(&r);
    r.link.set("w", Mode::Down);
    r.link.set(&peers[0], Mode::Down);
    let Err(CloseError::Refused(why)) = force(&r, epoch, &[&peers[0], &peers[1]]) else {
        panic!("a named replica that answers is not lost");
    };
    assert!(why.contains(&peers[1]), "{why}");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
}

// docs/specs/ebs-quorum-force-close AC-4
#[test]
fn with_no_replica_answering_nothing_closes() {
    let r = rig(config());
    let (epoch, peers) = written(&r);
    r.link.set("w", Mode::Down);
    for p in &peers {
        r.link.set(p, Mode::Down);
    }
    let all = ["w", peers[0].as_str(), peers[1].as_str()];
    let Err(CloseError::Refused(_)) = force(&r, epoch, &all) else {
        panic!("no entry can be read");
    };
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
}

// docs/specs/ebs-quorum-force-close AC-5
#[test]
fn a_seal_quorum_makes_an_ordinary_close() {
    let r = rig(config());
    let (epoch, peers) = written(&r);
    r.link.set(&peers[0], Mode::Down);
    let closed = force(&r, epoch, &[]).expect("closes");
    assert!(!closed.forced);
    assert_eq!(closed.last, Some(2));
}

// docs/specs/ebs-quorum-force-close AC-6: the seal waits its timeout
#[test]
fn a_slow_replica_answering_within_the_seal_timeout_counts_and_one_past_it_is_silent() {
    let r = rig(config());
    let (epoch, peers) = written(&r);
    let dir = TempDir::new("force-close-slow");
    let _again = on_a_new_disk(&r, &dir);
    // Within the timeout: it answers, a seal quorum forms, nothing forced.
    // The timeout is far past the 50 ms delay, so a loaded runner's slower
    // answers from every replica still land inside it.
    let r2 = rig(config());
    let (epoch2, peers2) = written(&r2);
    let dir2 = TempDir::new("force-close-slow-2");
    let _again2 = on_a_new_disk(&r2, &dir2);
    r2.link
        .set(&peers2[0], Mode::Slow(Duration::from_millis(50)));
    let patient = CloseConfig {
        seal_timeout: Duration::from_secs(5),
    };
    let closed = force_within(&r2, epoch2, &[], patient).expect("closes");
    assert!(!closed.forced, "the slow answer made the quorum");
    // Past the timeout: silence, refused unless named.
    r.link
        .set(&peers[0], Mode::Slow(Duration::from_millis(1500)));
    let Err(CloseError::Refused(why)) = force(&r, epoch, &[]) else {
        panic!("an answer after the timeout is no proof");
    };
    assert!(why.contains(&peers[0]), "{why}");
}

// docs/specs/ebs-quorum-force-close AC-4
#[test]
fn a_forced_close_whose_survivor_holds_nothing_of_the_epoch_is_refused() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let mut peers = peers_of(&r, epoch);
    peers.retain(|p| p != "w");
    let dir = TempDir::new("force-close-empty");
    let _again = on_a_new_disk(&r, &dir);
    r.link.set(&peers[0], Mode::Down);
    let Err(CloseError::Refused(why)) = force(&r, epoch, &[&peers[0]]) else {
        panic!("nothing to close at");
    };
    assert!(why.contains("no entry"), "{why}");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
}
