//! docs/specs/serverless-clusters, alias changes: a body naming indices and
//! aliases is placed by every name it adds, served by the one cluster that
//! holds them all, and refused when they span clusters.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

const ELSEWHERE: &str = "the request names indices that another serverless cluster holds";

fn expect(reply: (u16, String), status: u16) -> String {
    assert_eq!(reply.0, status, "{}", reply.1);
    reply.1
}

fn refused(reply: (u16, String)) {
    let text = expect(reply, 400);
    assert!(text.contains(ELSEWHERE), "{text}");
}

fn actions(list: &str) -> String {
    format!(r#"{{"actions":[{list}]}}"#)
}

// AC-20
#[test]
fn an_alias_change_is_served_where_its_names_are_held() {
    let (dir_a, dir_b) = (TempDir::new("aliases-a"), TempDir::new("aliases-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    // Made before the map is set: an alias here that the map will place
    // with another cluster.
    expect(send(&a, "PUT", "/tenant-42_x", Some("{}")), 200);
    expect(send(&a, "PUT", "/tenant-42_x/_alias/globex_all", None), 200);
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // tenant-42 -> 3554 (a), globex -> 12846 (b).
    let slots = "1;_;0-8000=a;8001-16383=b";
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    expect(send(&a, "PUT", "/globex_x", Some("{}")), 200);
    // Names one other cluster holds are changed there.
    let add = actions(r#"{"add":{"index":"globex_x","alias":"globex_read"}}"#);
    expect(send(&a, "POST", "/_aliases", Some(&add)), 200);
    let text = expect(send(&b, "GET", "/_alias/globex_read", None), 200);
    assert!(text.contains("globex_x"), "{text}");
    // Names this cluster holds are changed here.
    let add =
        actions(r#"{"add":{"index":"tenant-42_x","alias":"tenant-42_all","is_write_index":true}}"#);
    expect(send(&a, "POST", "/_aliases", Some(&add)), 200);
    let text = expect(send(&a, "GET", "/_alias/tenant-42_all", None), 200);
    assert!(text.contains("tenant-42_x"), "{text}");
    // The alias path's body may name another cluster's index and alias.
    let body = r#"{"index":"globex_x","alias":"globex_put"}"#;
    expect(send(&a, "PUT", "/_alias", Some(body)), 200);
    let text = expect(send(&b, "GET", "/_alias/globex_put", None), 200);
    assert!(text.contains("globex_x"), "{text}");
    // Beside a path index this cluster holds, that spans clusters.
    refused(send(
        &a,
        "PUT",
        "/tenant-42_x/_alias/globex_put",
        Some(body),
    ));
    // Names of two clusters are refused, and nothing is changed.
    let both = actions(
        r#"{"add":{"index":"tenant-42_x","alias":"tenant-42_read"}},{"add":{"index":"globex_x","alias":"globex_more"}}"#,
    );
    refused(send(&a, "POST", "/_aliases", Some(&both)));
    expect(send(&a, "GET", "/_alias/tenant-42_read", None), 404);
    expect(send(&b, "GET", "/_alias/globex_more", None), 404);
    // Adding this cluster's index to an alias the map places elsewhere is
    // refused, through any route that adds one.
    let join = actions(r#"{"add":{"index":"tenant-42_x","alias":"globex_all"}}"#);
    refused(send(&a, "POST", "/_aliases", Some(&join)));
    refused(send(&a, "PUT", "/tenant-42_x/_alias/globex_all", None));
    let create = r#"{"aliases":{"globex_all":{}}}"#;
    refused(send(&a, "PUT", "/tenant-42_y", Some(create)));
    expect(send(&a, "GET", "/tenant-42_y", None), 404);
    let rollover = r#"{"aliases":{"globex_all":{}}}"#;
    refused(send(
        &a,
        "POST",
        "/tenant-42_all/_rollover/tenant-42_z",
        Some(rollover),
    ));
    expect(send(&a, "GET", "/tenant-42_z", None), 404);
    // Taking this cluster's index out of it is served here.
    let out = actions(r#"{"remove":{"index":"tenant-42_x","alias":"globex_all"}}"#);
    expect(send(&a, "POST", "/_aliases", Some(&out)), 200);
    let text = expect(send(&a, "GET", "/tenant-42_x/_alias", None), 200);
    assert!(!text.contains("globex_all"), "{text}");
}
