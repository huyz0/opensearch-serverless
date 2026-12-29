use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, AtomicU64};

use oss_blob::{Emulator, S3Op};
use oss_format::NodeLease;

use super::*;

const NOW: i64 = 1_800_000_000_000;

struct Held(BTreeMap<&'static str, String>);

/// The live leases of `ids`, each naming the route check.
fn leases(ids: &[&str]) -> Vec<NodeLease> {
    ids.iter()
        .map(|id| {
            let mut lease = NodeLease::new(id, "e", "127.0.0.1:1", NOW + 60_000);
            lease.caps.stock_route = true;
            lease
        })
        .collect()
}

impl oss_types::settings::Source for Held {
    fn value(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}

/// The stock cluster: answers its indices' settings with `body`, or with
/// `status` when it is not 200, counting requests, and its release fences
/// with `templates`, counting those apart.
struct Java {
    origin: String,
    body: Arc<Mutex<String>>,
    status: Arc<AtomicU16>,
    asked: Arc<AtomicU64>,
    templates: Arc<Mutex<String>>,
    templates_status: Arc<AtomicU16>,
    fences_asked: Arc<AtomicU64>,
}

fn java() -> Java {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let body = Arc::new(Mutex::new("{}".to_owned()));
    let status = Arc::new(AtomicU16::new(200));
    let asked = Arc::new(AtomicU64::new(0));
    let templates = Arc::new(Mutex::new(r#"{"index_templates":[]}"#.to_owned()));
    let fences_asked = Arc::new(AtomicU64::new(0));
    let templates_status = Arc::new(AtomicU16::new(200));
    let ts = Arc::clone(&templates_status);
    let (b, s, a) = (Arc::clone(&body), Arc::clone(&status), Arc::clone(&asked));
    let (t, f) = (Arc::clone(&templates), Arc::clone(&fences_asked));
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
            if line.starts_with("GET /_index_template/oss-release-*") {
                f.fetch_add(1, Ordering::SeqCst);
                let text = t.lock().expect("templates").clone();
                let code = ts.load(Ordering::SeqCst);
                let _ = write!(
                    conn,
                    "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                continue;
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
        templates,
        templates_status,
        fences_asked,
    }
}

/// The catalog: the names it holds, and the releases recorded.
#[derive(Default)]
struct Names(
    Mutex<BTreeSet<String>>,
    Mutex<BTreeMap<String, releases::Release>>,
);

impl Look for Arc<Names> {
    fn held(&self, name: &str) -> Result<bool, String> {
        Ok(self.0.lock().expect("names").contains(name))
    }

    fn release(&self, name: &str) -> Result<Option<releases::Release>, String> {
        Ok(self.1.lock().expect("releases").get(name).cloned())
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
            crate::plugin_proxy::divert::identity::Identity::none()
                .own(Duration::from_secs(2), Duration::from_secs(5)),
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
                let hybrid = if n.starts_with("hy") {
                    r#","index.routing.allocation.require.oss_storage_hybrid":"true""#
                } else {
                    ""
                };
                format!(
                    r#""{n}":{{"settings":{{"index.creation_date":"{}","index.uuid":"u-{n}"{hybrid}}}}}"#,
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

fn later() {
    std::thread::sleep(Duration::from_millis(1_100));
}

#[test]
fn only_the_owner_asks_java_and_writes_only_when_the_warnings_change() {
    let rig = rig("1");
    let (mine, other) = owner_of_two();
    let live = leases(&[mine, other]);
    let (owning, not) = (rig.node(mine), rig.node(other));
    rig.java_holds(&["logs", "stock"]);
    rig.names.0.lock().expect("names").insert("logs".to_owned());
    not.tick(&live, NOW);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 0, "not the owner");
    assert_eq!(rig.store.meter().total(), 0, "nothing read or written");
    owning.tick(&live, NOW);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 1);
    assert_eq!(rig.puts(), 0, "a shadow seen once is not shown yet");
    let stats: serde_json::Value =
        serde_json::from_str(&owning.stats().expect("an upstream")).expect("json");
    assert_eq!(stats["owning"], true);
    assert_eq!(stats["checks"], 1);
    assert_eq!(stats["stock_requests"], 2, "settings and fences");
    assert_eq!(
        stats["record_reads"], 3,
        "logs and stock held, logs' release"
    );
    assert_eq!(stats["register_reads"], 1);
    let other: serde_json::Value =
        serde_json::from_str(&not.stats().expect("an upstream")).expect("json");
    assert_eq!(
        (&other["owning"], &other["checks"]),
        (&false.into(), &0.into())
    );
    owning.tick(&live, NOW);
    assert_eq!(
        rig.java.asked.load(Ordering::SeqCst),
        1,
        "not due within the period"
    );
    later();
    owning.tick(&live, NOW + 1_000);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 2);
    assert_eq!(rig.puts(), 1, "seen twice in a row, written");
    later();
    owning.tick(&live, NOW + 2_000);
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
    later();
    owning.tick(&live, NOW + 3_000);
    assert_eq!(rig.puts(), 2, "the cleared warning is written");
    assert_eq!(owning.warnings(), None, "the owner shows what it wrote");
    assert_eq!(rig.store.meter().count(S3Op::List), 0);
}

#[test]
fn only_a_live_unrevoked_node_naming_the_route_check_owns_it() {
    let rig = rig("1");
    let node = rig.node("a");
    rig.java_holds(&["stock"]);
    // Whichever way rendezvous ranks them, every other lease is out: a
    // Java or older lease without the capability, a revoked one, one
    // expired.
    let mut others = leases(&["java-1", "java-2", "revoked", "expired"]);
    for lease in &mut others {
        lease.caps.stock_route = false;
    }
    let mut revoked = leases(&["revoked-2"]);
    revoked[0].revoked = true;
    let mut expired = leases(&["expired-2"]);
    expired[0].expires_at_millis = NOW - 1;
    let mut live = leases(&["a"]);
    live.extend(others.into_iter().chain(revoked).chain(expired));
    node.tick(&live, NOW);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 1, "a owns the check");
    let mut without = leases(&["a"]);
    without[0].caps.stock_route = false;
    later();
    rig.node("a").tick(&without, NOW + 1_000);
    assert_eq!(
        rig.java.asked.load(Ordering::SeqCst),
        1,
        "no node names the check"
    );
}

#[test]
fn a_placeholder_past_the_bound_setting_is_shown_at_the_first_check() {
    let rig = rig("1");
    let node = rig.node("a");
    rig.java_holds(&["hybrid-old"]);
    node.tick(&leases(&["a"]), NOW);
    assert_eq!(node.warnings(), None, "two hours is under the default day");
    rig.upstream.apply(&Held(BTreeMap::from([
        ("serverless.stock.upstream", rig.java.origin.clone()),
        ("serverless.stock.health_check_seconds", "1".to_owned()),
        (
            "serverless.stock.placeholder_warn_seconds",
            "3600".to_owned(),
        ),
    ])));
    later();
    node.tick(&leases(&["a"]), NOW + 1_000);
    let shown = node.warnings().expect("warns");
    assert!(
        shown.contains(r#""placeholders":{"count":1,"names":["hybrid-old"]}"#),
        "{shown}"
    );
}

#[test]
fn a_fence_and_a_mark_no_release_holds_are_shown_once_two_checks_found_them() {
    let rig = rig("1");
    let node = rig.node("a");
    *rig.java.body.lock().expect("body") = format!(
        r#"{{"left":{{"settings":{{"index.creation_date":"{}","index.uuid":"U",
        "index.routing.allocation.exclude.oss_release":"U:r9"}}}}}}"#,
        NOW - 7_200_000
    );
    *rig.java.templates.lock().expect("templates") = r#"{"index_templates":[
        {"name":"oss-release-gone-r1","index_template":{"index_patterns":["gone"],
         "_meta":{"release":"r1","uuid":"G"}}}]}"#
        .to_owned();
    node.tick(&leases(&["a"]), NOW);
    assert_eq!(rig.java.fences_asked.load(Ordering::SeqCst), 1);
    assert_eq!(node.warnings(), None, "one check found them");
    later();
    node.tick(&leases(&["a"]), NOW + 1_000);
    assert_eq!(rig.java.fences_asked.load(Ordering::SeqCst), 2);
    let shown = node.warnings().expect("warns");
    assert!(
        shown.contains(r#""leftover_fences":{"count":1,"names":["oss-release-gone-r1"]}"#),
        "{shown}"
    );
    assert!(
        shown.contains(r#""stale_release_marks":{"count":1,"names":["left"]}"#),
        "{shown}"
    );
}

#[test]
fn a_stuck_release_is_shown_at_the_first_check_and_no_fence_is_none() {
    let rig = rig("1");
    let node = rig.node("a");
    rig.java.templates_status.store(404, Ordering::SeqCst);
    *rig.java.templates.lock().expect("templates") = r#"{"index_templates":[]}"#.to_owned();
    rig.java_holds(&["moving"]);
    rig.names
        .0
        .lock()
        .expect("names")
        .insert("moving".to_owned());
    rig.names.1.lock().expect("releases").insert(
        "moving".to_owned(),
        releases::Release {
            id: "r".to_owned(),
            uuid: "u-moving".to_owned(),
            expires_millis: NOW - 1,
            stuck: true,
        },
    );
    node.tick(&leases(&["a"]), NOW);
    let shown = node.warnings().expect("warns");
    assert!(
        shown.contains(r#""stuck_releases":{"count":1,"names":["moving"]}"#),
        "{shown}"
    );
    assert!(!shown.contains("shadowed"), "{shown}");
    assert!(!shown.contains("failed"), "a 404 is no fence: {shown}");
}

#[test]
fn nothing_is_asked_with_no_upstream_or_the_check_off() {
    let rig = rig("0");
    let node = rig.node("a");
    rig.java_holds(&["logs"]);
    node.tick(&leases(&["a"]), NOW);
    assert_eq!(node.warnings(), None);
    assert_eq!(node.stats(), None, "no counters with the check off");
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 0);
    assert_eq!(rig.store.meter().total(), 0);
    rig.upstream.apply(&Held(BTreeMap::from([(
        "serverless.stock.health_check_seconds",
        "1".to_owned(),
    )])));
    node.tick(&leases(&["a"]), NOW);
    assert_eq!(node.warnings(), None);
    assert_eq!(rig.java.asked.load(Ordering::SeqCst), 0, "no upstream");
    assert_eq!(rig.store.meter().total(), 0);
}

#[test]
fn java_failing_twice_in_a_row_is_shown_and_its_recovery_clears_it() {
    let rig = rig("1");
    let node = rig.node("a");
    rig.java.status.store(503, Ordering::SeqCst);
    node.tick(&leases(&["a"]), NOW);
    assert_eq!(rig.puts(), 0, "one failure is not shown");
    later();
    node.tick(&leases(&["a"]), NOW + 1_000);
    let shown = node.warnings().expect("warns");
    assert!(shown.contains("\"failed\""), "{shown}");
    let stats: serde_json::Value = serde_json::from_str(&node.stats().expect("on")).expect("json");
    assert_eq!(stats["checks"], 2);
    assert_eq!(stats["failed"], 2);
    assert_eq!(
        stats["stock_requests"], 2,
        "no fences asked after a failed read"
    );
    assert_eq!(stats["register_writes"], 1, "the failure shown");
    assert_eq!(
        stats["register_reads"], 1,
        "the check's first read; health shows what it wrote"
    );
    assert_eq!(stats["last_check_millis"], NOW + 1_000);
    rig.java.status.store(200, Ordering::SeqCst);
    later();
    node.tick(&leases(&["a"]), NOW + 2_000);
    assert_eq!(node.warnings(), None);
}

#[test]
fn two_owners_at_once_write_in_turn_over_what_each_read() {
    let rig = rig("1");
    let (first, second) = (rig.node("a"), rig.node("b"));
    rig.java_holds(&["hybrid-old"]);
    rig.upstream.apply(&Held(BTreeMap::from([
        ("serverless.stock.upstream", rig.java.origin.clone()),
        ("serverless.stock.health_check_seconds", "1".to_owned()),
        ("serverless.stock.placeholder_warn_seconds", "60".to_owned()),
    ])));
    // Each read the register absent before the other wrote: the second's
    // create meets the first's register and writes nothing.
    first.tick(&leases(&["a"]), NOW);
    *second.owning.lock().expect("owning") = Some(Owning {
        known: Some((None, 0)),
        ..Owning::default()
    });
    second.tick(&leases(&["b"]), NOW);
    assert_eq!(rig.puts(), 2, "the create was tried and refused");
    assert_eq!(
        first.read().expect("reads").0.map(|r| r.owner),
        Some("a".to_owned())
    );
    // A period on it reads the register again and, seeing the same
    // warnings, leaves it.
    later();
    second.tick(&leases(&["b"]), NOW + 1_000);
    assert_eq!(rig.puts(), 2);
    rig.java_holds(&[]);
    later();
    second.tick(&leases(&["b"]), NOW + 2_000);
    assert_eq!(
        rig.puts(),
        3,
        "a change is swapped over the first's register"
    );
    assert_eq!(
        second.read().expect("reads").0.map(|r| r.owner),
        Some("b".to_owned())
    );
}

#[test]
fn a_check_runs_apart_and_one_at_a_time() {
    let rig = Arc::new(rig("1"));
    let node = Arc::new(rig.node("a"));
    rig.java_holds(&["logs"]);
    let live: Arc<[NodeLease]> = leases(&["a"]).into();
    node.tick_apart(Arc::clone(&live), NOW);
    node.tick_apart(live, NOW);
    for _ in 0..100 {
        if !node.running.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!node.running.load(Ordering::Acquire));
    assert_eq!(
        rig.java.asked.load(Ordering::SeqCst),
        1,
        "the second waited for none"
    );
}

#[path = "pipelines_tests.rs"]
mod pipelines;
