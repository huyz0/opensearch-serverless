use std::sync::Mutex;

use super::*;

#[derive(Default)]
struct Sent(Mutex<Vec<ThresholdRequest>>);

impl Reporter for Sent {
    fn report(&self, request: ThresholdRequest) {
        self.0.lock().unwrap().push(request);
    }
}

fn manifest(docs: Option<u64>) -> Vec<u8> {
    oss_format::encode_manifest_with_docs(1, None, &[], -1, -1, None, docs).unwrap()
}

fn watch(sent: &Arc<Sent>) -> CountWatch {
    let w = CountWatch::new(Arc::clone(sent) as Arc<dyn Reporter>, || 1_000);
    let held = w.watch(
        &WatchRequest {
            index: "logs".into(),
            uuid: "u1".into(),
            shard: 0,
            threshold: 100,
        },
        Some(10),
    );
    assert!(held.held);
    w
}

#[test]
fn a_commit_reports_when_its_count_reaches_the_threshold() {
    let sent = Arc::new(Sent::default());
    let w = watch(&sent);
    w.committed("u1", 0, &manifest(Some(99)));
    assert!(sent.0.lock().unwrap().is_empty());
    w.committed("u1", 0, &manifest(Some(100)));
    let got = sent.0.lock().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].index.as_str(), got[0].docs), ("logs", 100));
}

#[test]
fn a_manifest_that_does_not_say_its_count_or_does_not_parse_reports_nothing() {
    let sent = Arc::new(Sent::default());
    let w = watch(&sent);
    w.committed("u1", 0, &manifest(None));
    w.committed("u1", 0, b"not a manifest");
    assert!(sent.0.lock().unwrap().is_empty());
}

#[test]
fn a_watch_the_shard_already_meets_reports_at_once() {
    let sent = Arc::new(Sent::default());
    let w = CountWatch::new(Arc::clone(&sent) as Arc<dyn Reporter>, || 1_000);
    let request = WatchRequest {
        index: "logs".into(),
        uuid: "u1".into(),
        shard: 2,
        threshold: 50,
    };
    w.watch(&request, None);
    assert!(sent.0.lock().unwrap().is_empty());
    w.watch(&request, Some(50));
    assert_eq!(sent.0.lock().unwrap().len(), 1);
}

#[test]
fn an_answer_settles_or_raises_and_a_closed_shard_stops_reporting() {
    let sent = Arc::new(Sent::default());
    let w = watch(&sent);
    let report = ThresholdRequest {
        index: "logs".into(),
        uuid: "u1".into(),
        shard: 0,
        docs: 100,
    };
    w.answered(
        &report,
        ThresholdResponse {
            settled: false,
            next: 150,
        },
    );
    w.committed("u1", 0, &manifest(Some(120)));
    assert!(sent.0.lock().unwrap().is_empty());
    w.committed("u1", 0, &manifest(Some(150)));
    assert_eq!(sent.0.lock().unwrap().len(), 1);
    w.closed("u1", 0);
    w.committed("u1", 0, &manifest(Some(900)));
    assert_eq!(sent.0.lock().unwrap().len(), 1);
}

#[test]
fn an_open_shard_asks_the_owner_and_a_not_settled_answer_starts_the_watch() {
    let sent = Arc::new(Sent::default());
    let w = CountWatch::new(Arc::clone(&sent) as Arc<dyn Reporter>, || 1_000);
    w.opened("logs", "u1", 3, 7);
    let hello = sent.0.lock().unwrap()[0].clone();
    assert_eq!((hello.shard, hello.docs), (3, 7));
    w.answered(
        &hello,
        ThresholdResponse {
            settled: false,
            next: 40,
        },
    );
    w.committed("u1", 3, &manifest(Some(40)));
    assert_eq!(sent.0.lock().unwrap().len(), 2);
}
