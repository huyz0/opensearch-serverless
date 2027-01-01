//! docs/specs/serverless-clusters AC-39: a slot move's record on its
//! source, taken by a run, taken over by the next, stepped forward only as
//! the source's map shows each step, and kept once the move ended.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn error_type(text: &str) -> String {
    json(text)["error"]["type"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

const RECORD: &str = "/_serverless/slot_moves/_record";

fn take(a: &oss_node::boot::Node, query: &str) -> (u16, String) {
    send(a, "POST", &format!("{RECORD}?{query}"), None)
}

fn step(a: &oss_node::boot::Node, id: &str, run: &str, step: &str) -> (u16, String) {
    send(
        a,
        "POST",
        &format!("{RECORD}/_step?id={id}&run={run}&step={step}"),
        None,
    )
}

// AC-39
#[test]
fn a_move_record_is_taken_stepped_with_the_map_and_kept_once_ended() {
    let dir = TempDir::new("record-a");
    let a = boot(dir.path(), "na");
    let origins = format!(
        "a=http://{},b=http://127.0.0.1:1,c=http://127.0.0.1:2",
        a.addr()
    );
    // No map: nothing to record.
    let (status, text) = take(&a, "lo=0&hi=99&target=b&run=r1");
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, "1;_;0-99=b;100-16383=a");
    // A span that is not all a's is not a move from here.
    let (status, text) = take(&a, "lo=0&hi=199&target=b&run=r1");
    assert_eq!(
        (status, error_type(&text)),
        (409, "serverless_slot_move_exception".into()),
        "{text}"
    );
    for bad in [
        "lo=200&hi=100&target=b&run=r1",
        "lo=100&hi=199&target=a&run=r1",
        "lo=100&hi=199&target=b",
    ] {
        let (status, text) = take(&a, bad);
        assert_eq!(status, 400, "{bad}: {text}");
    }
    let (status, text) = take(&a, "lo=100&hi=199&target=b&run=r1");
    assert_eq!(status, 200, "{text}");
    let opened = json(&text);
    let id = opened["id"].as_str().unwrap_or_default().to_owned();
    let id = id.as_str();
    assert!(id.starts_with("100-199-b-1-"), "{text}");
    assert_eq!(opened["step"], "moving", "{text}");
    // An overlapping span, or the span to another target, is refused.
    for other in [
        "lo=150&hi=250&target=b&run=r2",
        "lo=100&hi=199&target=c&run=r2",
    ] {
        let (status, text) = take(&a, other);
        assert_eq!(status, 409, "{other}: {text}");
        assert!(text.contains(id), "{text}");
    }
    // A second run takes it over; the first is refused at its next step.
    let (status, text) = take(&a, "lo=100&hi=199&target=b&run=r2");
    assert_eq!(
        (status, json(&text)["run"].as_str()),
        (200, Some("r2")),
        "{text}"
    );
    let (status, text) = step(&a, id, "r1", "frozen");
    assert_eq!(status, 409, "{text}");
    assert!(text.contains("driven by run [r2]"), "{text}");
    // Frozen waits for the map, and a flip for a frozen record.
    map(&a, "a", &origins, "2;_;0-99=b;100-199=a>b;200-16383=a");
    let (status, text) = step(&a, id, "r2", "frozen");
    assert_eq!(status, 409, "{text}");
    assert!(text.contains("does not show"), "{text}");
    let (status, text) = step(&a, id, "r2", "flipped");
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, "3;_;0-99=b;100-199=a>b!;200-16383=a");
    let (status, text) = step(&a, id, "r2", "frozen");
    assert_eq!(status, 200, "{text}");
    assert!(json(&text)["frozen_millis"].as_u64().is_some(), "{text}");
    map(&a, "a", &origins, "4;_;0-99=b;100-199=b@1000;200-16383=a");
    let (status, text) = step(&a, id, "r2", "flipped");
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["flip_epoch"], 4, "{text}");
    // Flipped, it is never called off.
    let (status, text) = step(&a, id, "r2", "calling_off");
    assert_eq!(status, 409, "{text}");
    let (status, text) = send(&a, "GET", RECORD, None);
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["moves"][0]["step"], "flipped", "{text}");
    // Ended, it leaves the open moves and keeps its own record; the step
    // asked again is answered from it.
    for _ in 0..2 {
        let (status, text) = step(&a, id, "r2", "retired");
        assert_eq!(status, 200, "{text}");
        assert_eq!(json(&text)["step"], "retired", "{text}");
    }
    let (status, text) = send(&a, "GET", RECORD, None);
    assert_eq!(
        json(&text)["moves"],
        serde_json::json!([]),
        "{status} {text}"
    );
    let (status, text) = send(&a, "GET", &format!("{RECORD}?id={id}"), None);
    assert_eq!(
        (status, json(&text)["step"].as_str()),
        (200, Some("retired")),
        "{text}"
    );
    let (status, text) = send(&a, "GET", &format!("{RECORD}?id=1-2-b-9"), None);
    assert_eq!(status, 404, "{text}");
    // AC-41: a move that ended leaving nothing has nothing to acknowledge,
    // and no such move is not found.
    let ack = |id: &str| send(&a, "POST", &format!("{RECORD}/_acknowledge?id={id}"), None);
    let (status, text) = ack(id);
    assert_eq!(status, 409, "{text}");
    assert!(text.contains("leaving nothing"), "{text}");
    let (status, text) = ack("1-2-b-9");
    assert_eq!(status, 404, "{text}");
    // Another run names no open move.
    let (status, text) = step(&a, id, "r9", "retired");
    assert_eq!(status, 404, "{text}");
    // A move called off ends once the source owns the span again.
    let (status, text) = take(&a, "lo=200&hi=299&target=b&run=r5");
    assert_eq!(status, 200, "{text}");
    let off = json(&text)["id"].as_str().unwrap_or_default().to_owned();
    map(
        &a,
        "a",
        &origins,
        "5;_;0-99=b;100-199=b@1000;200-299=a>b;300-16383=a",
    );
    let (status, text) = step(&a, &off, "r5", "calling_off");
    assert_eq!(status, 200, "{text}");
    let (status, text) = step(&a, &off, "r5", "called_off");
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, "6;_;0-99=b;100-199=b@1000;200-16383=a");
    let (status, text) = step(&a, &off, "r5", "called_off");
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&a, "GET", &format!("{RECORD}?id={off}"), None);
    assert_eq!(
        (status, json(&text)["step"].as_str()),
        (200, Some("called_off")),
        "{text}"
    );
    // A move the map flipped while its record lagged is not called off;
    // its record follows the map to the flip.
    let (status, text) = take(&a, "lo=300&hi=399&target=b&run=r6");
    assert_eq!(status, 200, "{text}");
    let late = json(&text)["id"].as_str().unwrap_or_default().to_owned();
    map(
        &a,
        "a",
        &origins,
        "7;_;0-99=b;100-199=b@1000;200-299=a;300-399=a>b;400-16383=a",
    );
    map(
        &a,
        "a",
        &origins,
        "8;_;0-99=b;100-199=b@1000;200-299=a;300-399=a>b!;400-16383=a",
    );
    map(
        &a,
        "a",
        &origins,
        "9;_;0-99=b;100-199=b@1000;200-299=a;300-399=b@2000;400-16383=a",
    );
    let (status, text) = step(&a, &late, "r6", "calling_off");
    assert_eq!(status, 409, "{text}");
    assert!(text.contains("does not show"), "{text}");
    for next in ["frozen", "flipped"] {
        let (status, text) = step(&a, &late, "r6", next);
        assert_eq!(status, 200, "{next}: {text}");
    }
    // A target with no origin is refused.
    let (status, text) = take(&a, "lo=500&hi=599&target=zz&run=r7");
    assert_eq!(status, 400, "{text}");
}
