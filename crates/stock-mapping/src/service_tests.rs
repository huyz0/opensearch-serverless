//! Tests of the put mapping request over index metadata.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use oss_stock_cluster_state::Settings;
use oss_stock_cluster_state::metadata::parts::SplitShardsMetadata;

use super::*;

/// Index metadata as Java's cluster state holds it, with `mapping` stored.
pub(crate) fn index(
    name: &str,
    settings: &[(&str, SettingValue)],
    mapping: Option<&str>,
) -> IndexMetadata {
    let mut s = Map::new();
    for (k, v) in settings {
        s.insert((*k).to_owned(), v.clone());
    }
    let mappings = match mapping {
        None => Map::new(),
        Some(json) => single(MappingMetadata {
            type_name: "_doc".into(),
            source: CompressedXContent {
                crc32: 0,
                bytes: oss_transport::frame::deflate(json.as_bytes()),
            },
            routing_required: false,
        }),
    };
    IndexMetadata {
        name: name.into(),
        version: 5,
        mapping_version: 2,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 1,
        state: 0,
        settings: Settings(s),
        mappings,
        aliases: Map::new(),
        custom_data: Map::new(),
        in_sync_allocation_ids: Map::new(),
        rollover_infos: Map::new(),
        system: false,
        context: None,
        ingestion_paused: None,
        split_shards: SplitShardsMetadata::default(),
        primary_terms: Map::new(),
    }
}

/// The mapping text `applied` publishes, its checksum checked.
pub(crate) fn source_of(applied: &Applied) -> String {
    let m = applied.index.mappings.get("_doc").unwrap();
    let bytes = oss_transport::frame::inflate_bounded(&m.source.bytes, 1 << 20).unwrap();
    assert_eq!(m.source.crc32, crc32fast::hash(&bytes).cast_signed());
    String::from_utf8(bytes).unwrap()
}

const LIMIT: usize = 1 << 20;

#[test]
fn a_new_field_raises_both_versions_of_the_index_that_changed_only() {
    let a = index(
        "a",
        &[],
        Some(r#"{"_doc":{"properties":{"x":{"type":"long"}}}}"#),
    );
    let b = index(
        "b",
        &[],
        Some(r#"{"_doc":{"properties":{"x":{"type":"long"},"y":{"type":"keyword"}}}}"#),
    );
    let update = br#"{"_doc":{"properties":{"y":{"type":"keyword"}}}}"#;
    let applied = put_mapping(&[&a, &b], update, LIMIT).unwrap().unwrap();
    assert!(applied[0].changed);
    assert_eq!(
        (applied[0].index.version, applied[0].index.mapping_version),
        (6, 3)
    );
    assert_eq!(
        source_of(&applied[0]),
        r#"{"_doc":{"properties":{"x":{"type":"long"},"y":{"type":"keyword"}}}}"#
    );
    assert!(!applied[1].changed);
    assert_eq!(
        (applied[1].index.version, applied[1].index.mapping_version),
        (6, 2)
    );
    assert_eq!(applied[1].index.mappings, b.mappings);
}

#[test]
fn nothing_changed_publishes_nothing_and_a_first_mapping_always_changes() {
    let a = index(
        "a",
        &[],
        Some(r#"{"_doc":{"properties":{"x":{"type":"long"}}}}"#),
    );
    assert_eq!(
        put_mapping(&[&a], br#"{"properties":{"x":{"type":"long"}}}"#, LIMIT).unwrap(),
        None
    );
    let empty = index(
        "e",
        &[("index.routing_partition_size", SettingValue::Null)],
        None,
    );
    let applied = put_mapping(
        &[&empty],
        br#"{"_doc":{"_routing":{"required":true}}}"#,
        LIMIT,
    )
    .unwrap()
    .unwrap();
    assert!(applied[0].changed);
    assert!(
        applied[0]
            .index
            .mappings
            .get("_doc")
            .unwrap()
            .routing_required
    );
    assert_eq!(
        source_of(&applied[0]),
        r#"{"_doc":{"_routing":{"required":true}}}"#
    );
}

#[test]
fn an_unchanged_index_beside_a_changed_one_gets_the_bytes_java_writes() {
    let canonical = index(
        "c",
        &[],
        Some(r#"{"_doc":{"properties":{"y":{"type":"keyword"}}}}"#),
    );
    let spaced = index(
        "s",
        &[],
        Some(r#"{ "_doc" : { "properties" : { "y" : { "type" : "keyword" } } } }"#),
    );
    let fresh = index("f", &[], None);
    let update = br#"{"properties":{"y":{"type":"keyword"}}}"#;
    let applied = put_mapping(&[&canonical, &spaced, &fresh], update, LIMIT)
        .unwrap()
        .unwrap();
    assert_eq!(applied[0].index.mappings, canonical.mappings);
    assert!(!applied[1].changed);
    assert_eq!(applied[1].index.mapping_version, spaced.mapping_version);
    assert_eq!(
        source_of(&applied[1]),
        r#"{"_doc":{"properties":{"y":{"type":"keyword"}}}}"#
    );
    assert!(applied[2].changed);
    // Alone, the spaced index changes nothing and publishes nothing.
    assert_eq!(put_mapping(&[&spaced], update, LIMIT).unwrap(), None);
}

#[test]
fn any_index_failing_fails_the_request() {
    let a = index(
        "a",
        &[],
        Some(r#"{"_doc":{"properties":{"x":{"type":"long"}}}}"#),
    );
    let b = index(
        "b",
        &[],
        Some(r#"{"_doc":{"properties":{"y":{"type":"long"}}}}"#),
    );
    let err = put_mapping(
        &[&a, &b],
        br#"{"_doc":{"properties":{"y":{"type":"keyword"}}}}"#,
        LIMIT,
    )
    .unwrap_err();
    assert_eq!(
        err.message,
        "mapper [y] cannot be changed from type [long] to [keyword]"
    );
    let limited = index(
        "l",
        &[(
            "index.mapping.total_fields.limit",
            SettingValue::String("1".into()),
        )],
        Some(r#"{"_doc":{"properties":{"x":{"type":"long"}}}}"#),
    );
    let err = put_mapping(
        &[&a, &limited],
        br#"{"properties":{"z":{"type":"long"}}}"#,
        LIMIT,
    )
    .unwrap_err();
    assert_eq!(err.message, "Limit of total fields [1] has been exceeded");
}

#[test]
fn settings_lists_reach_the_context() {
    let sorted = index(
        "s",
        &[("index.sort.field", SettingValue::List(vec!["n.x".into()]))],
        None,
    );
    let err = put_mapping(
        &[&sorted],
        br#"{"properties":{"n":{"type":"nested","properties":{"x":{"type":"long"}}}}}"#,
        LIMIT,
    )
    .unwrap_err();
    assert!(
        err.message
            .starts_with("index sorting on nested fields is not supported"),
        "{err}"
    );
}

#[test]
fn a_bad_existing_mapping_or_source_is_named() {
    let broken = index(
        "b",
        &[],
        Some(r#"{"_doc":{"properties":{"x":{"type":"long","bogus":1}}}}"#),
    );
    let err = put_mapping(&[&broken], b"{}", LIMIT).unwrap_err();
    assert_eq!(
        err.message,
        "the Rust cluster manager does not merge mappings with an index mapping it cannot recover as Java does \
         ([b]: MapperParsingException: unknown parameter [bogus] on mapper [x] of type [long]) yet"
    );
    assert_eq!(err.kind, Kind::Unsupported);
    let not_json = MappingMetadata {
        type_name: "_doc".into(),
        source: CompressedXContent {
            crc32: 0,
            bytes: oss_transport::frame::deflate(b"{"),
        },
        routing_required: false,
    };
    let mut garbled = index("g", &[], None);
    garbled.mappings = single(not_json);
    assert_eq!(
        put_mapping(&[&garbled], b"{}", LIMIT).unwrap_err().kind,
        Kind::Unsupported
    );
    let refused = index(
        "r",
        &[],
        Some(r#"{"_doc":{"properties":{"g":{"type":"geo_point"}}}}"#),
    );
    let refusal = put_mapping(&[&refused], b"{}", LIMIT).unwrap_err();
    assert_eq!(refusal.kind, Kind::Unsupported);
    assert!(
        refusal.message.contains("[geo_point]") && !refusal.message.contains("recover"),
        "{refusal}"
    );
    let a = index("a", &[], Some(r#"{"_doc":{}}"#));
    assert_eq!(
        put_mapping(&[&a], b"{", LIMIT).unwrap_err().to_string(),
        "OpenSearchParseException: Failed to parse content to map"
    );
    assert_eq!(
        put_mapping(&[&a], b"{}", 3).unwrap_err().kind,
        Kind::Unsupported
    );
    assert_eq!(
        put_mapping(&[&a], b"{\"_doc\":{}}", 3).unwrap_err().kind,
        Kind::Unsupported
    );
    // Nesting: `{"_doc":{"_meta":{"a":...}}}` as deep as allowed, and one
    // past it; brackets in strings, escaped quotes among them, do not count.
    let nested = |depth: usize, before: &str| {
        format!(
            r#"{{"_doc":{{"_meta":{{"s":"{before}",{}"z":1{}}}}}}}"#,
            r#""a":{"#.repeat(depth - 3),
            "}".repeat(depth - 3)
        )
    };
    assert!(put_mapping(&[&a], nested(64, "").as_bytes(), LIMIT).is_ok());
    let deep = put_mapping(&[&a], nested(65, "").as_bytes(), LIMIT).unwrap_err();
    assert!(deep.message.contains("nesting bounds"), "{deep}");
    let brackets = format!(r#"\"{}\\\"{}"#, "[".repeat(70), "{".repeat(70));
    assert!(put_mapping(&[&a], nested(64, &brackets).as_bytes(), LIMIT).is_ok());
    let after_string = format!(r#"["x",{}{}]"#, "[".repeat(65), "]".repeat(65));
    let deep = put_mapping(&[&a], after_string.as_bytes(), LIMIT).unwrap_err();
    assert!(deep.message.contains("nesting bounds"), "{deep}");
    // Sizes: the update and the merged mapping may be as long as the bound.
    let exact = br#"{"_doc":{"properties":{"x":{"type":"long"}}}}"#;
    let merged = put_mapping(&[&a], exact, exact.len()).unwrap().unwrap();
    assert_eq!(source_of(&merged[0]).len(), exact.len());
    let unwrapped = br#"{"properties":{"xy":{"type":"long"}}}"#;
    let e = put_mapping(&[&a], unwrapped, unwrapped.len() - 1).unwrap_err();
    assert!(e.message.contains("a mapping update of"), "{e}");
    let e = put_mapping(&[&a], unwrapped, unwrapped.len()).unwrap_err();
    assert!(e.message.contains("a merged mapping of"), "{e}");
    // The JSON reader's own size bound, past `max_source_bytes`.
    let mut huge = br#"{"_doc":{}}"#.to_vec();
    huge.resize(oss_doc::mapping::json::MAX_MAPPING_BYTES, b' ');
    assert!(put_mapping(&[&a], &huge, usize::MAX).is_ok());
    huge.push(b' ');
    let e = put_mapping(&[&a], &huge, usize::MAX).unwrap_err();
    assert!(e.message.contains("size or nesting bounds"), "{e}");
    let refused_settings = index(
        "d",
        &[(
            "index.derived_source.enabled",
            SettingValue::String("true".into()),
        )],
        None,
    );
    assert_eq!(
        put_mapping(&[&refused_settings], b"{}", LIMIT)
            .unwrap_err()
            .kind,
        Kind::Unsupported
    );
}

#[test]
fn wide_mappings_merge_in_linear_time() {
    // A quadratic parse or merge (a name search per child) takes about a
    // minute here; the linear one about two seconds, in a debug build.
    let n = 60_000;
    let props: Vec<String> = (0..n)
        .map(|i| format!(r#""f{i}":{{"type":"long"}}"#))
        .collect();
    let existing = format!(r#"{{"_doc":{{"properties":{{{}}}}}}}"#, props.join(","));
    let wide = index(
        "w",
        &[(
            "index.mapping.total_fields.limit",
            SettingValue::String("100000".into()),
        )],
        Some(&existing),
    );
    let update = format!(
        r#"{{"properties":{{{},"new":{{"type":"keyword"}}}}}}"#,
        props.join(",")
    );
    let started = std::time::Instant::now();
    let applied = put_mapping(&[&wide], update.as_bytes(), 8 << 20)
        .unwrap()
        .unwrap();
    assert!(applied[0].changed);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}
