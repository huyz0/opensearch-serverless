//! The `search` operation over a fake node search: what reaches it and how
//! its refusals read to a plugin.

use std::sync::{Arc, Mutex};

use oss_ext::host::{HostError, Who};
use oss_ext::search::SearchSink;
use serde_json::{Value, json};

use super::NodeSearch;
use crate::sql_route::{SqlBackend, SqlFailure};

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
        NodeSearch::new(fake as Arc<dyn SqlBackend>),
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
