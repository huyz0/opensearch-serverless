//! Writes to a name the stock cluster holds that it will not take.

use super::*;

#[test]
fn a_write_to_a_stock_index_with_a_default_pipeline_is_refused_unless_allowed() {
    let node = node();
    let (origin, seen) = stock_answering(&[("piped-logs", 200)]);
    set_upstream(&node, &origin);
    let answer = send(&node, &put("piped-logs", ""));
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    assert!(answer.contains("default pipeline"), "{answer}");
    assert!(
        !answer.contains("by-date"),
        "a kept answer may be another client's: the pipeline is not named: {answer}"
    );
    assert!(
        answer.contains("serverless.stock.forward_default_pipeline"),
        "{answer}"
    );
    assert_eq!(lines(&seen), [asked("piped-logs")], "asked, never written");
    set_upstream_with(
        &node,
        &origin,
        &[("serverless.stock.forward_default_pipeline", "allow")],
    );
    let answer = send(&node, &put("piped-logs", ""));
    assert!(answer.contains(r#""served":"stock""#), "{answer}");
    assert_eq!(
        lines(&seen),
        [
            asked("piped-logs"),
            "PUT /piped-logs/_doc/1 HTTP/1.1".to_owned()
        ],
        "the kept answer is taken, then the write sent"
    );
}

#[test]
fn a_write_java_will_not_place_is_refused_and_never_sent() {
    let node = node();
    let (origin, seen) = stock_answering(&[("locked", 403), ("busy", 503)]);
    set_upstream(&node, &origin);
    let answer = send(&node, &put("locked", ""));
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    assert!(answer.contains("security_exception"), "{answer}");
    let answer = send(&node, &put("busy", ""));
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(
        answer.contains("stock_forward_unavailable_exception"),
        "{answer}"
    );
    assert_eq!(
        lines(&seen),
        [asked("locked"), asked("busy")],
        "asked, never written, and neither answer kept"
    );
    let _ = send(&node, &put("busy", ""));
    assert_eq!(lines(&seen).len(), 3);
}
