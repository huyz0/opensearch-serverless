//! Stock OpenSearch keys the node reads from the cluster register: checked
//! as stock checks them on update, and stored with no warning.

use super::cluster_support::{call, get, rig};

// docs/specs/ebs-settings AC-8
#[test]
fn the_stock_copy_keys_are_checked_as_stock_checks_them_and_not_warned_on() {
    let r = rig();
    for body in [
        r#"{"persistent":{"indices.recovery.max_bytes_per_sec":"fast"}}"#,
        r#"{"persistent":{"indices.replication.max_bytes_per_sec":"40"}}"#,
        r#"{"persistent":{"cluster.routing.allocation.node_concurrent_outgoing_recoveries":-1}}"#,
    ] {
        let reply = call(&r, "PUT", "/_cluster/settings", Some(body));
        assert_eq!(reply.status, 400, "{body}: {}", reply.text());
    }
    // A good key beside a refused one is not written either.
    let mixed = r#"{"persistent":{"indices.recovery.max_bytes_per_sec":"40mb","cluster.routing.allocation.node_concurrent_recoveries":"x"}}"#;
    assert_eq!(
        call(&r, "PUT", "/_cluster/settings", Some(mixed)).status,
        400
    );
    assert_eq!(
        get(&r, "/_cluster/settings").text(),
        r#"{"persistent":{},"transient":{}}"#
    );
    let set = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(concat!(
            r#"{"persistent":{"indices.recovery.max_bytes_per_sec":"40mb","#,
            r#""indices.replication.max_bytes_per_sec":-1,"#,
            r#""cluster.routing.allocation.node_concurrent_outgoing_recoveries":4}}"#
        )),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert_eq!(set.header("warning"), None, "the node reads them");
}

// docs/specs/ebs-disk-weights AC-1
#[test]
fn the_stock_disk_watermarks_are_checked_together_and_not_warned_on() {
    let r = rig();
    for body in [
        r#"{"persistent":{"cluster.routing.allocation.disk.watermark.low":"fast"}}"#,
        r#"{"persistent":{"cluster.routing.allocation.disk.threshold_enabled":"yes"}}"#,
        // Out of order against the defaults, or mixing kinds.
        r#"{"persistent":{"cluster.routing.allocation.disk.watermark.low":"92%"}}"#,
        r#"{"persistent":{"cluster.routing.allocation.disk.watermark.flood_stage":"10gb"}}"#,
    ] {
        let reply = call(&r, "PUT", "/_cluster/settings", Some(body));
        assert_eq!(reply.status, 400, "{body}: {}", reply.text());
    }
    assert_eq!(
        get(&r, "/_cluster/settings").text(),
        r#"{"persistent":{},"transient":{}}"#
    );
    let set = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(concat!(
            r#"{"persistent":{"cluster.routing.allocation.disk.watermark.low":"50gb","#,
            r#""cluster.routing.allocation.disk.watermark.high":"20gb","#,
            r#""cluster.routing.allocation.disk.watermark.flood_stage":"5gb","#,
            r#""cluster.routing.allocation.disk.threshold_enabled":false}}"#
        )),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert_eq!(set.header("warning"), None, "the node reads them");
    // Against what the register holds now: high above low's free bytes.
    let over = r#"{"persistent":{"cluster.routing.allocation.disk.watermark.high":"60gb"}}"#;
    let reply = call(&r, "PUT", "/_cluster/settings", Some(over));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("less than high"), "{}", reply.text());
}
