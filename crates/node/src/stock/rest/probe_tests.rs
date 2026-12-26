//! A request judged by a probe first: what reaches the Java node, and what
//! the client gets back.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;

use oss_rest::{Request, Response, RestError};

use super::super::Probed;
use super::super::tests::PROBE_REFUSED;
use super::super::upstreams::Upstreams;
use super::Relay;
use super::tests::{drained, known, raw, read_request, serve_with};

/// A Java node stand-in taking one connection for each of `answers`,
/// recording each request.
fn java(answers: Vec<String>) -> (String, JoinHandle<Vec<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = std::thread::spawn(move || {
        let mut got = Vec::new();
        for answer in answers {
            let (mut socket, _) = listener.accept().expect("accept");
            got.push(read_request(&mut socket));
            socket.write_all(answer.as_bytes()).expect("write");
        }
        got
    });
    (base, handle)
}

/// A Java node stand-in answering a probe Java's refusal of the probe key,
/// then a create, as many of each as come within a few seconds; returns
/// what it was sent.
fn judging() -> (String, JoinHandle<Vec<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = std::thread::spawn(move || {
        let mut got = Vec::new();
        let end = super::super::deadline(std::time::Duration::from_secs(4));
        while std::time::Instant::now() < end {
            let Ok((mut socket, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            };
            socket.set_nonblocking(false).expect("blocking");
            got.push(read_request(&mut socket));
            let reply = if got.len() % 2 == 1 {
                answer("400 Bad Request", "", PROBE_REFUSED)
            } else {
                answer("200 OK", "", "acknowledged: true\n")
            };
            socket.write_all(reply.as_bytes()).expect("write");
        }
        got
    });
    (base, handle)
}

fn answer(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json; charset=UTF-8\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The bodies made, one count a test, as tests run at once.
static MADE: [AtomicUsize; 3] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];

/// The node a probe of test 2 names to try first.
static AHEAD: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn passed(status: u16, body: &[u8]) -> bool {
    status == 400 && body.starts_with(br#"{"error":{"root_cause":[{"type":"settings_exception""#)
}

fn probed<const T: usize>(
    relay: &Relay,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    let sent = drained(req)?;
    let most = sent.len().saturating_add(6);
    let prepare = Box::new(move || {
        let probe = [sent.as_slice(), b"-probe"].concat();
        Ok(Probed {
            probe,
            first: if T == 2 {
                AHEAD.lock().expect("ahead").clone()
            } else {
                None
            },
            passed,
            then: Box::new(move || {
                MADE[T].fetch_add(1, Ordering::SeqCst);
                Ok([sent.as_slice(), b"-made"].concat())
            }),
        })
    });
    super::super::Forward::forward_probed(relay, req, resp, most, prepare)
}

fn relay_to<const T: usize>(bases: Vec<String>) -> oss_rest::Server {
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(bases, 100 << 20));
    serve_with(Relay::new(upstreams, 2), probed::<T>)
}

const CREATE: &[u8] = b"PUT /x?filter_path=acknowledged&pretty&cluster_manager_timeout=7s HTTP/1.1\r\nhost: a\r\naccept: application/yaml\r\naccept-encoding: gzip\r\nauthorization: Basic dTpw\r\ncontent-length: 4\r\nconnection: close\r\n\r\nbody";

#[test]
fn a_passed_probe_sends_the_request_itself_to_the_same_node() {
    // A node refusing the connect, then two that take requests: the probe
    // goes to one of these, and the create to that one only.
    let (first, one) = judging();
    let (second, two) = judging();
    let server = relay_to::<0>(vec!["http://127.0.0.1:1".to_owned(), first, second]);
    let (status, body) = raw(&server, CREATE);
    assert_eq!((status, body.as_str()), (200, "acknowledged: true\n"));
    assert_eq!(MADE[0].load(Ordering::SeqCst), 1);
    let (one, two) = (one.join().expect("java"), two.join().expect("java"));
    let mut lens = [one.len(), two.len()];
    lens.sort_unstable();
    assert_eq!(lens, [0, 2], "one node takes the probe and the create");
    let got = if one.is_empty() { two } else { one };
    let probe = String::from_utf8_lossy(&got[0]).to_ascii_lowercase();
    // The probe's answer is read here: only the manager wait of the query,
    // plain JSON, the client's credentials.
    assert!(
        probe.starts_with("put /x?cluster_manager_timeout=7s http/1.1"),
        "{probe}"
    );
    assert!(probe.contains("accept: application/json\r\n"), "{probe}");
    assert!(
        !probe.contains("yaml") && !probe.contains("gzip"),
        "{probe}"
    );
    assert!(probe.contains("authorization: basic dtpw"), "{probe}");
    assert!(probe.ends_with("\r\n\r\nbody-probe"), "{probe}");
    // The request itself goes as the client sent it.
    let create = String::from_utf8_lossy(&got[1]).to_ascii_lowercase();
    assert!(
        create.starts_with("put /x?filter_path=acknowledged&pretty&cluster_manager_timeout=7s "),
        "{create}"
    );
    assert!(
        create.contains("accept: application/yaml") && create.contains("gzip"),
        "{create}"
    );
    assert!(create.ends_with("\r\n\r\nbody-made"), "{create}");
}

#[test]
fn any_other_answer_to_the_probe_is_relayed_whole_and_nothing_is_made() {
    let unauthorized = r#"Unauthorized"#;
    let forbidden = r#"{"error":{"root_cause":[{"type":"security_exception","reason":"no permissions for [indices:admin/create] and User [name=u, backend_roles=[], requestedTenant=null]"}],"type":"security_exception","reason":"no permissions for [indices:admin/create] and User [name=u, backend_roles=[], requestedTenant=null]"},"status":403}"#;
    let large = format!(r#"{{"pad":"{}"}}"#, "x".repeat(40 << 10));
    for (status, headers, body) in [
        (
            "401 Unauthorized",
            "www-authenticate: Basic realm=\"OpenSearch Security\"\r\n",
            unauthorized,
        ),
        ("403 Forbidden", "", forbidden),
        ("400 Bad Request", "", r#"{"error":"other","status":400}"#),
        ("400 Bad Request", "", large.as_str()),
    ] {
        let (base, handle) = java(vec![answer(status, headers, body)]);
        let server = relay_to::<1>(vec![base]);
        let mut socket = TcpStream::connect(server.local_addr()).expect("connect");
        socket.write_all(CREATE).expect("write");
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        while got.len() < 1 << 20 {
            match std::io::Read::read(&mut socket, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
        let text = String::from_utf8_lossy(&got);
        assert!(text.starts_with(&format!("HTTP/1.1 {status}")), "{text}");
        assert!(text.ends_with(body), "{status}");
        if !headers.is_empty() {
            assert!(
                text.to_ascii_lowercase()
                    .contains("www-authenticate: basic realm"),
                "{text}"
            );
        }
        assert_eq!(handle.join().expect("java").len(), 1);
    }
    assert_eq!(MADE[1].load(Ordering::SeqCst), 0);
}

#[test]
fn the_node_asked_first_goes_ahead_only_while_it_takes_connects() {
    let bases: Vec<String> = (1..=3).map(|i| format!("http://127.0.0.1:{i}")).collect();
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(bases.clone(), 100 << 20));
    let relay = Relay::new(upstreams, 2);
    let order = relay.order(&bases, Some(bases[2].as_str()));
    assert_eq!(order[0], bases[2]);
    assert_eq!(order.len(), 3);
    // Not a node of the list: the turn order alone, a rotation of the list.
    let order = relay.order(&bases, Some("http://elsewhere"));
    let start = bases.iter().position(|b| *b == order[0]).expect("a base");
    let mut rotated = bases.clone();
    rotated.rotate_left(start);
    assert_eq!(order, rotated);
    relay.passed_over(&bases[2]);
    let order = relay.order(&bases, Some(bases[2].as_str()));
    assert_eq!(
        order[2], bases[2],
        "a node that refused a connect stays last"
    );
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, bases);
}

#[test]
fn the_node_named_first_judges_every_probe_and_takes_every_create() {
    let (one, from_one) = judging();
    let (two, from_two) = judging();
    *AHEAD.lock().expect("ahead") = Some(two.clone());
    let server = relay_to::<2>(vec![one, two]);
    // Two creates: the turn alone would send one of them to the other node.
    for _ in 0..2 {
        let (status, body) = raw(&server, CREATE);
        assert_eq!((status, body.as_str()), (200, "acknowledged: true\n"));
    }
    assert_eq!(from_one.join().expect("java").len(), 0);
    assert_eq!(from_two.join().expect("java").len(), 4);
    assert_eq!(MADE[2].load(Ordering::SeqCst), 2);
}
