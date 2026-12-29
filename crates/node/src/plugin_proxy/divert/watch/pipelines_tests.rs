//! Stock indices with a default pipeline in the health report.

use super::*;

#[test]
fn indices_with_a_default_pipeline_are_shown_only_while_their_writes_are_forwarded() {
    let rig = rig("1");
    let node = rig.node("a");
    *rig.java.body.lock().expect("body") = format!(
        r#"{{"logs":{{"settings":{{"index.creation_date":"{created}","index.uuid":"u1","index.default_pipeline":"by-date"}}}},
            ".ds-app-000001":{{"settings":{{"index.creation_date":"{created}","index.uuid":"u2","index.default_pipeline":"parse"}}}},
            "plain":{{"settings":{{"index.creation_date":"{created}","index.uuid":"u3"}}}}}}"#,
        created = NOW - 7_200_000
    );
    node.tick(&leases(&["a"]), NOW);
    assert_eq!(node.warnings(), None, "refused writes are not warned of");
    rig.upstream.apply(&Held(BTreeMap::from([
        ("serverless.stock.upstream", rig.java.origin.clone()),
        ("serverless.stock.health_check_seconds", "1".to_owned()),
        (
            "serverless.stock.forward_default_pipeline",
            "allow".to_owned(),
        ),
    ])));
    later();
    node.tick(&leases(&["a"]), NOW + 1_000);
    let shown = node.warnings().expect("warns");
    assert!(
        shown.contains(r#""default_pipelines":{"count":2,"names":[".ds-app-000001","logs"]}"#),
        "a data stream's backing index too: {shown}"
    );
    assert_eq!(
        rig.java.asked.load(Ordering::SeqCst),
        2,
        "no request beyond the check's one settings read"
    );
}
