//! The search pipeline engine: what a definition may hold and what its
//! processors do to a search ([search-pipelines](../../../docs/specs/search-pipelines/SPEC.md)).

use oss_reader::dsl::{Query, Recorder, SearchSource};
use oss_reader::search_pipeline::{Refused, SearchPipeline};
use oss_rest::json::{Limits, Tokenizer};

fn source(doc: &str) -> SearchSource {
    let mut rec = Recorder::new(1 << 20);
    let mut t = Tokenizer::new(Limits::default());
    t.feed(doc.as_bytes(), &mut rec).expect("feeds");
    t.finish(&mut rec).expect("finishes");
    SearchSource::parse(&rec).expect("parses")
}

fn compile(def: &str) -> Result<SearchPipeline, Refused> {
    SearchPipeline::compile(def.as_bytes())
}

fn invalid(def: &str) -> String {
    match compile(def) {
        Err(Refused::Invalid(m)) => m,
        other => panic!("expected an invalid definition, got {:?}", other.map(drop)),
    }
}

fn unsupported(def: &str) -> String {
    match compile(def) {
        Err(Refused::Unsupported(m)) => m,
        other => panic!("expected an unsupported one, got {:?}", other.map(drop)),
    }
}

const BOTH: &str = r#"{"request_processors":[{"oversample":{"sample_factor":2.0}}],
 "response_processors":[{"truncate_hits":{}}]}"#;

#[test]
fn a_definition_of_supported_processors_is_accepted() {
    compile(BOTH).expect("both");
    compile(r#"{"description":"d","version":3,"request_processors":[{"filter_query":{"tag":"t","description":"x","query":{"term":{"a":1}}}}]}"#)
        .expect("filter");
    compile(r#"{"response_processors":[{"truncate_hits":{"target_size":2,"context_prefix":"p","ignore_failure":false}}]}"#)
        .expect("truncate");
}

#[test]
fn a_bad_definition_is_invalid() {
    assert!(invalid("[]").contains("object"));
    assert!(invalid(r#"{"request_processors":{}}"#).contains("array"));
    assert!(invalid(r#"{"request_processors":[{"nope":{}}]}"#).contains("[nope]"));
    assert!(
        invalid(r#"{"request_processors":[{"oversample":{},"filter_query":{}}]}"#)
            .contains("one type")
    );
    // A response processor in the request list is no processor of that kind.
    assert!(
        invalid(r#"{"request_processors":[{"truncate_hits":{}}]}"#).contains("[truncate_hits]")
    );
    assert!(
        invalid(r#"{"request_processors":[{"oversample":{"sample_factor":0.5}}]}"#)
            .contains("sample_factor")
    );
    assert!(invalid(r#"{"request_processors":[{"oversample":{}}]}"#).contains("sample_factor"));
    assert!(
        invalid(r#"{"request_processors":[{"oversample":{"sample_factor":2,"bogus":1}}]}"#)
            .contains("[bogus]")
    );
    assert!(
        invalid(r#"{"response_processors":[{"truncate_hits":{"target_size":-1}}]}"#)
            .contains("target_size")
    );
    assert!(invalid(r#"{"request_processors":[{"filter_query":{}}]}"#).contains("query"));
    assert!(
        invalid(r#"{"request_processors":[{"filter_query":{"query":{"nonesuch":{}}}}]}"#)
            .contains("nonesuch")
    );
    assert!(invalid(r#"{"unknown_key":1}"#).contains("[unknown_key]"));
}

#[test]
fn what_opensearch_ships_and_this_node_does_not_build_is_unsupported_by_name() {
    for (def, name) in [
        (r#"{"request_processors":[{"script":{}}]}"#, "script"),
        (
            r#"{"request_processors":[{"acl_routing_search":{}}]}"#,
            "acl_routing_search",
        ),
        (
            r#"{"response_processors":[{"rename_field":{}}]}"#,
            "rename_field",
        ),
        (r#"{"response_processors":[{"collapse":{}}]}"#, "collapse"),
        (r#"{"response_processors":[{"sort":{}}]}"#, "sort"),
        (r#"{"response_processors":[{"split":{}}]}"#, "split"),
        (
            r#"{"phase_results_processors":[{"score-ranker-processor":{}}]}"#,
            "score-ranker-processor",
        ),
        (
            r#"{"request_processors":[{"oversample":{"sample_factor":2,"ignore_failure":true}}]}"#,
            "ignore_failure",
        ),
    ] {
        let m = unsupported(def);
        assert!(m.contains(name), "{m}");
        assert!(
            m.contains("oversample") && m.contains("truncate_hits") && m.contains("filter_query"),
            "{m}"
        );
    }
    compile(r#"{"phase_results_processors":[]}"#).expect("an empty list is nothing");
}

#[test]
fn oversample_then_truncate_asks_for_more_and_cuts_back() {
    let pipe = compile(BOTH).expect("compiles");
    let mut s = source(r#"{"size":3}"#);
    pipe.apply(&mut s).expect("runs");
    assert_eq!(s.size, 6);
    assert_eq!(s.response_size_cap, Some(3));
    let mut s = source("{}");
    pipe.apply(&mut s).expect("runs");
    assert_eq!((s.size, s.response_size_cap), (20, Some(10)));
}

#[test]
fn the_factor_rounds_up() {
    let pipe =
        compile(r#"{"request_processors":[{"oversample":{"sample_factor":1.5}}]}"#).expect("c");
    let mut s = source(r#"{"size":3}"#);
    pipe.apply(&mut s).expect("runs");
    assert_eq!(s.size, 5);
    assert_eq!(s.response_size_cap, None);
}

#[test]
fn truncate_hits_uses_its_own_target_and_the_smallest_wins() {
    let pipe = compile(r#"{"response_processors":[{"truncate_hits":{"target_size":2}},{"truncate_hits":{"target_size":4}}]}"#).expect("c");
    let mut s = source(r#"{"size":10}"#);
    pipe.apply(&mut s).expect("runs");
    assert_eq!((s.size, s.response_size_cap), (10, Some(2)));
}

#[test]
fn truncate_without_a_target_or_an_earlier_oversample_fails() {
    let pipe = compile(r#"{"response_processors":[{"truncate_hits":{}}]}"#).expect("c");
    let err = pipe.apply(&mut source("{}")).expect_err("fails");
    assert!(err.to_string().contains("target_size"), "{err}");
}

#[test]
fn a_context_prefix_keeps_pairs_apart() {
    let pipe = compile(
        r#"{"request_processors":[{"oversample":{"sample_factor":2,"context_prefix":"a"}}],
            "response_processors":[{"truncate_hits":{"context_prefix":"b"}}]}"#,
    )
    .expect("c");
    assert!(pipe.apply(&mut source("{}")).is_err());
    let pipe = compile(
        r#"{"request_processors":[{"oversample":{"sample_factor":2,"context_prefix":"a"}}],
            "response_processors":[{"truncate_hits":{"context_prefix":"a"}}]}"#,
    )
    .expect("c");
    let mut s = source("{}");
    pipe.apply(&mut s).expect("runs");
    assert_eq!(s.response_size_cap, Some(10));
}

#[test]
fn filter_query_narrows_a_query_and_a_search_with_none() {
    let pipe =
        compile(r#"{"request_processors":[{"filter_query":{"query":{"term":{"tag":"x"}}}}]}"#)
            .expect("c");
    let mut with = source(r#"{"query":{"match_all":{}}}"#);
    pipe.apply(&mut with).expect("runs");
    let Some(Query::Bool(b)) = &with.query else {
        panic!("{:?}", with.query)
    };
    assert_eq!((b.must.len(), b.filter.len()), (1, 1));
    assert!(matches!(b.must[0], Query::MatchAll { .. }));
    assert!(matches!(b.filter[0], Query::Term { .. }));
    let mut without = source("{}");
    pipe.apply(&mut without).expect("runs");
    let Some(Query::Bool(b)) = &without.query else {
        panic!("{:?}", without.query)
    };
    assert_eq!((b.must.len(), b.filter.len()), (0, 1));
    assert!(b.adjust_pure_negative);
    assert_eq!(b.boost, 1.0, "the wrapper does not change a score's scale");
}

#[test]
fn a_factor_of_one_is_allowed_and_a_string_factor_is_read_as_a_number() {
    let one = compile(r#"{"request_processors":[{"oversample":{"sample_factor":1.0}}]}"#)
        .expect("one is the smallest factor");
    let mut s = source(r#"{"size":3}"#);
    one.apply(&mut s).expect("runs");
    assert_eq!(s.size, 3);
    let text = compile(r#"{"request_processors":[{"oversample":{"sample_factor":"2"}}]}"#)
        .expect("a string that holds a number");
    let mut s = source(r#"{"size":3}"#);
    text.apply(&mut s).expect("runs");
    assert_eq!(s.size, 6);
    assert!(
        invalid(r#"{"request_processors":[{"oversample":{"sample_factor":"many"}}]}"#)
            .contains("sample_factor")
    );
}

#[test]
fn a_filter_over_a_hybrid_query_joins_its_own_filter() {
    use oss_reader::dsl::queries::More;
    let pipe = compile(r#"{"request_processors":[{"filter_query":{"query":{"term":{"a":1}}}}]}"#)
        .expect("compiles");
    let hybrid_filter = |s: &SearchSource| match &s.query {
        Some(Query::More(m)) => match m.as_ref() {
            More::Hybrid(h) => h.filter.clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let mut s = source(r#"{"query":{"hybrid":{"queries":[{"match_all":{}}]}}}"#);
    pipe.apply(&mut s).expect("runs");
    assert!(
        matches!(hybrid_filter(&s), Some(Query::Term { .. })),
        "{:?}",
        s.query
    );
    let mut s =
        source(r#"{"query":{"hybrid":{"queries":[{"match_all":{}}],"filter":{"term":{"b":2}}}}}"#);
    pipe.apply(&mut s).expect("runs");
    assert!(matches!(hybrid_filter(&s), Some(Query::Bool(_))));
}

fn phase(config: &str) -> Result<SearchPipeline, Refused> {
    compile(&format!(
        r#"{{"phase_results_processors":[{{"normalization-processor":{config}}}]}}"#
    ))
}

fn refusal_text(r: Result<SearchPipeline, Refused>) -> (&'static str, String) {
    match r {
        Err(Refused::Argument(m)) => ("argument", m),
        Err(Refused::Parse(m)) => ("parse", m),
        Err(Refused::Invalid(m)) => ("invalid", m),
        Err(Refused::Unsupported(m)) => ("unsupported", m),
        other => panic!("expected a refusal, got {:?}", other.map(drop)),
    }
}

#[test]
fn the_normalization_processor_sets_the_search_s_fusion() {
    use oss_reader::fusion::{Combination, Normalization};
    let pipe = phase(
        r#"{"normalization":{"technique":"l2"},"combination":{"technique":"harmonic_mean","parameters":{"weights":[0.4,0.6]}}}"#,
    )
    .expect("compiles");
    let mut s = source("{}");
    pipe.apply(&mut s).expect("runs");
    let f = s.fusion.expect("fusion set");
    assert_eq!(f.normalization, Normalization::L2);
    assert_eq!(f.combination, Combination::Harmonic);
    assert_eq!(f.weights, vec![0.4, 0.6]);
    let mut s = source("{}");
    phase("{}").expect("defaults").apply(&mut s).expect("runs");
    assert_eq!(
        s.fusion.as_ref().expect("set").combination,
        Combination::Arithmetic
    );
    compile("{}").expect("none").apply(&mut s).expect("runs");
    assert!(s.fusion.is_none(), "a pipeline without one clears it");
    phase(r#"{"combination":{"technique":"geometric_mean"}}"#).expect("geometric");
}

#[test]
fn the_normalization_processor_refuses_what_stock_refuses() {
    for (config, kind, text) in [
        (r#"{"bogus":1}"#, "parse", "[bogus]"),
        (
            r#"{"ignore_failure":true}"#,
            "unsupported",
            "ignore_failure",
        ),
        (r#"{"normalization":5}"#, "parse", "isn't a map"),
        (
            r#"{"normalization":{"technique":5}}"#,
            "parse",
            "[technique]",
        ),
        (
            r#"{"normalization":{"parameters":[]}}"#,
            "parse",
            "[parameters]",
        ),
        (
            r#"{"normalization":{"technique":"x"}}"#,
            "argument",
            "normalization technique",
        ),
        (
            r#"{"normalization":{"parameters":{"lower_bounds":[]}}}"#,
            "unsupported",
            "bounds",
        ),
        (
            r#"{"normalization":{"technique":"l2","parameters":{"lower_bounds":[]}}}"#,
            "argument",
            "unrecognized",
        ),
        (
            r#"{"combination":{"technique":"rrf"}}"#,
            "argument",
            "rrf is not supported",
        ),
        (
            r#"{"normalization":{"technique":"l2"},"combination":{"technique":"rrf"}}"#,
            "argument",
            "normalization technique l2",
        ),
        (
            r#"{"combination":{"technique":"x"}}"#,
            "argument",
            "combination technique",
        ),
        (
            r#"{"combination":{"parameters":{"k":1}}}"#,
            "argument",
            "[weights]",
        ),
        (
            r#"{"combination":{"parameters":{"weights":5}}}"#,
            "argument",
            "collection",
        ),
        (
            r#"{"combination":{"parameters":{"weights":["a"]}}}"#,
            "argument",
            "collection",
        ),
        (
            r#"{"combination":{"parameters":{"weights":[1.5,-0.5]}}}"#,
            "argument",
            "range",
        ),
        (
            r#"{"combination":{"parameters":{"weights":[0.2,0.2]}}}"#,
            "argument",
            "sum of weights",
        ),
    ] {
        let (got, m) = refusal_text(phase(config));
        assert_eq!(got, kind, "{config}: {m}");
        assert!(m.contains(text), "{config}: {m}");
    }
    for (config, ty) in [
        (r#"{"normalization":true}"#, "Boolean"),
        (r#"{"normalization":1.5}"#, "Double"),
        (r#"{"normalization":1}"#, "Integer"),
        (r#"{"normalization":"s"}"#, "String"),
        (r#"{"normalization":[]}"#, "ArrayList"),
        (r#"{"normalization":null}"#, "null"),
    ] {
        let (_, m) = refusal_text(phase(config));
        assert!(m.contains(ty), "{m}");
    }
    let (kind, m) = refusal_text(phase("[]"));
    assert_eq!(kind, "invalid", "{m}");
    for def in [
        r#"{"phase_results_processors":[5]}"#,
        r#"{"phase_results_processors":[{"normalization-processor":{},"x":{}}]}"#,
        r#"{"phase_results_processors":[{"nope":{}}]}"#,
    ] {
        assert_eq!(refusal_text(compile(def)).0, "invalid", "{def}");
    }
    let (kind, _) = refusal_text(compile(
        r#"{"phase_results_processors":[{"normalization-processor":{}},{"normalization-processor":{}}]}"#,
    ));
    assert_eq!(kind, "unsupported");
    let (kind, _) = refusal_text(compile(
        r#"{"phase_results_processors":[{"score-ranker-processor":{}}]}"#,
    ));
    assert_eq!(kind, "unsupported");
}
