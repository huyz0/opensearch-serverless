use super::*;
use crate::security_audit::reads::fields::{FIELDS_CAP, FIELDS_MAX};

/// Watches index `logs*` fields `user*` and `ip`; records rendered docs.
#[derive(Default)]
struct Fake {
    values: bool,
    docs: Vec<(String, Option<String>, String)>,
}

impl Watch for Fake {
    fn reads(&self, index: &str) -> bool {
        index.starts_with("logs")
    }
    fn field(&self, index: &str, path: &str) -> bool {
        self.reads(index) && (path.starts_with("user") || path == "ip")
    }
    fn values(&self) -> bool {
        self.values
    }
    fn doc(&mut self, index: &str, id: Option<&str>, fields: &Fields) {
        let mut out = String::new();
        fields.render(self.values, &mut out);
        self.docs
            .push((index.to_owned(), id.map(str::to_owned), out));
    }
}

fn scan(body: &str, values: bool) -> Vec<(String, Option<String>, String)> {
    let mut fake = Fake {
        values,
        ..Fake::default()
    };
    Scanner::new().feed(body.as_bytes(), &mut fake);
    fake.docs
}

fn one(index: &str, id: &str, body: &str) -> (String, Option<String>, String) {
    (index.to_owned(), Some(id.to_owned()), body.to_owned())
}

#[test]
fn search_hits_name_watched_fields_only() {
    let body = r#"{"took":1,"hits":{"total":{"value":2},"hits":[
        {"_index":"logs-1","_id":"a","_score":1.0,"_source":{"user":"ann","msg":"hi","ip":"1.2.3.4"}},
        {"_index":"logs-1","_id":"b","_source":{"msg":"no watched field"}},
        {"_index":"other","_id":"c","_source":{"user":"bob"}}]}}"#;
    assert_eq!(
        scan(body, false),
        vec![one("logs-1", "a", r#"{"field_names":["user","ip"]}"#)]
    );
}

#[test]
fn values_are_kept_and_arrays_grouped() {
    let body = r#"{"_index":"logs","_id":"1","found":true,"_source":{"user":{"name":"ann","tags":["x",2]},"ip":null,"n":5}}"#;
    assert_eq!(
        scan(body, true),
        vec![one(
            "logs",
            "1",
            r#"{"user.name":"ann","user.tags":["x",2],"ip":null}"#
        )]
    );
}

#[test]
fn every_chunk_boundary_gives_the_same_events() {
    let body = r#"{"docs":[{"_index":"logs","_id":"k\"1","_source":{"user":"aé\"b","ip":"x"}},{"_index":"logs","_id":"2","found":false}]}"#;
    let whole = scan(body, true);
    assert_eq!(
        whole,
        vec![one("logs", r#"k\"1"#, r#"{"user":"aé\"b","ip":"x"}"#)]
    );
    for cut in 0..body.len() {
        let mut fake = Fake {
            values: true,
            ..Fake::default()
        };
        let mut scanner = Scanner::new();
        scanner.feed(&body.as_bytes()[..cut], &mut fake);
        scanner.feed(&body.as_bytes()[cut..], &mut fake);
        assert_eq!(fake.docs, whole, "cut at {cut}");
    }
}

#[test]
fn nested_hits_and_inherited_index_are_seen() {
    // msearch responses, top_hits inside aggregations, and explain's `get`.
    let body = r#"{"responses":[{"hits":{"hits":[]},"aggregations":{"t":{"buckets":[{"key":"k","top":{"hits":{"hits":[
        {"_index":"logs-2","_id":"t1","_source":{"user":"u"}}]}}}]}}}],
        "explain":{"_index":"logs-3","_id":"e1","matched":true,"get":{"found":true,"_source":{"ip":"9"}}}}"#;
    assert_eq!(
        scan(body, false),
        vec![
            one("logs-2", "t1", r#"{"field_names":["user"]}"#),
            one("logs-3", "e1", r#"{"field_names":["ip"]}"#),
        ]
    );
}

#[test]
fn a_forged_index_inside_a_source_names_nothing() {
    let body = r#"{"_index":"other","_id":"1","_source":{"inner":{"_index":"logs","_id":"x","_source":{"user":"u"}}}}"#;
    assert!(scan(body, false).is_empty());
    let body = r#"{"_index":"logs","_id":"1","_source":{"_index":"other","nested":{"_source":{"user":"u"}}}}"#;
    // The outer document is the one read; its inner keys are just fields.
    assert!(scan(body, false).is_empty());
}

#[test]
fn a_source_without_an_index_is_skipped() {
    let body = r#"{"mappings":{"_source":{"enabled":true,"user":"x"}}}"#;
    assert!(scan(body, false).is_empty());
}

#[test]
fn long_values_are_cut_inside_a_whole_character() {
    let long = "é".repeat(200);
    let body =
        format!(r#"{{"_index":"logs","_id":"1","_source":{{"user":"{long}","ip":123456789}}}}"#);
    let docs = scan(&body, true);
    assert_eq!(docs.len(), 1);
    let rendered = &docs[0].2;
    assert!(rendered.starts_with(r#"{"user":"éé"#), "{rendered}");
    assert!(rendered.ends_with(r#"é","ip":123456789}"#), "{rendered}");
    assert!(rendered.len() < VALUE_CAP + 32, "{}", rendered.len());
}

#[test]
fn deep_and_unwatched_values_are_skipped_without_losing_place() {
    let deep = "[".repeat(MAX_DEPTH + 5) + &"]".repeat(MAX_DEPTH + 5);
    let body = format!(
        r#"{{"x":{deep},"hits":[{{"_index":"other","_id":"0","_source":{{"a":"}}]]{{"}}}},{{"_index":"logs","_id":"1","_source":{{"user":1}}}}]}}"#
    );
    assert_eq!(
        scan(&body, false),
        vec![one("logs", "1", r#"{"field_names":["user"]}"#)]
    );
}

#[test]
fn fields_stop_at_their_caps() {
    let mut fields = Fields::default();
    for i in 0..FIELDS_MAX + 10 {
        fields.add(format!("f{i}").as_bytes(), None);
    }
    assert_eq!(fields.entries.len(), FIELDS_MAX);
    fields.add(b"f1", None);
    assert_eq!(fields.entries.len(), FIELDS_MAX);
    let mut big = Fields::default();
    big.add(&[b'a'; FIELDS_CAP], None);
    big.add(b"b", None);
    assert_eq!(big.entries.len(), 1);
}

#[test]
fn non_json_bodies_raise_nothing() {
    assert!(scan("index health\nlogs green 1 \"_source\" {", false).is_empty());
    assert!(scan("]]}}{{\"_index\":", false).is_empty());
}
