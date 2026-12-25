//! A source's sort, highlight, stored and docvalue fields against the rows
//! Java wrote.

use super::*;
use oss_transport::actions::search_shard::hit_options::{
    BoundaryScanner, FieldAndFormat, FieldSort, Highlight, HighlightField, HighlightOptions,
    HighlightOrder, Sort, SortMode, SortOrder, StoredFields,
};
use oss_transport::actions::search_shard::{self, Value};

fn match_all() -> Node {
    Node {
        query: Query::MatchAll,
        boost: 1.0,
        name: None,
    }
}

fn strings(values: &[&str]) -> Option<Vec<String>> {
    Some(values.iter().map(|v| (*v).to_owned()).collect())
}

fn field_sort(field: &str) -> FieldSort {
    FieldSort {
        field: field.into(),
        missing: Value::Null,
        order: Some(SortOrder::Asc),
        mode: None,
        unmapped_type: None,
        numeric_type: None,
    }
}

/// What `hitOptions()` in the recorder sets.
fn recorded_options() -> HitOptions {
    HitOptions {
        docvalue_fields: Some(vec![
            FieldAndFormat {
                field: "ts".into(),
                format: Some("epoch_millis".into()),
            },
            FieldAndFormat {
                field: "n".into(),
                format: None,
            },
        ]),
        stored_fields: Some(StoredFields {
            fields: strings(&["a", "b"]),
        }),
        highlight: Some(Highlight {
            options: HighlightOptions {
                pre_tags: strings(&["<em>"]),
                post_tags: strings(&["</em>"]),
                fragment_size: Some(50),
                highlighter_type: Some("unified".into()),
                fragmenter: Some("span".into()),
                order: Some(HighlightOrder::Score),
                highlight_filter: Some(true),
                force_source: Some(false),
                boundary_scanner: Some(BoundaryScanner::Sentence),
                boundary_max_scan: Some(30),
                boundary_chars: Some(".!".into()),
                boundary_scanner_locale: Some("en-US".into()),
                phrase_limit: Some(64),
                require_field_match: Some(false),
                max_analyzer_offset: Some(1000),
                ..HighlightOptions::default()
            },
            encoder: Some("html".into()),
            explicit_field_order: true,
            fields: vec![
                HighlightField {
                    options: HighlightOptions {
                        number_of_fragments: Some(2),
                        ..HighlightOptions::default()
                    },
                    name: "title".into(),
                    fragment_offset: 3,
                    matched_fields: strings(&["title", "title.raw"]),
                },
                HighlightField {
                    options: HighlightOptions {
                        no_match_size: Some(80),
                        query: Some(Box::new(match_all())),
                        ..HighlightOptions::default()
                    },
                    name: "body".into(),
                    fragment_offset: -1,
                    matched_fields: None,
                },
            ],
        }),
        sort: Some(vec![
            Sort::Field(FieldSort {
                missing: Value::Str("_first".into()),
                order: Some(SortOrder::Desc),
                mode: Some(SortMode::Max),
                unmapped_type: Some("long".into()),
                numeric_type: Some("date".into()),
                ..field_sort("ts")
            }),
            Sort::Score(SortOrder::Desc),
            Sort::Field(field_sort("_doc")),
        ]),
    }
}

fn source_of(name: &str) -> SearchSource {
    let request = ShardSearchRequest::read(&mut Input::new(&row(name))).unwrap();
    request.source.unwrap()
}

fn source(size: i32, query: Option<Node>) -> Source {
    Source {
        query,
        from: -1,
        size,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    }
}

#[test]
fn every_hit_shaping_part_reads_as_java_wrote_it() {
    let read = source_of("query_request_hit_options");
    assert_eq!(read.options(), &recorded_options());
    assert_eq!(read.source().query, Some(match_all()));
}

#[test]
fn hit_options_built_here_are_the_recorded_bytes() {
    let built = SearchSource::new(&source(-1, Some(match_all())), &recorded_options()).unwrap();
    assert_eq!(built, source_of("query_request_hit_options"));

    let stored_none = HitOptions {
        stored_fields: Some(StoredFields { fields: None }),
        sort: Some(vec![
            Sort::Field(FieldSort {
                missing: Value::Int(5),
                ..field_sort("n")
            }),
            Sort::Field(FieldSort {
                missing: Value::Double(2.5),
                mode: Some(SortMode::Median),
                ..field_sort("d")
            }),
        ]),
        ..HitOptions::default()
    };
    let built = SearchSource::new(&source(-1, None), &stored_none).unwrap();
    assert_eq!(built, source_of("query_request_stored_none"));

    let sort = HitOptions {
        sort: Some(vec![Sort::Field(FieldSort {
            order: Some(SortOrder::Desc),
            ..field_sort("ts")
        })]),
        ..HitOptions::default()
    };
    let built = SearchSource::new(&source(-1, None), &sort).unwrap();
    assert_eq!(built, source_of("query_request_sort"));
}

#[test]
fn a_highlight_query_the_writer_does_not_encode_is_refused() {
    let mut options = recorded_options();
    if let Some(highlight) = options.highlight.as_mut() {
        highlight.options.query = Some(Box::new(Node {
            query: Query::Exists("f".into()),
            boost: 1.0,
            name: None,
        }));
    }
    assert_eq!(
        SearchSource::new(&source(-1, None), &options).unwrap_err(),
        Error::unsupported("a query", "a query other than match_all")
    );
}

#[test]
fn the_forwarded_search_still_refuses_what_shapes_hits() {
    // `Source::read` is the forwarded shard search's reader: it serves none
    // of these parts and names the first.
    for (name, part) in [
        ("query_request_hit_options", "docvalue_fields"),
        ("query_request_stored_none", "stored_fields"),
        ("query_request_sort", "sort"),
    ] {
        let read = source_of(name);
        assert_eq!(
            Source::read(
                &mut Input::new(read.bytes()),
                &search_shard::Bounds::DEFAULT
            ),
            Err(search_shard::Refusal::Unsupported(part)),
            "{name}"
        );
    }
}

#[test]
fn the_forwarded_search_refuses_a_highlight() {
    let options = HitOptions {
        highlight: recorded_options().highlight,
        ..HitOptions::default()
    };
    let built = SearchSource::new(&source(-1, None), &options).unwrap();
    assert_eq!(
        Source::read(
            &mut Input::new(built.bytes()),
            &search_shard::Bounds::DEFAULT
        ),
        Err(search_shard::Refusal::Unsupported("highlight"))
    );
}
