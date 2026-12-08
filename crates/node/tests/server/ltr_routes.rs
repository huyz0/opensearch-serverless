//! docs/specs/ltr slice 2: the feature store and its routes.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_mem::MemoryBudget;
use oss_node::ltr_route::{LtrService, routes};
use oss_rest::{Router, Server};

const BUF: usize = 1 << 16;
const ACK: &str = r#"{"acknowledged":true}"#;
const SET: &str = r#"{"featureset":{"features":[
  {"name":"title","params":["q"],"template_language":"mustache","template":{"match":{"title":"{{q}}"}}},
  {"name":"views","params":[],"template":{"match_all":{}}}]}}"#;
const LINEAR: &str = r#"{"model":{"name":"lin","model":{"type":"model/linear","definition":"{\"title\":2.0,\"views\":0.5}"}}}"#;

struct Rig {
    server: Server,
    store: Arc<Emulator>,
}

fn rig() -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = Arc::new(LtrService::new(&blobs, "", BUF));
    let router = routes(Router::new(), &service).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, store }
}

fn call(r: &Rig, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    )
}

fn total(r: &Rig, op: S3Op) -> u64 {
    r.store.meter().count(op)
}

// AC-5
#[test]
fn a_store_a_feature_set_and_a_model_are_created_read_replaced_listed_and_deleted() {
    let r = rig();
    // no store yet: 404
    let none = call(&r, "PUT", "/_ltr/_featureset/fs", Some(SET));
    assert_eq!(none.status, 404, "{}", none.text());
    let made = call(&r, "PUT", "/_ltr", None);
    assert_eq!((made.status, made.text().as_str()), (200, ACK));
    let again = call(&r, "PUT", "/_ltr", None);
    assert_eq!(again.status, 400, "{}", again.text());
    assert!(again.text().contains("resource_already_exists_exception"));

    let put = call(&r, "PUT", "/_ltr/_featureset/fs", Some(SET));
    assert_eq!(put.status, 201, "{}", put.text());
    assert!(
        put.text().contains(r#""result":"created""#),
        "{}",
        put.text()
    );
    assert!(
        put.text().contains(r#""_id":"featureset-fs""#),
        "{}",
        put.text()
    );
    let replaced = call(&r, "POST", "/_plugins/_ltr/_featureset/fs", Some(SET));
    assert_eq!(replaced.status, 200, "{}", replaced.text());
    assert!(
        replaced.text().contains(r#""result":"updated""#),
        "{}",
        replaced.text()
    );

    let got = call(&r, "GET", "/_ltr/_featureset/fs", None);
    assert_eq!(got.status, 200, "{}", got.text());
    assert!(
        got.text().contains(r#""found":true"#) && got.text().contains("title"),
        "{}",
        got.text()
    );
    let missing = call(&r, "GET", "/_ltr/_featureset/nope", None);
    assert_eq!(missing.status, 404, "{}", missing.text());
    assert!(
        missing.text().contains(r#""found":false"#),
        "{}",
        missing.text()
    );

    let model = call(
        &r,
        "POST",
        "/_ltr/_featureset/fs/_createmodel",
        Some(LINEAR),
    );
    assert_eq!(model.status, 201, "{}", model.text());
    let read = call(&r, "GET", "/_ltr/_model/lin", None);
    assert_eq!(read.status, 200, "{}", read.text());
    assert!(
        read.text().contains("model/linear") && read.text().contains("feature_set"),
        "{}",
        read.text()
    );

    let sets = call(&r, "GET", "/_ltr/_featureset?prefix=f", None);
    assert!(sets.text().contains(r#""value":1"#), "{}", sets.text());
    let models = call(&r, "GET", "/_ltr/_model", None);
    assert!(models.text().contains(r#""value":1"#), "{}", models.text());
    let stores = call(&r, "GET", "/_ltr", None);
    assert!(
        stores.text().contains(r#""default":true"#),
        "{}",
        stores.text()
    );

    let gone = call(&r, "DELETE", "/_ltr/_model/lin", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
    let again = call(&r, "DELETE", "/_ltr/_model/lin", None);
    assert_eq!(again.status, 404, "{}", again.text());
    assert_eq!(call(&r, "GET", "/_ltr/_model/lin", None).status, 404);
    let deleted = call(&r, "DELETE", "/_ltr", None);
    assert_eq!(deleted.status, 200, "{}", deleted.text());
    assert_eq!(call(&r, "GET", "/_ltr/_featureset/fs", None).status, 404);
}

// AC-5: a named store is its own
#[test]
fn a_named_store_holds_its_own_objects() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_ltr/shop", None).status, 200);
    assert_eq!(
        call(&r, "PUT", "/_ltr/shop/_featureset/fs", Some(SET)).status,
        201
    );
    assert_eq!(
        call(&r, "GET", "/_ltr/shop/_featureset/fs", None).status,
        200
    );
    // the default store was never made
    assert_eq!(call(&r, "GET", "/_ltr/_featureset/fs", None).status, 404);
    let stores = call(&r, "GET", "/_ltr", None);
    assert!(
        stores.text().contains(".ltrstore_shop"),
        "{}",
        stores.text()
    );
    assert_eq!(call(&r, "PUT", "/_ltr/bad%2Fname", None).status, 400);
    assert_eq!(call(&r, "DELETE", "/_ltr/shop", None).status, 200);
    assert_eq!(
        call(&r, "GET", "/_ltr/shop/_featureset/fs", None).status,
        404
    );
}

// AC-5: an invalid object is a 400 with a reason
#[test]
fn an_invalid_feature_set_or_model_is_a_400() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_ltr", None).status, 200);
    for (body, why) in [
        (r#"{}"#, "[featureset]"),
        (r#"{"featureset":{"features":[{"name":"a"}]}}"#, "template"),
        (
            r#"{"featureset":{"features":[{"name":"_a","template":"x"}]}}"#,
            "'_'",
        ),
        (
            r#"{"featureset":{"features":[{"name":"a","template":"x"},{"name":"a","template":"y"}]}}"#,
            "twice",
        ),
        (
            r#"{"featureset":{"name":"other","features":[]}}"#,
            "does not match",
        ),
    ] {
        let put = call(&r, "PUT", "/_ltr/_featureset/fs", Some(body));
        assert_eq!(put.status, 400, "{body}: {}", put.text());
        assert!(put.text().contains(why), "{body}: {}", put.text());
    }
    assert_eq!(
        call(&r, "PUT", "/_ltr/_featureset/_bad", Some(SET)).status,
        400
    );
    assert_eq!(
        call(&r, "PUT", "/_ltr/_featureset/fs", Some("not json")).status,
        400
    );
    assert_eq!(
        call(&r, "PUT", "/_ltr/_featureset/fs", Some(SET)).status,
        201
    );

    let no_set = call(
        &r,
        "POST",
        "/_ltr/_featureset/none/_createmodel",
        Some(LINEAR),
    );
    assert_eq!(no_set.status, 404, "{}", no_set.text());
    for (body, why) in [
        (LINEAR.replace("title", "nope"), "[nope]"),
        (LINEAR.replace("model/linear", "model/other"), "unknown model type"),
        (LINEAR.replace("\"name\":\"lin\",", ""), "needs a [name]"),
        (
            r###"{"model":{"name":"m","model":{"type":"model/ranklib","definition":"## AdaRank\n<ensemble/>"}}}"###.to_owned(),
            "AdaRank",
        ),
    ] {
        let put = call(&r, "POST", "/_ltr/_featureset/fs/_createmodel", Some(body.as_str()));
        assert_eq!(put.status, 400, "{body}: {}", put.text());
        assert!(put.text().contains(why), "{body}: {}", put.text());
    }
}

// AC-7
#[test]
fn addfeatures_extends_a_set_and_createmodel_scores_its_features() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_ltr", None).status, 200);
    let added = call(
        &r,
        "POST",
        "/_ltr/_featureset/grow/_addfeatures",
        Some(r#"{"features":[{"name":"a","template":{"match_all":{}}}]}"#),
    );
    assert_eq!(added.status, 201, "{}", added.text());
    let more = call(
        &r,
        "POST",
        "/_ltr/_featureset/grow/_addfeatures",
        Some(r#"{"features":[{"name":"b","template":{"match_all":{}}}]}"#),
    );
    assert_eq!(more.status, 200, "{}", more.text());
    let dup = call(
        &r,
        "POST",
        "/_ltr/_featureset/grow/_addfeatures",
        Some(r#"{"features":[{"name":"a","template":{"match_all":{}}}]}"#),
    );
    assert_eq!(dup.status, 400, "{}", dup.text());
    let got = call(&r, "GET", "/_ltr/_featureset/grow", None);
    assert!(
        got.text().contains("\"a\"") && got.text().contains("\"b\""),
        "{}",
        got.text()
    );
    let model =
        r#"{"model":{"name":"m","model":{"type":"model/linear","definition":{"a":1.0,"b":2.0}}}}"#;
    assert_eq!(
        call(
            &r,
            "POST",
            "/_ltr/_featureset/grow/_createmodel",
            Some(model)
        )
        .status,
        201
    );
    // a model put with its set embedded
    let embedded = r#"{"model":{"name":"m2","model":{"type":"model/linear","definition":"{\"x\":1}"},
        "feature_set":{"name":"emb","features":[{"name":"x","template":"q"}]}}}"#;
    assert_eq!(
        call(&r, "PUT", "/_ltr/_model/m2", Some(embedded)).status,
        201
    );
    assert_eq!(
        call(&r, "PUT", "/_ltr/_model/other", Some(embedded)).status,
        400
    );
}

// AC-6
#[test]
fn a_put_costs_one_get_and_two_puts_a_read_two_gets_and_nothing_lists() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_ltr", None).status, 200);
    let (gets, puts) = (total(&r, S3Op::Get), total(&r, S3Op::Put));
    assert_eq!(
        call(&r, "PUT", "/_ltr/_featureset/fs", Some(SET)).status,
        201
    );
    assert_eq!(
        (total(&r, S3Op::Get) - gets, total(&r, S3Op::Put) - puts),
        (1, 2),
        "a put"
    );
    let gets = total(&r, S3Op::Get);
    assert_eq!(call(&r, "GET", "/_ltr/_featureset/fs", None).status, 200);
    assert_eq!(total(&r, S3Op::Get) - gets, 2, "a read");
    assert_eq!(total(&r, S3Op::List), 0);
}

// docs/specs/ltr-features AC-1, AC-2, AC-3
#[test]
fn a_standalone_feature_is_put_read_listed_and_deleted_in_its_store() {
    let r = rig();
    let feature =
        r#"{"feature":{"name":"title","params":["q"],"template":{"match":{"title":"{{q}}"}}}}"#;
    // no store yet: 404, and nothing is written
    let none = call(&r, "PUT", "/_ltr/_feature/title", Some(feature));
    assert_eq!(none.status, 404, "{}", none.text());
    assert_eq!(call(&r, "GET", "/_ltr/_feature/title", None).status, 404);
    assert_eq!(call(&r, "GET", "/_ltr/_feature", None).status, 404);
    assert_eq!(call(&r, "PUT", "/_ltr", None).status, 200);
    let put = call(&r, "PUT", "/_ltr/_feature/title", Some(feature));
    assert_eq!(put.status, 201, "{}", put.text());
    let again = call(&r, "POST", "/_ltr/_feature/title", Some(feature));
    assert_eq!(again.status, 200, "{}", again.text());
    let got = call(&r, "GET", "/_ltr/_feature/title", None).text();
    for part in [
        r#""_id":"feature-title""#,
        r#""found":true"#,
        r#""type":"feature""#,
        r#""template_language":"mustache""#,
        r#""params":["q"]"#,
    ] {
        assert!(got.contains(part), "{part} in {got}");
    }
    let other = r#"{"feature":{"name":"views","template":{"match_all":{}}}}"#;
    assert_eq!(
        call(&r, "PUT", "/_ltr/_feature/views", Some(other)).status,
        201
    );
    let page = call(&r, "GET", "/_ltr/_feature?prefix=ti", None).text();
    assert!(
        page.contains(r#""value":1"#) && page.contains("feature-title"),
        "{page}"
    );
    assert!(!page.contains("feature-views"), "{page}");
    // a name that disagrees with the path, or a bad feature, is a 400
    let clash = call(&r, "PUT", "/_ltr/_feature/other", Some(feature));
    assert_eq!(clash.status, 400, "{}", clash.text());
    let empty = call(&r, "PUT", "/_ltr/_feature/x", Some(r#"{"feature":{}}"#));
    assert_eq!(empty.status, 400, "{}", empty.text());
    // features and feature sets are separate objects
    assert_eq!(call(&r, "GET", "/_ltr/_featureset/title", None).status, 404);
    let gone = call(&r, "DELETE", "/_ltr/_feature/title", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
    assert_eq!(call(&r, "GET", "/_ltr/_feature/title", None).status, 404);
    // a named store holds its own
    assert_eq!(call(&r, "PUT", "/_ltr/shop", None).status, 200);
    assert_eq!(
        call(&r, "PUT", "/_ltr/shop/_feature/title", Some(feature)).status,
        201
    );
    assert_eq!(call(&r, "GET", "/_ltr/_feature/title", None).status, 404);
    // deleting the store removes its features
    assert_eq!(call(&r, "DELETE", "/_ltr/shop", None).status, 200);
    assert_eq!(
        call(&r, "GET", "/_ltr/shop/_feature/title", None).status,
        404
    );
}

// docs/specs/ltr-features AC-4
#[test]
fn a_feature_costs_what_a_feature_set_costs_and_nothing_lists() {
    let r = rig();
    let feature = r#"{"feature":{"name":"title","template":{"match_all":{}}}}"#;
    assert_eq!(call(&r, "PUT", "/_ltr", None).status, 200);
    let (lists, gets) = (total(&r, S3Op::List), total(&r, S3Op::Get));
    assert_eq!(
        call(&r, "PUT", "/_ltr/_feature/title", Some(feature)).status,
        201
    );
    assert_eq!(call(&r, "GET", "/_ltr/_feature/title", None).status, 200);
    assert_eq!(call(&r, "GET", "/_ltr/_feature", None).status, 200);
    assert_eq!(total(&r, S3Op::List), lists, "no LIST");
    assert!(total(&r, S3Op::Get) - gets <= 12, "a handful of reads");
}

// docs/specs/ltr-features AC-5
#[test]
fn stored_features_join_a_set_by_name_or_prefix_and_merge_replaces() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_ltr", None).status, 200);
    for (name, field) in [("title_a", "a"), ("title_b", "b"), ("views", "v")] {
        let body = format!(
            r#"{{"feature":{{"name":"{name}","template":{{"match":{{"{field}":"x"}}}}}}}}"#
        );
        assert_eq!(
            call(&r, "PUT", &format!("/_ltr/_feature/{name}"), Some(&body)).status,
            201
        );
    }
    let by_prefix = call(&r, "POST", "/_ltr/_featureset/fs/_addfeatures/title*", None);
    assert_eq!(by_prefix.status, 201, "{}", by_prefix.text());
    let set = call(&r, "GET", "/_ltr/_featureset/fs", None).text();
    assert!(set.contains("title_a") && set.contains("title_b"), "{set}");
    assert!(!set.contains("views"), "{set}");
    // a name already in the set is refused, unless merging
    let dup = call(
        &r,
        "POST",
        "/_ltr/_featureset/fs/_addfeatures/title_a",
        None,
    );
    assert_eq!(dup.status, 400, "{}", dup.text());
    let changed = r#"{"feature":{"name":"title_a","template":{"match":{"z":"x"}}}}"#;
    assert_eq!(
        call(&r, "PUT", "/_ltr/_feature/title_a", Some(changed)).status,
        200
    );
    let merged = call(
        &r,
        "POST",
        "/_ltr/_featureset/fs/_addfeatures/title_a?merge=true",
        None,
    );
    assert_eq!(merged.status, 200, "{}", merged.text());
    let set = call(&r, "GET", "/_ltr/_featureset/fs", None).text();
    assert!(
        set.contains(r#""z":"x""#) && set.matches("title_a").count() == 1,
        "{set}"
    );
    // no match, or a store that was never made, is a 404
    let none = call(&r, "POST", "/_ltr/_featureset/fs/_addfeatures/nope*", None);
    assert_eq!(none.status, 404, "{}", none.text());
    let gone = call(
        &r,
        "POST",
        "/_ltr/other/_featureset/fs/_addfeatures/x",
        None,
    );
    assert_eq!(gone.status, 404, "{}", gone.text());
    // a bad merge flag is a 400
    let bad = call(
        &r,
        "POST",
        "/_ltr/_featureset/fs/_addfeatures/views?merge=maybe",
        None,
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
}

#[test]
fn stock_xgboost_model_upload_uses_the_existing_store_budget() {
    let dump = r#"{"model":{"name":"stock","model":{"type":"model/xgboost+json",
            "feature_normalizers":{},
            "definition":[{"nodeid":0,"depth":0,"split":"title","split_condition":1,
                           "yes":1,"no":2,"missing":2,"children":[
                               {"nodeid":1,"leaf":2},{"nodeid":2,"leaf":5}]}]}}}"#;
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_ltr/shop", None).status, 200);
    assert_eq!(
        call(&r, "PUT", "/_ltr/shop/_featureset/fs", Some(SET)).status,
        201
    );
    let (gets, puts) = (total(&r, S3Op::Get), total(&r, S3Op::Put));
    let put = call(
        &r,
        "POST",
        "/_ltr/shop/_featureset/fs/_createmodel",
        Some(dump),
    );
    assert_eq!(put.status, 201, "{}", put.text());
    assert_eq!(total(&r, S3Op::Get).saturating_sub(gets), 3);
    assert_eq!(total(&r, S3Op::Put).saturating_sub(puts), 2);
    assert_eq!(total(&r, S3Op::List), 0);
    let after_upload = total(&r, S3Op::Get);
    let read = call(&r, "GET", "/_ltr/shop/_model/stock", None);
    assert_eq!(read.status, 200, "{}", read.text());
    assert_eq!(total(&r, S3Op::Get).saturating_sub(after_upload), 2);
    assert_eq!(total(&r, S3Op::Put).saturating_sub(puts), 2);
    assert_eq!(total(&r, S3Op::List), 0);
    let exported: serde_json::Value = serde_json::from_str(&read.text()).unwrap();
    let inner = &exported["_source"]["model"]["model"];
    assert_eq!(inner["definition"][0]["split_condition"], 1);
    assert_eq!(inner["feature_normalizers"], serde_json::json!({}));

    let normalized = dump.replace("stock", "normalized").replace(
        r#""feature_normalizers":{}"#,
        r#""feature_normalizers":{"title":{"standard":{"mean":2,"standard_deviation":1}}}"#,
    );
    let put = call(
        &r,
        "POST",
        "/_ltr/shop/_featureset/fs/_createmodel",
        Some(&normalized),
    );
    assert_eq!(put.status, 201, "{}", put.text());
    assert_eq!(total(&r, S3Op::Put).saturating_sub(puts), 4);
    let after_upload = total(&r, S3Op::Get);
    let read = call(&r, "GET", "/_ltr/shop/_model/normalized", None);
    assert_eq!(read.status, 200, "{}", read.text());
    assert_eq!(total(&r, S3Op::Get).saturating_sub(after_upload), 2);
    let exported: serde_json::Value = serde_json::from_str(&read.text()).unwrap();
    let mean =
        &exported["_source"]["model"]["model"]["feature_normalizers"]["title"]["standard"]["mean"];
    assert_eq!(mean.as_f64(), Some(2.0));
}
