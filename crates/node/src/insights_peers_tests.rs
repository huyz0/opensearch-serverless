use std::collections::HashMap;

use super::*;

struct Fake {
    answers: HashMap<String, Result<InsightsResponse, String>>,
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
    }
}

// docs/specs/query-insights-cluster AC-4
#[test]
fn a_peer_that_fails_is_counted_with_a_reason_and_the_others_answer() {
    let fake = Fake {
        answers: HashMap::from([
            ("a".to_owned(), ok(r#"{"top_queries":[{"node_id":"a"}]}"#)),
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
    };
    let got = gather(
        &fake,
        "me",
        &request(),
        Duration::from_secs(1),
        Duration::from_secs(5),
    );
    assert_eq!(got.asked, 5, "not itself");
    assert_eq!(got.answers.len(), 2);
    let failed: Vec<&str> = got.failures.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(failed, ["b", "c", "d"]);
    assert!(got.failures[1].1.contains("400"), "{:?}", got.failures);
}

// docs/specs/query-insights-cluster AC-4
#[test]
fn peers_past_the_overall_time_are_failures_without_being_asked() {
    let fake = Fake {
        answers: (0..40)
            .map(|i| (format!("n{i:02}"), ok(r#"{"top_queries":[]}"#)))
            .collect(),
    };
    let got = gather(
        &fake,
        "me",
        &request(),
        Duration::from_secs(1),
        Duration::ZERO,
    );
    assert_eq!(got.asked, 40);
    assert_eq!(got.failures.len(), 40);
    assert!(got.failures.iter().all(|(_, why)| why == "timed out"));
}
