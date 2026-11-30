//! An `sltr` rescore over a shard, checked against scores worked out from the
//! documents: the window rescored, the hits behind it scaled, the refusals.
//! Its own binary, because the resolver is installed process-wide.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::cast_precision_loss)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::ltr::Evaluator;
use oss_reader::ltr::models::{Feature, FeatureSet, Models, ResolveError, Resolved, install};
use oss_reader::search::{Hits, ShardError, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

const DOCS: usize = 100;
const MAX_WINDOW: usize = 50;

struct Fixed;

fn feature(name: &str, params: &[&str], template: &str) -> Feature {
    Feature {
        name: name.to_owned(),
        params: params.iter().map(|p| (*p).to_owned()).collect(),
        template: template.to_owned(),
    }
}

/// `a` matches the documents whose word is `w1`; `b` the ones whose second word is
/// `u0`, boosted by a param; `c` the documents numbered 10 to 19.
fn features() -> Vec<Feature> {
    vec![
        feature(
            "a",
            &[],
            r#"{"constant_score":{"filter":{"term":{"x0":"w1"}},"boost":2}}"#,
        ),
        feature(
            "b",
            &["b"],
            r#"{"constant_score":{"filter":{"term":{"x0":"u0"}},"boost":{{b}}}}"#,
        ),
        feature(
            "c",
            &[],
            r#"{"constant_score":{"filter":{"range":{"n":{"gte":10,"lt":20}}},"boost":4}}"#,
        ),
    ]
}

fn resolved(features: Vec<Feature>) -> Arc<Resolved> {
    let names: Vec<String> = features.iter().map(|f| f.name.clone()).collect();
    let weights: Vec<String> = names
        .iter()
        .map(|n| match n.as_str() {
            "a" => r#""a":10.0"#,
            "b" => r#""b":1.0"#,
            _ => r#""c":100.0"#,
        })
        .map(str::to_owned)
        .collect();
    let evaluator = Evaluator::parse(
        "model/linear",
        &format!("{{{}}}", weights.join(",")),
        &names,
    )
    .expect("parses");
    Arc::new(Resolved {
        evaluator,
        features,
    })
}

impl Models for Fixed {
    fn resolve(&self, _: Option<&str>, name: &str) -> Result<Arc<Resolved>, ResolveError> {
        match name {
            "m" => Ok(resolved(features())),
            "bad_json" => Ok(resolved(vec![feature("a", &[], r#"{"term":"#)])),
            "bad_query" => Ok(resolved(vec![feature("a", &[], r#"{"nope":{}}"#)])),
            "big" => Err(ResolveError::TooBig("model is too big".to_owned())),
            "broken" => Err(ResolveError::Failed("store is down".to_owned())),
            _ => Err(ResolveError::NotFound(format!("no model {name}"))),
        }
    }

    fn feature_set(&self, _: Option<&str>, _: &str) -> Result<Arc<FeatureSet>, ResolveError> {
        Ok(Arc::new(FeatureSet {
            features: features(),
        }))
    }

    fn max_window(&self) -> usize {
        MAX_WINDOW
    }
}

fn shard() -> (OpenShard<Emulator>, Arc<PooledStore<Emulator>>) {
    install(Arc::new(Fixed));
    let spec = Spec::new("ltrscore", DOCS).segments_of(40).with_texts(1);
    let config = BudgetConfig::new(8 << 20)
        .with_pool(Pool::Transport, 8 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(Emulator::new(64 << 20, 1), buffers));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    let shard = open_shard(Arc::clone(&store), cache, "", &spec.name, 0).expect("opens");
    (shard, store)
}

fn run(shard: &OpenShard<Emulator>, rescore: &str) -> Result<Hits, ShardError> {
    run_sized(shard, 100, rescore)
}

fn run_sized(shard: &OpenShard<Emulator>, size: usize, rescore: &str) -> Result<Hits, ShardError> {
    let body = format!(r#"{{"size":{size},"query":{{"match_all":{{}}}},"rescore":{rescore}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

fn sltr(window: usize, weights: &str, inner: &str) -> String {
    format!(
        r#"{{"window_size":{window},"query":{{"rescore_query":{{"sltr":{{{inner}}}}}{weights}}}}}"#
    )
}

/// Document `i`'s model score: a on `w1`, b on `u0` (boost 3), c on 10 to 19.
fn model(i: usize, active: [bool; 3]) -> f32 {
    let a = if active[0] && i % 50 == 1 { 2.0 } else { 0.0 };
    let b = if active[1] && (i * 7).is_multiple_of(13) {
        3.0
    } else {
        0.0
    };
    let c = if active[2] && (10..20).contains(&i) {
        4.0
    } else {
        0.0
    };
    a * 10.0 + b + c * 100.0
}

fn scores(hits: &Hits) -> Vec<(i32, f32)> {
    hits.hits
        .iter()
        .map(|h| (h.doc, h.score.expect("scored")))
        .collect()
}

fn refusal(r: Result<Hits, ShardError>) -> (u16, String) {
    let e = r.expect_err("refused");
    (e.status, format!("{:?}", e.failure))
}

#[test]
fn the_window_is_rescored_and_the_hits_behind_it_are_scaled() {
    let (shard, _) = shard();
    let weights = r#","query_weight":2,"rescore_query_weight":3"#;
    let got = run(
        &shard,
        &sltr(30, weights, r#""model":"m","params":{"b":3}"#),
    )
    .expect("searches");
    let by_doc = scores(&got);
    assert_eq!(by_doc.len(), DOCS);
    for (doc, score) in &by_doc {
        let i = usize::try_from(*doc).expect("doc");
        let want = if i < 30 {
            2.0 + 3.0 * model(i, [true; 3])
        } else {
            2.0
        };
        assert_eq!(*score, want, "doc {doc}");
    }
    // best first, equal scores in document order
    for pair in by_doc.windows(2) {
        assert!(
            pair[0].1 > pair[1].1 || (pair[0].1 == pair[1].1 && pair[0].0 < pair[1].0),
            "{pair:?}"
        );
    }
    assert_eq!(by_doc[0].0, 13, "in the range, and b as well");
}

#[test]
fn a_feature_that_is_not_active_scores_zero() {
    let (shard, _) = shard();
    let got = run(
        &shard,
        &sltr(
            100.min(MAX_WINDOW),
            "",
            r#""model":"m","params":{"b":3},"active_features":["a"]"#,
        ),
    )
    .expect("searches");
    for (doc, score) in scores(&got) {
        let i = usize::try_from(doc).expect("doc");
        let want = if i < MAX_WINDOW {
            1.0 + model(i, [true, false, false])
        } else {
            1.0
        };
        assert_eq!(score, want, "doc {doc}");
    }
}

#[test]
fn a_window_at_the_limit_is_served_and_one_over_is_refused() {
    let (shard, _) = shard();
    run(
        &shard,
        &sltr(MAX_WINDOW, "", r#""model":"m","params":{"b":1}"#),
    )
    .expect("at the limit");
    let (status, text) = refusal(run(
        &shard,
        &sltr(MAX_WINDOW + 1, "", r#""model":"m","params":{"b":1}"#),
    ));
    assert_eq!(status, 400);
    assert!(text.contains("max_window"), "{text}");
}

#[test]
fn the_refusals_name_what_was_wrong() {
    let (shard, _) = shard();
    let cases = [
        (r#""featureset":"fs""#, 400, "[featureset]"),
        (r#""model":"m""#, 400, "missing required param [b]"),
        (
            r#""model":"m","params":{"b":1},"active_features":["zzz"]"#,
            400,
            "unknown feature [zzz]",
        ),
        (r#""model":"bad_json""#, 400, "is not a query"),
        (r#""model":"bad_query""#, 400, ""),
        (r#""model":"nope""#, 404, "no model nope"),
        (r#""model":"big""#, 429, "model is too big"),
        (r#""model":"broken""#, 500, "store is down"),
    ];
    for (inner, status, text) in cases {
        let (got, said) = refusal(run(&shard, &sltr(10, "", inner)));
        assert_eq!(got, status, "{inner}: {said}");
        assert!(said.contains(text), "{inner}: {said}");
    }
}

#[test]
fn the_first_pass_collects_the_whole_window_not_only_the_page() {
    let (shard, _) = shard();
    // Documents 10 to 19 score 400 or more, so a page of 3 drawn from a window of 30
    // holds three of them; a first pass that kept only the page would not reach them.
    let got = run_sized(&shard, 3, &sltr(30, "", r#""model":"m","params":{"b":3}"#)).expect("ok");
    let docs: Vec<i32> = got.hits.iter().map(|h| h.doc).collect();
    assert_eq!(docs.len(), 3);
    assert!(docs.iter().all(|d| (10..20).contains(d)), "{docs:?}");
}
