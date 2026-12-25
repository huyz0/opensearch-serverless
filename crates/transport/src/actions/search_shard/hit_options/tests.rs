//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::write::{mode_ordinal, scanner_ordinal};
use super::*;
use crate::actions::search_shard::query::{HIT_ITEMS, Limits};
use crate::stream::Output;

fn budget() -> Budget {
    Budget::new(Limits {
        depth: 16,
        clauses: 1_024,
    })
}

/// A highlight with `fields` fields, each given `field` option bytes, after
/// top-level options that are all absent.
fn highlight_bytes(fields: u8, field: &[u8]) -> Vec<u8> {
    let mut bytes = absent_options();
    bytes.extend_from_slice(&[0, 0, fields]);
    for _ in 0..fields {
        bytes.extend_from_slice(field);
        string(&mut bytes, "f");
        bytes.extend_from_slice(&[0, 0]);
    }
    bytes
}

/// The 19 option bytes of an `AbstractHighlighterBuilder` with nothing set.
fn absent_options() -> Vec<u8> {
    let mut bytes = vec![0; 8];
    bytes.extend_from_slice(&[2, 2]);
    bytes.extend_from_slice(&[0; 7]);
    bytes.extend_from_slice(&[2, 0]);
    bytes
}

fn string(bytes: &mut Vec<u8>, text: &str) {
    bytes.push(u8::try_from(text.len()).unwrap());
    bytes.extend_from_slice(text.as_bytes());
}

fn sorts_of(bytes: &[u8]) -> Result<Vec<Sort>, Refusal> {
    sorts(&mut Input::new(bytes), &mut budget())
}

/// A one-sort list of `field_sort` on "f", with `rest` after the field.
fn field_sort_bytes(rest: &[u8]) -> Vec<u8> {
    let mut bytes = vec![1];
    string(&mut bytes, "field_sort");
    string(&mut bytes, "f");
    bytes.extend_from_slice(rest);
    bytes
}

#[test]
fn a_sort_not_ported_is_refused_by_name() {
    for (name, refused) in [
        ("_geo_distance", "sort [_geo_distance]"),
        ("_script", "sort [_script]"),
        ("_shard_doc", "sort [_shard_doc]"),
        ("_other", "sort of an unknown kind"),
    ] {
        let mut bytes = vec![1];
        string(&mut bytes, name);
        bytes.extend_from_slice(&[0; 8]);
        assert_eq!(
            sorts_of(&bytes),
            Err(Refusal::Unsupported(refused)),
            "{name}"
        );
    }
    assert_eq!(
        sorts_of(&field_sort_bytes(&[1])),
        Err(Refusal::Unsupported("sort nested_filter"))
    );
    assert_eq!(
        sorts_of(&field_sort_bytes(&[0, 1])),
        Err(Refusal::Unsupported("sort nested_path"))
    );
    // No filter, no path, no missing, no order or mode, no unmapped type,
    // then a nested sort.
    assert_eq!(
        sorts_of(&field_sort_bytes(&[0, 0, 0xFF, 0, 0, 0, 1])),
        Err(Refusal::Unsupported("sort nested"))
    );
}

#[test]
fn each_enum_reads_its_ordinals_and_refuses_the_next() {
    let modes = [
        SortMode::Min,
        SortMode::Max,
        SortMode::Sum,
        SortMode::Avg,
        SortMode::Median,
    ];
    for (ordinal, mode) in modes.into_iter().enumerate() {
        let ordinal = u8::try_from(ordinal).unwrap();
        let read = sorts_of(&field_sort_bytes(&[0, 0, 0xFF, 1, 1, 1, ordinal, 0, 0, 0]));
        let Ok(sorts) = read else {
            panic!("mode {ordinal}: {read:?}");
        };
        assert!(
            matches!(&sorts[..], [Sort::Field(sort)] if sort.mode == Some(mode)
            && sort.order == Some(SortOrder::Desc))
        );
        assert_eq!(mode_ordinal(mode), ordinal);
    }
    assert!(sorts_of(&field_sort_bytes(&[0, 0, 0xFF, 1, 1, 1, 5, 0, 0, 0])).is_err());
    assert!(sorts_of(&field_sort_bytes(&[0, 0, 0xFF, 1, 2])).is_err());
    let mut score = vec![1];
    string(&mut score, "_score");
    score.push(0);
    assert_eq!(sorts_of(&score), Ok(vec![Sort::Score(SortOrder::Asc)]));
    for (ordinal, scanner) in [
        BoundaryScanner::Chars,
        BoundaryScanner::Word,
        BoundaryScanner::Sentence,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(usize::from(scanner_ordinal(scanner)), ordinal);
    }
}

#[test]
fn stored_fields_are_a_generic_list_of_strings() {
    let read = |bytes: &[u8]| stored_fields(&mut Input::new(bytes), &mut budget());
    assert_eq!(read(&[0]), Ok(StoredFields { fields: None }));
    assert_eq!(
        read(&[1, 7, 1, 0, 1, b'a']),
        Ok(StoredFields {
            fields: Some(vec!["a".into()])
        })
    );
    assert!(read(&[1, 8, 0]).is_err());
    assert!(read(&[1, 7, 1, 1, 0, 0, 0, 5]).is_err());
}

#[test]
fn an_optional_boolean_is_0_1_or_2() {
    for (byte, value) in [(0_u8, Some(false)), (1, Some(true)), (2, None)] {
        assert_eq!(optional_bool(&mut Input::new(&[byte]), "b"), Ok(value));
    }
    assert!(optional_bool(&mut Input::new(&[3]), "b").is_err());
}

#[test]
fn a_part_is_refused_by_name_unless_it_is_read() {
    let read = |bytes: &[u8], wide: bool| {
        part(
            &mut Input::new(bytes),
            wide,
            "docvalue_fields",
            &mut budget(),
            docvalue_fields,
        )
    };
    assert_eq!(read(&[0], false), Ok(None));
    assert_eq!(
        read(&[1, 0], false),
        Err(Refusal::Unsupported("docvalue_fields"))
    );
    assert_eq!(read(&[1, 0], true), Ok(Some(Vec::new())));
}

#[test]
fn highlighter_options_are_refused_by_name() {
    // Sixteen absent options, then `options` present.
    let mut bytes = vec![0; 2];
    bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0]);
    bytes.push(1);
    assert_eq!(
        highlight(&mut Input::new(&bytes), &mut budget()),
        Err(Refusal::Unsupported("highlight options"))
    );
}

#[test]
fn a_reservation_stops_at_the_cap() {
    assert_eq!(preallocated::<u64>(3).capacity(), 3);
    assert_eq!(preallocated::<u64>(1 << 20).capacity(), PREALLOC);
}

#[test]
fn highlight_enums_refuse_an_ordinal_past_the_enum() {
    let read = |bytes: &[u8]| highlight(&mut Input::new(bytes), &mut budget());
    assert!(read(&highlight_bytes(0, &[])).is_ok());
    // order (the eighth flag) set to 2, then boundary_scanner set to 3.
    let mut order = absent_options();
    order.splice(7..8, [1, 2]);
    order.extend_from_slice(&[0, 0, 0]);
    assert!(read(&order).is_err());
    order.splice(7..9, [1, 1]);
    assert_eq!(
        read(&order).unwrap().options.order,
        Some(HighlightOrder::Score)
    );
    let mut scanner = absent_options();
    scanner.splice(10..11, [1, 3]);
    scanner.extend_from_slice(&[0, 0, 0]);
    assert!(read(&scanner).is_err());
}

#[test]
fn a_highlight_query_spends_the_search_budget() {
    // Each field holds a match_all highlight query.
    let mut field = vec![0; 6];
    field.push(1);
    string(&mut field, "match_all");
    field.extend_from_slice(&[0x3f, 0x80, 0, 0, 0]);
    field.extend_from_slice(&absent_options()[7..]);
    let bytes = highlight_bytes(3, &field);
    let mut room = Budget::new(Limits {
        depth: 16,
        clauses: 3,
    });
    assert!(highlight(&mut Input::new(&bytes), &mut room).is_ok());
    let mut short = Budget::new(Limits {
        depth: 16,
        clauses: 2,
    });
    assert_eq!(
        highlight(&mut Input::new(&bytes), &mut short),
        Err(Refusal::TooLarge("query clauses"))
    );
}

#[test]
fn hit_shaping_items_stop_at_the_cap() {
    let items = u32::try_from(HIT_ITEMS).unwrap();
    let docvalues = |count: u32| {
        let mut bytes = Vec::new();
        let mut rest = count;
        while rest >= 0x80 {
            bytes.push(u8::try_from(rest & 0x7f).unwrap() | 0x80);
            rest >>= 7;
        }
        bytes.push(u8::try_from(rest).unwrap());
        for _ in 0..count {
            bytes.extend_from_slice(&[1, b'f', 0]);
        }
        bytes
    };
    let mut room = budget();
    assert!(docvalue_fields(&mut Input::new(&docvalues(items)), &mut room).is_ok());
    assert_eq!(
        stored_fields(&mut Input::new(&[1, 7, 1, 0, 1, b'a']), &mut room),
        Err(Refusal::TooLarge(
            "sort, highlight, stored and docvalue items"
        ))
    );
    assert_eq!(
        docvalue_fields(&mut Input::new(&docvalues(items + 1)), &mut budget()),
        Err(Refusal::TooLarge(
            "sort, highlight, stored and docvalue items"
        ))
    );
    // Tags spend items too.
    let mut tags = vec![1, 2, 0, 0];
    tags.extend_from_slice(&absent_options()[1..]);
    tags.extend_from_slice(&[0, 0, 0]);
    let mut one = budget();
    one.items(HIT_ITEMS - 1).unwrap();
    assert_eq!(
        highlight(&mut Input::new(&tags), &mut one),
        Err(Refusal::TooLarge(
            "sort, highlight, stored and docvalue items"
        ))
    );
    assert!(highlight(&mut Input::new(&tags), &mut budget()).is_ok());
}

fn every_option(order: HighlightOrder, scanner: BoundaryScanner, query: bool) -> HighlightOptions {
    HighlightOptions {
        pre_tags: Some(vec!["<b>".into(), "<i>".into()]),
        post_tags: Some(Vec::new()),
        fragment_size: Some(7),
        number_of_fragments: Some(9),
        highlighter_type: Some("plain".into()),
        fragmenter: Some("simple".into()),
        query: query.then(|| {
            Box::new(Node {
                query: query::Query::MatchAll,
                boost: 2.0,
                name: None,
            })
        }),
        order: Some(order),
        highlight_filter: Some(false),
        force_source: Some(true),
        boundary_scanner: Some(scanner),
        boundary_max_scan: Some(11),
        boundary_chars: Some(",".into()),
        boundary_scanner_locale: Some("fr".into()),
        no_match_size: Some(13),
        phrase_limit: Some(15),
        require_field_match: Some(true),
        max_analyzer_offset: Some(17),
    }
}

#[test]
fn every_part_written_here_reads_back() {
    let sort = |missing: Value, order: SortOrder, mode: SortMode| {
        Sort::Field(FieldSort {
            field: "f".into(),
            missing,
            order: Some(order),
            mode: Some(mode),
            unmapped_type: Some("long".into()),
            numeric_type: Some("double".into()),
        })
    };
    let options = HitOptions {
        docvalue_fields: Some(vec![FieldAndFormat {
            field: "d".into(),
            format: Some("x".into()),
        }]),
        stored_fields: Some(StoredFields {
            fields: Some(Vec::new()),
        }),
        highlight: Some(Highlight {
            options: every_option(HighlightOrder::None, BoundaryScanner::Chars, true),
            encoder: None,
            explicit_field_order: false,
            fields: vec![HighlightField {
                options: every_option(HighlightOrder::Score, BoundaryScanner::Word, false),
                name: "h".into(),
                fragment_offset: 4,
                matched_fields: Some(vec!["m".into()]),
            }],
        }),
        sort: Some(vec![
            sort(Value::Long(-3), SortOrder::Desc, SortMode::Sum),
            sort(Value::Float(1.5), SortOrder::Asc, SortMode::Avg),
            sort(Value::Bool(true), SortOrder::Desc, SortMode::Min),
            sort(Value::Str("_last".into()), SortOrder::Asc, SortMode::Median),
            Sort::Score(SortOrder::Desc),
            Sort::Score(SortOrder::Asc),
        ]),
    };
    let source = crate::actions::search_shard::Source {
        query: None,
        from: -1,
        size: -1,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    };
    let mut bytes = Vec::new();
    source
        .write_with(&options, &mut Output::new(&mut bytes, 1 << 16))
        .unwrap();
    let mut input = Input::new(&bytes);
    let bounds = crate::actions::search_shard::Bounds::DEFAULT;
    let read = crate::actions::search_shard::Source::read_with(&mut input, &bounds).unwrap();
    input.finish("a source").unwrap();
    assert_eq!(read, (source, options));
}
