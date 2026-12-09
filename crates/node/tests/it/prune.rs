//! docs/specs/search-shard-pruning: a search skips the cold shards its
//! query rules out, from the digest each commit carries.
//!
//! The index is the Java's `compat-range` (its commit's digest holds `year`
//! 1999 to 2010) declared with three shards, each a copy of shard 0, each
//! with a head written here.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, PooledStore, Rounds, SliceSource};
use oss_format::ShardHead;
use oss_mem::MemoryBudget;
use oss_node::search::cold_cap::MAX_COLD_SHARDS;
use oss_node::search::prune::PRUNE_ENABLED;
use oss_node::search::{SearchService, start_reader};
use oss_rest::Server;
use oss_testkit::budget;
use oss_types::settings::{Live, Snapshot};

use crate::support::{
    budget_config, loaded, put_manifest_with, put_shard_copy, put_variant, request, server_config,
};

pub(crate) type Store = Arc<PooledStore<Rounds<Emulator>>>;

pub(crate) const OUT: &str = r#"{"query":{"range":{"year":{"gt":2010}}}}"#;
pub(crate) const IN: &str = r#"{"query":{"range":{"year":{"gte":2005}}}}"#;

/// What a head of shard `shard` holds.
#[derive(Clone, Copy)]
pub(crate) struct Head<'a> {
    pub(crate) owner: Option<&'a str>,
    pub(crate) uuid: &'a str,
    pub(crate) term: i64,
    pub(crate) writers: &'a [&'a str],
}

pub(crate) const QUIET: Head<'static> = Head {
    owner: None,
    uuid: "compat-range-uuid",
    term: 1,
    writers: &[],
};

pub(crate) fn put_head(store: &Store, shard: u32, head: &Head<'_>) {
    let value = ShardHead {
        index: "compat-range".to_owned(),
        shard,
        term: head.term,
        owner_node_id: head.owner.map(str::to_owned),
        owner_ephemeral_id: head.owner.map(|_| "e1".to_owned()),
        lease_expires_at_millis: if head.owner.is_some() { i64::MAX } else { 0 },
        index_uuid: Some(head.uuid.to_owned()),
        writers: head.writers.iter().map(|w| (*w).to_owned()).collect(),
    }
    .to_bytes()
    .expect("encodes");
    let mut blob = 1u64.to_be_bytes().to_vec();
    blob.extend_from_slice(&value);
    let key = oss_cluster::heads::shard_head_key("", "compat-range", shard);
    store
        .put(&key, &mut SliceSource::new(&blob))
        .expect("put head");
}

pub(crate) struct Node {
    pub(crate) store: Store,
    pub(crate) server: Server,
    service: Arc<SearchService<Rounds<Emulator>>>,
    live: Arc<Live>,
}

/// A reader over `range3`, its shards' heads as `heads` gives them, with
/// pruning `on` or off in the cluster register.
pub(crate) fn node(on: bool, heads: impl Fn(u32) -> Head<'static>) -> Node {
    node_of(3, on, heads)
}

/// As [`node`], over an index of `count` shards.
pub(crate) fn node_of(count: u32, on: bool, heads: impl Fn(u32) -> Head<'static>) -> Node {
    node_with(
        count,
        on,
        heads,
        loaded(Rounds::new(Emulator::new(64 << 20, 1))),
    )
}

pub(crate) fn node_with(
    count: u32,
    on: bool,
    heads: impl Fn(u32) -> Head<'static>,
    store: Arc<PooledStore<Rounds<Emulator>>>,
) -> Node {
    node_bounded(count, on, heads, store, None)
}

/// As [`node_with`], every shard's manifest also carrying `bounds`, a
/// `"field_bounds":{...}` member.
pub(crate) fn node_bounded(
    count: u32,
    on: bool,
    heads: impl Fn(u32) -> Head<'static>,
    store: Arc<PooledStore<Rounds<Emulator>>>,
    bounds: Option<&str>,
) -> Node {
    put_variant(&store, "compat-range", "range3", |j| {
        j.replace(
            r#""number_of_shards":1"#,
            &format!(r#""number_of_shards":{count}"#),
        )
    });
    for shard in 1..count {
        put_shard_copy(&store, "compat-range", "compat-range-uuid", shard);
    }
    for shard in 0..count {
        put_head(&store, shard, &heads(shard));
        if let Some(extra) = bounds {
            put_manifest_with(&store, "compat-range", "compat-range-uuid", shard, extra);
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, service) = start_reader(
        listener,
        server_config(),
        store.clone(),
        "",
        "node-1",
        &memory,
    )
    .expect("starts");
    let live = Arc::new(Live::new());
    service.set_settings(Arc::clone(&live), BTreeMap::new());
    let node = Node {
        store,
        server,
        service,
        live,
    };
    node.switch(on, 1);
    node
}

impl Node {
    fn switch(&self, on: bool, generation: u64) {
        self.set(generation, &[(PRUNE_ENABLED.key(), &on.to_string())]);
    }

    /// Puts `values` in the cluster register as its `generation`.
    pub(crate) fn set(&self, generation: u64, values: &[(&str, &str)]) {
        self.live.replace(Snapshot {
            generation,
            values: values
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        });
    }

    /// Pruning `on`, and at most `cap` shards not open here a search.
    fn cap(&self, on: bool, cap: usize, generation: u64) {
        self.set(
            generation,
            &[
                (PRUNE_ENABLED.key(), &on.to_string()),
                (MAX_COLD_SHARDS.key(), &cap.to_string()),
            ],
        );
    }

    /// The status and body of `body` over `target`.
    fn raw(&self, target: &str, body: &str) -> (u16, String) {
        let r = request(
            self.server.local_addr(),
            "POST",
            target,
            Some(body.as_bytes()),
        );
        (r.status, r.text())
    }

    /// The response to `body` over `target`, and the requests it made.
    fn search_at(&self, target: &str, body: &str) -> (String, u64) {
        let rounds = self.store.store();
        let before = rounds.meter().total();
        let r = request(
            self.server.local_addr(),
            "POST",
            target,
            Some(body.as_bytes()),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        (r.text(), rounds.meter().total() - before)
    }

    pub(crate) fn search(&self, body: &str) -> (String, u64) {
        self.search_at("/range3/_search", body)
    }
}

/// The `_shards` object of a response.
pub(crate) fn shards(body: &str) -> &str {
    let at = body.find(r#""_shards":"#).expect("_shards");
    let rest = &body[at..];
    &rest[..=rest.find('}').expect("closes")]
}

/// The response with its `took` and `_shards` cut, to compare answers.
fn answer(body: &str) -> String {
    let hits = body.find(r#""hits":"#).expect("hits");
    body[hits..].to_owned()
}

#[test]
fn with_the_switch_off_nothing_is_judged_and_nothing_more_is_read() {
    let off = node(false, |_| QUIET);
    let (body, requests) = off.search(OUT);
    assert_eq!(
        shards(&body),
        r#""_shards":{"total":3,"successful":3,"skipped":0,"failed":0}"#
    );
    budget::check(
        "search.prune.off.requests",
        requests,
        &off.store.store().detail(),
    );
}

#[test]
fn shards_the_digest_rules_out_are_skipped_and_one_is_searched() {
    let on = node(true, |_| QUIET);
    let off = node(false, |_| QUIET);
    let (pruned, requests) = on.search(OUT);
    assert_eq!(
        shards(&pruned),
        r#""_shards":{"total":3,"successful":3,"skipped":2,"failed":0}"#
    );
    assert_eq!(answer(&pruned), answer(&off.search(OUT).0));
    budget::check(
        "search.prune.ruled_out.requests",
        requests,
        &on.store.store().detail(),
    );
    assert_eq!(on.service.open_indexes(), 1);
}

#[test]
fn a_query_the_digest_does_not_rule_out_costs_no_more_than_with_the_switch_off() {
    let on = node(true, |_| QUIET);
    let off = node(false, |_| QUIET);
    let (body, on_requests) = on.search(IN);
    let (expected, off_requests) = off.search(IN);
    assert!(shards(&body).contains(r#""skipped":0"#), "{body}");
    assert_eq!(answer(&body), answer(&expected));
    assert_eq!(on_requests, off_requests, "{}", on.store.store().detail());
}

#[test]
fn an_open_shard_is_not_judged() {
    let on = node(true, |_| QUIET);
    on.search(IN);
    assert_eq!(on.service.open_indexes(), 3);
    let (body, requests) = on.search(OUT);
    assert!(shards(&body).contains(r#""skipped":0"#), "{body}");
    assert_eq!(requests, 0, "{}", on.store.store().detail());
}

#[test]
fn a_shard_whose_head_could_hide_a_write_is_searched() {
    for (what, head) in [
        (
            "an owner",
            Head {
                owner: Some("w1"),
                ..QUIET
            },
        ),
        (
            "another uuid",
            Head {
                uuid: "other-uuid",
                ..QUIET
            },
        ),
        ("a later term", Head { term: 2, ..QUIET }),
    ] {
        let on = node(true, |shard| if shard == 2 { head } else { QUIET });
        let (body, _) = on.search(OUT);
        // Shards 0 and 1 are skipped; shard 2 is searched.
        assert!(
            shards(&body).contains(r#""total":3,"successful":3,"skipped":2"#),
            "{what}: {body}"
        );
        assert_eq!(on.service.open_indexes(), 1, "{what}");
    }
}

#[test]
fn a_search_whose_answer_reads_unmatched_documents_is_not_judged() {
    let on = node(true, |_| QUIET);
    let global = r#"{"query":{"range":{"year":{"gt":2010}}},"aggs":{"g":{"global":{}}}}"#;
    let (body, _) = on.search(global);
    assert!(shards(&body).contains(r#""skipped":0"#), "{body}");
}

#[test]
fn every_shard_ruled_out_still_answers_with_the_aggregations_shape() {
    let on = node(true, |_| QUIET);
    let off = node(false, |_| QUIET);
    let body = r#"{"query":{"range":{"year":{"gt":2010}}},"aggs":{"y":{"max":{"field":"year"}},"t":{"terms":{"field":"tag"}}}}"#;
    let (pruned, _) = on.search(body);
    assert!(shards(&pruned).contains(r#""skipped":2"#), "{pruned}");
    assert_eq!(answer(&pruned), answer(&off.search(body).0));
}

#[test]
fn the_switch_is_followed_while_the_node_runs() {
    let on = node(false, |_| QUIET);
    assert!(shards(&on.search(OUT).0).contains(r#""skipped":0"#));
    let fresh = node(false, |_| QUIET);
    fresh.switch(true, 2);
    assert!(shards(&fresh.search(OUT).0).contains(r#""skipped":2"#));
}

#[test]
fn an_index_list_skips_across_its_indexes() {
    let on = node(true, |_| QUIET);
    put_variant(&on.store, "compat-range", "range1", |j| j.to_owned());
    let (body, _) = on.search_at("/range3,range1/_search", OUT);
    assert_eq!(
        shards(&body),
        r#""_shards":{"total":4,"successful":4,"skipped":3,"failed":0}"#
    );
}

#[test]
fn a_ruled_out_shard_that_is_owned_costs_one_head_more_and_is_searched() {
    let owned = Head {
        owner: Some("w1"),
        ..QUIET
    };
    let on = node(true, |_| owned);
    let (body, requests) = on.search(OUT);
    assert!(shards(&body).contains(r#""skipped":0"#), "{body}");
    budget::check(
        "search.prune.owned.requests",
        requests,
        &on.store.store().detail(),
    );
}

#[test]
fn past_the_cold_cap_a_search_is_refused_before_any_shard_is_opened() {
    let on = node(false, |_| QUIET);
    put_variant(&on.store, "compat-range", "range1", |j| j.to_owned());
    on.cap(false, 2, 2);
    for target in ["/range3/_search", "/range3,range1/_search"] {
        let (status, body) = on.raw(target, IN);
        assert_eq!(status, 400, "{target}: {body}");
        assert!(body.contains("allow_partial_activation"), "{body}");
        assert!(
            body.contains("serverless.search.max_cold_shards_per_query"),
            "{body}"
        );
        assert_eq!(on.service.open_indexes(), 0, "{target}");
    }
}

#[test]
fn with_partial_activation_the_first_cold_shards_answer_and_the_rest_fail() {
    let on = node(false, |_| QUIET);
    on.cap(false, 2, 2);
    let (status, body) = on.raw("/range3/_search?allow_partial_activation=true", IN);
    assert_eq!(status, 200, "{body}");
    assert!(
        shards(&body).starts_with(r#""_shards":{"total":3,"successful":2,"skipped":0,"failed":1"#),
        "{body}"
    );
    assert!(
        body.contains("not searched: the query's activation budget of 2 was spent on other shards"),
        "{body}"
    );
    assert_eq!(on.service.open_indexes(), 2);
}

#[test]
fn pruned_and_open_shards_do_not_count_against_the_cold_cap() {
    let pruning = node(true, |_| QUIET);
    pruning.cap(true, 1, 2);
    let (body, _) = pruning.search(OUT);
    assert!(shards(&body).contains(r#""skipped":2"#), "{body}");

    let warm = node(false, |_| QUIET);
    warm.search(IN);
    assert_eq!(warm.service.open_indexes(), 3);
    warm.cap(false, 1, 2);
    let (body, requests) = warm.search(IN);
    assert!(shards(&body).contains(r#""failed":0"#), "{body}");
    assert_eq!(requests, 0, "{}", warm.store.store().detail());
}

/// Keyword `tag` terms of the fixture lie between `0` and `z`.
const BOUNDS: &str = r#""field_bounds":{"keywords":{"tag":{"min":"0","max":"z"}},"absent":[]}"#;
const TAG_OUT: &str = r#"{"query":{"term":{"tag":"~~"}}}"#;
const TAG_IN: &str = r#"{"query":{"term":{"tag":"a"}}}"#;

fn bounded(on: bool) -> Node {
    node_bounded(
        3,
        on,
        |_| QUIET,
        loaded(Rounds::new(Emulator::new(64 << 20, 1))),
        Some(BOUNDS),
    )
}

/// docs/specs/prune-field-bounds AC-4 and AC-6: a keyword term outside a
/// commit's bounds skips its shards at the numeric digest's request cost.
#[test]
fn a_keyword_term_outside_the_bounds_skips_shards_at_the_numeric_cost() {
    let on = bounded(true);
    let off = bounded(false);
    let (pruned, requests) = on.search(TAG_OUT);
    assert_eq!(
        shards(&pruned),
        r#""_shards":{"total":3,"successful":3,"skipped":2,"failed":0}"#
    );
    assert_eq!(answer(&pruned), answer(&off.search(TAG_OUT).0));
    budget::check(
        "search.prune.ruled_out.requests",
        requests,
        &on.store.store().detail(),
    );
    assert_eq!(on.service.open_indexes(), 1);
}

#[test]
fn a_keyword_term_inside_the_bounds_costs_no_more_than_with_the_switch_off() {
    let on = bounded(true);
    let off = bounded(false);
    let (body, on_requests) = on.search(TAG_IN);
    let (expected, off_requests) = off.search(TAG_IN);
    assert!(shards(&body).contains(r#""skipped":0"#), "{body}");
    assert_eq!(answer(&body), answer(&expected));
    assert_eq!(on_requests, off_requests, "{}", on.store.store().detail());
}

/// The `field_blooms` fragment of a commit whose `tag` holds only `a`.
fn blooms_fragment() -> String {
    let blooms = oss_format::FieldBlooms::new(vec![oss_format::FieldBloom {
        name: "tag".to_owned(),
        terms: 1,
        bloom: oss_format::TermBloom::build(1, [b"a".as_slice()]),
    }]);
    let mut json = Vec::new();
    blooms.write_json(&mut json);
    format!(
        r#"{BOUNDS},"field_blooms":{}"#,
        String::from_utf8(json).expect("utf8")
    )
}

fn bloomed(on: bool) -> Node {
    node_bounded(
        3,
        on,
        |_| QUIET,
        loaded(Rounds::new(Emulator::new(64 << 20, 1))),
        Some(&blooms_fragment()),
    )
}

/// docs/specs/prune-term-bloom AC-4 and AC-5: a term between a commit's
/// bounds that its filter lacks skips the shards at the numeric digest's
/// request cost, with the answer of the switch-off search.
#[test]
fn a_term_between_the_bounds_that_the_filter_lacks_skips_shards_at_the_numeric_cost() {
    const BETWEEN: &str = r#"{"query":{"term":{"tag":"m"}}}"#;
    let on = bloomed(true);
    let off = bloomed(false);
    let (pruned, requests) = on.search(BETWEEN);
    assert_eq!(
        shards(&pruned),
        r#""_shards":{"total":3,"successful":3,"skipped":2,"failed":0}"#
    );
    assert_eq!(answer(&pruned), answer(&off.search(BETWEEN).0));
    budget::check(
        "search.prune.ruled_out.requests",
        requests,
        &on.store.store().detail(),
    );
    let (kept, _) = bloomed(true).search(TAG_IN);
    assert!(shards(&kept).contains(r#""skipped":0"#), "{kept}");
}
