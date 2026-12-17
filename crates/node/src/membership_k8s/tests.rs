//! The provider against a fake API server on a loopback socket.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_cluster::provider::{MembershipProvider, Token};

use super::api::{parse_list, roots};
use super::*;

const CA: &[u8] = include_bytes!("../../../../fixtures/membership-k8s/ca.pem");

fn slice(ready: bool, ip: &str, pod: &str) -> String {
    format!(
        r#"{{"endpoints":[{{"addresses":["{ip}"],"conditions":{{"ready":{ready}}},"targetRef":{{"kind":"Pod","name":"{pod}"}}}}]}}"#
    )
}

fn list_of(slices: &[String], rv: &str) -> String {
    format!(
        r#"{{"metadata":{{"resourceVersion":"{rv}"}},"items":[{}]}}"#,
        slices
            .iter()
            .map(|s| s.replacen("{\"endpoints\"", "{\"ports\":[{\"name\":\"http\",\"port\":9200},{\"name\":\"transport\",\"port\":9300}],\"endpoints\"", 1))
            .collect::<Vec<_>>()
            .join(",")
    )
}

#[test]
fn only_ready_endpoints_are_candidates_with_the_named_port() {
    let body = list_of(
        &[
            slice(true, "10.0.0.1", "n-0"),
            slice(false, "10.0.0.2", "n-1"),
            slice(true, "fd00::3", "n-2"),
        ],
        "7",
    );
    let listed = parse_list(body.as_bytes(), "transport", false).expect("parsed");
    let addresses: Vec<_> = listed
        .candidates
        .iter()
        .map(|c| c.address.as_str())
        .collect();
    assert_eq!(addresses, ["10.0.0.1:9300", "[fd00::3]:9300"]);
    assert!(listed.candidates.iter().all(|c| c.node_id.is_none()));
    assert_eq!(listed.resource_version, "7");
}

#[test]
fn the_pod_name_is_the_node_id_only_when_asked_and_a_missing_port_name_takes_the_first() {
    let body = list_of(&[slice(true, "10.0.0.1", "n-0")], "1");
    let listed = parse_list(body.as_bytes(), "transport", true).expect("parsed");
    assert_eq!(listed.candidates[0].node_id.as_deref(), Some("n-0"));
    let first = parse_list(body.as_bytes(), "absent", false).expect("parsed");
    assert_eq!(first.candidates[0].address, "10.0.0.1:9200");
}

#[test]
fn an_answer_that_is_not_a_list_is_refused() {
    assert!(parse_list(b"not json", "t", false).is_err());
    assert!(parse_list(br#"{"kind":"Status"}"#, "t", false).is_err());
}

#[test]
fn the_ca_files_certificates_are_the_roots_and_none_is_refused() {
    let two = [CA, CA].concat();
    assert!(matches!(roots(&two), Ok(ureq::tls::RootCerts::Specific(c)) if c.len() == 2));
    assert!(roots(b"nothing here").is_err());
}

/// One request the fake saw.
#[derive(Clone, Debug)]
struct Seen {
    line: String,
    auth: Option<String>,
    at: Instant,
}

type Script = Box<dyn FnMut(&Seen, usize) -> (u16, String) + Send>;

struct Fake {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
}

impl Fake {
    fn start(mut script: Script) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, halt) = (Arc::clone(&seen), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !halt.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                stream.set_nonblocking(false).expect("blocking");
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                let count = {
                    let mut log = log.lock().expect("lock");
                    log.push(request.clone());
                    log.len()
                };
                let (status, body) = script(&request, count);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        Self { url, seen, stop }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("lock").clone()
    }

    fn lists(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|s| !s.line.contains("watch=true"))
            .collect()
    }

    fn watches(&self) -> usize {
        self.seen()
            .iter()
            .filter(|s| s.line.contains("watch=true"))
            .count()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).ok()?;
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.lines();
    let line = lines.next()?.to_owned();
    let auth = lines
        .find_map(|l| {
            l.strip_prefix("authorization: ")
                .or_else(|| l.strip_prefix("Authorization: "))
        })
        .map(str::to_owned);
    Some(Seen {
        line,
        auth,
        at: Instant::now(),
    })
}

fn timing() -> Timing {
    Timing {
        gap: Duration::from_millis(40),
        backoff_min: Duration::from_millis(40),
        backoff_max: Duration::from_millis(320),
        watch_seconds: 1,
        period: Duration::from_millis(60),
    }
}

fn settings(url: &str, dir: &std::path::Path) -> Settings {
    let token_file = dir.join("token");
    std::fs::write(&token_file, "tok-1\n").expect("token");
    Settings {
        api: url.to_owned(),
        namespace: "search".to_owned(),
        service: "oss".to_owned(),
        token_file,
        ca_file: None,
        port_name: "transport".to_owned(),
        pod_is_node_id: true,
        label_selector: None,
    }
}

fn provider(fake: &Fake) -> (KubernetesProvider, tempdir::Dir) {
    let dir = tempdir::Dir::new();
    let p = KubernetesProvider::spawn(settings(&fake.url, dir.path()), timing()).expect("spawn");
    (p, dir)
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now()
        .checked_add(Duration::from_secs(5))
        .expect("time");
    while !ok() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

mod tempdir {
    pub struct Dir(std::path::PathBuf);
    impl Dir {
        pub fn new() -> Self {
            let n = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir().join(format!("k8s-{n}-{}", std::process::id()));
            std::fs::create_dir_all(&path).expect("dir");
            Self(path)
        }
        pub fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[test]
fn poll_answers_from_memory_once_per_change_and_the_request_names_the_service() {
    let list = list_of(&[slice(true, "10.0.0.1", "n-0")], "1");
    let fake = Fake::start(Box::new(move |seen, _| {
        if seen.line.contains("watch=true") {
            (200, String::new())
        } else {
            (200, list.clone())
        }
    }));
    let (p, _dir) = provider(&fake);
    let mut got = None;
    wait_for("first list", || {
        got = p.poll(Token(0)).expect("poll");
        got.is_some()
    });
    let first = got.expect("some");
    assert_eq!(first.items[0].address, "10.0.0.1:9300");
    assert_eq!(first.items[0].node_id.as_deref(), Some("n-0"));
    let before = fake.seen().len();
    assert_eq!(p.poll(first.token).expect("poll"), None, "nothing changed");
    let first_request = &fake.lists()[0];
    assert!(
        first_request
            .line
            .contains("/namespaces/search/endpointslices"),
        "{first_request:?}"
    );
    assert!(
        first_request
            .line
            .contains("labelSelector=kubernetes.io/service-name%3Doss")
    );
    assert_eq!(first_request.auth.as_deref(), Some("Bearer tok-1"));
    let _ = before;
}

#[test]
fn a_configured_selector_is_added_to_the_listing_request_escaped() {
    let list = list_of(&[slice(true, "10.0.0.1", "n-0")], "1");
    let fake = Fake::start(Box::new(move |seen, _| {
        if seen.line.contains("watch=true") {
            (200, String::new())
        } else {
            (200, list.clone())
        }
    }));
    let dir = tempdir::Dir::new();
    let mut set = settings(&fake.url, dir.path());
    set.label_selector = Some("app=state,tier in (a,b)".to_owned());
    let p = KubernetesProvider::spawn(set, timing()).expect("spawn");
    wait_for("first list", || p.poll(Token(0)).expect("poll").is_some());
    let line = fake.lists()[0].line.clone();
    assert!(
        line.contains("labelSelector=kubernetes.io/service-name%3Doss%2Capp%3Dstate%2Ctier"),
        "{line}"
    );
    assert!(!line.contains(' ') || line.ends_with("HTTP/1.1"), "{line}");
}

#[test]
fn a_watch_event_leads_to_a_new_list() {
    let one = list_of(&[slice(true, "10.0.0.1", "n-0")], "1");
    let two = list_of(
        &[
            slice(true, "10.0.0.1", "n-0"),
            slice(true, "10.0.0.2", "n-1"),
        ],
        "2",
    );
    let fake = Fake::start(Box::new(move |seen, count| {
        if seen.line.contains("watch=true") {
            // A burst of events in one answer is one change.
            (
                200,
                "{\"type\":\"ADDED\",\"object\":{}}\n{\"type\":\"MODIFIED\",\"object\":{}}\n"
                    .to_owned(),
            )
        } else if count < 3 {
            (200, one.clone())
        } else {
            (200, two.clone())
        }
    }));
    let (p, _dir) = provider(&fake);
    wait_for("the second pod", || {
        p.poll(Token(0))
            .expect("poll")
            .is_some_and(|c| c.items.len() == 2)
    });
}

#[test]
fn after_a_watch_ends_the_gap_counts_from_the_last_list() {
    let gap = Duration::from_millis(40);
    assert_eq!(
        wait_after_change(gap, Duration::ZERO),
        gap,
        "a quick change waits the gap"
    );
    assert_eq!(
        wait_after_change(gap, Duration::from_millis(15)),
        Duration::from_millis(25)
    );
    assert_eq!(
        wait_after_change(gap, gap),
        Duration::ZERO,
        "a quiet period waits not at all"
    );
    assert_eq!(
        wait_after_change(gap, Duration::from_secs(300)),
        Duration::ZERO
    );
}

#[test]
fn failures_back_off_instead_of_looping() {
    let fake = Fake::start(Box::new(|_, _| (500, "{}".to_owned())));
    let (p, _dir) = provider(&fake);
    // 40, 80, 160, 320 ms waits (plus jitter): the fifth list comes after
    // about 600 ms, not after 4 gaps.
    wait_for("five lists", || fake.lists().len() >= 5);
    let lists = fake.lists();
    assert!(lists.len() <= 7, "{} lists", lists.len());
    let gaps: Vec<_> = lists.windows(2).map(|w| w[1].at - w[0].at).collect();
    assert!(gaps.last() > gaps.first(), "{gaps:?}");
    assert_eq!(p.poll(Token(0)).expect("poll"), None);
}

#[test]
fn a_garbage_answer_changes_nothing_and_counts_as_a_failure() {
    let fake = Fake::start(Box::new(|_, _| (200, "<html>".to_owned())));
    let (p, _dir) = provider(&fake);
    wait_for("four lists", || fake.lists().len() >= 4);
    assert_eq!(p.poll(Token(0)).expect("poll"), None);
    let lists = fake.lists();
    let gaps: Vec<_> = lists.windows(2).map(|w| w[1].at - w[0].at).collect();
    assert!(gaps.last() > gaps.first(), "backs off: {gaps:?}");
}

#[test]
fn a_refused_watch_lists_every_period_and_is_not_asked_again() {
    let list = list_of(&[slice(true, "10.0.0.1", "n-0")], "1");
    let fake = Fake::start(Box::new(move |seen, _| {
        if seen.line.contains("watch=true") {
            (403, "{}".to_owned())
        } else {
            (200, list.clone())
        }
    }));
    let (_p, _dir) = provider(&fake);
    wait_for("four lists", || fake.lists().len() >= 4);
    assert_eq!(fake.watches(), 1, "asked once, then never");
}

#[test]
fn an_error_event_and_a_gone_watch_list_again_after_a_backoff() {
    for answer in [
        (
            200,
            "{\"type\":\"ERROR\",\"object\":{\"code\":410}}\n".to_owned(),
        ),
        (410, "{}".to_owned()),
    ] {
        let list = list_of(&[slice(true, "10.0.0.1", "n-0")], "1");
        let fake = Fake::start(Box::new(move |seen, _| {
            if seen.line.contains("watch=true") {
                answer.clone()
            } else {
                (200, list.clone())
            }
        }));
        let (_p, _dir) = provider(&fake);
        wait_for("a second list", || fake.lists().len() >= 2);
        assert!(fake.lists().len() <= 7, "{} lists", fake.lists().len());
    }
}

#[test]
fn the_token_is_read_again_for_each_request() {
    let list = list_of(&[slice(true, "10.0.0.1", "n-0")], "1");
    let fake = Fake::start(Box::new(move |seen, _| {
        if seen.line.contains("watch=true") {
            (200, "{\"type\":\"MODIFIED\",\"object\":{}}\n".to_owned())
        } else {
            (200, list.clone())
        }
    }));
    let (_p, dir) = provider(&fake);
    wait_for("a first list", || !fake.lists().is_empty());
    std::fs::write(dir.path().join("token"), "tok-2").expect("rotate");
    wait_for("a list with the new token", || {
        fake.lists()
            .iter()
            .any(|s| s.auth.as_deref() == Some("Bearer tok-2"))
    });
}
