//! `search`: the call's bytes, the routing and the answer's ceiling.

use std::sync::{Arc, Mutex};

use oss_ext::host::{Backend, HostError, NoBackend, Who};
use oss_ext::job::{MAX_BODY_BYTES, encode_submit};
use oss_ext::search::{MAX_RESULT_BYTES, SearchBackend, SearchSink};

struct Fake {
    seen: Mutex<Vec<(String, String, Vec<u8>)>>,
    answer: Result<Vec<u8>, HostError>,
}

impl SearchSink for Fake {
    fn search(&self, who: &Who<'_>, index: &str, body: &[u8]) -> Result<Vec<u8>, HostError> {
        self.seen.lock().expect("lock").push((
            who.plugin.to_owned(),
            index.to_owned(),
            body.to_vec(),
        ));
        self.answer.clone()
    }
}

fn who() -> Who<'static> {
    Who {
        plugin: "geo",
        tenant: "t1",
        grants: &[],
    }
}

fn backend(answer: Result<Vec<u8>, HostError>) -> (Arc<Fake>, SearchBackend) {
    let fake = Arc::new(Fake {
        seen: Mutex::new(Vec::new()),
        answer,
    });
    let b = SearchBackend::new(
        Arc::clone(&fake) as Arc<dyn SearchSink>,
        Arc::new(NoBackend),
    );
    (fake, b)
}

#[test]
fn a_search_reaches_the_sink_with_its_index_and_body() {
    let (fake, b) = backend(Ok(b"{}".to_vec()));
    let out = b
        .call(&who(), "search", &encode_submit("logs-*", b"{\"size\":1}"))
        .expect("answers");
    assert_eq!(out, b"{}");
    assert_eq!(
        *fake.seen.lock().expect("lock"),
        [(
            "geo".to_owned(),
            "logs-*".to_owned(),
            b"{\"size\":1}".to_vec()
        )]
    );
}

#[test]
fn bytes_that_are_not_a_call_never_reach_the_sink() {
    let (fake, b) = backend(Ok(Vec::new()));
    assert_eq!(b.call(&who(), "search", &[9]), Err(HostError::Invalid));
    let over = encode_submit("i", &vec![b' '; MAX_BODY_BYTES + 1]);
    assert_eq!(b.call(&who(), "search", &over), Err(HostError::Invalid));
    assert!(fake.seen.lock().expect("lock").is_empty());
}

#[test]
fn a_refusal_passes_through_and_a_response_over_the_ceiling_is_413() {
    let (_, b) = backend(Err(HostError::Invalid));
    assert_eq!(
        b.call(&who(), "search", &encode_submit("i", b"{}")),
        Err(HostError::Invalid)
    );
    let (_, b) = backend(Ok(vec![0; MAX_RESULT_BYTES + 1]));
    assert_eq!(
        b.call(&who(), "search", &encode_submit("i", b"{}")),
        Err(HostError::TooLarge)
    );
    let (_, b) = backend(Ok(vec![0; MAX_RESULT_BYTES]));
    assert!(b.call(&who(), "search", &encode_submit("i", b"{}")).is_ok());
}

#[test]
fn another_operation_goes_to_the_backend_behind() {
    let (fake, b) = backend(Ok(Vec::new()));
    assert_eq!(
        b.call(&who(), "egress", &[]),
        NoBackend.call(&who(), "egress", &[])
    );
    assert!(fake.seen.lock().expect("lock").is_empty());
}
