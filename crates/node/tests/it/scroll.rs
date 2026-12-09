//! docs/specs/scroll: `?scroll=` over a point in time, its next pages and its
//! clear.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use oss_blob::{BlobStore, Emulator, PooledStore, S3Op};
use oss_format::PointInTime;
use oss_meta::{PitClock, PointInTimeStore};
use oss_node::search::{ScrollViews, SearchService};
use oss_rest::{Request, RestError};
use serde_json::Value;

use crate::frozen_search::{Rig, rig_with, view};
use crate::support::{Reply, request};

const INDEX: &str = "compat-term";
const QUERY: &str = r#"{"query":{"term":{"title":"brown"}}}"#;
const START: u64 = 1_000_000;

/// Freezes the rig's index as capture would, and releases views from the
/// same store the node reads them from.
struct Views {
    pits: PointInTimeStore,
    store: Arc<PooledStore<Emulator>>,
    service: Arc<SearchService<Emulator>>,
    shards: usize,
    clock: PitClock,
    made: AtomicU32,
}

impl ScrollViews for Views {
    fn capture(
        &self,
        _: &mut Request<'_>,
        index: &str,
        keep_alive: u64,
        _: Option<&[u32]>,
    ) -> Result<PointInTime, RestError> {
        if index != INDEX {
            return Err(RestError::simple(404, "no such index"));
        }
        let n = self.made.fetch_add(1, Ordering::SeqCst);
        let id = format!("{}{}", "B".repeat(21), char::from(b'A' + n as u8));
        let record = view(&self.store, &id, self.shards, (self.clock)() + keep_alive);
        self.pits
            .create(&record, &mut vec![0u8; 1 << 20])
            .expect("create");
        Ok(record)
    }

    fn release(&self, _: &mut Request<'_>, ids: &[String]) -> Result<usize, RestError> {
        let mut freed = 0;
        for id in ids {
            if self
                .pits
                .release(id, &mut vec![0u8; 1 << 20])
                .expect("release")
            {
                self.service.close_view(id);
                freed += 1;
            }
        }
        Ok(freed)
    }
}

struct Scroll {
    rig: Rig,
    now: Arc<AtomicU64>,
    views: Arc<Views>,
}

fn scroll_rig(shards: usize) -> Scroll {
    let now = Arc::new(AtomicU64::new(START));
    let read = Arc::clone(&now);
    let clock: PitClock = Arc::new(move || read.load(Ordering::SeqCst));
    let rig = rig_with(shards, u64::MAX / 2, &clock);
    let views = Arc::new(Views {
        pits: PointInTimeStore::new(Arc::clone(&rig.pits) as _, "", Arc::clone(&clock))
            .expect("store"),
        store: Arc::clone(&rig.node.store),
        service: Arc::clone(&rig.node.service),
        shards,
        clock,
        made: AtomicU32::new(0),
    });
    assert!(rig.node.service.set_scroll_views(Arc::clone(&views) as _));
    Scroll { rig, now, views }
}

impl Scroll {
    fn call(&self, method: &str, target: &str, body: Option<&str>) -> Reply {
        request(
            self.rig.node.addr(),
            method,
            target,
            body.map(str::as_bytes),
        )
    }

    fn next(&self, id: &str) -> Reply {
        let body = format!(r#"{{"scroll":"1m","scroll_id":"{id}"}}"#);
        self.call("POST", "/_search/scroll", Some(&body))
    }

    fn captured(&self) -> u32 {
        self.views.made.load(Ordering::SeqCst)
    }
}

fn json(reply: &Reply) -> Value {
    assert_eq!(reply.status, 200, "{}", reply.text());
    serde_json::from_slice(&reply.body).expect("json")
}

fn ids(page: &Value) -> Vec<String> {
    page["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| h["_id"].as_str().expect("id").to_owned())
        .collect()
}

fn scroll_id(page: &Value) -> String {
    page["_scroll_id"].as_str().expect("_scroll_id").to_owned()
}

#[test]
fn a_scroll_returns_every_match_of_every_shard_once_then_an_empty_page() {
    let s = scroll_rig(2);
    let first = s.call("POST", "/compat-term/_search?scroll=1m&size=1", Some(QUERY));
    assert!(
        first.text().starts_with("{\"_scroll_id\":"),
        "{}",
        first.text()
    );
    let mut page = json(&first);
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        assert_eq!(page["hits"]["total"]["value"], 4, "{page}");
        assert_eq!(page["hits"]["total"]["relation"], "eq", "{page}");
        let got = ids(&page);
        if got.is_empty() {
            break;
        }
        assert_eq!(got.len(), 1, "{page}");
        seen.extend(got);
        pages += 1;
        assert!(pages <= 4, "the scroll ends: {seen:?}");
        page = json(&s.next(&scroll_id(&page)));
    }
    // Each shard holds the same two documents.
    seen.sort();
    assert_eq!(seen.len(), 4, "{seen:?}");
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[2], seen[3]);
    assert_ne!(seen[0], seen[2]);
    assert_eq!(s.captured(), 1);
    // A read past the end stays empty.
    let after = json(&s.next(&scroll_id(&page)));
    assert!(ids(&after).is_empty(), "{after}");
}

#[test]
fn a_whole_shard_page_matches_a_live_search_and_next_pages_take_every_spelling() {
    let s = scroll_rig(1);
    let live = json(&s.call(
        "POST",
        "/compat-term/_search",
        Some(r#"{"size":100,"track_total_hits":true}"#),
    ));
    let total = live["hits"]["total"]["value"].as_u64().expect("total");
    assert!(total > 2, "{live}");
    let first = json(&s.call(
        "POST",
        "/compat-term/_search?scroll=1m&rest_total_hits_as_int=true",
        Some(r#"{"size":2,"sort":["_doc"]}"#),
    ));
    assert_eq!(first["hits"]["total"], total, "{first}");
    // The body's size is the page's.
    assert_eq!(ids(&first).len(), 2, "{first}");
    let mut seen = ids(&first);
    let mut id = scroll_id(&first);
    for (method, spelling) in [("GET", 0), ("POST", 1), ("GET", 2)] {
        let reply = match spelling {
            0 => s.call(method, &format!("/_search/scroll/{id}?scroll=1m"), None),
            1 => s.call(method, &format!("/_search/scroll?scroll_id={id}"), None),
            _ => s.call(
                method,
                "/_search/scroll",
                Some(&format!(r#"{{"scroll_id":["{id}"]}}"#)),
            ),
        };
        let page = json(&reply);
        assert_eq!(page["hits"]["total"], total, "{page}");
        assert!(ids(&page).len() <= 2, "{page}");
        seen.extend(ids(&page));
        id = scroll_id(&page);
    }
    loop {
        let page = json(&s.next(&id));
        if ids(&page).is_empty() {
            break;
        }
        seen.extend(ids(&page));
        id = scroll_id(&page);
    }
    let mut want = ids(&live);
    want.sort();
    seen.sort();
    assert_eq!(seen, want);
}

#[test]
fn a_cleared_or_expired_scroll_is_missing() {
    let s = scroll_rig(2);
    let first = json(&s.call("POST", "/compat-term/_search?scroll=1m&size=1", Some(QUERY)));
    let id = scroll_id(&first);
    let body = format!(r#"{{"scroll_id":["{id}"]}}"#);
    let cleared = s.call("DELETE", "/_search/scroll", Some(&body));
    assert_eq!(cleared.status, 200, "{}", cleared.text());
    assert_eq!(cleared.text(), r#"{"succeeded":true,"num_freed":1}"#);
    let gone = s.next(&id);
    assert_eq!(gone.status, 404, "{}", gone.text());
    assert!(
        gone.text().contains("search_context_missing_exception"),
        "{}",
        gone.text()
    );
    let again = s.call("DELETE", &format!("/_search/scroll/{id}"), None);
    assert_eq!(again.status, 404, "{}", again.text());
    assert_eq!(again.text(), r#"{"succeeded":true,"num_freed":0}"#);

    let first = json(&s.call("POST", "/compat-term/_search?scroll=1m&size=1", Some(QUERY)));
    s.now.fetch_add(60_000, Ordering::SeqCst);
    let expired = s.next(&scroll_id(&first));
    assert_eq!(expired.status, 404, "{}", expired.text());
    assert!(
        expired.text().contains("search_context_missing_exception"),
        "{}",
        expired.text()
    );
}

#[test]
fn a_page_moves_the_deadline_only_once_half_the_keep_alive_is_gone() {
    let s = scroll_rig(1);
    let first = json(&s.call("POST", "/compat-term/_search?scroll=1m&size=1", Some(QUERY)));
    let puts = |s: &Scroll| s.rig.pits.meter().count(S3Op::Put);
    let before = puts(&s);
    s.now.fetch_add(29_000, Ordering::SeqCst);
    let second = json(&s.next(&scroll_id(&first)));
    assert_eq!(puts(&s), before, "31s of 60s left: nothing written");
    s.now.fetch_add(2_000, Ordering::SeqCst);
    let third = json(&s.next(&scroll_id(&second)));
    assert_eq!(puts(&s), before + 1, "29s left: the deadline moves");
    // The deadline moved to now plus a minute: 59s on, the scroll is live.
    s.now.fetch_add(59_000, Ordering::SeqCst);
    assert_eq!(s.next(&scroll_id(&third)).status, 200);
}

#[test]
fn what_a_scroll_cannot_read_page_after_page_is_refused_and_freezes_nothing() {
    let s = scroll_rig(1);
    let big = format!(
        r#"{{"query":{{"term":{{"title":"{}"}}}}}}"#,
        "x".repeat(17_000)
    );
    for (target, body) in [
        ("/_search?scroll=1m", QUERY),
        ("/compat-term,other/_search?scroll=1m", QUERY),
        ("/compat-*/_search?scroll=1m", QUERY),
        ("/compat-term/_search?scroll=2h", QUERY),
        ("/compat-term/_search?scroll=abc", QUERY),
        ("/compat-term/_search?scroll=1m&q=brown", "{}"),
        ("/compat-term/_search?scroll=1m&sort=title", "{}"),
        ("/compat-term/_search?scroll=1m&from=1", "{}"),
        ("/compat-term/_search?scroll=1m&size=x", "{}"),
        ("/compat-term/_search?scroll=1m", r#"{"from":1}"#),
        (
            "/compat-term/_search?scroll=1m",
            r#"{"aggs":{"n":{"max":{"field":"n"}}}}"#,
        ),
        ("/compat-term/_search?scroll=1m", r#"{"search_after":[1]}"#),
        ("/compat-term/_search?scroll=1m", r#"{"sort":["title"]}"#),
        (
            "/compat-term/_search?scroll=1m",
            r#"{"sort":[{"_doc":"desc"}]}"#,
        ),
        (
            "/compat-term/_search?scroll=1m",
            r#"{"collapse":{"field":"title"}}"#,
        ),
        ("/compat-term/_search?scroll=1m", &big),
        ("/compat-term/_search?scroll=1m", r#"{"terminate_after":1}"#),
        (
            "/compat-term/_search?scroll=1m",
            r#"{"suggest":{"s":{"text":"quik","term":{"field":"title"}}}}"#,
        ),
    ] {
        let reply = s.call("POST", target, Some(body));
        assert_eq!(reply.status, 400, "{target} {body:.60}: {}", reply.text());
    }
    assert_eq!(s.captured(), 0, "nothing frozen");
    for (method, target, body) in [
        ("POST", "/_search/scroll", r#"{"scroll_id":"abc"}"#),
        ("POST", "/_search/scroll", "{}"),
        ("POST", "/_search/scroll", r#"{"scroll_id":"abc","size":1}"#),
        ("DELETE", "/_search/scroll", r#"{"scroll_id":"abc"}"#),
    ] {
        let reply = s.call(method, target, Some(body));
        assert_eq!(reply.status, 400, "{method} {body}: {}", reply.text());
    }
    let bad = s.call("POST", "/_search/scroll", Some(r#"{"scroll_id":"abc"}"#));
    assert!(
        bad.text().contains("Cannot parse scroll id"),
        "{}",
        bad.text()
    );
    let all = s.call("DELETE", "/_search/scroll/_all", None);
    assert_eq!(all.status, 501, "{}", all.text());
}

#[test]
fn a_node_without_scroll_views_refuses_a_scroll() {
    let rig = crate::frozen_search::rig(1, u64::MAX / 2);
    let reply = request(
        rig.node.addr(),
        "POST",
        "/compat-term/_search?scroll=1m",
        Some(QUERY.as_bytes()),
    );
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("not supported"), "{}", reply.text());
}

#[test]
fn a_next_page_reads_the_view_record_and_nothing_else() {
    let s = scroll_rig(2);
    let first = json(&s.call("POST", "/compat-term/_search?scroll=1m&size=1", Some(QUERY)));
    let second = json(&s.next(&scroll_id(&first)));
    let node_before = crate::support::counts(&s.rig.node.store);
    let pits_before: Vec<u64> = S3Op::ALL
        .iter()
        .map(|op| s.rig.pits.meter().count(*op))
        .collect();
    // The second shard is open from the count: the page reads one GET.
    json(&s.next(&scroll_id(&second)));
    assert_eq!(
        crate::support::counts(&s.rig.node.store),
        node_before,
        "no index read"
    );
    let pits: Vec<u64> = S3Op::ALL
        .iter()
        .map(|op| s.rig.pits.meter().count(*op))
        .collect();
    let delta: u64 = pits.iter().zip(&pits_before).map(|(a, b)| a - b).sum();
    assert_eq!(delta, 1, "one request: {pits:?} from {pits_before:?}");
    assert_eq!(
        s.rig.pits.meter().count(S3Op::Get) - pits_before[0],
        1,
        "the view's record"
    );
}

/// Scopes a read to the index the request names: `compat-term` narrowed to
/// a query, any other refused.
struct OneIndex;

impl oss_node::search::scope::ReadScope for OneIndex {
    fn scope(
        &self,
        req: &Request<'_>,
        _action: &'static str,
    ) -> Result<Option<oss_node::search::scope::ReadView>, RestError> {
        match req.path_param("index").as_deref() {
            Some(INDEX) => Ok(Some(oss_node::search::scope::ReadView {
                query: Some(r#"{"term":{"title":"brown"}}"#.to_owned()),
                include: Vec::new(),
                hidden: Vec::new(),
                masked: Vec::new(),
                salt: Arc::from("salt"),
            })),
            _ => Err(RestError::simple(403, "no permissions")),
        }
    }
}

#[test]
fn every_page_is_scoped_against_the_view_index_by_document_level_security() {
    let s = scroll_rig(1);
    assert!(s.rig.node.service.set_read_scope(Arc::new(OneIndex)));
    let first = json(&s.call("POST", "/compat-term/_search?scroll=1m&size=1", Some("{}")));
    // Every page holds what the query narrows the index to: two documents.
    assert_eq!(first["hits"]["total"]["value"], 2, "{first}");
    let mut seen = ids(&first);
    let mut id = scroll_id(&first);
    loop {
        let page = json(&s.next(&id));
        assert_eq!(page["hits"]["total"]["value"], 2, "{page}");
        if ids(&page).is_empty() {
            break;
        }
        seen.extend(ids(&page));
        id = scroll_id(&page);
    }
    assert_eq!(seen.len(), 2, "{seen:?}");
}

#[test]
fn dfs_runs_over_a_scroll_of_one_shard_and_is_refused_over_several() {
    let one = scroll_rig(1);
    let path = "/compat-term/_search?scroll=1m&search_type=dfs_query_then_fetch";
    let served = one.call("POST", path, Some(QUERY));
    assert_eq!(served.status, 200, "{}", served.text());
    assert_eq!(json(&served)["hits"]["total"]["value"], 2);
    let unknown = one.call(
        "POST",
        "/compat-term/_search?scroll=1m&search_type=scan",
        Some(QUERY),
    );
    assert_eq!(unknown.status, 400, "{}", unknown.text());
    assert!(
        unknown.text().contains("No search type for [scan]"),
        "{}",
        unknown.text()
    );
    let two = scroll_rig(2);
    let refused = two.call("POST", path, Some(QUERY));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused
            .text()
            .contains("over several shards is not supported"),
        "{}",
        refused.text()
    );
}

#[path = "scroll_slice.rs"]
mod slice;
