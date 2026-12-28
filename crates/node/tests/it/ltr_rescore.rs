//! docs/specs/ltr slice 3: an `sltr` rescore over the compat index, with a
//! model resolver standing in for the node's store.

use std::sync::{Arc, Once};

use crate::support::{request, start};
use oss_reader::ltr::Evaluator;
use oss_reader::ltr::models::{
    Feature, FeatureSet, Language, Models, ResolveError, Resolved, install,
};
use serde_json::{Value, json};

const ANIMAL: &str = r#"{"constant_score":{"filter":{"term":{"tag":"animal"}},"boost":5}}"#;
const FOOD: &str = r#"{"constant_score":{"filter":{"term":{"tag":"food"}},"boost":{{w}}}}"#;
const STOCK: &str = include_str!("../../../../fixtures/stock-plugins/ltr-xgboost.json");

pub(crate) struct Fake;

fn features() -> Vec<Feature> {
    vec![
        Feature {
            name: "animal".into(),
            params: vec![],
            template: ANIMAL.into(),
            language: Language::Mustache,
        },
        Feature {
            name: "food".into(),
            params: vec!["w".into()],
            template: FOOD.into(),
            language: Language::Mustache,
        },
    ]
}

impl Models for Fake {
    fn resolve(&self, store: Option<&str>, name: &str) -> Result<Arc<Resolved>, ResolveError> {
        if store.is_some() || !matches!(name, "lin" | "dump" | "zero" | "derived" | "script") {
            return Err(ResolveError::NotFound(format!(
                "model [{name}] does not exist"
            )));
        }
        let mut features = features();
        if name == "derived" {
            features.push(Feature {
                name: "boosted".into(),
                params: vec!["w".into()],
                template: "animal * 2 + w".into(),
                language: Language::Derived,
            });
        }
        if name == "script" {
            features.push(Feature {
                name: "doubled".into(),
                params: vec!["w".into()],
                template:
                    r#"{"lang":"painless","source":"params.w * 2 + params.k","params":{"k":1}}"#
                        .into(),
                language: Language::Script,
            });
        }
        let names: Vec<String> = features.iter().map(|f| f.name.clone()).collect();
        let evaluator = if name == "script" {
            Evaluator::parse("model/linear", r#"{"doubled":1.0}"#, &names)
        } else if name == "derived" {
            Evaluator::parse("model/linear", r#"{"boosted":1.0}"#, &names)
        } else if name == "lin" {
            Evaluator::parse("model/linear", r#"{"animal":2.0,"food":1.0}"#, &names)
        } else {
            let fixture: Value = serde_json::from_str(STOCK).expect("recording");
            let upload = format!("upload {name}");
            let step = fixture["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .find(|step| step["name"] == upload)
                .expect("recorded upload");
            let mut definition = step["request"]["body"]["model"]["model"]["definition"].clone();
            if name == "zero" {
                definition["splits"][0]["split"] = json!("food");
            } else {
                definition[0]["split"] = json!("food");
            }
            Evaluator::parse("model/xgboost+json", &definition.to_string(), &names)
        }
        .expect("parses");
        Ok(Arc::new(Resolved::new(evaluator, features, None)))
    }

    fn feature_set(&self, _: Option<&str>, name: &str) -> Result<Arc<FeatureSet>, ResolveError> {
        if name != "fs" {
            return Err(ResolveError::NotFound(format!(
                "feature set [{name}] does not exist"
            )));
        }
        Ok(Arc::new(FeatureSet::new(features(), None)))
    }

    fn max_window(&self) -> usize {
        100
    }
}

fn run(inner: &str, window: u32) -> (u16, String) {
    run_search(inner, window, "")
}

fn run_search(inner: &str, window: u32, ext: &str) -> (u16, String) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| install(Arc::new(Fake)));
    let node = start();
    let body = format!(
        r#"{{"size":10,"query":{{"constant_score":{{"filter":{{"match_all":{{}}}},"boost":2}}}},"rescore":{{"window_size":{window},"query":{{{inner}}}}}{ext}}}"#
    );
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

fn scores(body: &str) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find(r#""_id":""#) {
        rest = &rest[i + 7..];
        let id = rest[..rest.find('"').expect("id")].to_owned();
        let j = rest.find(r#""_score":"#).expect("score") + 9;
        let end = rest[j..].find([',', '}']).expect("end") + j;
        out.push((id, rest[j..end].parse().expect("a number")));
    }
    out
}

fn sltr(extra: &str) -> String {
    format!(
        r#""rescore_query":{{"sltr":{{"model":"lin","params":{{"w":3}}{extra}}}}},"query_weight":0"#
    )
}

// AC-8
#[test]
fn an_sltr_rescore_reorders_the_window_by_the_models_score() {
    let (status, body) = run(&sltr(""), 10);
    assert_eq!(status, 200, "{body}");
    let got = scores(&body);
    // animal documents 2 x 5; the food one 3 (w); the manual one matches no feature
    for (id, score) in &got {
        let want = match id.as_str() {
            "1" | "2" | "5" => 10.0,
            "4" => 3.0,
            _ => 0.0,
        };
        assert_eq!(*score, want, "{id}: {body}");
    }
    assert!(got[..3].iter().all(|(_, s)| *s == 10.0), "{body}");
}

#[test]
fn stock_xgboost_rescore_distinguishes_missing_and_zero() {
    for (model, extra, matching, missing) in [
        ("dump", "", 2.0, 5.0),
        ("dump", r#","active_features":["animal"]"#, 5.0, 5.0),
        ("zero", "", 2.0, 2.0),
    ] {
        let inner = format!(
            r#""rescore_query":{{"sltr":{{"model":"{model}","params":{{"w":0}}{extra}}}}},"query_weight":0"#
        );
        let log = r#","ext":{"ltr_log":{"log_specs":{"name":"training","rescore_index":0}}}"#;
        let (status, body) = run_search(&inner, 10, log);
        assert_eq!(status, 200, "{body}");
        let hits = scores(&body);
        assert_eq!(hits.len(), 5, "{body}");
        for (id, score) in &hits {
            assert_eq!(*score, if id == "4" { matching } else { missing }, "{body}");
        }
        if missing > matching {
            assert_eq!(hits.last().expect("five hits").0, "4", "{body}");
        }
        if extra.is_empty() {
            let response: Value = serde_json::from_str(&body).expect("valid search response");
            let hits = response["hits"]["hits"].as_array().expect("hits");
            for hit in hits {
                let feature = if hit["_id"] == "4" {
                    json!({"name": "food", "value": 0.0})
                } else {
                    json!({"name": "food"})
                };
                assert_eq!(
                    hit["fields"]["_ltrlog"][0]["training"][1], feature,
                    "{body}"
                );
            }
        }
    }
}

// AC-8: hits outside the window keep the first pass's score and order
#[test]
fn hits_outside_the_window_keep_their_first_pass_order() {
    let inner = r#""rescore_query":{"sltr":{"model":"lin","params":{"w":3}}},"query_weight":1"#;
    let (status, body) = run(inner, 2);
    assert_eq!(status, 200, "{body}");
    let got = scores(&body);
    assert_eq!(got.len(), 5, "{body}");
    // two rescored hits lead (2 + model), the other three keep 2
    assert!(got[0].1 > 2.0 && got[1].1 > 2.0, "{body}");
    assert!(got[2..].iter().all(|(_, s)| *s == 2.0), "{body}");
}

// AC-9
#[test]
fn params_reach_the_templates_and_an_inactive_feature_scores_zero() {
    let (_, body) = run(&sltr(r#","active_features":["animal"]"#), 10);
    for (id, score) in scores(&body) {
        let want = if ["1", "2", "5"].contains(&id.as_str()) {
            10.0
        } else {
            0.0
        };
        assert_eq!(score, want, "{id}: {body}");
    }
    let no_param = r#""rescore_query":{"sltr":{"model":"lin"}},"query_weight":0"#;
    let (status, body) = run(no_param, 10);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("missing required param [w]"), "{body}");
}

// AC-12
#[test]
fn a_missing_model_is_404_an_unknown_feature_400_and_a_wide_window_400() {
    let missing = r#""rescore_query":{"sltr":{"model":"nope","params":{"w":1}}}"#;
    let (status, body) = run(missing, 10);
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("resource_not_found_exception"), "{body}");
    let (status, body) = run(&sltr(r#","active_features":["nope"]"#), 10);
    assert_eq!(status, 400, "{body}");
    let (status, body) = run(&sltr(""), 101);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("max_window"), "{body}");
}

#[test]
fn a_model_sltr_query_scores_every_hit_with_the_model() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| install(Arc::new(Fake)));
    let node = start();
    let body = r#"{"size":10,"query":{"sltr":{"model":"lin","params":{"w":1}}}}"#;
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let got = scores(&r.text());
    assert!(!got.is_empty(), "{}", r.text());
    for (id, score) in &got {
        // animal documents 2 x 5; the food one 1 (w); the others 0
        let want = match id.as_str() {
            "1" | "2" | "5" => 10.0,
            "4" => 1.0,
            _ => 0.0,
        };
        assert_eq!(*score, want, "{id}: {}", r.text());
    }
}

// docs/specs/ltr-stock-parity AC-3
#[test]
fn a_derived_expression_feature_reads_other_features_and_params() {
    let inner = r#""rescore_query":{"sltr":{"model":"derived","params":{"w":3}}},"query_weight":0"#;
    let (status, body) = run(inner, 10);
    assert_eq!(status, 200, "{body}");
    for (id, score) in scores(&body) {
        // animal documents: 5 * 2 + 3; the others: the param alone
        let want = if matches!(id.as_str(), "1" | "2" | "5") {
            13.0
        } else {
            3.0
        };
        assert_eq!(score, want, "{id}: {body}");
    }
}

// docs/specs/ltr-stock-parity AC-4
#[test]
fn a_script_feature_runs_its_painless_score_script_with_the_query_params() {
    let _switch = crate::support::PAINLESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    oss_reader::painless_switch::set_native_compile(true);
    let inner = r#""rescore_query":{"sltr":{"model":"script","params":{"w":3}}},"query_weight":0"#;
    let (status, body) = run(inner, 10);
    assert_eq!(status, 200, "{body}");
    let got = scores(&body);
    assert!(!got.is_empty(), "{body}");
    // 3 * 2 + 1 on every document
    assert!(got.iter().all(|(_, s)| *s == 7.0), "{body}");
}
