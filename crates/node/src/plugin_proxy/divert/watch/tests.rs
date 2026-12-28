use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, AtomicU64};

use oss_blob::{Emulator, S3Op};

use super::*;

const NOW: i64 = 1_800_000_000_000;

struct Held(BTreeMap<&'static str, String>);

impl oss_types::settings::Source for Held {
    fn value(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}

/// The stock cluster: answers its indices' settings with `body`, or with
/// `status` when it is not 200, counting requests.
struct Java {
    origin: String,
    body: Arc<Mutex<String>>,
    status: Arc<AtomicU16>,
    asked: Arc<AtomicU64>,
}

fn java() -> Java {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let body = Arc::new(Mutex::new("{}".to_owned()));
    let status = Arc::new(AtomicU16::new(200));
    let asked = Arc::new(AtomicU64::new(0));
    let (b, s, a) = (Arc::clone(&body), Arc::clone(&status), Arc::clone(&asked));
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
            }
            assert!(line.starts_with("GET /_all/_settings/"), "{line}");
            a.fetch_add(1, Ordering::SeqCst);
            let text = b.lock().expect("body").clone();
            let code = s.load(Ordering::SeqCst);
            let _ = write!(
                conn,
                "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    Java {
        origin,
        body,
        status,
        asked,
    }
}

/// The catalog: the names it holds.
#[derive(Default)]
struct Names(Mutex<BTreeSet<String>>);

impl Look for Arc<Names> {
    fn held(&self, name: &str) -> Result<bool, String> {
        Ok(self.0.lock().expect("names").contains(name))
    }

    fn releasing(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn pace(&self) {}
}

struct Rig {
    java: Java,
    store: Arc<dyn BlobStore>,
    names: Arc<Names>,
    upstream: Arc<Upstream>,
}

fn rig(check_seconds: &str) -> Rig {
    let java = java();
    let upstream = Arc::new(Upstream::default());
    upstream.apply(&Held(BTreeMap::from([
        ("serverless.stock.upstream", java.origin.clone()),
        (
            "serverless.stock.health_check_seconds",
            check_seconds.to_owned(),
        ),
    ])));
    Rig {
        java,
        store: Arc::new(Emulator::new(1 << 22, 3)),
        names: Arc::default(),
        upstream,
    }
}

impl Rig {
    fn node(&self, id: &str) -> Watch {
        Watch::new(
            &self.upstream,
            (&self.store, "route/", id),
            Box::new(Arc::clone(&self.names)),
            crate::plugin_proxy::relay::agent(Duration::from_secs(2), Duration::from_secs(5)),
            MemoryBudget::new(
                &oss_mem::BudgetConfig::new(64 << 20)
                    .with_pool(oss_mem::Pool::RequestBodies, 64 << 20)
                    .expect("pool"),
            ),
        )
    }

    fn java_holds(&self, names: &[&str]) {
        let body: Vec<String> = names
            .iter()
            .map(|n| {
                format!(
                    r#""{n}":{{"settings":{{"index.creation_date":"{}","index.uuid":"u-{n}"}}}}"#,
                    NOW - 7_200_000
                )
            })
            .collect();
        *self.java.body.lock().expect("body") = format!("{{{}}}", body.join(","));
    }

    fn puts(&self) -> u64 {
        self.store.meter().count(S3Op::Put)
    }

    fn gets(&self) -> u64 {
        self.store.meter().count(S3Op::Get)
    }
}

/// The node among `a` and `b` that owns the check.
fn owner_of_two() -> (&'static str, &'static str) {
    let owner = owner(ShardKey::new(OWNER_KEY, 0), ["a", "b"]).expect("an owner");
    if owner == "a" { ("a", "b") } else { ("b", "a") }
}

#[test]
fn only_the_owner_asks_java_and_writes_only_when_the_warnings_change() {
    let rig = rig("1");
    let (mine, other) = owner_of_two();
    let (owning, not) = (rig.node(mine), rig.node(other));
    rig.java_holds(&["logs", "stock"]);
    rig.names.0.lock().expect("names").insert("logs".to_owned());
    not.tick(&[mine, other], NOW);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 0, "not the owner");
    assert_eq!(rig.store.meter().total(), 0, "nothing read or written");
    owning.tick(&[mine, other], NOW);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 1);
    assert_eq!(rig.puts(), 1, "the first warning is written");
    owning.tick(&[mine, other], NOW);
    assert_eq!(
        rig.java.asked.load(Ordering::SeqCst),
        1,
        "not due within the period"
    );
    std::thread::sleep(Duration::from_millis(1_100));
    owning.tick(&[mine, other], NOW + 1_000);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 2);
    assert_eq!(rig.puts(), 1, "the same warnings are not written again");

    let gets = rig.gets();
    let shown = not.warnings().expect("warns");
    let doc: serde_json::Value = serde_json::from_str(&shown).expect("json");
    assert_eq!(doc["shadowed"]["names"], serde_json::json!(["logs"]));
    assert_eq!(doc["checked_by"], mine);
    assert_eq!(rig.gets(), gets + 1, "one GET of the register");
    assert!(not.warnings().is_some());
    assert_eq!(rig.gets(), gets + 1, "kept for the period");

    rig.names.0.lock().expect("names").clear();
    std::thread::sleep(Duration::from_millis(1_100));
    owning.tick(&[mine, other], NOW + 2_000);
    assert_eq!(rig.puts(), 2, "the cleared warning is written");
    assert_eq!(owning.warnings(), None, "the owner shows what it wrote");
    assert_eq!(rig.store.meter().count(S3Op::List), 0);
}

#[test]
fn nothing_is_asked_with_no_upstream_or_the_check_off() {
    let rig = rig("0");
    let node = rig.node("a");
    rig.java_holds(&["logs"]);
    node.tick(&["a"], NOW);
    assert_eq!(node.warnings(), None);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 0);
    assert_eq!(rig.store.meter().total(), 0);
    rig.upstream.apply(&Held(BTreeMap::from([(
        "serverless.stock.health_check_seconds",
        "1".to_owned(),
    )])));
    node.tick(&["a"], NOW);
    assert_eq!(node.warnings(), None);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 0, "no upstream");
    assert_eq!(rig.store.meter().total(), 0);
}

#[test]
fn java_failing_twice_in_a_row_is_shown_and_its_recovery_clears_it() {
    let rig = rig("1");
    let node = rig.node("a");
    rig.java.status.store(503, Ordering::SeqCst);
    node.tick(&["a"], NOW);
    assert_eq!(rig.puts(), 0, "one failure is not shown");
    std::thread::sleep(Duration::from_millis(1_100));
    node.tick(&["a"], NOW + 1_000);
    let shown = node.warnings().expect("warns");
    assert!(shown.contains("\"failed\""), "{shown}");
    rig.java.status.store(200, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1_100));
    node.tick(&["a"], NOW + 2_000);
    assert_eq!(node.warnings(), None);
}

#[test]
fn a_new_owner_writes_over_what_another_wrote() {
    let rig = rig("1");
    let (first, second) = (rig.node("a"), rig.node("b"));
    rig.java_holds(&["logs"]);
    rig.names.0.lock().expect("names").insert("logs".to_owned());
    first.tick(&["a"], NOW);
    assert_eq!(rig.puts(), 1);
    rig.names.0.lock().expect("names").clear();
    second.tick(&["b"], NOW + 1_000);
    assert_eq!(
        rig.puts(),
        2,
        "the second owner swaps over the first's register"
    );
    assert_eq!(
        first.read().expect("reads").0.map(|r| r.owner),
        Some("b".to_owned())
    );
}
