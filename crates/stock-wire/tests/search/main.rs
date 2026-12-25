//! The search shard messages against bytes stock 3.10.0's own classes wrote
//! (`fixtures/search.txt`, recorded by
//! `fixtures/stock-wire/SearchWireRecordings.java`).

use oss_stock_wire::search::{
    CanMatchResponse, ContextId, FetchSearchResult, FieldDoc, FreeContextRequest,
    FreeContextResponse, IndicesOptions, LastEmittedDoc, MissingValue, OriginalIndices,
    QueryFetchSearchResult, QueryResult, QuerySearchResult, RescoreDocIds, ScoreDoc, SearchHit,
    SearchHits, SearchSource, SearchType, ShardFetchRequest, ShardFetchSearchRequest,
    ShardSearchRequest, ShardTarget, SortField, SortValue, TopDocs, TopHits, TotalHits,
};
use oss_stock_wire::shard::{Index, ShardId};
use oss_stock_wire::{DocValueFormat, Error, GenericValue};
use oss_transport::actions::search_shard::{HitOptions, Node, Query, Source};
use oss_transport::stream::{Input, Output, TaskId};

mod built;
mod fields;
mod hit_options;

const FIXTURES: &str = include_str!("../fixtures/search.txt");

fn rows() -> Vec<(&'static str, Vec<u8>)> {
    FIXTURES
        .lines()
        .map(|line| {
            let (name, hex) = line.split_once('\t').expect("name<TAB>hex");
            let bytes = hex
                .as_bytes()
                .chunks(2)
                .map(|pair| {
                    u8::from_str_radix(std::str::from_utf8(pair).expect("ascii"), 16).expect("hex")
                })
                .collect();
            (name, bytes)
        })
        .collect()
}

pub(crate) fn row(name: &str) -> Vec<u8> {
    rows()
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("no row {name}"))
        .1
}

pub(crate) fn encode(f: impl FnOnce(&mut Output<'_>) -> Result<(), Error>) -> Vec<u8> {
    let mut buf = Vec::new();
    f(&mut Output::new(&mut buf, 1 << 20)).expect("encodes");
    buf
}

macro_rules! codec {
    ($bytes:expr, $read:path, $write:ident) => {{
        let mut input = Input::new($bytes);
        let value = $read(&mut input)?;
        input.finish("a message")?;
        Ok(encode(|out| value.$write(out)))
    }};
}

/// Decodes a row by its message type, and re-encodes it.
fn round_trip(name: &str, bytes: &[u8]) -> Result<Vec<u8>, Error> {
    match name {
        n if n.starts_with("query_request") || n == "can_match_request" => {
            codec!(bytes, ShardSearchRequest::read, write)
        }
        n if n.starts_with("fetch_request") => codec!(bytes, ShardFetchSearchRequest::read, write),
        "fetch_scroll_request" => codec!(bytes, ShardFetchRequest::read, write),
        "free_context_request" => codec!(bytes, FreeContextRequest::read, write),
        "free_context_scroll_request" => codec!(bytes, FreeContextRequest::read_scroll, write),
        n if n.starts_with("free_context_response") => {
            codec!(bytes, FreeContextResponse::read, write)
        }
        n if n.starts_with("can_match_response") => codec!(bytes, CanMatchResponse::read, write),
        n if n.starts_with("query_result") => codec!(bytes, QuerySearchResult::read, write),
        n if n.starts_with("fetch_result") => codec!(bytes, FetchSearchResult::read, write),
        "query_fetch_result" => codec!(bytes, QueryFetchSearchResult::read, write),
        other => panic!("no message type for {other}"),
    }
}

/// The rows a Rust node refuses, each with what it names.
fn refusal(name: &str) -> Option<Error> {
    match name {
        "query_request_match" => Some(Error::unsupported("a query", "match")),
        "query_request_script_sort" => {
            Some(Error::unsupported("a search source part", "sort [_script]"))
        }
        "query_request_nested_sort" => {
            Some(Error::unsupported("a search source part", "sort nested"))
        }
        "query_request_highlight_options" => Some(Error::unsupported(
            "a search source part",
            "highlight options",
        )),
        _ => None,
    }
}

#[test]
fn every_recording_decodes_and_re_encodes_to_the_same_bytes() {
    let rows = rows();
    assert_eq!(rows.len(), 27);
    for (name, bytes) in rows {
        match refusal(name) {
            Some(expected) => assert_eq!(round_trip(name, &bytes).unwrap_err(), expected, "{name}"),
            None => assert_eq!(round_trip(name, &bytes).unwrap(), bytes, "{name}"),
        }
    }
}

#[test]
fn no_prefix_or_byte_change_panics() {
    for (name, bytes) in rows() {
        for end in 0..bytes.len() {
            assert!(
                round_trip(name, &bytes[..end]).is_err(),
                "{name} prefix {end}"
            );
        }
        for at in 0..bytes.len().min(64) {
            for flip in 1..=255_u8 {
                let mut changed = bytes.clone();
                changed[at] ^= flip;
                let _ = round_trip(name, &changed);
            }
        }
    }
}

pub(crate) fn parent() -> TaskId {
    TaskId {
        task: Some(("node-1".into(), 7)),
    }
}

pub(crate) fn shard() -> ShardId {
    ShardId {
        index: Index {
            name: "logs".into(),
            uuid: "uuid-1".into(),
        },
        id: 2,
    }
}

pub(crate) fn original() -> OriginalIndices {
    OriginalIndices {
        indices: vec!["logs".into()],
        options: IndicesOptions::LENIENT_EXPAND_OPEN,
    }
}

pub(crate) fn context(id: i64) -> ContextId {
    ContextId {
        session: "session-a".into(),
        id,
    }
}

pub(crate) fn sort_fields() -> Vec<SortField> {
    vec![
        SortField {
            field: Some("ts".into()),
            sort_type: 5,
            missing: MissingValue::Value(GenericValue::Long(i64::MIN)),
            reverse: true,
        },
        SortField {
            field: Some("name".into()),
            sort_type: 2,
            missing: MissingValue::StringLast,
            reverse: false,
        },
    ]
}
