//! The k-NN queries a Java coordinator sends a shard, as recorded
//! (`fixtures/search-shard/java-knn-requests-3.10.0.txt`), as the reader runs
//! them: each converts to what the same query's REST JSON parses to.

use oss_transport::actions::search_shard::{Generic, Knn, Node, Query, ScriptScore};

use crate::search_shard_action::convert::{ConvertError, search_source};

const RECORDED: &str =
    include_str!("../../../../../fixtures/search-shard/java-knn-requests-3.10.0.txt");

fn request(name: &str) -> oss_transport::actions::search_shard::Source {
    let hex = RECORDED
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .unwrap_or_else(|| panic!("no request {name}"));
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect();
    let mut input = oss_transport::stream::Input::new(&bytes);
    let request = oss_stock_wire::search::ShardSearchRequest::read(&mut input).expect("a request");
    request.source.expect("a source").source().clone()
}

fn converted(name: &str) -> Result<oss_reader::dsl::SearchSource, ConvertError> {
    search_source(&request(name))
}

/// The query the REST body `{"query": query}` parses to.
fn rest(query: &str) -> oss_reader::dsl::Query {
    let body = format!(r#"{{"query":{query}}}"#);
    oss_reader::dsl::parse_chunks([body.as_bytes()])
        .expect("the REST body parses")
        .query
        .expect("a query")
}

fn query_of(name: &str) -> oss_reader::dsl::Query {
    converted(name)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"))
        .query
        .expect("a query")
}

#[test]
fn each_recorded_knn_query_runs_as_its_rest_form() {
    let v = r#""vector":[0.1,0.2,0.3]"#;
    for (name, json) in [
        ("knn.default", format!(r#"{{"knn":{{"v":{{{v},"k":3}}}}}}"#)),
        (
            "knn.options",
            format!(
                r#"{{"knn":{{"v":{{{v},"k":4,"filter":{{"term":{{"tag":"red"}}}},"boost":2.0,"_name":"nn"}}}}}}"#
            ),
        ),
        (
            "knn.method_parameters",
            format!(r#"{{"knn":{{"v":{{{v},"k":4,"method_parameters":{{"ef_search":50}}}}}}}}"#),
        ),
        (
            "knn.radial_distance",
            format!(r#"{{"knn":{{"v":{{{v},"max_distance":0.5}}}}}}"#),
        ),
        (
            "knn.radial_score",
            format!(r#"{{"knn":{{"v":{{{v},"min_score":0.8}}}}}}"#),
        ),
        (
            "knn.rescore",
            format!(r#"{{"knn":{{"v":{{{v},"k":4,"rescore":{{"oversample_factor":2.0}}}}}}}}"#),
        ),
        (
            "knn.in_bool",
            format!(
                r#"{{"bool":{{"must":[{{"knn":{{"v":{{{v},"k":3}}}}}}],"filter":[{{"term":{{"tag":"blue"}}}}]}}}}"#
            ),
        ),
        (
            "knn.radial_from",
            format!(r#"{{"knn":{{"v":{{{v},"max_distance":0.5}}}}}}"#),
        ),
        // `rescore: true` crosses as the factor 1.0, which is what a Java
        // data node then runs.
        (
            "knn.rescore_true",
            format!(r#"{{"knn":{{"v":{{{v},"k":4,"rescore":{{"oversample_factor":1.0}}}}}}}}"#),
        ),
        (
            "knn.rescore_false",
            format!(r#"{{"knn":{{"v":{{{v},"k":4,"rescore":false}}}}}}"#),
        ),
        (
            "knn.ignore_unmapped",
            format!(r#"{{"knn":{{"v":{{{v},"k":4,"ignore_unmapped":true}}}}}}"#),
        ),
        (
            "script.knn_score_boost",
            r#"{"script_score":{"query":{"term":{"tag":"red"}},"boost":1.5,"_name":"s","script":{"source":"knn_score","lang":"knn","params":{"field":"v","query_value":[0.1,0.2,0.3],"space_type":"l1"}}}}"#.to_owned(),
        ),
        (
            "script.knn_score",
            r#"{"script_score":{"query":{"match_all":{}},"script":{"source":"knn_score","lang":"knn","params":{"field":"v","query_value":[0.1,0.2,0.3],"space_type":"l2"}}}}"#.to_owned(),
        ),
    ] {
        assert_eq!(query_of(name), rest(&json), "{name}");
    }
}

#[test]
fn a_knn_score_with_min_score_is_refused_as_its_rest_form_is() {
    // Java runs it; the reader refuses `min_score` beside `knn_score` over
    // REST too, and the refusal names it.
    let Err(ConvertError::Parse(e)) = converted("script.knn_score_filtered") else {
        panic!("refused");
    };
    assert!(
        format!("{e:?}").contains("[min_score] beside a [knn_score] script"),
        "{e:?}"
    );
}

/// `node` converted in a recorded request's place, and the same query's
/// REST JSON, parse alike: to the same query, or to the same refusal.
fn alike(node: Node, json: &str) {
    let mut source = request("knn.default");
    source.query = Some(node);
    let body = format!(r#"{{"query":{json}}}"#);
    let rest = oss_reader::dsl::parse_chunks([body.as_bytes()]);
    match (search_source(&source), rest) {
        (Ok(a), Ok(b)) => assert_eq!(a.query, b.query, "{json}"),
        (Err(ConvertError::Parse(a)), Err(b)) => {
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "{json}")
        }
        (a, b) => panic!("{json}: converted {a:?}, REST {b:?}"),
    }
}

fn knn(edit: impl FnOnce(&mut Knn)) -> Node {
    let mut k = Knn {
        field: "v".into(),
        vector: vec![0.5, -1.25],
        k: Some(2),
        filter: None,
        ignore_unmapped: None,
        max_distance: None,
        min_score: None,
        method_parameters: Vec::new(),
        rescore: None,
        expand_nested: None,
        size: None,
    };
    edit(&mut k);
    Node {
        query: Query::Knn(Box::new(k)),
        boost: 1.0,
        name: None,
    }
}

#[test]
fn every_knn_option_converts_as_its_rest_form() {
    let v = r#""vector":[0.5,-1.25],"k":2"#;
    alike(
        knn(|k| k.expand_nested = Some(true)),
        &format!(r#"{{"knn":{{"v":{{{v},"expand_nested_docs":true}}}}}}"#),
    );
    alike(
        knn(|k| k.expand_nested = Some(false)),
        &format!(r#"{{"knn":{{"v":{{{v},"expand_nested_docs":false}}}}}}"#),
    );
    alike(
        knn(|k| k.rescore = Some((3.0, false))),
        &format!(r#"{{"knn":{{"v":{{{v},"rescore":false}}}}}}"#),
    );
    alike(
        knn(|k| k.rescore = Some((3.0, true))),
        &format!(r#"{{"knn":{{"v":{{{v},"rescore":{{"oversample_factor":3.0}}}}}}}}"#),
    );
    alike(
        knn(|k| {
            k.method_parameters = vec![
                ("nprobes".into(), Generic::Int(7)),
                ("ef_search".into(), Generic::Int(9)),
            ]
        }),
        &format!(r#"{{"knn":{{"v":{{{v},"method_parameters":{{"nprobes":7,"ef_search":9}}}}}}}}"#),
    );
    alike(
        knn(|k| k.ignore_unmapped = Some(true)),
        &format!(r#"{{"knn":{{"v":{{{v},"ignore_unmapped":true}}}}}}"#),
    );
}

fn script(params: Vec<(String, Generic)>, options: Vec<(String, Generic)>) -> Node {
    Node {
        query: Query::ScriptScore(Box::new(ScriptScore {
            query: Box::new(Node {
                query: Query::MatchAll,
                boost: 1.0,
                name: None,
            }),
            lang: Some("expression".into()),
            source: "doc['n'].value * f".into(),
            options,
            params,
            min_score: Some(0.25),
        })),
        boost: 2.0,
        name: Some("s".into()),
    }
}

#[test]
fn script_params_of_each_kind_convert_as_their_rest_form() {
    let rest = |params: &str| {
        format!(
            r#"{{"script_score":{{"query":{{"match_all":{{}}}},"script":{{"source":"doc['n'].value * f","lang":"expression","params":{params}}},"min_score":0.25,"boost":2.0,"_name":"s"}}}}"#
        )
    };
    for (value, json) in [
        (Generic::Float(1.5), "1.5"),
        (Generic::Double(0.1), "0.1"),
        (Generic::Long(1 << 40), "1099511627776"),
        (Generic::Int(-3), "-3"),
        (Generic::Bool(true), "true"),
        (Generic::Str("x".into()), r#""x""#),
        (
            Generic::Map(vec![("a".into(), Generic::Null)]),
            r#"{"a":null}"#,
        ),
    ] {
        alike(
            script(vec![("f".into(), value)], Vec::new()),
            &rest(&format!(r#"{{"f":{json}}}"#)),
        );
    }
}

#[test]
fn script_options_are_refused_as_their_rest_form_is() {
    alike(
        script(
            Vec::new(),
            vec![(
                "content_type".into(),
                Generic::Str("application/json".into()),
            )],
        ),
        r#"{"script_score":{"query":{"match_all":{}},"script":{"source":"doc['n'].value * f","lang":"expression","options":{"content_type":"application/json"}},"min_score":0.25,"boost":2.0,"_name":"s"}}"#,
    );
}
