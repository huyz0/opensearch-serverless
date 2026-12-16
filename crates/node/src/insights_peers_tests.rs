use std::collections::HashMap;

use super::*;
use crate::search::insights::Metric;
use crate::search::insights_merge::Rank;

struct Fake {
    answers: HashMap<String, Result<InsightsResponse, String>>,
    /// A peer (or `*` for every one) that takes this long to answer.
    slow: Option<(String, Duration)>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl InsightPeers for Fake {
    fn peers(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.answers.keys().cloned().collect();
        ids.push("me".to_owned());
        ids
    }

    fn ask(
        &self,
        node: &str,
        _: &InsightsRequest,
        _: Duration,
    ) -> Result<InsightsResponse, String> {
        self.asked.lock().unwrap().push(node.to_owned());
        if let Some((_, wait)) = self.slow.as_ref().filter(|(w, _)| w == "*" || w == node) {
            std::thread::sleep(*wait);
        }
        match &self.answers[node] {
            Ok(a) => Ok(a.clone()),
            Err(_) => Err("no such node".to_owned()),
        }
    }
}

fn ok(body: &str) -> Result<InsightsResponse, String> {
    Ok(InsightsResponse {
        status: 200,
        body: body.to_owned(),
    })
}

fn request() -> InsightsRequest {
    InsightsRequest {
        metric: "latency".into(),
        size: 5,
        tenant: String::new(),
        opaque_id: String::new(),
        trace_id: String::new(),
    }
}

fn latency(node: &str, nanos: u64) -> String {
    format!(r#"{{"node_id":"{node}","x_serverless":{{"took_in_nanos":{nanos}}}}}"#)
}

// docs/specs/query-insights-cluster AC-4
#[test]
fn a_peer_that_fails_is_counted_with_a_reason_and_the_others_answer() {
    let fake = Fake {
        answers: HashMap::from([
            (
                "a".to_owned(),
                ok(&format!(r#"{{"top_queries":[{}]}}"#, latency("a", 5))),
            ),
            ("b".to_owned(), Err("no such node".to_owned())),
            (
                "c".to_owned(),
                Ok(InsightsResponse {
                    status: 400,
                    body: String::new(),
                }),
            ),
            ("d".to_owned(), ok("not json")),
            ("e".to_owned(), ok(r#"{"top_queries":[]}"#)),
        ]),
        slow: None,
        asked: Default::default(),
    };
    let got = gather(
        &fake,
        "me",
        &request(),
        Rank::Metric(Metric::Latency),
        Duration::from_secs(1),
        Duration::from_secs(5),
    );
    assert_eq!(got.asked, 5, "not itself");
    assert_eq!(got.answered, 2);
    assert_eq!(got.merged.len(), 1);
    let mut failed: Vec<&str> = got.failures.iter().map(|(id, _)| id.as_str()).collect();
    failed.sort_unstable();
    assert_eq!(failed, ["b", "c", "d"]);
    assert!(
        got.failures.iter().any(|(_, why)| why.contains("400")),
        "{:?}",
        got.failures
    );
}

// docs/specs/query-insights-cluster AC-4
#[test]
fn nothing_is_asked_past_the_deadline_and_a_peer_is_asked_for_no_more_than_is_left() {
    let fake = Fake {
        answers: (0..40)
            .map(|i| (format!("n{i:02}"), ok(r#"{"top_queries":[]}"#)))
            .collect(),
        slow: None,
        asked: Default::default(),
    };
    let got = gather(
        &fake,
        "me",
        &request(),
        Rank::Metric(Metric::Latency),
        Duration::from_secs(1),
        Duration::ZERO,
    );
    assert_eq!(got.asked, 40);
    assert_eq!(got.failures.len(), 40);
    assert!(got.failures.iter().all(|(_, why)| why == "timed out"));
    assert!(fake.asked.lock().unwrap().is_empty(), "none was asked");
}

// docs/specs/query-insights-cluster AC-4: a slow peer holds one place.
#[test]
fn one_slow_peer_does_not_hold_the_healthy_ones_behind_it() {
    let fake = Fake {
        answers: (0..70)
            .map(|i| (format!("n{i:02}"), ok(r#"{"top_queries":[]}"#)))
            .collect(),
        slow: Some(("n00".to_owned(), Duration::from_millis(400))),
        asked: Default::default(),
    };
    let began = Instant::now();
    let got = gather(
        &fake,
        "me",
        &request(),
        Rank::Metric(Metric::Latency),
        Duration::from_secs(2),
        Duration::from_secs(5),
    );
    assert_eq!(got.answered, 70, "{:?}", got.failures);
    assert!(
        began.elapsed() < Duration::from_millis(1_200),
        "70 peers at 32 a time with one slow: {:?}",
        began.elapsed()
    );
}

// docs/specs/query-insights-cluster AC-4: the deadline bounds the whole answer.
#[test]
fn a_deadline_reached_midway_fails_the_peers_not_yet_started() {
    let fake = Fake {
        answers: (0..64)
            .map(|i| (format!("n{i:02}"), ok(r#"{"top_queries":[]}"#)))
            .collect(),
        slow: Some(("*".to_owned(), Duration::from_millis(150))),
        asked: Default::default(),
    };
    let began = Instant::now();
    let got = gather(
        &fake,
        "me",
        &request(),
        Rank::Metric(Metric::Latency),
        Duration::from_secs(2),
        Duration::from_millis(100),
    );
    assert!(got.answered >= 32, "{}", got.answered);
    assert!(!got.failures.is_empty());
    assert!(got.failures.iter().all(|(_, why)| why == "timed out"));
    assert!(began.elapsed() < Duration::from_millis(600));
}

// docs/specs/query-insights-cluster AC-2: what is held is the best size, not every peer's.
#[test]
fn only_the_best_records_asked_for_are_held() {
    let answer = |node: &str, base: u64| {
        let rows: Vec<String> = (0..5).map(|i| latency(node, base + i)).collect();
        ok(&format!(r#"{{"top_queries":[{}]}}"#, rows.join(",")))
    };
    let fake = Fake {
        answers: HashMap::from([
            ("a".to_owned(), answer("a", 10)),
            ("b".to_owned(), answer("b", 100)),
        ]),
        slow: None,
        asked: Default::default(),
    };
    let mut ask = request();
    ask.size = 3;
    let got = gather(
        &fake,
        "me",
        &ask,
        Rank::Metric(Metric::Latency),
        Duration::from_secs(1),
        Duration::from_secs(5),
    );
    let nodes: Vec<&str> = got
        .merged
        .iter()
        .map(|r| r["node_id"].as_str().unwrap())
        .collect();
    assert_eq!(nodes, ["b", "b", "b"]);
}
