//! Admission and retained memory on a cold LTR load.

use oss_format::DocKind;
use oss_mem::Pool;
use oss_meta::DocSet;
use oss_reader::ltr::models::{Models, ResolveError};

use super::{call, gets, rig, seed};

#[test]
fn a_padded_saved_xgboost_model_loads_when_its_tokens_fit() {
    let r = rig(16 << 20);
    seed(&r);
    let fixture = include_str!("../../../../fixtures/ltr/xgboost-reg-squarederror-model.json");
    let rest = fixture
        .trim_start()
        .strip_prefix('{')
        .expect("saved object");
    let definition = format!(
        "{}{{\"metadata\":\"{}\",{rest}",
        " ".repeat(1 << 20),
        "x".repeat(1 << 20)
    );
    let features: Vec<_> = (1..=4)
        .map(|i| serde_json::json!({"name":format!("f{i}"),"template":{"match_all":{}}}))
        .collect();
    let doc = serde_json::json!({"model":{"model":{"type":"model/xgboost+json","definition":definition},
        "feature_set":{"features":features}}});
    let set = DocSet::new_created(r.store.clone(), "ltr/_default_/", DocKind::LtrModels)
        .expect("models set");
    set.put(
        "padded",
        doc.to_string().as_bytes(),
        true,
        &mut vec![0; 1 << 16],
    )
    .expect("existing stored model");
    let before = gets(&r);
    let loaded = r.models.resolve(None, "padded").expect("decoder fits");
    assert!((0.433027..0.43303).contains(&loaded.evaluator.score(&[0.1, 0.9, 0.3, 0.5])));
    assert_eq!(gets(&r).saturating_sub(before), 3);
}

#[test]
fn a_cold_feature_set_charges_json_scratch_and_retained_parameter_slots() {
    let r = rig(8 << 20);
    seed(&r);
    let params = vec![""; 512];
    let body = serde_json::json!({"featureset":{"features":[{
        "name":"f","params":params,"template":{"match_all":{}}
    }]}})
    .to_string();
    assert_eq!(
        call(&r, "PUT", "/_ltr/_featureset/many", Some(&body)).status,
        201
    );
    let free = r.budget.available(Pool::OpenIndexes);
    let pressure = r
        .budget
        .try_reserve(
            Pool::OpenIndexes,
            free.saturating_sub((1 << 20) + (64 << 10) + (24 << 10)),
        )
        .expect("pressure");
    let before = gets(&r);
    assert!(matches!(
        r.models.feature_set(None, "many"),
        Err(ResolveError::TooBig(_))
    ));
    assert_eq!(gets(&r).saturating_sub(before), 3);
    assert_eq!(r.models.held(), (0, 0));
    drop(pressure);
    let features = r
        .models
        .feature_set(None, "many")
        .expect("JSON scratch fits");
    let (_, bytes) = r.models.held();
    assert_eq!(features.features[0].params.len(), 512);
    assert!(bytes >= 512_usize.saturating_mul(std::mem::size_of::<String>()));
    assert_eq!(
        free.saturating_sub(r.budget.available(Pool::OpenIndexes)),
        bytes
    );
}
