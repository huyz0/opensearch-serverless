//! The create check over a fake stock cluster.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_meta::{CreateCheck, MetaError};

use super::super::Upstream;
use super::super::holds::{Ask, Holds, Says};
use super::NotHeldThere;

struct Fake {
    says: Mutex<BTreeMap<String, Says>>,
    asked: AtomicUsize,
    secured: Mutex<Option<bool>>,
}

impl Ask for Arc<Fake> {
    fn ask(&self, name: &str, _: super::super::holds::Asker<'_>) -> Says {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.says
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or(Says::Lacks)
    }

    fn secured(&self) -> Option<bool> {
        *self.secured.lock().unwrap()
    }
}

struct Held(BTreeMap<&'static str, String>);

impl oss_types::settings::Source for Held {
    fn value(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}

fn check(says: &[(&str, Says)], origin: &str) -> (NotHeldThere, Arc<Fake>) {
    let fake = Arc::new(Fake {
        says: Mutex::new(
            says.iter()
                .map(|(n, s)| ((*n).to_owned(), s.clone()))
                .collect(),
        ),
        asked: AtomicUsize::new(0),
        secured: Mutex::new(Some(false)),
    });
    let upstream = Arc::new(Upstream::default());
    upstream.apply(&Held(
        [("serverless.stock.upstream", origin.to_owned())].into(),
    ));
    let holds = Holds::new(
        Box::new(Arc::clone(&fake)),
        Duration::from_secs(5),
        Box::new(Instant::now),
    );
    upstream.holds.set(Arc::new(holds)).expect("first");
    (NotHeldThere::new(upstream), fake)
}

fn status(r: Result<(), MetaError>) -> Option<u16> {
    match r {
        Ok(()) => None,
        Err(MetaError::Refused { status, .. }) => Some(status),
        Err(other) => panic!("{other}"),
    }
}

#[test]
fn a_name_java_holds_is_never_created_here() {
    let (c, fake) = check(
        &[
            ("java-logs", Says::Holds),
            ("piped-logs", Says::Reroutes("by-date".into())),
            ("locked", Says::Denied(401)),
            ("down", Says::Unsure),
        ],
        "http://stock:9200",
    );
    assert_eq!(status(c.check("java-logs")), Some(400));
    assert_eq!(status(c.check("piped-logs")), Some(400));
    assert_eq!(status(c.check("new-logs")), None);
    assert_eq!(status(c.check("locked")), Some(503));
    assert_eq!(status(c.check("down")), Some(503));
    assert_eq!(
        status(c.check(".kibana")),
        None,
        "a dot name is this cluster's"
    );
    assert_eq!(fake.asked.load(Ordering::SeqCst), 5);
    assert_eq!(status(c.check("new-logs")), None);
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        5,
        "the two checks of one create, within a second, ask once"
    );
}

#[test]
fn a_create_never_rests_on_an_answer_kept_for_a_write() {
    let (c, fake) = check(&[], "http://stock:9200");
    let holds = c.upstream.holds.get().expect("mounted");
    assert_eq!(
        holds.place(
            "logs",
            Some("Basic dTpw"),
            c.upstream.generation.load(Ordering::Acquire),
            8
        ),
        super::super::holds::Place::Here,
        "a client's write was told 404"
    );
    fake.says
        .lock()
        .unwrap()
        .insert("logs".to_owned(), Says::Holds);
    assert_eq!(
        status(c.check("logs")),
        Some(400),
        "the create asked again and saw Java's index"
    );
    assert_eq!(fake.asked.load(Ordering::SeqCst), 2);
}

#[test]
fn without_an_upstream_nothing_is_asked() {
    let (c, fake) = check(&[("java-logs", Says::Holds)], "");
    assert_eq!(status(c.check("java-logs")), None);
    assert_eq!(fake.asked.load(Ordering::SeqCst), 0);
}

#[test]
fn an_unmounted_divert_refuses_rather_than_guesses() {
    let upstream = Arc::new(Upstream::default());
    upstream.apply(&Held(
        [("serverless.stock.upstream", "http://stock:9200".to_owned())].into(),
    ));
    let c = NotHeldThere::new(upstream);
    assert_eq!(status(c.check("logs")), Some(503));
}

#[test]
fn nothing_is_created_beside_a_stock_cluster_that_runs_the_security_plugin() {
    let (c, fake) = check(&[], "http://stock:9200");
    *fake.secured.lock().unwrap() = Some(true);
    assert_eq!(status(c.check("new-logs")), Some(400));
    assert_eq!(fake.asked.load(Ordering::SeqCst), 0, "no name is asked");
    assert_eq!(
        status(c.check(".kibana")),
        None,
        "a dot name is this cluster's"
    );
    let (c, fake) = check(&[], "http://stock:9200");
    *fake.secured.lock().unwrap() = None;
    assert_eq!(
        status(c.check("new-logs")),
        Some(503),
        "not known is not created"
    );
}

#[test]
fn the_stock_base_is_kept_only_when_it_ends_in_a_slash() {
    let upstream = Upstream::default();
    assert_eq!(upstream.stock_base(), None);
    for (given, kept) in [
        ("stock/", Some("stock/")),
        (" members/a/ ", Some("members/a/")),
        ("stock", None),
        ("", None),
        ("/", None),
        ("a//", None),
        ("./x/", None),
        ("x/../y/", None),
        ("a/b/", Some("a/b/")),
    ] {
        upstream.apply(&Held([("serverless.stock.base", given.to_owned())].into()));
        assert_eq!(upstream.stock_base().as_deref(), kept, "{given:?}");
    }
}
