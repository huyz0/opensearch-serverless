use std::sync::Mutex;

use oss_transport::actions::threshold::ThresholdRequest;
use oss_transport::actions::watch::WatchResponse;
use oss_transport::frame::VariableHeader;
use oss_transport::version::WireVersion;

use super::*;
use crate::ism_watch::Reporter;

struct Docs(Option<u64>);

impl LastDocs for Docs {
    fn docs(&self, _: &str, _: u32) -> Option<u64> {
        self.0
    }
}

#[derive(Default)]
struct Sent(Mutex<Vec<ThresholdRequest>>);

impl Reporter for Sent {
    fn report(&self, request: ThresholdRequest) {
        self.0.lock().unwrap().push(request);
    }
}

fn ask(docs: Option<u64>, message: &[u8]) -> (Result<Vec<u8>, RemoteException>, Arc<Sent>) {
    let sent = Arc::new(Sent::default());
    let watch = Arc::new(CountWatch::new(
        Arc::clone(&sent) as Arc<dyn Reporter>,
        || 0,
    ));
    let handler = WatchHandler::new(watch, Arc::new(Docs(docs)));
    let variable = VariableHeader::default();
    let request = Request {
        action: "x",
        variable: &variable,
        message,
        version: WireVersion::SHELL,
    };
    let mut out = Vec::new();
    let done = handler
        .handle(&request, &mut Output::new(&mut out, 4096))
        .map(|()| out);
    (done, sent)
}

fn watch_message(threshold: u64) -> Vec<u8> {
    let mut buf = Vec::new();
    WatchRequest {
        index: "logs".into(),
        uuid: "u1".into(),
        shard: 1,
        threshold,
    }
    .write(&mut Output::new(&mut buf, 4096))
    .unwrap();
    buf
}

#[test]
fn a_watch_is_kept_and_answered_held() {
    let (done, sent) = ask(Some(5), &watch_message(100));
    let answer = WatchResponse::read(&mut Input::new(&done.unwrap())).unwrap();
    assert!(answer.held);
    assert!(sent.0.lock().unwrap().is_empty());
}

#[test]
fn a_shard_already_at_the_threshold_reports_at_once() {
    let (done, sent) = ask(Some(100), &watch_message(100));
    assert!(done.is_ok());
    let got = sent.0.lock().unwrap();
    assert_eq!((got[0].shard, got[0].docs), (1, 100));
}

#[test]
fn a_message_that_does_not_read_is_refused() {
    let (done, sent) = ask(Some(100), b"\x01");
    assert!(done.is_err());
    assert!(sent.0.lock().unwrap().is_empty());
}
