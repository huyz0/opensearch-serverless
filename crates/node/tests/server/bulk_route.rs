//! docs/specs/node-bulk-route: `_bulk` over a writer node's own shards.

use crate::support;

mod streaming;

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardKey};
use oss_mem::MemoryBudget;
use oss_node::bulk_route::{BulkService, routes};
use oss_node::writer::{Routes, WriterRole};
use oss_rest::{Router, Server};
use oss_writer::bulk::{BulkBudget, IndexInfo, ItemResult, Owner, Planned, StreamConfig};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};
use oss_writer::mapping::Mapping;

struct Lease;

impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Admit;

impl ShardAdmission for Admit {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

/// One index, `docs`, of one shard held here; any other name is unknown.
struct Local;

fn info() -> IndexInfo {
    IndexInfo {
        name: "docs".into(),
        uuid: "docs-uuid".into(),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::HYBRID,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

impl Routes for Local {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        (name == "docs").then(info)
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        unreachable!("every shard is local: {}", group.len())
    }
}

struct Rig {
    server: Server,
    store: Arc<Emulator>,
    budget: BulkBudget,
    service: Arc<BulkService>,
}

fn rig(slice_bytes: usize) -> Rig {
    rig_in(slice_bytes, &MemoryBudget::new(&support::budget_config()))
}

fn rig_in(slice_bytes: usize, memory: &MemoryBudget) -> Rig {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let log =
        NodeLogStore::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", "node-1").expect("names");
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        7,
        Box::new(Arc::new(Lease)),
        Box::new(Arc::new(Admit)),
        CommitterConfig {
            window: Duration::from_millis(0),
            ..CommitterConfig::default()
        },
    ));
    let role = Arc::new(WriterRole::new(committer, Arc::new(Local)));
    role.open_shard(
        &info(),
        0,
        3,
        Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"),
    )
    .expect("opens");
    let budget = BulkBudget::new(1 << 20, 2);
    let service = Arc::new(BulkService::new(
        role,
        budget.clone(),
        StreamConfig {
            slice_bytes,
            max_wait: Duration::from_secs(5),
        },
        [0; 6],
    ));
    let router = routes(Router::new(), Arc::clone(&service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server = Server::start(listener, support::server_config(), router, memory).expect("starts");
    Rig {
        server,
        store,
        budget,
        service,
    }
}

fn post(r: &Rig, method: &str, target: &str, body: &str) -> support::Reply {
    support::request(r.server.local_addr(), method, target, Some(body.as_bytes()))
}

const TWO: &str =
    "{\"index\":{\"_id\":\"1\"}}\n{\"n\":1}\n{\"index\":{\"_id\":\"2\"}}\n{\"n\":2}\n";

#[test]
fn a_bulk_applies_its_items_by_post_and_put_with_and_without_an_index() {
    let r = rig(1 << 20);
    for (method, target, body) in [
        ("POST", "/docs/_bulk", TWO.to_owned()),
        ("PUT", "/docs/_bulk", TWO.to_owned()),
        (
            "POST",
            "/_bulk",
            TWO.replace("{\"_id\"", "{\"_index\":\"docs\",\"_id\""),
        ),
    ] {
        let reply = post(&r, method, target, &body);
        let text = reply.text();
        assert_eq!(reply.status, 200, "{text}");
        assert!(text.contains(r#""errors":false,"items":["#), "{text}");
        assert!(
            text.contains(r#""_index":"docs","_id":"1""#) && text.contains(r#""_id":"2""#),
            "{text}"
        );
        assert!(
            text.find(r#""_id":"1""#) < text.find(r#""_id":"2""#),
            "in order: {text}"
        );
    }
}

#[test]
fn a_refused_item_fails_alone() {
    let r = rig(1 << 20);
    let body =
        "{\"index\":{\"_id\":\"1\"}}\n{\"n\":\"abc\"}\n{\"index\":{\"_id\":\"2\"}}\n{\"n\":2}\n";
    let text = post(&r, "POST", "/docs/_bulk", body).text();
    assert!(text.contains(r#""errors":true"#), "{text}");
    assert!(text.contains(r#""_id":"2","_version":1"#), "{text}");
    assert!(text.contains(r#""_id":"1","status":400"#), "{text}");
}

#[test]
fn refresh_follows_the_parameter() {
    let r = rig(1 << 20);
    for refresh in ["true", ""] {
        let text = post(&r, "POST", &format!("/docs/_bulk?refresh={refresh}"), TWO).text();
        assert!(
            text.contains(r#""forced_refresh":true"#),
            "{refresh}: {text}"
        );
    }
    // `wait_for` refreshes as `true` does but is not a forced refresh, as the
    // server answers it (the response leaves `forced_refresh` out).
    for target in [
        "/docs/_bulk?refresh=wait_for",
        "/docs/_bulk?refresh=false",
        "/docs/_bulk",
    ] {
        let text = post(&r, "POST", target, TWO).text();
        assert!(!text.contains("forced_refresh"), "{text}");
    }
    let bad = post(&r, "POST", "/docs/_bulk?refresh=maybe", TWO);
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(bad.text().contains("illegal_argument_exception"));
}

#[test]
fn a_bad_body_and_an_unknown_index_are_answered() {
    let r = rig(1 << 20);
    let bad = post(&r, "POST", "/docs/_bulk", "{not json\n");
    assert_eq!(bad.status, 400, "{}", bad.text());
    let text = post(&r, "POST", "/nope/_bulk", TWO).text();
    assert!(text.contains(r#""errors":true"#), "{text}");
    assert!(text.contains(r#""_index":"nope""#), "{text}");
}

#[test]
fn a_body_of_several_slices_is_applied_whole() {
    let r = rig(512);
    let body: String = (0..300)
        .map(|i| format!("{{\"index\":{{\"_id\":\"d{i}\"}}}}\n{{\"n\":{i}}}\n"))
        .collect();
    assert!(body.len() > 4 * 512);
    let text = post(&r, "POST", "/docs/_bulk", &body).text();
    assert_eq!(
        text.matches(r#""result":"created""#).count(),
        300,
        "{text:.300}"
    );
    assert_eq!(r.budget.in_use(), (0, 0), "the budget is free again");
}

/// The items a bulk answers are held in the request-body pool. A bulk
/// whose first slice's answers the pool cannot hold is refused whole with
/// 429; one that outgrows it after a slice applied answers what applied and
/// a 429 item for each operation left, so a retry of the failures writes
/// nothing twice. Either way the pool is given back.
#[test]
fn a_bulk_whose_answers_outgrow_the_body_pool_is_refused() {
    let config = oss_mem::BudgetConfig::new(64 << 20)
        .with_pool(oss_mem::Pool::RequestBodies, 2 << 20)
        .and_then(|c| c.with_pool(oss_mem::Pool::OpenIndexes, 16 << 20))
        .expect("fits");
    let memory = MemoryBudget::new(&config);
    let body = |n: usize| -> String {
        (0..n)
            .map(|i| format!("{{\"delete\":{{\"_id\":\"{i}\"}}}}\n"))
            .collect()
    };
    // One slice of the whole body, in a smaller pool: refused before
    // anything applied.
    let tight = oss_mem::BudgetConfig::new(64 << 20)
        .with_pool(oss_mem::Pool::RequestBodies, 512 << 10)
        .and_then(|c| c.with_pool(oss_mem::Pool::OpenIndexes, 16 << 20))
        .expect("fits");
    let tight = MemoryBudget::new(&tight);
    let whole = rig_in(1 << 20, &tight);
    let idle = tight.in_use(oss_mem::Pool::RequestBodies);
    let one_slice = body(20_000);
    assert!(one_slice.len() < 1 << 20, "inside one slice");
    let refused = post(&whole, "POST", "/docs/_bulk", &one_slice);
    assert_eq!(refused.status, 429, "{:.300}", refused.text());
    assert!(refused.text().contains("circuit_breaking_exception"));
    assert_eq!(
        tight.in_use(oss_mem::Pool::RequestBodies),
        idle,
        "given back"
    );
    assert_eq!(
        whole.budget.in_use(),
        (0, 0),
        "the bulk budget is free again"
    );
    drop(whole);

    let r = rig_in(4096, &memory);
    let idle = memory.in_use(oss_mem::Pool::RequestBodies);
    // A few hundred answers fit.
    let small = post(&r, "POST", "/docs/_bulk", &body(300));
    assert_eq!(small.status, 200, "{}", small.text());
    assert!(!small.text().contains("\"errors\":true"));
    assert_eq!(
        memory.in_use(oss_mem::Pool::RequestBodies),
        idle,
        "given back"
    );
    // Fifty thousand answers, from a body well inside the pool's size, do
    // not fit; in small slices the first ones apply before the pool fills.
    let big = body(50_000);
    assert!(big.len() < 2 << 20);
    let partial = post(&r, "POST", "/docs/_bulk", &big);
    assert_eq!(partial.status, 200, "{:.300}", partial.text());
    let answer: serde_json::Value = serde_json::from_str(&partial.text()).expect("json");
    assert_eq!(answer["errors"], true);
    let items = answer["items"].as_array().expect("items");
    assert_eq!(items.len(), 50_000, "one item an operation");
    let applied = items
        .iter()
        .take_while(|i| i["delete"]["status"] != 429)
        .count();
    assert!((1..50_000).contains(&applied), "{applied}");
    for (n, item) in items.iter().enumerate() {
        let item = &item["delete"];
        assert_eq!(item["_id"], n.to_string(), "in request order");
        if n < applied {
            assert_eq!(item["status"], 404, "{item}");
        } else {
            assert_eq!(item["status"], 429, "{item}");
            assert_eq!(item["error"]["type"], "circuit_breaking_exception");
        }
    }
    assert_eq!(
        memory.in_use(oss_mem::Pool::RequestBodies),
        idle,
        "given back"
    );
    assert_eq!(r.budget.in_use(), (0, 0), "the bulk budget is free again");
}

/// The millis a time-based id was made at: its bytes lie as
/// `IdGenerator::next` lays them out.
fn id_millis(id: &str) -> u64 {
    let value = |c: char| {
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
            .find(c)
            .expect("base64url") as u32
    };
    let chars: Vec<u32> = id.chars().map(value).collect();
    let bytes: Vec<u8> = chars
        .chunks(4)
        .flat_map(|c| {
            let n = (c[0] << 18) | (c[1] << 12) | (c[2] << 6) | c[3];
            [(n >> 16) as u8, (n >> 8) as u8, n as u8]
        })
        .collect();
    let at = |i: usize| u64::from(bytes[i]);
    at(14) | at(12) << 8 | at(2) << 16 | at(3) << 24 | at(4) << 32 | at(5) << 40
}

#[test]
fn an_item_without_an_id_gets_a_time_based_one() {
    let r = rig(1 << 20);
    let text = post(&r, "POST", "/docs/_bulk", "{\"index\":{}}\n{\"n\":1}\n").text();
    let id = text
        .split(r#""_id":""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("an id")
        .to_owned();
    assert_eq!(id.len(), 20, "{text}");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let made = id_millis(&id);
    assert!(made <= now && now - made < 60_000, "{made} against {now}");
}

#[test]
fn require_alias_refuses_an_index_that_is_not_one() {
    let r = rig(1 << 20);
    let text = post(&r, "POST", "/docs/_bulk?require_alias=true", TWO).text();
    assert!(text.contains(r#""errors":true"#), "{text}");
    let text = post(&r, "POST", "/docs/_bulk?require_alias=false", TWO).text();
    assert!(text.contains(r#""errors":false"#), "{text}");
}

// docs/specs/plugin-system, Host API 1.0: `index.docs` writes through the `_bulk` service.
#[test]
fn a_plugin_indexes_documents_through_the_bulk_service() {
    use oss_ext::doc_sink::{Doc, DocSink};
    use oss_ext::host::HostError;
    let r = rig(1 << 20);
    let doc = |id: Option<&str>, source: &str| Doc {
        id: id.map(str::to_owned),
        source: source.as_bytes().to_vec(),
    };
    let first = r
        .service
        .index(
            "docs",
            &[doc(Some("a"), r#"{"n":1}"#), doc(None, r#"{"n":2}"#)],
        )
        .expect("indexes");
    assert_eq!(first.len(), 2);
    assert_eq!((first[0].id.as_str(), first[0].status), ("a", 201));
    assert!(!first[1].id.is_empty(), "an id is generated");
    assert_eq!(first[1].status, 201);
    let again = r
        .service
        .index("docs", &[doc(Some("a"), r#"{"n":3}"#)])
        .expect("indexes");
    assert_eq!(again[0].status, 200, "a second write of an id updates it");
    let mixed = r
        .service
        .index(
            "docs",
            &[
                doc(Some("ok"), r#"{"n":4}"#),
                doc(Some("bad"), r#"{"n":"x"}"#),
            ],
        )
        .expect("one bad document does not fail the call");
    assert_eq!(mixed[0].status, 201);
    assert_eq!(mixed[1].status, 400, "the document that fails fails alone");
    assert_eq!(r.service.index("docs", &[]), Ok(Vec::new()));
    for bad in [r#"not json"#, r#"[1]"#, r#""s""#] {
        assert_eq!(
            r.service.index("docs", &[doc(None, bad)]),
            Err(HostError::Invalid),
            "{bad}"
        );
    }
}

// docs/specs/bulk-source-params AC-1, AC-2
#[test]
fn a_bulk_takes_source_false_and_refuses_the_forms_that_would_return_documents() {
    let r = rig(1 << 20);
    let text = post(&r, "POST", "/docs/_bulk?_source=false", TWO).text();
    assert!(text.contains(r#""errors":false"#), "{text}");
    assert!(!text.contains(r#""get""#), "{text}");
    for bad in [
        "_source=true",
        "_source=title",
        "_source_includes=title",
        "_source_excludes=body",
    ] {
        let reply = post(&r, "POST", &format!("/docs/_bulk?{bad}"), TWO);
        assert_eq!(reply.status, 400, "{bad}: {}", reply.text());
        assert!(
            reply.text().contains("illegal_argument_exception") && reply.text().contains("_source"),
            "{bad}: {}",
            reply.text()
        );
    }
}

#[test]
fn a_bulk_accepts_timeout_and_wait_for_active_shards() {
    let r = rig(1 << 20);
    let text = post(
        &r,
        "POST",
        "/docs/_bulk?timeout=1m&wait_for_active_shards=1",
        TWO,
    )
    .text();
    assert!(text.contains(r#""errors":false"#), "{text}");
    for good in ["all", "default", "0", "3"] {
        let reply = post(
            &r,
            "POST",
            &format!("/docs/_bulk?wait_for_active_shards={good}"),
            TWO,
        );
        assert_eq!(reply.status, 200, "{good}: {}", reply.text());
    }
    for bad in ["maybe", "-1"] {
        let reply = post(
            &r,
            "POST",
            &format!("/docs/_bulk?wait_for_active_shards={bad}"),
            TWO,
        );
        assert_eq!(reply.status, 400, "{bad}: {}", reply.text());
        assert!(reply.text().contains("illegal_argument_exception"));
    }
    for good in ["5m", "500ms", "0", "-1"] {
        let reply = post(&r, "POST", &format!("/docs/_bulk?timeout={good}"), TWO);
        assert_eq!(reply.status, 200, "{good}: {}", reply.text());
    }
    for bad in ["soon", "5"] {
        let reply = post(&r, "POST", &format!("/docs/_bulk?timeout={bad}"), TWO);
        assert_eq!(reply.status, 400, "{bad}: {}", reply.text());
        assert!(reply.text().contains("illegal_argument_exception"));
    }
}
