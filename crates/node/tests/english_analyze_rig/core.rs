//! Core analyzer bounds and store costs through the production HTTP routes.

use super::{call, counts, rig, terms};
use oss_blob::BlobStore;
use serde_json::{Value, json};

// docs/specs/native-core-analyze AC-3 and AC-4
#[test]
fn native_core_calls_keep_cold_open_and_warm_zero_store_costs() {
    for analyzer in ["simple", "whitespace", "stop"] {
        let rig = rig::rig(Some("{}"), 8 << 20);
        let query = json!({"analyzer":analyzer,"text":"The QUICK fox"});
        let before = counts(&rig);
        let bytes = rig.store.store().meter().bytes_read();
        let global = call(&rig, "POST", "/_analyze", &query);
        assert_eq!(global.status, 200, "{}", global.text());
        assert_eq!(counts(&rig), before);
        assert_eq!(rig.store.store().meter().bytes_read(), bytes);
        let indexed = call(&rig, "POST", "/english/_analyze", &query);
        assert_eq!((indexed.status, indexed.text()), (200, global.text()));
        assert_eq!(
            counts(&rig)
                .into_iter()
                .zip(before)
                .map(|(after, before)| after.saturating_sub(before))
                .collect::<Vec<_>>(),
            [2, 1, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            rig.store.store().meter().bytes_read().saturating_sub(bytes),
            364
        );
        let warm = counts(&rig);
        let warm_bytes = rig.store.store().meter().bytes_read();
        let again = call(&rig, "GET", "/english/_analyze", &query);
        assert_eq!((again.status, again.text()), (200, global.text()));
        assert_eq!(counts(&rig), warm);
        assert_eq!(rig.store.store().meter().bytes_read(), warm_bytes);
        let missing = call(&rig, "POST", "/missing/_analyze", &query);
        assert_eq!(missing.status, 404, "{}", missing.text());
        assert!(missing.text().contains("index_not_found_exception"));
    }
}

// docs/specs/native-core-analyze AC-2
#[test]
fn native_core_setup_refuses_a_small_pool_and_releases_the_request() {
    let rig = rig::rig(None, 48 << 10);
    for analyzer in ["simple", "whitespace", "stop"] {
        let reply = call(
            &rig,
            "POST",
            "/_analyze",
            &json!({"analyzer":analyzer,"text":"THE Quick"}),
        );
        assert_eq!(reply.status, 429, "{analyzer}: {}", reply.text());
        let standard = call(&rig, "POST", "/_analyze", &json!({"text":"Running"}));
        assert_eq!(standard.status, 200, "{}", standard.text());
        assert_eq!(terms(&standard), ["running"]);
    }
    assert_eq!(counts(&rig), [0; 7]);
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
}

// docs/specs/native-core-analyze AC-4
#[test]
fn native_core_analysis_keeps_the_token_limit_boundary() {
    let rig = rig::rig(None, 8 << 20);
    for analyzer in ["simple", "whitespace", "stop"] {
        for (count, status) in [(10_000, 200), (10_001, 500)] {
            let reply = call(
                &rig,
                "POST",
                "/_analyze",
                &json!({"analyzer":analyzer,"text":"Quick ".repeat(count)}),
            );
            assert_eq!(reply.status, status, "{analyzer}: {}", reply.text());
            if status == 200 {
                let body: Value = serde_json::from_str(&reply.text()).unwrap();
                assert_eq!(body["tokens"].as_array().unwrap().len(), count);
            } else {
                assert!(reply.text().contains("illegal_state_exception"));
                assert!(reply.text().contains("maximum of [10000]"));
            }
        }
    }
    assert_eq!(rig.service.open_indexes(), 0);
    assert_eq!(counts(&rig), [0; 7]);
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
}
