//! The `search` operation over a fake node search: what reaches it and how
//! its refusals read to a plugin.

use std::sync::{Arc, Mutex};

use oss_ext::host::{HostError, Who};
use oss_ext::search::SearchSink;
use serde_json::{Value, json};

use super::NodeSearch;
use crate::sql_route::{AllowAll, SqlBackend, SqlFailure, SqlGuard};

struct Fake {
    seen: Mutex<Vec<(Vec<String>, Value)>>,
    status: Option<u16>,
}

impl SqlBackend for Fake {
    fn mapping(&self, _: &str) -> Result<Value, SqlFailure> {
        Ok(json!({}))
    }

    fn search(&self, names: &[String], body: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.seen
            .lock()
            .expect("lock")
            .push((names.to_vec(), body.clone()));
        match self.status {
            None => Ok(b"{\"hits\":{}}".to_vec()),
            Some(s) => Err(SqlFailure::Body(s, b"{}".to_vec())),
        }
    }
}

fn who() -> Who<'static> {
    Who {
        plugin: "geo",
        tenant: "t1",
        grants: &[],
    }
}

fn rig(status: Option<u16>) -> (Arc<Fake>, NodeSearch) {
    let fake = Arc::new(Fake {
        seen: Mutex::new(Vec::new()),
        status,
    });
    (
        Arc::clone(&fake),
        NodeSearch::new(fake as Arc<dyn SqlBackend>, Arc::new(AllowAll)),
    )
}

#[test]
fn an_index_expression_is_split_and_the_body_is_passed_on() {
    let (fake, s) = rig(None);
    let out = s.search(&who(), "a,b", br#"{"size":3}"#).expect("searches");
    assert_eq!(out, b"{\"hits\":{}}");
    assert_eq!(
        *fake.seen.lock().expect("lock"),
        [(vec!["a".to_owned(), "b".to_owned()], json!({"size": 3}))]
    );
}

#[test]
fn no_index_is_every_index_and_a_body_that_is_not_an_object_is_match_all() {
    let (fake, s) = rig(None);
    s.search(&who(), "", b"[1]").expect("searches");
    s.search(&who(), "x", b"not json").expect("searches");
    assert_eq!(
        *fake.seen.lock().expect("lock"),
        [
            (vec!["*".to_owned()], json!({})),
            (vec!["x".to_owned()], json!({}))
        ]
    );
}

#[test]
fn a_refused_search_is_the_plugins_mistake_and_a_failed_one_the_nodes() {
    assert_eq!(
        rig(Some(400)).1.search(&who(), "x", b"{}"),
        Err(HostError::Invalid)
    );
    assert_eq!(
        rig(Some(404)).1.search(&who(), "x", b"{}"),
        Err(HostError::Invalid)
    );
    assert_eq!(
        rig(Some(500)).1.search(&who(), "x", b"{}"),
        Err(HostError::Failed)
    );
}

/// One question: the principal, requested tenant, action and index names.
type Asked = (Option<String>, String, String, Vec<String>);

/// A guard that lets `reader` search `open` alone, and records what it was asked.
#[derive(Default)]
struct Guard {
    asked: Mutex<Vec<Asked>>,
}

impl SqlGuard for Guard {
    fn allow(
        &self,
        principal: Option<&oss_rest::Identity>,
        tenant: oss_rest::RequestedTenant<'_>,
        action: &str,
        names: &[&str],
    ) -> Result<(), String> {
        self.asked.lock().expect("lock").push((
            principal.map(|p| p.name().to_owned()),
            format!("{tenant:?}"),
            action.to_owned(),
            names.iter().map(|n| (*n).to_owned()).collect(),
        ));
        if tenant == oss_rest::RequestedTenant::Absent
            && principal.is_some_and(|p| p.name() == "reader" && p.token_roles().is_none())
            && names == ["open"]
        {
            Ok(())
        } else {
            Err("{}".to_owned())
        }
    }
}

fn as_tenant(tenant: &'static str) -> Who<'static> {
    Who {
        plugin: "geo",
        tenant,
        grants: &[],
    }
}

// A plugin's search runs as the caller: the indexes it names are judged
// against the caller's permissions, as a SQL statement's are, before any search.
#[test]
fn a_search_is_judged_as_the_caller_and_a_refused_one_reaches_no_index() {
    let fake = Arc::new(Fake {
        seen: Mutex::new(Vec::new()),
        status: None,
    });
    let guard = Arc::new(Guard::default());
    let s = NodeSearch::new(
        Arc::clone(&fake) as Arc<dyn SqlBackend>,
        Arc::clone(&guard) as Arc<dyn SqlGuard>,
    );
    s.search(&as_tenant("reader"), "open", b"{}")
        .expect("allowed");
    assert_eq!(
        s.search(&as_tenant("reader"), "secret", b"{}"),
        Err(HostError::Denied)
    );
    assert_eq!(
        s.search(&as_tenant("other"), "open", b"{}"),
        Err(HostError::Denied)
    );
    assert_eq!(
        s.search(&as_tenant(""), "open", b"{}"),
        Err(HostError::Denied),
        "a call with no caller is judged as no one"
    );
    assert_eq!(
        *guard.asked.lock().expect("lock"),
        [
            (
                Some("reader".to_owned()),
                "Absent".to_owned(),
                "indices:data/read/search".to_owned(),
                vec!["open".to_owned()]
            ),
            (
                Some("reader".to_owned()),
                "Absent".to_owned(),
                "indices:data/read/search".to_owned(),
                vec!["secret".to_owned()]
            ),
            (
                Some("other".to_owned()),
                "Absent".to_owned(),
                "indices:data/read/search".to_owned(),
                vec!["open".to_owned()]
            ),
            (
                None,
                "Absent".to_owned(),
                "indices:data/read/search".to_owned(),
                vec!["open".to_owned()]
            ),
        ]
    );
    assert_eq!(
        fake.seen.lock().expect("lock").len(),
        1,
        "only the allowed search ran"
    );
}
