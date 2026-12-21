//! A previous process's epoch closed on the own copy's proof alone
//! (docs/specs/ebs-own-force-close): a writer restarted on its own disk
//! whose epoch's peers are gone or silent closes that epoch at its own
//! copy's last entry, on its next open and when its own log is read for a
//! takeover; never on a peer's word, never with its own copy rebuilt, and
//! never an epoch this process ended.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::StateStore;
use oss_blob::state::MeteredState;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_testkit::TempDir;
use oss_writer::log::quorum::{
    Appended, CloseConfig, CloseError, LogPeer, OpenRefusal, QuorumLog, close_own_epoch,
};
use oss_writer::log::{NodeLogCommitter, NodeLogTakeover, QuorumSource, TakeoverError};

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{Admission, rec, shard, window};
use crate::common::emulated;

const QUICK: CloseConfig = CloseConfig {
    seal_timeout: Duration::from_millis(300),
};

fn state_of(r: &Rig, epoch: u64) -> Option<EnsembleState> {
    Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(epoch)
        .map(|e| e.state)
}

/// An epoch of `w` holding entries 0 to `to`, and its two peers.
fn written(r: &Rig, to: u64) -> (u64, Vec<String>) {
    let epoch = r.log.open_epoch().unwrap();
    for n in 0..=to {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    let mut peers = peers_of(r, epoch);
    peers.retain(|p| p != "w");
    (epoch, peers)
}

/// `node`'s lease lapsed: no candidate, no zone.
fn lapse(r: &Rig, node: &str) {
    let mut fleet = r.fleet.lock().unwrap();
    fleet.candidates.retain(|c| c.node_id != node);
    fleet.leaving.retain(|c| c.node_id != node);
}

/// The open after a close on the own copy, both peers' zones gone from
/// the fleet: refused for want of zones, never for the close.
fn opens_short(log: &QuorumLog) {
    assert!(
        matches!(log.open_epoch(), Err(OpenRefusal::TooFewZones)),
        "the close landed; only the next set is short"
    );
}

/// A later process of `w` on the same disk: the own replica as it stands.
fn restarted(r: &Rig) -> QuorumLog {
    QuorumLog::new(
        "w",
        "t/",
        // Metered as the first process's: `r.counts` counts both.
        Arc::new(MeteredState::new(
            Arc::clone(&r.state) as Arc<dyn StateStore>,
            Arc::clone(&r.counts),
        )),
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        config(),
    )
}

// docs/specs/ebs-own-force-close AC-1
#[test]
fn a_restart_on_its_own_disk_with_both_peers_rebuilt_closes_at_its_own_last_entry() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 2);
    let dir = TempDir::new("own-force");
    for p in &peers {
        r.link.replace(p, dir.path());
    }
    let again = restarted(&r);
    let next = again.open_epoch().expect("closed on the own copy, opened");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(2))));
    assert_eq!(again.stats().closed_own_forced, 1);
    assert_eq!(again.append(next, 0, 0, &frame(0)), Appended::Landed);
}

// docs/specs/ebs-own-force-close AC-1
#[test]
fn a_restart_on_its_own_disk_with_both_peers_silent_closes_too_and_the_old_process_is_fenced() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 1);
    for p in &peers {
        r.link.set(p, Mode::Down);
        lapse(&r, p);
    }
    let again = restarted(&r);
    opens_short(&again);
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(1))));
    assert_eq!(again.stats().closed_own_forced, 1);
    // Peers back: the old process lands nothing more, its appends need
    // the sealed own copy.
    for p in &peers {
        r.link.set(p, Mode::Up);
    }
    assert_ne!(r.log.append(epoch, 2, 0, &frame(2)), Appended::Landed);
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(1))));
}

// docs/specs/ebs-own-force-close AC-1: a silent peer whose lease is live
// is only away, as in a rolling restart; the close waits for it.
#[test]
fn a_silent_peer_with_a_live_lease_is_waited_for() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 1);
    for p in &peers {
        r.link.set(p, Mode::Down);
    }
    lapse(&r, &peers[0]);
    let again = restarted(&r);
    let Err(OpenRefusal::NotClosed { .. }) = again.open_epoch() else {
        panic!("one silent peer still holds a lease");
    };
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
    assert_eq!(again.stats().closed_own_forced, 0);
    lapse(&r, &peers[1]);
    opens_short(&again);
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(1))));
    assert_eq!(again.stats().closed_own_forced, 1);
}

// docs/specs/ebs-own-force-close AC-2: the own copy answering with another
// incarnation than the one asked for is no proof.
#[test]
fn an_own_copy_answering_with_another_incarnation_proves_nothing() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 1);
    for p in &peers {
        r.link.set(p, Mode::Down);
    }
    let register = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let link = Arc::clone(&r.link) as Arc<dyn LogPeer>;
    let gone = |_: &str| true;
    let Err(CloseError::Refused(why)) =
        close_own_epoch(&register, &link, ("w", epoch), QUICK, ([0xAA; 16], &gone))
    else {
        panic!("not this process's journal");
    };
    assert!(why.contains("own copy"), "{why}");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
}

// docs/specs/ebs-own-force-close AC-2
#[test]
fn with_its_own_copy_rebuilt_or_a_peer_answering_alone_nothing_is_forced() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 2);
    // The own disk is new: its incarnation is not the fragment's.
    let dir = TempDir::new("own-force-new-disk");
    let fresh = r.link.replace("w", dir.path());
    *r.own.lock().unwrap() = Some(Arc::clone(&fresh));
    r.link.set(&peers[0], Mode::Down);
    let again = restarted(&r);
    let Err(OpenRefusal::NotClosed { .. }) = again.open_epoch() else {
        panic!("no proof: the own copy is another journal");
    };
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
    assert_eq!(again.stats().closed_own_forced, 0);
    // Asked directly with the new disk's incarnation: one peer answering
    // is never the proof.
    let register = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let link = Arc::clone(&r.link) as Arc<dyn LogPeer>;
    let Err(CloseError::Refused(_)) = close_own_epoch(
        &register,
        &link,
        ("w", epoch),
        QUICK,
        (fresh.incarnation(), &|_| true),
    ) else {
        panic!("a peer's word is not the own copy's proof");
    };
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
}

// docs/specs/ebs-own-force-close AC-3
#[test]
fn a_seal_quorum_closes_as_ever_and_an_empty_own_copy_closes_empty() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 2);
    let b = peers.iter().find(|p| p.starts_with('b')).unwrap();
    r.link.set(b, Mode::Down);
    let again = restarted(&r);
    again
        .open_epoch()
        .expect("own copy and one peer: a seal quorum");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(2))));
    assert_eq!(again.stats().closed_own_forced, 0, "not forced");

    // Opened, nothing appended, then the restart with both peers silent.
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    for p in peers_of(&r, epoch).iter().filter(|p| *p != "w") {
        r.link.set(p, Mode::Down);
        lapse(&r, p);
    }
    let again = restarted(&r);
    opens_short(&again);
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(None)));
    assert_eq!(again.stats().closed_own_forced, 1);
}

// docs/specs/ebs-own-force-close AC-4
#[test]
fn an_epoch_this_process_ended_is_never_forced() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 1);
    // Ended by this process: rolled after its next append.
    r.log.request_roll(epoch);
    assert_eq!(r.log.append(epoch, 2, 0, &frame(2)), Appended::Rolled);
    for p in &peers {
        r.link.set(p, Mode::Down);
        lapse(&r, p);
    }
    let Err(OpenRefusal::NotClosed { .. }) = r.log.open_epoch() else {
        panic!("its shards are open: the tail would stay on one copy");
    };
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
}

fn commit(c: &CRig, from: usize, n: usize) -> Vec<String> {
    (from..from.saturating_add(n))
        .map(|i| {
            let id = format!("d{i}");
            let seq = i64::try_from(i).unwrap().saturating_add(1);
            c.committer.commit(&shard(1), 1, &[rec(&id, seq)]).unwrap();
            id
        })
        .collect()
}

/// The epochs, with their last entries, a take closed on the own copy.
type Forced = Arc<Mutex<Vec<(u64, Option<u64>)>>>;

/// What a take of `w`'s own log replays, its reader built as the node
/// builds it from `own`, this process's committer, when set.
fn take(
    c: &CRig,
    own: Option<&Arc<NodeLogCommitter>>,
    forced: &Forced,
) -> Result<Vec<String>, TakeoverError> {
    let source = QuorumSource::new(
        "w",
        Arc::clone(&c.rig.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&c.rig.link) as Arc<dyn LogPeer>,
        QUICK,
    );
    let source = match own {
        Some(own) => {
            let (wrote, told) = (Arc::clone(own), Arc::clone(forced));
            source
                .with_own(Box::new(move |nonce| wrote.quorum_wrote(nonce)))
                .with_own_copy(own.quorum_own_copy(Box::new(move |epoch, last| {
                    told.lock().unwrap().push((epoch, last));
                })))
        }
        None => source,
    };
    let take = NodeLogTakeover::quorum(source);
    let mut got = Vec::new();
    take.for_each_record(&shard(1), |record| {
        got.push(record.id().to_owned());
        Ok::<(), TakeoverError>(())
    })?;
    Ok(got)
}

fn closed_at(c: &CRig, epoch: u64) -> Option<EnsembleState> {
    Ensembles::new(c.rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(epoch)
        .map(|e| e.state)
}

// docs/specs/ebs-own-force-close AC-5
#[test]
fn a_take_of_its_own_log_replays_every_acked_record_from_its_own_copy() {
    let c = crig(config(), window(0));
    let acked = commit(&c, 0, 4);
    c.settle();
    let peers: Vec<String> = peers_of(&c.rig, 1)
        .into_iter()
        .filter(|p| p != "w")
        .collect();
    for p in &peers {
        c.rig.link.set(p, Mode::Down);
        lapse(&c.rig, p);
    }
    // A later process on the same disk: a committer over the same replica
    // whose own log opened an epoch of its own, so its replica is open.
    let later = later(&c);
    let forced = Forced::default();
    assert!(
        take(&c, None, &forced).is_err(),
        "no seal quorum, no proof asked"
    );
    assert_eq!(closed_at(&c, 1), Some(EnsembleState::Open));
    assert_eq!(take(&c, Some(&later), &forced).unwrap(), acked);
    let Some(EnsembleState::Closed(last)) = closed_at(&c, 1) else {
        panic!("closed on the own copy");
    };
    assert!(last.is_some());
    assert_eq!(*forced.lock().unwrap(), vec![(1, last)]);
    assert_eq!(later.quorum_stats().unwrap().closed_own_forced, 1);
}

// docs/specs/ebs-own-force-close AC-4: the reader of its own log, built as
// the node builds it, leaves an epoch this process opened alone.
#[test]
fn a_take_of_its_own_log_leaves_this_process_s_epoch_open() {
    let c = crig(config(), window(0));
    commit(&c, 0, 2);
    c.settle();
    for p in peers_of(&c.rig, 1).iter().filter(|p| *p != "w") {
        c.rig.link.set(p, Mode::Down);
        lapse(&c.rig, p);
    }
    let forced = Forced::default();
    let got = take(&c, Some(&c.committer), &forced).unwrap();
    assert!(got.is_empty(), "its open epoch is left unread: {got:?}");
    assert_eq!(closed_at(&c, 1), Some(EnsembleState::Open));
    assert!(forced.lock().unwrap().is_empty());
    assert_eq!(c.committer.quorum_stats().unwrap().closed_own_forced, 0);
}

/// A later process of `w` on the same disk, as a committer.
fn later(c: &CRig) -> Arc<NodeLogCommitter> {
    let (_, node_log) = emulated();
    Arc::new(NodeLogCommitter::quorum(
        node_log,
        restarted(&c.rig),
        Box::new(Arc::new(Admission::default())),
        window(0),
    ))
}

// docs/specs/ebs-own-force-close AC-6
#[test]
fn a_restarted_writer_taking_no_write_closes_its_previous_epoch_at_upkeep() {
    let c = crig(config(), window(0));
    commit(&c, 0, 3);
    c.settle();
    for p in peers_of(&c.rig, 1).iter().filter(|p| *p != "w") {
        c.rig.link.set(p, Mode::Down);
        lapse(&c.rig, p);
    }
    let later = later(&c);
    later.quorum_upkeep();
    let Some(EnsembleState::Closed(Some(_))) = closed_at(&c, 1) else {
        panic!("closed with no open asked");
    };
    let stats = later.quorum_stats().unwrap();
    assert_eq!(stats.closed_own_forced, 1);
    assert_eq!(stats.epochs_opened, 0, "nothing opened");
}

// docs/specs/ebs-own-force-close AC-6
#[test]
fn an_upkeep_close_waits_for_a_live_peer_and_backs_off() {
    let r = rig(config());
    let (epoch, peers) = written(&r, 1);
    for p in &peers {
        r.link.set(p, Mode::Down);
    }
    let again = restarted(&r);
    let mut waits = config();
    waits.open_backoff = Duration::from_secs(60);
    again.set_config(waits);
    assert!(!again.close_previous(), "its peers' leases are live");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
    let reads = r.counts.total();
    assert!(!again.close_previous(), "backing off");
    assert_eq!(
        r.counts.total(),
        reads,
        "no register request while backing off"
    );
    assert_eq!(again.stats().closed_own_forced, 0);
    // Nothing open: done at once, and for good.
    let fresh = rig(config());
    let idle = restarted(&fresh);
    assert!(idle.close_previous());
    let reads = fresh.counts.total();
    assert!(idle.close_previous());
    assert_eq!(fresh.counts.total(), reads, "none once done");
}
