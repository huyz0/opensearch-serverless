//! Telling a holder the readers kept for a shard it holds.

use std::sync::mpsc::Receiver as Rx;

use oss_format::NodeLease;
use oss_transport::actions::held::HeldResponse;

use super::*;
use crate::held_announce::HeldLink;
use crate::push_sender::LinkError;

/// Readers kept for shard 0 of `logs` alone.
struct Kept(Vec<&'static str>);

impl HoldsReaders for Kept {
    fn holds(&self, _: &str, _: u32, _: &str) {}

    fn open(&self, index: &str, shard: u32) -> Vec<String> {
        if index == "logs" && shard == 0 {
            self.0.iter().map(|r| (*r).to_owned()).collect()
        } else {
            Vec::new()
        }
    }
}

#[derive(Clone)]
struct Fleet(Vec<NodeLease>);

impl Leases for Fleet {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.clone().into()
    }
}

fn fleet() -> Fleet {
    let mut revoked = NodeLease::new("w9", "e9", "127.0.0.1:1", 0);
    revoked.revoked = true;
    Fleet(vec![NodeLease::new("w2", "e2", "127.0.0.1:1", 0), revoked])
}

/// Records each request, by the node it went to; blocks first when `gate`
/// is set, until it is released.
#[derive(Clone, Default)]
struct Link {
    sent: Arc<Mutex<Vec<(String, HeldRequest)>>>,
    gate: Option<Arc<Mutex<Rx<()>>>>,
}

impl HeldLink for Link {
    fn send(
        &self,
        lease: &NodeLease,
        request: &HeldRequest,
    ) -> Result<Option<HeldResponse>, LinkError> {
        if let Some(gate) = &self.gate {
            let _ = gate.lock().expect("gate").recv();
        }
        self.sent
            .lock()
            .expect("sent")
            .push((lease.node_id.clone(), request.clone()));
        Ok(None)
    }
}

fn told(
    kept: Vec<&'static str>,
    learned: &[(&str, u32, &str)],
) -> (u64, Vec<(String, HeldRequest)>) {
    let link = Link::default();
    let tell =
        ReadersToHolder::start(Arc::new(Kept(kept)), fleet(), link.clone(), "w1").expect("starts");
    for (index, shard, holder) in learned {
        tell.learned(index, &format!("{index}-uuid"), *shard, holder);
    }
    tell.stop();
    let sent = link.sent.lock().expect("sent").clone();
    (tell.sent(), sent)
}

#[test]
fn a_holder_learned_is_named_the_readers_kept_for_the_shard_but_itself_and_this_node() {
    let (count, sent) = told(vec!["r5", "w2", "w1", "r6"], &[("logs", 0, "w2")]);
    assert_eq!(count, 1);
    let [(node, request)] = sent.as_slice() else {
        panic!("one request: {sent:?}")
    };
    assert_eq!(node, "w2");
    assert_eq!(request.from, "w1");
    assert!(!request.commits, "it asks for no commit");
    assert_eq!(request.readers, ["r5", "r6"]);
    assert_eq!(
        request.shards,
        [ShardRef {
            index_name: "logs".into(),
            index_uuid: "logs-uuid".into(),
            shard: 0,
        }]
    );
}

#[test]
fn nothing_is_sent_with_no_reader_kept_or_a_holder_with_no_live_lease() {
    let (count, sent) = told(vec!["w2"], &[("logs", 0, "w2"), ("logs", 1, "w2")]);
    assert_eq!((count, sent.len()), (0, 0), "no reader but the holder");
    let (count, sent) = told(vec!["r5"], &[("logs", 0, "w9"), ("logs", 0, "w7")]);
    assert_eq!((count, sent.len()), (0, 0), "revoked, and no lease at all");
}

#[test]
fn a_full_queue_drops_the_holder_learned_and_the_write_never_waits() {
    let (release, gate) = sync_channel(QUEUE + 8);
    let link = Link {
        gate: Some(Arc::new(Mutex::new(gate))),
        ..Link::default()
    };
    let tell = ReadersToHolder::start(Arc::new(Kept(vec!["r5"])), fleet(), link.clone(), "w1")
        .expect("starts");
    // One in flight, held at the gate, the queue full behind it, and more.
    for _ in 0..QUEUE + 4 {
        tell.learned("logs", "logs-uuid", 0, "w2");
    }
    assert!(tell.dropped() >= 3, "dropped {}", tell.dropped());
    for _ in 0..QUEUE + 4 {
        let _ = release.send(());
    }
    tell.stop();
    tell.learned("logs", "logs-uuid", 0, "w2");
    let sent = link.sent.lock().expect("sent").len();
    assert_eq!(
        u64::try_from(sent).expect("small"),
        tell.sent(),
        "nothing is queued once stopped"
    );
}
