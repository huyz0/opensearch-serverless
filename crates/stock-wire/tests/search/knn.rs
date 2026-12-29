//! The k-NN plugin's `knn` and `script_score` queries in the shard
//! requests a 3.10.0 Java coordinator sent (`fixtures/search-shard/
//! java-knn-requests-3.10.0.txt`, taken by the stock rig's recorder with
//! the bundle distribution; the searches are listed in
//! docs/specs/stock-vector-queries/SPEC.md).

use oss_transport::actions::search_shard::{Generic, Knn, ScriptScore};

use super::*;

const RECORDED: &str =
    include_str!("../../../../fixtures/search-shard/java-knn-requests-3.10.0.txt");

/// The query of the recorded request `name`, read whole and written back.
fn query(name: &str) -> Node {
    let hex = RECORDED
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .unwrap_or_else(|| panic!("no request {name}"));
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect();
    let mut input = Input::new(&bytes);
    let request = ShardSearchRequest::read(&mut input).unwrap_or_else(|e| panic!("{name}: {e}"));
    input.finish("a request").unwrap();
    assert_eq!(encode(|o| request.write(o)), bytes, "{name}: re-encodes");
    request
        .source
        .expect("a source")
        .source()
        .query
        .clone()
        .expect("a query")
}

fn knn(name: &str) -> (Knn, f32, Option<String>) {
    let node = query(name);
    match node.query {
        Query::Knn(k) => (*k, node.boost, node.name),
        other => panic!("{name}: {other:?}"),
    }
}

const VECTOR: [f32; 3] = [0.1, 0.2, 0.3];

fn plain(k: Option<i32>) -> Knn {
    Knn {
        field: "v".into(),
        vector: VECTOR.to_vec(),
        k,
        filter: None,
        ignore_unmapped: Some(false),
        max_distance: None,
        min_score: None,
        method_parameters: Vec::new(),
        rescore: None,
        expand_nested: None,
        size: None,
    }
}

fn term(field: &str, value: &str) -> Node {
    Node {
        query: Query::Term {
            field: field.into(),
            value: oss_transport::actions::search_shard::Value::Str(value.into()),
            case_insensitive: false,
        },
        boost: 1.0,
        name: None,
    }
}

#[test]
fn a_knn_query_reads_its_vector_k_and_defaults() {
    assert_eq!(knn("knn.default"), (plain(Some(3)), 1.0, None));
}

#[test]
fn a_knn_query_reads_its_filter_boost_and_name() {
    let mut want = plain(Some(4));
    want.filter = Some(Box::new(term("tag", "red")));
    assert_eq!(knn("knn.options"), (want, 2.0, Some("nn".into())));
}

#[test]
fn a_knn_query_reads_its_method_parameters_and_rescore() {
    let mut want = plain(Some(4));
    want.method_parameters = vec![("ef_search".into(), Generic::Int(50))];
    assert_eq!(knn("knn.method_parameters").0, want);
    let mut want = plain(Some(4));
    want.rescore = Some((2.0, true));
    assert_eq!(knn("knn.rescore").0, want);
}

#[test]
fn a_radial_knn_query_reads_its_bound_and_the_search_size() {
    let mut want = plain(None);
    want.max_distance = Some(0.5);
    want.size = Some(5);
    assert_eq!(knn("knn.radial_distance").0, want);
    let mut want = plain(None);
    want.min_score = Some(0.8);
    want.size = Some(5);
    assert_eq!(knn("knn.radial_score").0, want);
}

#[test]
fn a_knn_query_reads_inside_a_bool() {
    let Query::Bool { must, filter, .. } = query("knn.in_bool").query else {
        panic!("a bool");
    };
    assert!(matches!(&must[0].query, Query::Knn(k) if **k == plain(Some(3))));
    assert_eq!(filter, [term("tag", "blue")]);
}

fn script(name: &str) -> (ScriptScore, f32) {
    let node = query(name);
    match node.query {
        Query::ScriptScore(s) => (*s, node.boost),
        other => panic!("{name}: {other:?}"),
    }
}

fn knn_score(space: &str) -> Vec<(String, Generic)> {
    vec![
        ("field".into(), Generic::Str("v".into())),
        ("space_type".into(), Generic::Str(space.into())),
        (
            "query_value".into(),
            Generic::List([0.1, 0.2, 0.3].into_iter().map(Generic::Double).collect()),
        ),
    ]
}

#[test]
fn a_script_score_reads_its_query_inline_script_and_params() {
    let match_all = Node {
        query: Query::MatchAll,
        boost: 1.0,
        name: None,
    };
    assert_eq!(
        script("script.knn_score"),
        (
            ScriptScore {
                query: Box::new(match_all),
                lang: Some("knn".into()),
                source: "knn_score".into(),
                options: Vec::new(),
                params: knn_score("l2"),
                min_score: None,
            },
            1.0
        )
    );
    assert_eq!(
        script("script.knn_score_filtered"),
        (
            ScriptScore {
                query: Box::new(term("tag", "red")),
                lang: Some("knn".into()),
                source: "knn_score".into(),
                options: Vec::new(),
                params: knn_score("cosinesimil"),
                min_score: Some(0.1),
            },
            1.5
        )
    );
}

#[test]
fn a_radial_query_carries_the_search_size_not_the_shard_window() {
    // `from: 2, size: 3`: the shard collects five, the query names three.
    let mut want = plain(None);
    want.max_distance = Some(0.5);
    want.size = Some(3);
    assert_eq!(knn("knn.radial_from").0, want);
}

#[test]
fn rescore_and_ignore_unmapped_flags_read_as_java_wrote_them() {
    // `rescore: true` and `rescore: false` both cross with the factor 1.0.
    let mut want = plain(Some(4));
    want.rescore = Some((1.0, true));
    assert_eq!(knn("knn.rescore_true").0, want);
    want.rescore = Some((1.0, false));
    assert_eq!(knn("knn.rescore_false").0, want);
    let mut want = plain(Some(4));
    want.ignore_unmapped = Some(true);
    assert_eq!(knn("knn.ignore_unmapped").0, want);
}

#[test]
fn a_script_score_reads_its_boost_and_name() {
    let node = query("script.knn_score_boost");
    assert_eq!((node.boost, node.name.as_deref()), (1.5, Some("s")));
    let Query::ScriptScore(s) = node.query else {
        panic!("a script_score");
    };
    assert_eq!(s.params, knn_score("l1"));
    assert_eq!(*s.query, term("tag", "red"));
}
