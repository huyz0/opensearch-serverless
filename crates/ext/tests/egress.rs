//! `egress`: the bytes are bounded and strict, only a granted host is
//! reached, and the answer is a status and nothing else.

use std::sync::{Arc, Mutex};

use oss_ext::Capability;
use oss_ext::egress::{
    EgressBackend, EgressSink, MAX_BODY_BYTES, MAX_HEADER_BYTES, MAX_HEADERS, MAX_URL_BYTES, Post,
    decode_post, decode_status, encode_post, encode_status,
};
use oss_ext::host::{Backend, HostError, NoBackend, Who};
use oss_ext::rest::CodecError;

struct Fake {
    seen: Mutex<Vec<Post>>,
    answer: Result<u16, HostError>,
}

impl EgressSink for Fake {
    fn post(&self, post: &Post) -> Result<u16, HostError> {
        self.seen.lock().expect("lock").push(post.clone());
        self.answer
    }
}

fn post(url: &str) -> Post {
    Post {
        url: url.to_owned(),
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: b"{}".to_vec(),
    }
}

fn rig(answer: Result<u16, HostError>) -> (Arc<Fake>, EgressBackend) {
    let fake = Arc::new(Fake {
        seen: Mutex::new(Vec::new()),
        answer,
    });
    let b = EgressBackend::new(
        Arc::clone(&fake) as Arc<dyn EgressSink>,
        Arc::new(NoBackend),
    );
    (fake, b)
}

fn ask(b: &EgressBackend, grants: &[Capability], url: &str) -> Result<Vec<u8>, HostError> {
    let who = Who {
        plugin: "hook",
        tenant: "t1",
        grants,
    };
    b.call(&who, "egress", &encode_post(&post(url)))
}

fn api() -> Vec<Capability> {
    vec![Capability::Egress("api.example.com".to_owned())]
}

#[test]
fn a_call_and_an_answer_round_trip_and_the_call_has_golden_bytes() {
    let p = post("http://a.io/x");
    let bytes = encode_post(&p);
    let mut want = vec![1, 13, 0];
    want.extend_from_slice(b"http://a.io/x");
    want.push(1);
    want.extend_from_slice(&[12, 0]);
    want.extend_from_slice(b"content-type");
    want.extend_from_slice(&[16, 0]);
    want.extend_from_slice(b"application/json");
    want.extend_from_slice(&[2, 0, 0, 0, b'{', b'}']);
    assert_eq!(bytes, want);
    assert_eq!(decode_post(&bytes), Ok(p));
    assert_eq!(encode_status(404), [1, 0x94, 1]);
    assert_eq!(decode_status(&encode_status(404)), Ok(404));
}

#[test]
fn bytes_over_a_ceiling_or_not_exactly_a_call_are_refused() {
    // Each ceiling is met exactly and refused one past it.
    let mut p = post("http://a.io/");
    p.url = format!("{}{}", "http://a.io/", "x".repeat(MAX_URL_BYTES - 12));
    assert!(decode_post(&encode_post(&p)).is_ok());
    p.url.push('x');
    assert_eq!(decode_post(&encode_post(&p)), Err(CodecError::Bound));
    let mut p = post("http://a.io/");
    p.headers = vec![("a".to_owned(), "b".to_owned()); MAX_HEADERS];
    assert!(decode_post(&encode_post(&p)).is_ok());
    p.headers.push(("a".to_owned(), "b".to_owned()));
    assert_eq!(decode_post(&encode_post(&p)), Err(CodecError::Bound));
    let mut p = post("http://a.io/");
    p.headers = vec![("h".repeat(MAX_HEADER_BYTES), "v".repeat(MAX_HEADER_BYTES))];
    assert!(decode_post(&encode_post(&p)).is_ok());
    p.headers = vec![("h".repeat(MAX_HEADER_BYTES + 1), "v".to_owned())];
    assert_eq!(decode_post(&encode_post(&p)), Err(CodecError::Bound));
    p.headers = vec![("h".to_owned(), "v".repeat(MAX_HEADER_BYTES + 1))];
    assert_eq!(decode_post(&encode_post(&p)), Err(CodecError::Bound));
    let mut p = post("http://a.io/");
    p.body = vec![0; MAX_BODY_BYTES];
    assert!(decode_post(&encode_post(&p)).is_ok());
    p.body.push(0);
    assert_eq!(decode_post(&encode_post(&p)), Err(CodecError::Bound));
    let mut b = encode_post(&post("http://a.io/"));
    b.push(0);
    assert_eq!(decode_post(&b), Err(CodecError::Trailing));
    assert_eq!(decode_post(&[2]), Err(CodecError::Version));
    assert_eq!(decode_post(&[1, 5, 0]), Err(CodecError::Short));
    assert_eq!(decode_status(&[1, 1]), Err(CodecError::Short));
    assert_eq!(decode_status(&[1, 1, 0, 0]), Err(CodecError::Trailing));
    assert_eq!(decode_status(&[3, 1, 0]), Err(CodecError::Version));
}

#[test]
fn a_granted_host_is_called_and_its_status_is_the_whole_answer() {
    let (fake, b) = rig(Ok(204));
    let out = ask(&b, &api(), "https://API.example.com./hook?x=1").expect("answers");
    assert_eq!(decode_status(&out), Ok(204));
    assert_eq!(fake.seen.lock().expect("lock").len(), 1);
}

#[test]
fn any_other_host_is_denied_before_the_sink_is_asked() {
    let (fake, b) = rig(Ok(200));
    for url in [
        "https://other.example.com/",
        "https://api.example.com.evil.io/",
        "https://evil.io/api.example.com",
        "https://api.example.com@evil.io/",
        "https://evil.io\\@api.example.com/",
        "https://sub.api.example.com/",
    ] {
        let r = ask(&b, &api(), url);
        assert!(
            matches!(r, Err(HostError::Denied | HostError::Invalid)),
            "{url}"
        );
    }
    assert_eq!(
        ask(&b, &[], "https://api.example.com/"),
        Err(HostError::Denied)
    );
    assert!(fake.seen.lock().expect("lock").is_empty());
}

#[test]
fn a_url_that_is_not_http_or_not_a_host_is_invalid() {
    let (fake, b) = rig(Ok(200));
    for url in [
        "ftp://api.example.com/",
        "file:///etc/passwd",
        "api.example.com",
        "https:///x",
        "https://api.example.com/a b",
        "https://[::1]/",
    ] {
        assert_eq!(ask(&b, &api(), url), Err(HostError::Invalid), "{url}");
    }
    assert!(fake.seen.lock().expect("lock").is_empty());
}

#[test]
fn a_refusal_passes_through_and_another_operation_goes_behind() {
    let (_, b) = rig(Err(HostError::Unavailable));
    assert_eq!(
        ask(&b, &api(), "https://api.example.com/"),
        Err(HostError::Unavailable)
    );
    let who = Who {
        plugin: "hook",
        tenant: "",
        grants: &[],
    };
    assert_eq!(
        b.call(&who, "search", &[]),
        NoBackend.call(&who, "search", &[])
    );
    assert_eq!(b.call(&who, "egress", &[9]), Err(HostError::Invalid));
}
