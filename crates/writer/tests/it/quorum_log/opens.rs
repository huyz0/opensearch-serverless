//! Opening quorum log epochs: zones, the own replica, the register's
//! rules (docs/specs/ebs-quorum-writer AC-2, AC-6).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{MemState, StateStore};
use oss_cluster::log_ensemble::Ensembles;
use oss_format::{EnsembleFragment, EnsembleReplica, EnsembleState};
use oss_writer::log::quorum::{LogPeer, OpenRefusal, QuorumConfig, QuorumLog};

use super::rig::*;

#[test]
fn peers_are_one_in_each_of_two_other_zones_or_nothing_opens() {
    // No own zone.
    let r = rig(config());
    r.fleet.lock().unwrap().zone = None;
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::NoZone));
    // One other zone only.
    let r = rig(config());
    r.fleet.lock().unwrap().candidates.retain(|c| c.zone == "b");
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::TooFewZones));
    assert_eq!(r.link.runs.load(Ordering::Relaxed), 0, "nothing appended");
    let read = Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    assert!(read.ensemble.epochs.is_empty(), "nothing written");
    // A zone whose best candidate refuses gives its next one.
    let r = rig(config());
    let ranked = oss_writer::log::quorum::rank("w", "a", &r.fleet.lock().unwrap().candidates)
        .into_iter()
        .map(|z| z.into_iter().map(|c| c.node_id.clone()).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let b = ranked
        .iter()
        .find(|z| z[0].starts_with('b'))
        .unwrap()
        .clone();
    r.link.set(&b[0], Mode::Off);
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    assert!(peers.contains(&b[1]) && !peers.contains(&b[0]), "{peers:?}");
    assert!(peers.contains(&"c1".to_owned()));
}

#[test]
fn an_own_replica_not_open_refuses_and_backs_off() {
    let r = rig(QuorumConfig {
        open_backoff: Duration::from_secs(30),
        ..config()
    });
    *r.own.lock().unwrap() = None;
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::NotReady));
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::Backoff));
    assert_eq!(r.log.stats().refused_not_ready, 1);
}

#[test]
fn a_previous_processs_open_epoch_that_cannot_be_closed_refuses() {
    let r = rig(config());
    let ensembles = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let fragment = EnsembleFragment {
        first: 0,
        replicas: vec![EnsembleReplica {
            node_id: "w".into(),
            incarnation: [0; 16],
        }],
    };
    let earlier = ensembles
        .open(&ensembles.read().unwrap(), [42; 16], fragment)
        .unwrap();
    // Its one replica answers another incarnation: no seal quorum.
    assert!(matches!(
        r.log.open_epoch(),
        Err(OpenRefusal::NotClosed { epoch: 1, .. })
    ));
    assert_eq!(r.log.stats().refused_previous, 1);
    // Closed by its takeover: this process opens above it.
    ensembles.close(&earlier, 1, &[42; 16], Some(3)).unwrap();
    let r2 = QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&r.state) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        config(),
    );
    assert_eq!(r2.open_epoch(), Ok(2));
    let read = ensembles.read().unwrap();
    assert_eq!(read.epoch(1).unwrap().state, EnsembleState::Closed(Some(3)));
}

#[test]
fn an_own_open_that_landed_late_is_closed_empty_and_the_next_opens_above() {
    let r = rig(config());
    let store = Arc::new(Holding {
        inner: MemState::new(1 << 20),
        hold: Mutex::new(true),
        held: Mutex::new(None),
    });
    let log = QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&store) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        config(),
    );
    assert!(matches!(log.open_epoch(), Err(OpenRefusal::Register(_))));
    store.land();
    // The late epoch 1 is this process's unseen attempt, never written to.
    let mut opened = log.open_epoch();
    if matches!(opened, Err(OpenRefusal::Register(_))) {
        // The cached value was stale: the conflict brought the new one.
        opened = log.open_epoch();
    }
    assert_eq!(opened, Ok(2));
    let read = Ensembles::new(store.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    assert_eq!(read.epoch(1).unwrap().state, EnsembleState::Closed(None));
    assert_eq!(read.epoch(2).unwrap().state, EnsembleState::Open);
}

#[test]
fn a_peer_that_starts_answering_is_asked_again_soon_after() {
    // Zone c's only peer is still starting: the open is refused.
    let r = rig(QuorumConfig {
        open_backoff: Duration::from_millis(20),
        peer_refused_for: Duration::from_millis(150),
        ..config()
    });
    r.link.set("c1", Mode::Off);
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::TooFewZones));
    // Refused again while it is passed over: the wait doubles, but not
    // past the pass-over.
    while r.log.stats().refused_zones < 6 {
        let _ = r.log.open_epoch();
        std::thread::sleep(Duration::from_millis(5));
    }
    r.link.set("c1", Mode::Up);
    // Once it answers, an open lands within two pass-overs.
    let started = std::time::Instant::now();
    let opened = loop {
        match r.log.open_epoch() {
            Ok(epoch) => break epoch,
            Err(_) if started.elapsed() < Duration::from_millis(300) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("still refused after {:?}: {e:?}", started.elapsed()),
        }
    };
    assert!(peers_of(&r, opened).contains(&"c1".to_owned()));
}
