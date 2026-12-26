use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use super::super::super::catalog::marker::{RECORD_KEY, Storage};
use super::super::super::catalog::settings::{RecordStore, ServerlessSettings};
use super::super::health::compute::tests::recorded;
use super::super::tests::{Rig, rig_with};
use super::super::upstreams::Known;
use super::{AUTO_EXPAND, Create, DELAYED, MAX_BODY};

/// Records kept in memory; refuses every write when `failing`.
#[derive(Default)]
struct Kept {
    written: Mutex<Vec<(String, ServerlessSettings)>>,
    failing: AtomicBool,
}

impl RecordStore for Kept {
    fn read(&self, id: &str) -> Result<Option<ServerlessSettings>, String> {
        Ok(self
            .written
            .lock()
            .expect("records")
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, s)| s.clone()))
    }

    fn write(&self, id: &str, settings: &ServerlessSettings) -> Result<(), String> {
        if self.failing.load(Ordering::SeqCst) {
            return Err("bucket-name/secret-key: refused".to_owned());
        }
        self.written
            .lock()
            .expect("records")
            .push((id.to_owned(), settings.clone()));
        Ok(())
    }
}

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json")
}

#[test]
fn only_a_create_naming_a_serverless_setting_is_read() {
    for sent in [
        json!({"settings": {"number_of_shards": 2}}),
        json!({"mappings": {"properties": {}}}),
        json!({"settings": "index.serverless.storage.mode"}),
        json!([1, 2]),
    ] {
        assert!(
            Create::read(&body(&sent)).expect("read").is_none(),
            "{sent}"
        );
    }
    assert!(Create::read(b"{not json").expect("read").is_none());
    for sent in [
        json!({"settings": {"index.serverless.storage.mode": "hybrid"}}),
        json!({"settings": {"serverless.storage.mode": "hybrid"}}),
        json!({"settings": {"index": {"serverless": {"storage": {"mode": "hybrid"}}}}}),
    ] {
        assert!(
            Create::read(&body(&sent)).expect("read").is_some(),
            "{sent}"
        );
    }
}

#[test]
fn only_the_storage_mode_and_the_modes_own_layout_may_be_set() {
    let refused = |settings: Value| {
        let create = Create::read(&body(&json!({ "settings": settings })))
            .expect("read")
            .expect("serverless");
        create.narrow().err().map(|e| format!("{e:?}"))
    };
    let other = refused(
        json!({"index.serverless.storage.mode": "hybrid", "index.serverless.refresh": "1s"}),
    );
    assert!(other.is_some_and(|e| e.contains("[index.serverless.refresh] cannot be set")));
    let expand =
        refused(json!({"serverless.storage.mode": "hybrid", "auto_expand_replicas": "0-1"}));
    assert!(expand.is_some_and(|e| e.contains("[auto_expand_replicas] is [0-1]")));
    let unit = refused(
        json!({"serverless.storage.mode": "hybrid", "index.unassigned.node_left.delayed_timeout": "0abc"}),
    );
    assert!(unit.is_some_and(|e| e.contains("is [0abc]")));
    let delayed = refused(json!({
        "serverless.storage.mode": "hybrid",
        "index": {"unassigned": {"node_left": {"delayed_timeout": "1m"}}}
    }));
    assert!(delayed.is_some_and(|e| e.contains("delayed_timeout] is [1m]")));
    for same in [
        json!({"serverless.storage.mode": "hybrid", "auto_expand_replicas": "0-all"}),
        json!({"serverless.storage.mode": "hybrid", "index.unassigned.node_left.delayed_timeout": "0s"}),
        json!({"serverless.storage.mode": "hybrid", "index.unassigned.node_left.delayed_timeout": 0}),
        json!({"serverless.storage.mode": "hybrid", "auto_expand_replicas": null}),
    ] {
        assert_eq!(refused(same.clone()), None, "{same}");
    }
}

#[test]
fn the_rewritten_create_carries_the_marker_record_and_layout_and_nothing_serverless() {
    let sent = json!({
        "settings": {
            "index": {"number_of_shards": 2, "serverless.storage.mode": "hybrid"},
            "auto_expand_replicas": "0-all",
            "analysis": {"analyzer": {"a": {"type": "standard", "stopwords": ["x", "y"]}}}
        },
        "mappings": {"properties": {"f": {"type": "keyword"}}},
        "aliases": {"al": {}}
    });
    let create = Create::read(&body(&sent))
        .expect("read")
        .expect("serverless");
    let out: Value =
        serde_json::from_slice(&create.body(Storage::Hybrid, "rec-1", false).expect("body"))
            .expect("json");
    // The probe is the same create with the probe key.
    let mut probe: Value =
        serde_json::from_slice(&create.body(Storage::Hybrid, "rec-1", true).expect("probe"))
            .expect("json");
    let settings = probe["settings"].as_object_mut().expect("settings");
    assert_eq!(settings.remove(super::PROBE_KEY), Some(json!(true)));
    assert_eq!(probe, out);
    assert_eq!(out["mappings"], sent["mappings"]);
    assert_eq!(out["aliases"], sent["aliases"]);
    let settings = out["settings"].as_object().expect("settings");
    assert_eq!(settings["index.number_of_shards"], json!(2));
    assert_eq!(settings["analysis.analyzer.a.stopwords"], json!(["x", "y"]));
    assert_eq!(settings[Storage::Hybrid.marker()], json!("true"));
    assert_eq!(settings[RECORD_KEY], json!("rec-1"));
    assert_eq!(settings[AUTO_EXPAND.0], json!(AUTO_EXPAND.1));
    assert_eq!(settings[DELAYED.0], json!(DELAYED.1));
    assert!(!settings.contains_key("auto_expand_replicas"));
    assert!(
        settings.keys().all(|k| !k.contains("serverless")),
        "{settings:?}"
    );
}

fn known(rig: &Rig, security: bool, checked: bool) {
    rig.upstreams.set(Known {
        bases: vec!["http://127.0.0.1:1".to_owned()],
        max_body: 100 << 20,
        security,
        checked,
    });
}

fn put(rig: &Rig, path: &str, sent: &[u8]) -> (u16, String) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut answer = agent
        .put(format!("http://{}{path}", rig.server.local_addr()))
        .header("content-type", "application/json")
        .send(sent)
        .expect("answer");
    let status = answer.status().as_u16();
    (status, answer.body_mut().read_to_string().expect("body"))
}

fn member(records: Option<Arc<Kept>>) -> Rig {
    let rig = rig_with(true, records.map(|r| r as Arc<dyn RecordStore>));
    super::super::view::publish(&rig.committed, recorded(16));
    known(&rig, false, true);
    rig
}

const HYBRID: &str =
    r#"{"settings":{"index.serverless.storage.mode":"hybrid","number_of_shards":1}}"#;

#[test]
fn a_hybrid_create_writes_its_record_then_sends_the_stock_create() {
    let records = Arc::new(Kept::default());
    let rig = member(Some(Arc::clone(&records)));
    assert_eq!(
        put(&rig, "/fresh-1", HYBRID.as_bytes()),
        (200, "forwarded".to_owned())
    );
    let written = records.written.lock().expect("records").clone();
    assert_eq!(written.len(), 1);
    let (id, record) = &written[0];
    assert_eq!(record.get("index.serverless.storage.mode"), Some("hybrid"));
    let bodies = rig.forwarded.1.lock().expect("bodies").clone();
    assert_eq!(bodies.len(), 1);
    let out: Value = serde_json::from_slice(&bodies[0]).expect("json");
    assert_eq!(out["settings"][RECORD_KEY], json!(id));
    assert_eq!(out["settings"]["number_of_shards"], json!(1));
    // A second create gets a record of its own.
    assert_eq!(put(&rig, "/fresh-2", HYBRID.as_bytes()).0, 200);
    let ids: Vec<String> = records
        .written
        .lock()
        .expect("records")
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn a_stock_create_and_what_is_not_a_create_go_on_as_sent() {
    let records = Arc::new(Kept::default());
    let rig = member(Some(Arc::clone(&records)));
    let stock = br#"{"settings":{"number_of_shards":1}}"#;
    assert_eq!(put(&rig, "/plain", stock).0, 200);
    assert_eq!(
        rig.forwarded.1.lock().expect("bodies").clone(),
        vec![stock.to_vec()]
    );
    for path in ["/_bulk", "/a/_doc/1", "/a/_settings"] {
        assert_eq!(put(&rig, path, HYBRID.as_bytes()).0, 200, "{path}");
    }
    assert_eq!(rig.forwarded.1.lock().expect("bodies").len(), 1);
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 4);
    // A body declared over the bound is not read here: it goes on as it streams.
    let big = format!(
        r#"{{"settings":{{"serverless.storage.mode":"hybrid"}},"pad":"{}"}}"#,
        "x".repeat(MAX_BODY)
    );
    assert_eq!(put(&rig, "/big", big.as_bytes()).0, 200);
    assert_eq!(
        rig.forwarded.1.lock().expect("bodies").last(),
        Some(&Vec::new())
    );
    assert!(records.written.lock().expect("records").is_empty());
}

#[test]
fn a_create_that_cannot_be_served_is_refused_by_name_and_writes_nothing() {
    let records = Arc::new(Kept::default());
    let rig = member(Some(Arc::clone(&records)));
    let existing = recorded(16)
        .metadata
        .indices
        .iter()
        .map(|(name, _)| name.clone())
        .next()
        .expect("an index");
    let cases = [
        (
            format!("/{existing}"),
            HYBRID.to_owned(),
            400,
            "resource_already_exists_exception",
        ),
        (
            "/e".to_owned(),
            r#"{"settings":{"serverless.storage.mode":"ebs"}}"#.to_owned(),
            400,
            "at least 3 zones",
        ),
        (
            "/o".to_owned(),
            r#"{"settings":{"serverless.storage.mode":"hybrid","serverless.x":"1"}}"#.to_owned(),
            400,
            "[serverless.x] cannot be set",
        ),
        (
            "/m".to_owned(),
            r#"{"settings":{"serverless.storage.mode":"cold"}}"#.to_owned(),
            400,
            "is [cold]",
        ),
        (
            "/r".to_owned(),
            format!(r#"{{"settings":{{"serverless.storage.mode":"hybrid","{RECORD_KEY}":"x"}}}}"#),
            400,
            "not on its own",
        ),
    ];
    for (path, sent, status, says) in &cases {
        let (got, text) = put(&rig, path, sent.as_bytes());
        assert_eq!(got, *status, "{path}: {text}");
        assert!(text.contains(says), "{path}: {text}");
    }
    assert!(records.written.lock().expect("records").is_empty());
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 0);
}

#[test]
fn a_member_without_storage_refuses_a_serverless_create() {
    let rig = member(None);
    let (status, text) = put(&rig, "/fresh-1", HYBRID.as_bytes());
    assert_eq!(status, 400);
    assert!(text.contains("serves no storage mode"), "{text}");
    assert!(rig.forwarded.2.lock().expect("probes").is_empty());
}

#[test]
fn a_create_is_authorized_by_java_before_its_record_is_written() {
    // Under the security plugin, and before every Java node has said
    // whether it runs it: Java judges the probe either way.
    for (security, checked) in [(true, true), (false, false)] {
        let records = Arc::new(Kept::default());
        let rig = member(Some(Arc::clone(&records)));
        known(&rig, security, checked);
        let forbidden = r#"{"error":{"type":"security_exception"},"status":403}"#;
        *rig.forwarded.3.lock().expect("answer") = Some((403, forbidden.to_owned()));
        assert_eq!(
            put(&rig, "/fresh-1", HYBRID.as_bytes()),
            (403, forbidden.to_owned())
        );
        assert!(records.written.lock().expect("records").is_empty());
        assert!(rig.forwarded.1.lock().expect("bodies").is_empty());

        *rig.forwarded.3.lock().expect("answer") = None;
        assert_eq!(put(&rig, "/fresh-1", HYBRID.as_bytes()).0, 200);
        let written = records.written.lock().expect("records").clone();
        assert_eq!(written.len(), 1);
        let probes = rig.forwarded.2.lock().expect("probes").clone();
        let probe: Value = serde_json::from_slice(&probes[1]).expect("json");
        assert_eq!(probe["settings"][super::PROBE_KEY], json!(true));
        // The probe names the record the create then names.
        assert_eq!(probe["settings"][RECORD_KEY], json!(written[0].0));
        let bodies = rig.forwarded.1.lock().expect("bodies").clone();
        let create: Value = serde_json::from_slice(&bodies[0]).expect("json");
        assert_eq!(create["settings"][RECORD_KEY], json!(written[0].0));
        assert!(create["settings"].get(super::PROBE_KEY).is_none());
    }
}

#[test]
fn only_javas_refusal_of_the_probe_key_alone_passes() {
    use super::super::tests::PROBE_REFUSED;
    assert!(super::authorized(400, PROBE_REFUSED.as_bytes()));
    assert!(!super::authorized(403, PROBE_REFUSED.as_bytes()));
    let mut other: Value = serde_json::from_str(PROBE_REFUSED).expect("json");
    other["error"]["suppressed"] = json!([{"type": "illegal_argument_exception"}]);
    assert!(!super::authorized(400, &body(&other)));
    for (key, value) in [
        (
            "reason",
            json!("unknown setting [index.sort.x] please check"),
        ),
        ("type", json!("illegal_argument_exception")),
    ] {
        let mut other: Value = serde_json::from_str(PROBE_REFUSED).expect("json");
        other["error"][key] = value;
        assert!(!super::authorized(400, &body(&other)), "{key}");
    }
    let mut two: Value = serde_json::from_str(PROBE_REFUSED).expect("json");
    let cause = two["error"]["root_cause"][0].clone();
    two["error"]["root_cause"] = json!([cause.clone(), cause]);
    assert!(!super::authorized(400, &body(&two)));
    assert!(!super::authorized(400, b"Bad Request"));
    // Java suggests a near key: still the probe key alone.
    let near = PROBE_REFUSED.replace(
        "please check that any required plugins are installed, or check the breaking changes documentation for removed settings",
        "did you mean [index.x]?",
    );
    assert!(super::authorized(400, near.as_bytes()));
}

#[test]
fn a_serverless_create_java_would_refuse_is_refused_here_first() {
    let dup = json!({"settings": {"index.number_of_replicas": 1, "index": {"number_of_replicas": 2}, "serverless.storage.mode": "hybrid"}});
    let err = Create::read(&body(&dup)).err().map(|e| format!("{e:?}"));
    assert!(err.is_some_and(|e| e.contains("duplicate settings key")));
    let unknown = json!({"settings": {"serverless.storage.mode": "hybrid"}, "setings": {}});
    let err = Create::read(&body(&unknown))
        .err()
        .map(|e| format!("{e:?}"));
    assert!(err.is_some_and(|e| e.contains("unknown key [setings] for create index")));
    for (name, says) in [
        ("Logs", "must be lowercase"),
        ("a*b", "must not contain the following characters"),
        ("-a", "must not start with"),
        ("a#b", "must not contain '#'"),
        ("..", "must not be '.' or '..'"),
    ] {
        let err = super::valid_name(name).err().map(|e| format!("{e:?}"));
        assert!(err.is_some_and(|e| e.contains(says)), "{name}");
    }
    assert!(super::valid_name(&"a".repeat(256)).is_err());
    // A long key over many short leaves: refused, not grown into.
    let leaves: Map<String, Value> = (0..2000).map(|i| (format!("k{i}"), json!(0))).collect();
    let mut settings = Map::new();
    settings.insert("serverless.storage.mode".to_owned(), json!("hybrid"));
    settings.insert("x".repeat(32 << 10), Value::Object(leaves));
    let long = json!({ "settings": settings });
    let err = Create::read(&body(&long)).err().map(|e| format!("{e:?}"));
    assert!(err.is_some_and(|e| e.contains("keys are over")));
    assert!(super::valid_name("logs-2026.12").is_ok());
}

#[test]
fn creates_through_the_front_refuse_before_any_record_is_written() {
    let records = Arc::new(Kept::default());
    let rig = member(Some(Arc::clone(&records)));
    for (path, says) in [
        ("/Logs", "must be lowercase"),
        ("/fresh%2DA", "must be lowercase"),
        ("/a%23b/", "must not contain '#'"),
    ] {
        let (status, text) = put(&rig, path, HYBRID.as_bytes());
        assert_eq!(status, 400, "{path}: {text}");
        assert!(text.contains(says), "{path}: {text}");
    }
    // An API path once decoded is not a create: Java judges it, unread.
    assert_eq!(put(&rig, "/%5Fx", HYBRID.as_bytes()).0, 200);
    assert_eq!(rig.forwarded.0.swap(0, Ordering::SeqCst), 1);
    // A serverless create too large to read whole is refused by name.
    let big = format!(
        r#"{{"settings":{{"serverless.storage.mode":"hybrid"}},"mappings":{{"_meta":{{"pad":"{}"}}}}}}"#,
        "x".repeat(MAX_BODY)
    );
    let (status, text) = put_chunked(&rig, "/big", big.as_bytes());
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("is read whole on a Rust node"), "{text}");
    // A failing store answers a named 503 that names no store internals.
    records.failing.store(true, Ordering::SeqCst);
    let (status, text) = put(&rig, "/fresh-3", HYBRID.as_bytes());
    assert_eq!(status, 503, "{text}");
    assert!(
        text.contains("stock_create_failed_exception") && !text.contains("secret"),
        "{text}"
    );
    assert!(records.written.lock().expect("records").is_empty());
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 0);
}

#[test]
fn a_stock_create_of_any_size_or_type_goes_on_unparsed() {
    let records = Arc::new(Kept::default());
    let rig = member(Some(Arc::clone(&records)));
    // Chunked and over the bound: what was read goes first, the rest after.
    let big = format!(
        r#"{{"settings":{{}},"mappings":{{"_meta":{{"pad":"{}"}}}}}}"#,
        "x".repeat(MAX_BODY)
    );
    assert_eq!(put_chunked(&rig, "/big", big.as_bytes()).0, 200);
    let bodies = rig.forwarded.1.lock().expect("bodies").clone();
    assert_eq!(bodies.len(), 1);
    assert!(big.as_bytes().starts_with(&bodies[0]) && bodies[0].len() >= MAX_BODY);
    // Not JSON: not read here.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let answer = agent
        .put(format!("http://{}/yaml", rig.server.local_addr()))
        .header("content-type", "application/yaml")
        .send("settings:\n  index.serverless.storage.mode: hybrid\n")
        .expect("answer");
    assert_eq!(answer.status().as_u16(), 200);
    assert_eq!(rig.forwarded.1.lock().expect("bodies").len(), 1);
    // A body naming serverless only in a mapping is parsed, then sent as is.
    let named = br#"{"mappings":{"properties":{"serverless":{"type":"keyword"}}}}"#;
    assert_eq!(put(&rig, "/named", named).0, 200);
    assert_eq!(
        rig.forwarded.1.lock().expect("bodies").last(),
        Some(&named.to_vec())
    );
    assert!(records.written.lock().expect("records").is_empty());
}

#[test]
fn a_serverless_create_waits_for_a_state_and_refuses_a_dot_name() {
    let records = Arc::new(Kept::default());
    // No state applied yet: a named 503.
    let rig = rig_with(true, Some(Arc::clone(&records) as Arc<dyn RecordStore>));
    known(&rig, false, true);
    let (status, text) = put(&rig, "/fresh-5", HYBRID.as_bytes());
    assert_eq!(status, 503, "{text}");
    assert!(text.contains("no cluster state"), "{text}");
    // A name the security plugin may rename for a tenant.
    let rig = member(Some(Arc::clone(&records)));
    let (status, text) = put(&rig, "/.kibana", HYBRID.as_bytes());
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("starts with '.'"), "{text}");
    assert!(records.written.lock().expect("records").is_empty());
    assert!(rig.forwarded.2.lock().expect("probes").is_empty());
}

fn put_chunked(rig: &Rig, path: &str, sent: &[u8]) -> (u16, String) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut answer = agent
        .put(format!("http://{}{path}", rig.server.local_addr()))
        .header("content-type", "application/json")
        .send(ureq::SendBody::from_reader(&mut std::io::Cursor::new(
            sent.to_vec(),
        )))
        .expect("answer");
    let status = answer.status().as_u16();
    (status, answer.body_mut().read_to_string().expect("body"))
}
