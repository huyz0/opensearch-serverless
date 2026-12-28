//! `query_string` with what Dashboards' query bar sends: `analyze_wildcard`,
//! `time_zone` and `_exists_`. Each expectation is the query OpenSearch
//! 3.10.0's `QueryStringQueryParser` builds for the same body. Compiled only
//! under `#[cfg(test)]`.

use lucene_analysis::Analyzer;

use crate::dsl::parse_chunks;
use crate::dsl::queries::simple_string_build_tests::show;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, to_lucene};
use crate::mapping::Mapping;

const MAPPING: &str = r#"{"properties":{"title":{"type":"text"},"tag":{"type":"keyword"},
    "bytes":{"type":"long"},"published":{"type":"date"},"status":{"type":"long"},
    "host":{"type":"keyword"}}}"#;

/// The query `query` (a search body's `query`) builds, shown.
fn built(query: &str) -> Result<String, Failure> {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: Some(1_600_000_000_000),
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let text = format!(r#"{{"query":{query}}}"#);
    let source =
        parse_chunks([text.as_bytes()]).map_err(|e| Failure::plain("refused", format!("{e:?}")))?;
    to_lucene(&source.query.expect("query"), &cx).map(|b| match b.must.as_slice() {
        // A query the search wraps, shown alone.
        [one] if b.should.is_empty() && b.filter.is_empty() && b.must_not.is_empty() => show(one),
        _ => show(&lucene_search::Clause::Boolean(Box::new(b))),
    })
}

fn qs(body: &str) -> String {
    built(&format!(r#"{{"query_string":{body}}}"#)).expect("builds")
}

fn wild(query: &str, extra: &str) -> String {
    qs(&format!(
        r#"{{"query":"{query}","fields":["title"],"analyze_wildcard":true{extra}}}"#
    ))
}

#[test]
fn an_analysed_prefix_is_split_by_the_field_s_analyzer() {
    // One token: a prefix of it, lower-cased by the analyzer.
    assert_eq!(wild("QUI*", ""), "title:qui*");
    // Several: a term each, the last a prefix, joined by the operator.
    assert_eq!(wild("quick-FO*", ""), "(title:quick title:fo*)");
    assert_eq!(
        wild("quick-fo*", r#","default_operator":"and""#),
        "(+title:quick +title:fo*)"
    );
    // No token: the clause is dropped.
    assert_eq!(wild("=*", ""), qs(r#"{"query":"=","fields":["title"]}"#));
    // Without it, the prefix is the normalised text whole.
    assert_eq!(
        qs(r#"{"query":"quick-FO*","fields":["title"]}"#),
        "title:quick-fo*"
    );
}

#[test]
fn analyze_wildcard_leaves_keywords_and_wildcards_alone() {
    let kw = |q: &str, on: bool| {
        qs(&format!(
            r#"{{"query":"{q}","fields":["tag"],"analyze_wildcard":{on}}}"#
        ))
    };
    assert_eq!(kw("Quick-FO*", true), kw("Quick-FO*", false));
    assert_eq!(
        wild("qu?ck-f*x", ""),
        qs(r#"{"query":"qu?ck-f*x","fields":["title"]}"#)
    );
}

#[test]
fn discover_s_query_bar_is_served() {
    for query in ["status AND 404", "host:www* AND bytes:>1000"] {
        let body = format!(
            r#"{{"bool":{{"must":[{{"query_string":{{"query":"{query}","analyze_wildcard":true,"time_zone":"Europe/Paris"}}}}]}}}}"#
        );
        assert!(built(&body).is_ok(), "{query}: {:?}", built(&body));
        let body = format!(
            r#"{{"query_string":{{"query":"{query}","default_field":"*","analyze_wildcard":true,"time_zone":"Europe/Paris"}}}}"#
        );
        assert!(built(&body).is_ok(), "{query}: {:?}", built(&body));
    }
    assert_eq!(
        qs(r#"{"query":"host:www* AND bytes:>1000","analyze_wildcard":true}"#),
        qs(r#"{"query":"host:www* AND bytes:>1000"}"#)
    );
}

/// The `range` query over `published` with `bounds` and `zone`, shown.
fn date_range(bounds: &str, zone: &str) -> String {
    built(&format!(
        r#"{{"range":{{"published":{{{bounds},"time_zone":"{zone}"}}}}}}"#
    ))
    .expect("range")
}

#[test]
fn a_time_zone_reads_date_ranges_and_date_words_in_it() {
    for zone in ["+01:00", "Europe/Paris"] {
        let z = |q: &str| qs(&format!(r#"{{"query":"{q}","time_zone":"{zone}"}}"#));
        assert_eq!(
            z("published:[2020-01-01 TO 2020-02-01]"),
            date_range(r#""gte":"2020-01-01","lte":"2020-02-01""#, zone)
        );
        assert_eq!(
            z("published:>=2020-01-01"),
            date_range(r#""gte":"2020-01-01""#, zone)
        );
        // A word on a date field is the range of that word in the zone.
        assert_eq!(
            z("published:2020-01-01"),
            date_range(r#""gte":"2020-01-01","lte":"2020-01-01""#, zone)
        );
        assert_ne!(
            z("published:2020-01-01"),
            qs(r#"{"query":"published:2020-01-01"}"#)
        );
        // A number range ignores it, and so do words that are not dates: on
        // another field, quoted, or of one character (`queryText.length() > 1`).
        assert_eq!(z("bytes:[1 TO 5]"), qs(r#"{"query":"bytes:[1 TO 5]"}"#));
        for word in [
            "title:quick",
            "bytes:5",
            r#"published:\"2020-01-01\""#,
            "published:5",
        ] {
            let plain = qs(&format!(r#"{{"query":"{word}"}}"#));
            assert_eq!(z(word), plain, "{word}");
        }
    }
}

#[test]
fn a_zone_the_range_query_refuses_is_refused() {
    let f =
        built(r#"{"query_string":{"query":"x","time_zone":"Mars/Base"}}"#).expect_err("refused");
    assert!(
        f.reason.contains("[query_string] [time_zone] [Mars/Base]"),
        "{}",
        f.reason
    );
    // Java analyses a wildcard only with an explicit analyzer.
    let f =
        built(r#"{"query_string":{"query":"x","analyzer":"standard","analyze_wildcard":true}}"#)
            .expect_err("refused");
    assert!(
        f.reason.contains("is not supported by this node yet"),
        "{}",
        f.reason
    );
}

#[test]
fn exists_field_is_an_exists_query() {
    assert_eq!(
        qs(r#"{"query":"_exists_:title"}"#),
        built(r#"{"exists":{"field":"title"}}"#).expect("exists")
    );
    assert_eq!(
        qs(r#"{"query":"_exists_:nope"}"#),
        built(r#"{"exists":{"field":"nope"}}"#).expect("exists")
    );
}

#[test]
fn an_analysed_prefix_over_several_fields_is_a_dis_max() {
    // Discover's default, every field: each field's prefix, lenient on the
    // fields a prefix cannot read.
    let every = qs(r#"{"query":"quick-fo*","analyze_wildcard":true}"#);
    assert_eq!(
        every,
        "dm0(none|host:quick-fo*|none|none|tag:quick-fo*|(title:quick title:fo*))"
    );
    // A boost stays on its field's query.
    assert_eq!(
        qs(r#"{"query":"quick-fo*","fields":["title^2","tag"],"analyze_wildcard":true}"#),
        "dm0((title:quick title:fo*)^2|tag:quick-fo*)"
    );
    // No field gives a token: the clause is dropped, as over one field.
    assert_eq!(
        qs(r#"{"query":"=*","fields":["title","title"],"analyze_wildcard":true}"#),
        qs(r#"{"query":"=","fields":["title"]}"#)
    );
}
