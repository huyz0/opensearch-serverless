//! Replays unchanged stock observations and names deliberate storage refusals.

use super::*;
#[path = "knn_controls/columns.rs"]
mod columns;

pub(super) struct RefusalTarget<T> {
    inner: T,
    expected: Vec<(String, Request, String, bool)>,
    columns: Vec<(Request, Response)>,
}

impl<T> RefusalTarget<T> {
    pub(super) fn new(inner: T, fixture: &Fixture, rules: &[(&str, &str)]) -> Self {
        let expected = rules
            .iter()
            .map(|(name, reason)| {
                let step = fixture
                    .steps
                    .iter()
                    .find(|s| s.name == *name)
                    .expect("named stock step");
                assert_eq!(
                    step.response.as_ref().unwrap().status,
                    200,
                    "recorded stock acceptance remains unchanged"
                );
                (
                    name.to_string(),
                    step.request.clone(),
                    reason.to_string(),
                    false,
                )
            })
            .collect();
        let columns = fixture
            .steps
            .iter()
            .filter(|step| columns::applies(&step.name) && fixture.name == columns::FIXTURE)
            .map(|step| (step.request.clone(), step.response.clone().unwrap()))
            .collect();
        Self {
            inner,
            expected,
            columns,
        }
    }
    pub(super) fn complete(&self) {
        for (name, _, _, seen) in &self.expected {
            assert!(seen, "refusal was not exercised: {name}");
        }
    }
}
impl<T: Target> Target for RefusalTarget<T> {
    fn send(&mut self, request: &Request) -> Result<Response, TargetError> {
        let response = self.inner.send(request)?;
        for (expected, recorded) in &self.columns {
            if expected == request {
                columns::check(recorded, &response);
            }
        }
        for (name, expected, reason, seen) in &mut self.expected {
            if expected == request {
                assert_eq!(response.status, 400, "{name}: {response:?}");
                let body = format!("{:?}", response.body);
                assert!(body.contains(reason.as_str()), "{name}: {body}");
                assert!(
                    body.contains("illegal_argument_exception"),
                    "{name}: {body}"
                );
                *seen = true;
                eprintln!("DELIBERATE STOCK DIFFERENCE: {name}: stock200, Rust400: {reason}");
            }
        }
        Ok(response)
    }
}

pub(super) fn classify(report: &oss_compat::SuiteReport, rules: &[(&str, &str)]) -> Vec<String> {
    let mut failed = Vec::new();
    for fixture in &report.fixtures {
        for step in &fixture.steps {
            if rules.iter().any(|(name, _)| step.name == *name) {
                // Keep the real mismatch in the report; never normalize it away.
                match &step.outcome {
                    StepOutcome::Failed { stale_rules, .. } => {
                        assert!(stale_rules.is_empty(), "{step:?}")
                    }
                    other => panic!("expected the documented stock differential: {other:?}"),
                }
            } else if step.outcome != StepOutcome::Passed {
                failed.push(format!(
                    "{} / {}: {:?}",
                    fixture.name, step.name, step.outcome
                ));
            }
        }
    }
    failed
}

#[test]
fn lucene_query_options_replay_every_stock_step_and_name_the_radial_rescore_refusal() {
    let mut fixture = load_dir(&root().join("compat/knn-options"))
        .unwrap()
        .into_iter()
        .map(|(_, f)| f)
        .find(|f| f.name == "knn query options on the lucene engine")
        .unwrap();
    assert_eq!(fixture.steps.len(), 32);
    columns::normalise(&mut fixture);
    let failed = replay_geo_qualified(
        fixture,
        true,
        false,
        false,
        false,
        &[(
            "max_distance with rescore",
            "radial traversal are not query-controlled",
        )],
    );
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
