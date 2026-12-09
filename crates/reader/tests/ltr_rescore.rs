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
use oss_reader::ltr::models::{
    Feature, FeatureSet, Language, Models, ResolveError, Resolved, install,
};
use oss_reader::search::{Hits, ShardError, search};
use oss_reader::search_ltr_log::{LogRows, LtrLogged, write};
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
        language: Language::Mustache,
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
            "d" => r#""d":1.0"#,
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
    Arc::new(Resolved::new(evaluator, features, None))
}

impl Models for Fixed {
    fn resolve(&self, _: Option<&str>, name: &str) -> Result<Arc<Resolved>, ResolveError> {
        match name {
            "m" => Ok(resolved(features())),
            "bm25" => Ok(resolved(vec![feature("d", &[], r#"{"term":{"x0":"w1"}}"#)])),
            "bad_json" => Ok(resolved(vec![feature("a", &[], r#"{"term":"#)])),
            "bad_query" => Ok(resolved(vec![feature("a", &[], r#"{"nope":{}}"#)])),
            "big" => Err(ResolveError::TooBig("model is too big".to_owned())),
            "broken" => Err(ResolveError::Failed("store is down".to_owned())),
            _ => Err(ResolveError::NotFound(format!("no model {name}"))),
        }
    }

    fn feature_set(&self, _: Option<&str>, name: &str) -> Result<Arc<FeatureSet>, ResolveError> {
        let features = match name {
            "fs_bm25" => vec![feature("d", &[], r#"{"term":{"x0":"w1"}}"#)],
            _ => features(),
        };
        Ok(Arc::new(FeatureSet::new(features, None)))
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

fn log_search(
    shard: &OpenShard<Emulator>,
    query: &str,
    specs: &str,
    rescore: &str,
) -> Result<Hits, ShardError> {
    let body = format!(
        r#"{{"size":100,"query":{query}{rescore},"ext":{{"ltr_log":{{"log_specs":{specs}}}}}}}"#
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

fn logged(hits: &Hits) -> Arc<LtrLogged> {
    let field = hits
        .fields
        .iter()
        .find(|f| f.name == "_ltrlog")
        .unwrap_or_else(|| panic!("an _ltrlog field in {} hits", hits.hits.len()));
    Arc::clone(field.ltr.as_ref().expect("its rows"))
}

const NAMED_M: &str = r#"{"sltr":{"_name":"q","featureset":"fs","params":{"b":3}}}"#;
const MODEL_M: &str = r#"{"sltr":{"model":"m","params":{"b":3}}}"#;

fn bool_with(clause: &str) -> String {
    let all = if clause == "should" {
        r#""filter":[{"match_all":{}}],"#
    } else {
        ""
    };
    format!(r#"{{"bool":{{{all}"{clause}":[{NAMED_M}]}}}}"#)
}

#[test]
fn a_log_scores_each_feature_of_each_hit_and_names_what_matched() {
    let shard = shard().0;
    let spec = r#"{"name":"l","named_query":"q"}"#;
    // The named query is found in every clause of a bool.
    for clause in ["must", "filter", "should"] {
        let hits = log_search(&shard, &bool_with(clause), spec, "");
        let hits = hits.unwrap_or_else(|e| panic!("{clause}: {:?}", e.failure));
        let all = logged(&hits);
        assert_eq!(all.logs.len(), 1, "{clause}");
        let log = &all.logs[0];
        assert_eq!(log.name, "l");
        assert_eq!(log.features, ["a", "b", "c"], "{clause}");
        for (doc, row) in &log.rows {
            let i = usize::try_from(*doc).expect("doc");
            let want = [
                (i % 50 == 1).then_some(2.0),
                (i * 7).is_multiple_of(13).then_some(3.0),
                (10..20).contains(&i).then_some(4.0),
            ];
            for (f, (got, want)) in row.iter().zip(want).enumerate() {
                match want {
                    Some(w) => assert_eq!(*got, w, "{clause} doc {doc} feature {f}"),
                    None => assert!(got.is_nan(), "{clause} doc {doc} feature {f}"),
                }
            }
        }
    }
    // Named inside a named query, and by a feature set rather than a model.
    let nested = r#"{"bool":{"must":[{"bool":{"_name":"w","filter":[{"sltr":{"_name":"q","featureset":"fs","params":{"b":3}}}]}}]}}"#;
    let hits = log_search(&shard, nested, spec, "").expect("searches");
    assert_eq!(logged(&hits).logs[0].features, ["a", "b", "c"]);
}

#[test]
fn a_feature_that_matched_nothing_reads_zero_only_when_asked() {
    let shard = shard().0;
    for (missing, nan) in [(false, true), (true, false)] {
        let spec = format!(r#"{{"name":"l","named_query":"q","missing_as_zero":{missing}}}"#);
        let hits = log_search(&shard, &bool_with("filter"), &spec, "").expect("searches");
        let all = logged(&hits);
        let row = &all.logs[0].rows[&0];
        // document 0: b matches (3), a and c do not
        assert_eq!(row[1], 3.0);
        assert_eq!(row[0].is_nan(), nan);
        assert_eq!(row[2].is_nan(), nan);
        if !nan {
            assert_eq!((row[0], row[2]), (0.0, 0.0));
        }
    }
}

#[test]
fn a_log_can_name_a_rescore_by_its_position() {
    let shard = shard().0;
    let rescore =
        format!(r#","rescore":{{"window_size":10,"query":{{"rescore_query":{MODEL_M}}}}}"#);
    let hits = log_search(
        &shard,
        r#"{"match_all":{}}"#,
        r#"{"name":"r","rescore_index":0}"#,
        &rescore,
    )
    .expect("searches");
    assert_eq!(logged(&hits).logs[0].features, ["a", "b", "c"]);
}

#[test]
fn a_logged_text_feature_scores_as_the_same_query_does() {
    let shard = shard().0;
    let plain = log_search(&shard, r#"{"term":{"x0":"w1"}}"#, "[]", "").expect("plain");
    let want = plain.hits[0].score.expect("scored");
    let doc = plain.hits[0].doc;
    let spec = r#"{"name":"l","named_query":"q"}"#;
    let query =
        r#"{"bool":{"filter":[{"sltr":{"_name":"q","featureset":"fs_bm25"}},{"match_all":{}}]}}"#;
    let hits = log_search(&shard, query, spec, "").expect("searches");
    let all = logged(&hits);
    assert_eq!(all.logs[0].rows[&doc][0], want);
}

#[test]
fn a_log_that_names_nothing_usable_is_refused() {
    let shard = shard().0;
    let plain_sltr = bool_with("filter");
    let cases = [
        (
            r#"{"match_all":{}}"#.to_owned(),
            r#"{"name":"l","named_query":"q"}"#,
            "",
        ),
        (plain_sltr, r#"{"name":"l","named_query":"other"}"#, ""),
        (
            r#"{"match_all":{}}"#.to_owned(),
            r#"{"name":"l","rescore_index":0}"#,
            "",
        ),
    ];
    for (query, spec, rescore) in cases {
        let (status, text) = refusal(log_search(&shard, &query, spec, rescore));
        assert_eq!(status, 400, "{spec}: {text}");
    }
    let rescore =
        r#","rescore":{"window_size":10,"query":{"rescore_query":{"prefix":{"x0":"w"}}}}"#;
    let (status, text) = refusal(log_search(
        &shard,
        r#"{"match_all":{}}"#,
        r#"{"name":"l","rescore_index":0}"#,
        rescore,
    ));
    assert_eq!(status, 400);
    assert!(text.contains("is not an [sltr] query"), "{text}");
    let (_, text) = refusal(log_search(
        &shard,
        &bool_with("filter"),
        r#"{"name":"l","named_query":"other"}"#,
        "",
    ));
    assert!(text.contains("No query named [other] found"), "{text}");
    let (_, text) = refusal(log_search(
        &shard,
        r#"{"match_all":{}}"#,
        r#"{"name":"l","rescore_index":0}"#,
        "",
    ));
    assert!(text.contains("No rescore at [rescore_index] [0]"), "{text}");
}

#[test]
fn the_log_is_written_as_the_plugin_writes_it() {
    let logged = LtrLogged {
        logs: vec![
            LogRows {
                name: "one".to_owned(),
                features: vec!["x".to_owned(), "y\"".to_owned()],
                rows: [(7, vec![2.0, f32::NAN]), (8, vec![0.5, 1.0])].into(),
            },
            LogRows {
                name: "two".to_owned(),
                features: vec!["z".to_owned()],
                rows: [(7, vec![-1.5])].into(),
            },
        ],
    };
    let text = |doc| {
        let mut out = Vec::new();
        write(&mut out, &logged, doc).expect("writes");
        String::from_utf8(out).expect("utf8")
    };
    assert_eq!(
        text(7),
        r#""_ltrlog":[{"one":[{"name":"x","value":2.0},{"name":"y\""}]},{"two":[{"name":"z","value":-1.5}]}]"#
    );
    // a log with no row for the hit is left out, and the first written is not preceded by a comma
    assert_eq!(
        text(8),
        r#""_ltrlog":[{"one":[{"name":"x","value":0.5},{"name":"y\"","value":1.0}]}]"#
    );
    assert_eq!(text(9), r#""_ltrlog":[]"#);
}
