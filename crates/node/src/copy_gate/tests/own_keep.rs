//! docs/specs/ebs-accept AC-6, the gate's side: a shard on node disks has
//! the writer keep its own copy, from the commit's source, before any
//! holder is asked; a keep that fails or cannot run refuses the publish,
//! and a shard not on node disks never keeps one.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, Refusal};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use super::{LONG, Scripted, entries, fleet, gates};
use crate::copy_gate::{Mode, OwnKeep, ShardGate};

struct Directory;

impl RangeSource for Directory {
    fn get_range(
        &self,
        _key: &str,
        _range: ByteRange,
        _buf: &mut [u8],
        _sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        Err(BlobError::NotFound)
    }
}

/// Keeps as told, writing each keep into the log the link writes too.
struct Keeper {
    log: Arc<Mutex<Vec<String>>>,
    asks: Mutex<Vec<CopyConfirmRequest>>,
    refuse: Option<Refusal>,
}

impl OwnKeep for Keeper {
    fn keep_own(&self, ask: &CopyConfirmRequest, _: &dyn RangeSource) -> Result<(), Refusal> {
        self.log.lock().unwrap().push("own".to_owned());
        self.asks.lock().unwrap().push(ask.clone());
        self.refuse.map_or(Ok(()), Err)
    }
}

struct Rig {
    gate: Arc<ShardGate>,
    gates: Arc<crate::copy_gate::CopyGates>,
    link: Arc<Scripted>,
    keeper: Arc<Keeper>,
    log: Arc<Mutex<Vec<String>>>,
}

fn rig(on_disks: Option<bool>, refuse: Option<Refusal>, installed: bool) -> Rig {
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let logged = Arc::clone(&log);
    let link = Scripted::new(Box::new(move |lease, _| {
        logged.lock().unwrap().push(lease.node_id.clone());
        Ok(
            oss_transport::actions::copy_confirm::CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            },
        )
    }));
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let keeper = Arc::new(Keeper {
        log: Arc::clone(&log),
        asks: Mutex::default(),
        refuse,
    });
    if installed {
        assert!(gates.set_own_keep(Arc::clone(&keeper) as Arc<dyn OwnKeep>));
    }
    assert!(gates.set_index_on_disks(Box::new(move |name, uuid| {
        (name == "logs" && uuid == "u1")
            .then_some(on_disks)
            .flatten()
    })));
    Rig {
        gate: gates.for_shard("logs", "u1", 0),
        gates,
        link,
        keeper,
        log,
    }
}

fn publish(gate: &ShardGate, source: Option<&dyn RangeSource>) -> GateVerdict {
    let entries = entries(&["_0.cfs", "_0.si"]);
    gate.confirm(
        &GateCommit {
            term: 3,
            generation: 10,
            entries: &entries,
            source,
        },
        LONG,
    )
}

#[test]
fn a_shard_on_node_disks_keeps_its_own_copy_before_any_holder_is_asked() {
    let r = rig(Some(true), None, true);
    assert!(r.gate.keeps_own(), "its shard never stages");
    assert!(r.gate.ready());
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    let log = r.log.lock().unwrap().clone();
    assert_eq!(log.first().map(String::as_str), Some("own"), "{log:?}");
    assert!(log.len() >= 2, "a holder asked after: {log:?}");
    let asks = r.keeper.asks.lock().unwrap();
    assert_eq!(asks.len(), 1);
    assert_eq!(
        (asks[0].term, asks[0].generation, asks[0].base),
        (3, 10, None)
    );
    assert_eq!((asks[0].index_uuid.as_str(), asks[0].shard), ("u1", 0));
    assert_eq!(asks[0].files.len(), 2);
    assert_eq!(r.gates.stats().own_kept.load(Ordering::Relaxed), 1);
}

#[test]
fn an_own_copy_that_is_not_kept_refuses_the_publish_and_asks_no_holder() {
    let r = rig(Some(true), Some(Refusal::NoRoom), true);
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Short);
    assert!(r.link.sent().is_empty(), "no holder asked");
    // A staged commit's flush carries no source: refused, never counted.
    let r = rig(Some(true), None, true);
    assert_eq!(publish(&r.gate, None), GateVerdict::Short);
    assert!(r.keeper.asks.lock().unwrap().is_empty());
    assert!(r.link.sent().is_empty(), "no holder asked");
    assert_eq!(r.gates.stats().own_refused.load(Ordering::Relaxed), 1);
}

#[test]
fn before_the_holder_is_installed_a_shard_on_node_disks_is_not_ready() {
    let r = rig(Some(true), None, false);
    assert!(!r.gate.ready());
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Short);
    assert!(r.link.sent().is_empty(), "no holder asked");
}

#[test]
fn a_shard_not_on_node_disks_keeps_no_own_copy() {
    let r = rig(Some(false), None, true);
    assert!(!r.gate.keeps_own());
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    assert!(r.keeper.asks.lock().unwrap().is_empty());
    assert_eq!(r.gates.stats().own_kept.load(Ordering::Relaxed), 0);
}

#[test]
fn a_shard_opened_on_node_disks_keeps_its_own_copy_whatever_the_cache_says() {
    for cached in [None, Some(false)] {
        let r = rig(cached, None, true);
        assert!(!r.gate.keeps_own(), "not known yet: {cached:?}");
        r.gate.opened_on_disks();
        assert!(r.gate.keeps_own(), "{cached:?}");
        assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
        assert_eq!(r.keeper.asks.lock().unwrap().len(), 1, "{cached:?}");
    }
}
