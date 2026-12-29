//! docs/specs/query-percolate-extract AC-4: what a cold percolate reads from
//! a stored segment whose extracted terms span several pages, held to
//! docs/request-budgets.md.

// ARITH: test arithmetic on counts; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
#![cfg(all(feature = "writer", feature = "reader"))]

use crate::proactive_support;

use std::sync::Arc;
use std::time::Duration;

use lucene_store::directory::Directory;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, PooledStore, Rounds, S3Op, Shared};
use oss_format::IndexRecord;
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool};
use oss_node::writer::{RoleTarget, WriterRole};
use oss_testkit::budget;
use oss_writer::bulk::{Bulk, BulkBudget, Defaults, IdGenerator, StreamConfig, stream};
use proactive_support::*;

/// Each call is held this long, so calls sent together overlap.
const DELAY: Duration = Duration::from_millis(20);

/// Stored queries, each a term of its own tag.
const QUERIES: usize = 20_000;

const PERCOLATOR: &str =
    r#"{"properties":{"query":{"type":"percolator"},"tag":{"type":"keyword"}}}"#;

/// The tag of the one `partial` stored query: it sorts amid the others.
const PARTIAL: &str = "t15000-partial";

/// The tag of stored query `i`: long and unlike its neighbours, so the
/// extracted terms take several pages.
fn tag(i: usize) -> String {
    let mut seed = u64::try_from(i)
        .expect("fits")
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        | 1;
    let tail: String = (0..120)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            char::from(b'a' + u8::try_from(seed % 26).expect("letter"))
        })
        .collect();
    format!("t{i}-{tail}")
}

fn bulk(role: &WriterRole, body: &str) {
    let defaults = Defaults {
        index: Some("logs".into()),
        ..Defaults::default()
    };
    let budget = BulkBudget::new(64 << 20, 2);
    let config = StreamConfig {
        slice_bytes: 1 << 20,
        max_wait: Duration::from_secs(30),
    };
    let mut target = RoleTarget::new(role);
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 4096];
    let mut run = Bulk::new(&mut target, &mut ids, 1, false);
    stream(
        &mut body.as_bytes(),
        &mut buffer,
        &defaults,
        &budget,
        config,
        &mut run,
    )
    .expect("streams");
    for item in run.finish().expect("finishes") {
        assert!(
            matches!(item.result, oss_writer::bulk::ItemResult::Written { .. }),
            "{:?}",
            item.result
        );
    }
}

/// A cluster holding index `logs` of [`QUERIES`] stored queries, published.
fn stored() -> Cluster {
    let c = cluster();
    let mut record = IndexRecord::new("logs", "u1", 1);
    record.mapping = Some(std::borrow::Cow::Borrowed(PERCOLATOR));
    c.descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
    let one = node(&c, "node-1", 1, false, None);
    let info = info_n(1);
    one.role.hold(&info, 0).expect("holds");
    let mut body = String::new();
    for i in 0..QUERIES {
        if i == QUERIES / 2 {
            // One stored query that is only `partial` (a `must_not`
            // unverifies it), amid the others, in their field.
            body.push_str(&format!(
                "{{\"index\":{{\"_id\":\"partial\"}}}}\n{{\"query\":{{\"bool\":{{\"must\":{{\"term\":{{\"tag\":\"{PARTIAL}\"}}}},\"must_not\":{{\"term\":{{\"tag\":\"none\"}}}}}}}}}}\n"
            ));
        }
        body.push_str(&format!(
            "{{\"index\":{{\"_id\":\"q{i}\"}}}}\n{{\"query\":{{\"term\":{{\"tag\":\"{}\"}}}}}}\n",
            tag(i)
        ));
    }
    bulk(&one.role, &body);
    one.role.refresh(&info, 0).expect("published");
    c
}

/// The percolate query of a document with `tags`.
fn percolate_tags(tags: &[String]) -> String {
    let list = tags
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(",");
    percolate_of(&format!(r#"{{"tag":[{list}]}}"#))
}

/// The percolate query of `document`.
fn percolate_of(document: &str) -> String {
    format!(r#"{{"percolate":{{"field":"query","document":{document}}}}}"#)
}

/// The search body of a percolate of a document with `tags`.
fn percolate_body(tags: &[String]) -> String {
    format!(r#"{{"size":10,"query":{}}}"#, percolate_tags(tags))
}

/// The search body of `query` in a `bool` filter, where its scores are dropped.
fn filtered(query: &str) -> String {
    format!(r#"{{"size":10,"query":{{"bool":{{"filter":[{query}]}}}}}}"#)
}

fn parse(body: &str) -> oss_reader::dsl::SearchSource {
    let mut rec = oss_reader::dsl::Recorder::new(oss_reader::dsl::MAX_RECORDED_BYTES);
    let mut tokenizer = oss_reader::dsl::source::tokenizer();
    tokenizer.feed(body.as_bytes(), &mut rec).expect("feeds");
    tokenizer.finish(&mut rec).expect("ends");
    oss_reader::dsl::SearchSource::parse(&rec).expect("parses")
}

/// `store` behind a buffer pool of its own.
fn pooled(store: Arc<dyn BlobStore>) -> Arc<PooledStore<Shared>> {
    let pools = BudgetConfig::new(8 << 20)
        .with_pool(Pool::Transport, 8 << 20)
        .expect("fits");
    let buffers =
        BufferPool::new(&MemoryBudget::new(&pools), Pool::Transport, 64 << 10, 16).expect("fits");
    Arc::new(PooledStore::new(Shared::new(store), buffers))
}

/// One cold open followed by a percolate search, with its paging mode known.
struct Measured {
    requests: u64,
    depth: u64,
    detail: String,
    total: u64,
    demand: bool,
}

impl Measured {
    fn check(&self, demand: [&str; 2], eager: [&str; 2]) {
        let keys = if self.demand { demand } else { eager };
        budget::check(keys[0], self.requests, &self.detail);
        budget::check(keys[1], self.depth, &self.detail);
    }
}

/// Always exercises eager reads, plus demand paging when the host supports it.
/// Each mode opens with its own empty page cache and request meter.
fn cold_search(body: &str) -> Vec<Measured> {
    let c = stored();
    let available = lucene_store::page_cache::demand_paging_available();
    assert!(
        available || std::env::var_os("OSS_TEST_REQUIRE_DEMAND_PAGING").is_none(),
        "OSS_TEST_REQUIRE_DEMAND_PAGING requires a host that permits userfaultfd"
    );
    let source = parse(body);
    [false, true]
        .into_iter()
        .filter(|demand| !demand || available)
        .map(|demand| {
            let rounds = Arc::new(Rounds::new(Shared::new(c.base())));
            let dynrounds: Arc<dyn BlobStore> = rounds.clone();
            let cache = Arc::new(
                PageCache::new(PageCacheConfig {
                    demand_paging: demand,
                    ..PageCacheConfig::default()
                })
                .expect("cache"),
            );
            let before_open = S3Op::ALL.map(|op| rounds.meter().count(op));
            let before_bytes = rounds.meter().bytes_read();
            let open =
                oss_reader::open_shard(pooled(dynrounds), cache, "", "logs", 0).expect("opens");
            let open_ops = S3Op::ALL.map(|op| rounds.meter().count(op) - before_open[op.index()]);
            let open_bytes = rounds.meter().bytes_read() - before_bytes;
            println!("PERCOLATE_OPEN demand={demand} ops={open_ops:?} bytes={open_bytes}");
            if !demand {
                assert_eq!(
                    open_ops,
                    [2, 5, 0, 0, 0, 0, 0],
                    "cold eager open operation counts"
                );
                assert!(
                    (4 << 20..=5 << 20).contains(&open_bytes),
                    "eager open read {open_bytes} bytes; expected the fixture's 4–5 MiB"
                );
            }
            rounds.reset(DELAY);
            let before = S3Op::ALL.map(|op| rounds.meter().count(op));
            let hits = oss_reader::search::search(
                &open,
                "logs",
                &source,
                &lucene_analysis::Analyzer::standard(None),
            )
            .expect("searches");
            let ops = S3Op::ALL.map(|op| rounds.meter().count(op) - before[op.index()]);
            if !demand {
                assert_eq!(
                    ops, [0; 7],
                    "search uses files already fetched by the eager open"
                );
                assert_eq!(rounds.meter().bytes_read(), before_bytes + open_bytes);
            }
            Measured {
                requests: ops.iter().sum(),
                depth: rounds.depth() as u64,
                detail: rounds.detail(),
                total: hits.total,
                demand,
            }
        })
        .collect()
}

#[test]
fn a_cold_percolate_of_one_term() {
    for measured in cold_search(&percolate_body(&[tag(12_345)])) {
        assert_eq!(measured.total, 1);
        measured.check(
            [
                "percolate.cold.one_term.requests",
                "percolate.cold.one_term.round_trips",
            ],
            [
                "percolate.eager.one_term.requests",
                "percolate.eager.one_term.round_trips",
            ],
        );
    }
}

#[test]
fn a_cold_percolate_of_1023_terms() {
    let mut tags: Vec<String> = (0..1_020).map(|i| format!("w{i}")).collect();
    tags.extend([tag(3), tag(10_000), tag(19_999)]);
    for measured in cold_search(&percolate_body(&tags)) {
        assert_eq!(measured.total, 3);
        measured.check(
            [
                "percolate.cold.1023_terms.requests",
                "percolate.cold.1023_terms.round_trips",
            ],
            [
                "percolate.eager.1023_terms.requests",
                "percolate.eager.1023_terms.round_trips",
            ],
        );
    }
}

#[test]
fn a_cold_filtered_percolate_of_a_complete_match() {
    for measured in cold_search(&filtered(&percolate_tags(&[tag(12_345)]))) {
        assert_eq!(measured.total, 1);
        measured.check(
            [
                "percolate.cold.filtered_complete.requests",
                "percolate.cold.filtered_complete.round_trips",
            ],
            [
                "percolate.eager.filtered_complete.requests",
                "percolate.eager.filtered_complete.round_trips",
            ],
        );
    }
}

#[test]
fn a_cold_filtered_percolate_of_a_partial_match() {
    let query = percolate_tags(&[PARTIAL.to_owned()]);
    let scored = cold_search(&format!(r#"{{"size":10,"query":{query}}}"#));
    for (measured, scored) in cold_search(&filtered(&query)).iter().zip(scored) {
        assert_eq!(measured.total, 1);
        assert_eq!(scored.total, 1);
        assert_eq!(measured.demand, scored.demand);
        assert!(measured.requests <= scored.requests && measured.depth <= scored.depth);
        measured.check(
            [
                "percolate.cold.filtered_partial.requests",
                "percolate.cold.filtered_partial.round_trips",
            ],
            [
                "percolate.eager.filtered_partial.requests",
                "percolate.eager.filtered_partial.round_trips",
            ],
        );
    }
}

#[test]
fn a_cold_percolate_of_three_documents_reads_no_more_for_their_slots() {
    let documents = format!(
        r#"{{"size":10,"query":{{"percolate":{{"field":"query","documents":[{{"tag":"{}"}},{{"tag":"{}"}},{{"tag":["{}","{}"]}}]}}}}}}"#,
        tag(3),
        tag(10_000),
        tag(19_999),
        tag(3)
    );
    for measured in cold_search(&documents) {
        assert_eq!(measured.total, 3);
        measured.check(
            [
                "percolate.cold.slots.requests",
                "percolate.cold.slots.round_trips",
            ],
            [
                "percolate.eager.slots.requests",
                "percolate.eager.slots.round_trips",
            ],
        );
    }
}

/// Room for the reply's three sources and its framing, reserved as it is written.
const REPLY_ROOM: usize = 64 << 10;

/// Sends `body` to `/logs/_search` and returns the status and reply.
fn post_search(addr: std::net::SocketAddr, body: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(addr).expect("connects");
    s.set_read_timeout(Some(Duration::from_secs(30)))
        .expect("timeout");
    let head = format!(
        "POST /logs/_search HTTP/1.1\r\nhost: test\r\nconnection: close\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).expect("sends head");
    s.write_all(body.as_bytes()).expect("sends body");
    // The reply is a few KiB: read in chunks up to a bound.
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 16 << 10];
    loop {
        match s.read(&mut chunk).expect("reads") {
            0 => break,
            n => bytes.extend_from_slice(&chunk[..n]),
        }
        assert!(bytes.len() <= 1 << 20, "a reply over 1 MiB");
    }
    let reply = String::from_utf8(bytes).expect("utf-8");
    let status = reply.get(9..12).map_or(0, |s| s.parse().expect("status"));
    (status, reply)
}

/// A reader node over `store` whose request-body pool holds `bodies` bytes.
fn reader(
    store: Arc<dyn BlobStore>,
    bodies: usize,
) -> (oss_rest::Server, std::net::SocketAddr, MemoryBudget) {
    let budget = MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::RequestBodies, bodies)
            .and_then(|c| c.with_pool(Pool::OpenIndexes, 64 << 20))
            .expect("fits"),
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let addr = listener.local_addr().expect("addr");
    let config = oss_rest::ServerConfig {
        workers: 4,
        max_connections: 16,
        body_buffers: 4,
        ..oss_rest::ServerConfig::default()
    };
    let (server, _service) =
        oss_node::search::start_reader(listener, config, pooled(store), "", "reader-1", &budget)
            .expect("starts");
    (server, addr, budget)
}

/// The figure a circuit-breaking reply says the request would hold.
fn would_hold(reply: &str) -> usize {
    reply
        .split("would be [")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no figure in {reply:.600}"))
}

/// What a percolate reserves for each stored query: the count, candidate,
/// prefetch range and match that `oss_reader::percolate` sizes at 76 bytes.
const BYTES_A_STORED_QUERY: usize = 76;

/// The term batch's two 64 KiB halves, without its clauses.
const BATCH_BYTES: usize = 2 * (64 << 10);

#[test]
fn a_reservation_one_byte_short_is_refused() {
    let c = stored();
    let tags = [tag(3), tag(10_000), tag(19_999)];
    let body = percolate_body(&tags);
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("cache"));
    let open = oss_reader::open_shard(pooled(c.base()), cache, "", "logs", 0).expect("opens");
    // The rows' shape: two segments, and 20,000 distinct terms of over 120
    // random letters, at least 1.4 MB however the dictionary compresses
    // them, so the extracted terms take several 256 KiB pages.
    assert_eq!(open.reader.segment_readers().len(), 2);
    let largest = open
        .directory
        .list_all()
        .expect("files")
        .iter()
        .map(|f| open.directory.file_length(f).expect("length"))
        .max()
        .expect("a file");
    assert!(
        largest > 4 * (256 << 10),
        "the largest segment holds {largest} B"
    );
    let need = oss_reader::search::hits_bytes(&parse(&body), &open);
    let plain = oss_reader::search::hits_bytes(&parse(r#"{"size":10}"#), &open);
    // The stored queries' counts and the term batch, both held before the pass.
    assert!(
        need - plain >= QUERIES * BYTES_A_STORED_QUERY + BATCH_BYTES,
        "percolate reserves {} B beyond a plain search",
        need - plain
    );

    // The server's own buffers and the search's hits: refused, and the reply
    // names what the request would hold, the percolate's reservation with
    // whatever else the request records. One byte less than that refuses
    // the search before it reads a byte of the shard; with room for the
    // reply's sources too, which the reply reserves as it writes them, it
    // is served.
    let (probe, _, probe_budget) = reader(c.base(), 64 << 20);
    let buffers = probe_budget.in_use(Pool::RequestBodies);
    probe.shutdown();
    let rounds = Arc::new(Rounds::new(Shared::new(c.base())));
    let metered: Arc<dyn BlobStore> = rounds.clone();
    let would_be = |pool: usize| {
        let (node, addr, _) = reader(Arc::clone(&metered), pool);
        // A plain search opens the shard; the percolate is measured after.
        let (status, reply) = post_search(addr, r#"{"size":0}"#);
        assert_eq!(status, 200, "{reply:.300}");
        let before = rounds.meter().total();
        let (status, reply) = post_search(addr, &body);
        let requests = rounds.meter().total() - before;
        node.shutdown();
        (status, reply, requests)
    };
    let (status, reply, _) = would_be(buffers + need - 1);
    assert_eq!(status, 429, "{reply:.300}");
    let held = would_hold(&reply);
    assert!(
        held >= buffers + need,
        "held {held}, buffers {buffers}, need {need}"
    );
    let (status, reply, _) = would_be(held + REPLY_ROOM);
    assert_eq!(
        status, 200,
        "held {held}, buffers {buffers}, need {need}: {reply:.300}"
    );
    assert!(reply.contains(r#""total":{"value":3"#), "{reply:.600}");
    let (status, reply, requests) = would_be(held - 1);
    assert_eq!(status, 429, "{reply:.300}");
    assert!(reply.contains("circuit_breaking_exception"), "{reply:.300}");
    assert_eq!(would_hold(&reply), held, "the same reservation is refused");
    assert_eq!(requests, 0, "the refused percolate read the shard");
}
