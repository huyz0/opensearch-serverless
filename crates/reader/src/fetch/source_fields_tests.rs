//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::dsl::parse_chunks;

/// [`write_fields`] with the object closed, as the response closes it.
fn write_closed(out: &mut Vec<u8>, fields: &[HitField], source: &[u8]) -> io::Result<()> {
    let mut opened = false;
    write_fields(out, fields, source, &mut opened)?;
    crate::fetch::docvalue_fields::close_fields(out, opened)
}

const MAPPING: &str = r#"{"properties":{
  "title":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":5}}},
  "tag":{"type":"keyword"},
  "n":{"type":"integer"},
  "big":{"type":"long"},
  "when":{"type":"date"},
  "obj":{"properties":{"a":{"type":"keyword"},"b":{"type":"short"}}},
  "nv":{"type":"keyword","null_value":"none"},
  "geo":{"type":"geo_point"},
  "copied":{"type":"keyword","copy_to":["target"]},
  "target":{"type":"keyword"}
}}"#;

fn mapping() -> Mapping {
    Mapping::from_json(MAPPING).expect("mapping")
}

fn asked(body: &str) -> Vec<DocValueField> {
    parse_chunks([body.as_bytes()]).expect("body").fields
}

fn resolved(fields: &str) -> Result<Vec<HitField>, ShardError> {
    resolve(&asked(&format!(r#"{{"fields":{fields}}}"#)), &mapping())
}

fn written(fields: &str, source: &str) -> String {
    let hit = resolved(fields).expect("resolves");
    let mut out = Vec::new();
    write_closed(&mut out, &hit, source.as_bytes()).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

fn refusal(fields: &str) -> String {
    match resolved(fields) {
        Err(e) => e.failure.reason,
        Ok(f) => panic!("resolved {f:?}"),
    }
}

#[test]
fn names_and_patterns_resolve_over_the_mapping() {
    let names = |fields: &str| -> Vec<String> {
        let mut n: Vec<String> = resolved(fields)
            .expect("resolves")
            .into_iter()
            .map(|f| f.name)
            .collect();
        n.sort();
        n
    };
    assert_eq!(names(r#"["tag","tag","missing","_id"]"#), ["tag"]);
    assert_eq!(names(r#"["obj.*"]"#), ["obj.a", "obj.b"]);
    assert_eq!(names(r#"["title*"]"#), ["title", "title.keyword"]);
    assert_eq!(names(r#"[{"field":"n"},7]"#), ["n"]);
}

#[test]
fn a_multi_field_reads_its_parents_path() {
    let hit = resolved(r#"["title.keyword","tag"]"#).expect("resolves");
    let path = |name: &str| {
        hit.iter()
            .find(|f| f.name == name)
            .and_then(|f| f.source.as_ref())
            .map(|s| s.path.clone())
    };
    assert_eq!(path("title.keyword").as_deref(), Some("title"));
    assert_eq!(path("tag").as_deref(), Some("tag"));
}

#[test]
fn keyword_and_text_write_the_value_s_text_and_nested_arrays_flatten_breadth_first() {
    let out = written(r#"["tag"]"#, r#"{"tag":["x",["y","z"],"w",null]}"#);
    assert_eq!(
        out,
        r#",\"fields\":{"tag":["x","w","y","z"]}"#.replace('\\', "")
    );
    let out = written(
        r#"["tag"]"#,
        r#"{"tag":[1,2.5,true,-0,10000000000000000000,1e2]}"#,
    );
    assert_eq!(
        out,
        r#","fields":{"tag":["1","2.5","true","0","10000000000000000000","100.0"]}"#
    );
    assert_eq!(
        written(r#"["title"]"#, r#"{"title":"Hello \"W\""}"#),
        r#","fields":{"title":["Hello \"W\""]}"#
    );
}

#[test]
fn a_keyword_over_its_ignore_above_and_a_missing_or_null_value_add_nothing() {
    assert_eq!(
        written(r#"["title.keyword"]"#, r#"{"title":"Hello World"}"#),
        ""
    );
    assert_eq!(
        written(r#"["title.keyword"]"#, r#"{"title":"Hello"}"#),
        r#","fields":{"title.keyword":["Hello"]}"#
    );
    // Six UTF-16 units though five characters: a surrogate pair counts as two.
    assert_eq!(written(r#"["title.keyword"]"#, r#"{"title":"abcd😀"}"#), "");
    assert_eq!(
        written(r#"["title.keyword"]"#, r#"{"title":"abc😀"}"#),
        r#","fields":{"title.keyword":["abc😀"]}"#
    );
    assert_eq!(written(r#"["tag"]"#, r#"{"tag":null}"#), "");
    assert_eq!(written(r#"["tag"]"#, r#"{"other":1}"#), "");
    assert_eq!(written(r#"["tag"]"#, r#"{"tag":[]}"#), "");
}

#[test]
fn numbers_keep_their_precision_and_truncate_a_decimal_part() {
    let out = written(r#"["n","big"]"#, r#"{"n":"7","big":9007199254740993}"#);
    assert!(out.contains(r#""n":[7]"#), "{out}");
    assert!(out.contains(r#""big":[9007199254740993]"#), "{out}");
    assert_eq!(
        written(r#"["n"]"#, r#"{"n":[5.9,-5.9,"6.5",""]}"#),
        r#","fields":{"n":[5,-5,6]}"#
    );
    assert_eq!(
        written(r#"["big"]"#, r#"{"big":[1e3,"12"]}"#),
        r#","fields":{"big":[1000,12]}"#
    );
}

#[test]
fn a_date_is_written_in_the_default_format() {
    assert_eq!(
        written(
            r#"["when"]"#,
            r#"{"when":["2001-03-04","2001-03-04T05:06:07.8Z",983664000123]}"#
        ),
        r#","fields":{"when":["2001-03-04T00:00:00.000Z","2001-03-04T05:06:07.800Z","2001-03-04T00:00:00.123Z"]}"#
    );
}

#[test]
fn a_path_runs_through_objects_arrays_of_objects_and_dotted_keys() {
    let source = r#"{"obj":[{"a":"p"},{"a":["q","r"]},{"c":1},"junk"]}"#;
    assert_eq!(
        written(r#"["obj.a"]"#, source),
        r#","fields":{"obj.a":["p","q","r"]}"#
    );
    assert_eq!(
        written(r#"["obj.a"]"#, r#"{"obj.a":"flat"}"#),
        r#","fields":{"obj.a":["flat"]}"#
    );
    assert_eq!(written(r#"["obj.a"]"#, r#"{"obj":{"a":null}}"#), "");
}

#[test]
fn the_fields_object_is_in_hash_map_order_and_absent_without_a_value() {
    let out = written(
        r#"["n","obj.*","tag"]"#,
        r#"{"tag":"t","n":1,"obj":{"a":"v","b":2}}"#,
    );
    // `HashMap` order of "n", "obj.a", "obj.b", "tag".
    let mut at: Vec<usize> = ["\"n\":", "\"obj.a\":", "\"obj.b\":", "\"tag\":"]
        .iter()
        .map(|k| out.find(k).unwrap_or_else(|| panic!("{k} in {out}")))
        .collect();
    let by_name = at.clone();
    at.sort_unstable();
    let expected: Vec<&str> = {
        let names = ["n", "obj.a", "obj.b", "tag"];
        let mut order = Vec::new();
        java_hash_order(&names, &mut order);
        order
            .iter()
            .filter_map(|&i| names.get(i).copied())
            .collect()
    };
    let in_written: Vec<&str> = {
        let names = ["n", "obj.a", "obj.b", "tag"];
        let mut idx: Vec<usize> = (0..4).collect();
        idx.sort_by_key(|&i| by_name.get(i).copied());
        idx.iter().filter_map(|&i| names.get(i).copied()).collect()
    };
    assert_eq!(in_written, expected);
    assert_eq!(written(r#"["tag"]"#, "{}"), "");
}

#[test]
fn a_format_fails_as_the_mapper_fails() {
    assert_eq!(
        refusal(r#"[{"field":"tag","format":"x"}]"#),
        "Field [tag] of type [keyword] doesn't support formats."
    );
    assert_eq!(
        refusal(r#"[{"field":"n","format":"x"}]"#),
        "Field [n] of type [integer] doesn't support formats."
    );
    assert_eq!(
        refusal(r#"[{"field":"big","format":"x"}]"#),
        "Field [big] of type [long] doesn't support formats."
    );
    assert_eq!(
        refusal(r#"[{"field":"title","format":"x"}]"#),
        "Field [title] doesn't support formats."
    );
    assert!(
        refusal(r#"[{"field":"when","format":"x"}]"#).contains("not supported by this node yet")
    );
}

#[test]
fn a_geo_point_reads_as_geojson_or_wkt() {
    let source = r#"{"geo":{"lat":41.12,"lon":-71.34}}"#;
    assert_eq!(
        written(r#"["geo"]"#, source),
        r#","fields":{"geo":[{"coordinates":[-71.34,41.12],"type":"Point"}]}"#
    );
    assert_eq!(
        written(r#"[{"field":"geo","format":"wkt"}]"#, source),
        r#","fields":{"geo":["POINT (-71.34 41.12)"]}"#
    );
}

#[test]
fn a_geo_point_reads_by_the_options_of_its_mapping() {
    let m = Mapping::from_json(
        r#"{"properties":{
          "lenient":{"type":"geo_point","ignore_malformed":true},
          "strict":{"type":"geo_point","ignore_z_value":false},
          "plain":{"type":"geo_point"},
          "n":{"type":"integer","ignore_malformed":true}}}"#,
    )
    .expect("mapping");
    let hit = |fields: &str, source: &str| -> Result<String, String> {
        let r = resolve(&asked(&format!(r#"{{"fields":{fields}}}"#)), &m)
            .map_err(|e| e.failure.reason)?;
        let mut out = Vec::new();
        write_closed(&mut out, &r, source.as_bytes()).map_err(|e| e.to_string())?;
        Ok(String::from_utf8(out).expect("utf-8"))
    };
    // A point out of range is normalized, and a malformed value left out.
    assert_eq!(
        hit(r#"["lenient"]"#, r#"{"lenient":[0,91]}"#).as_deref(),
        Ok(r#","fields":{"lenient":[{"coordinates":[180.0,89.0],"type":"Point"}]}"#)
    );
    assert_eq!(
        hit(r#"["lenient"]"#, r#"{"lenient":"nope"}"#).as_deref(),
        Ok("")
    );
    // Without the option the same values fail the search.
    assert!(hit(r#"["plain"]"#, r#"{"plain":[0,91]}"#).is_err());
    assert!(hit(r#"["plain"]"#, r#"{"plain":"nope"}"#).is_err());
    assert!(hit(r#"["strict"]"#, r#"{"strict":[1,2]}"#).is_ok());
    // Another type with the option stays unserved.
    assert!(
        hit(r#"["n"]"#, r#"{"n":1}"#)
            .expect_err("refused")
            .contains("[ignore_malformed]")
    );
}

#[test]
fn what_this_node_does_not_read_is_refused() {
    for fields in [r#"["nv"]"#, r#"["target"]"#, r#"["*"]"#] {
        assert!(
            refusal(fields).contains("is not supported by this node yet"),
            "{fields}"
        );
    }
    // The field that copies reads its own path.
    assert!(resolved(r#"["copied"]"#).is_ok());
    assert!(check_alone(true).is_err());
    assert!(check_alone(false).is_ok());
}

#[test]
fn a_value_the_field_cannot_read_fails_the_write() {
    for (fields, source) in [
        (r#"["n"]"#, r#"{"n":"abc"}"#),
        (r#"["n"]"#, r#"{"n":3000000000}"#),
        (r#"["when"]"#, r#"{"when":"yesterday"}"#),
        (r#"["tag"]"#, r#"{"tag":{"a":1}}"#),
        (r#"["tag"]"#, r#"[1]"#),
    ] {
        let hit = resolved(fields).expect("resolves");
        assert!(
            write_closed(&mut Vec::new(), &hit, source.as_bytes()).is_err(),
            "{fields} {source}"
        );
    }
}

#[test]
fn a_double_and_a_float_read_from_the_source_as_the_mapper_parses_them() {
    let mapping =
        Mapping::from_json(r#"{"properties":{"d":{"type":"double"},"f":{"type":"float"}}}"#)
            .expect("mapping");
    let fields = asked(r#"{"fields":["d","f"]}"#);
    let hit = resolve(&fields, &mapping).expect("resolves");
    let write = |source: &str| {
        let mut out = Vec::new();
        write_closed(&mut out, &hit, source.as_bytes())
            .map(|()| String::from_utf8(out).expect("utf-8"))
    };
    assert_eq!(
        write(r#"{"d":[1,"2.5",1e3,""],"f":[0.1,"3"]}"#).expect("writes"),
        r#","fields":{"d":[1.0,2.5,1000.0],"f":[0.1,3.0]}"#
    );
    // Infinity and text that is not a number fail the write, as the mapper's parse fails.
    for source in [
        r#"{"d":"Infinity"}"#,
        r#"{"f":1e39}"#,
        r#"{"d":"x"}"#,
        r#"{"d":true}"#,
    ] {
        assert!(write(source).is_err(), "{source}");
    }
    let formatted = asked(r#"{"fields":[{"field":"d","format":"x"}]}"#);
    let e = resolve(&formatted, &mapping).expect_err("refused");
    assert_eq!(
        e.failure.reason,
        "Field [d] of type [double] doesn't support formats."
    );
}

#[test]
fn an_object_another_writer_opened_is_joined_not_opened_again() {
    let hit = resolved(r#"["tag"]"#).expect("resolves");
    // The slots or the LTR log opened the object first.
    let mut out = br#","fields":{"_percolator_document_slot":[0]"#.to_vec();
    let mut opened = true;
    write_fields(&mut out, &hit, br#"{"tag":"a"}"#, &mut opened).expect("writes");
    crate::fetch::docvalue_fields::close_fields(&mut out, opened).expect("closes");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        r#","fields":{"_percolator_document_slot":[0],"tag":["a"]}"#
    );
    // Nothing to add leaves an open object open, for the caller to close.
    let mut out = Vec::new();
    let mut opened = true;
    write_fields(&mut out, &hit, br#"{"other":1}"#, &mut opened).expect("writes");
    assert!(out.is_empty() && opened);
}

#[test]
fn a_keyword_with_a_normalizer_writes_its_normalised_value() {
    let mapping = Mapping::from_json(
        r#"{"properties":{"l":{"type":"keyword","normalizer":"lowercase","ignore_above":4}}}"#,
    )
    .expect("mapping");
    let hit = resolve(&asked(r#"{"fields":["l"]}"#), &mapping).expect("resolves");
    let write = |source: &str| {
        let mut out = Vec::new();
        write_closed(&mut out, &hit, source.as_bytes()).expect("writes");
        String::from_utf8(out).expect("utf-8")
    };
    assert_eq!(
        write(r#"{"l":["ABC","Äb"]}"#),
        r#","fields":{"l":["abc","äb"]}"#
    );
    // Past `ignore_above` before it is normalised.
    assert_eq!(write(r#"{"l":"ABCDE"}"#), "");
    let refused = resolve(
        &asked(r#"{"fields":[{"field":"l","format":"x"}]}"#),
        &mapping,
    )
    .expect_err("a format");
    assert!(refused.failure.reason.contains("doesn't support formats"));
}
