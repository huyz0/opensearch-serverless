//! docs/specs/serverless-clusters, forwards: two serverless clusters, each
//! one node on its own root, each sending a request naming only the other's
//! names to it, marked as a hop, and serving its own.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::support;

pub(crate) fn boot(root: &std::path::Path, id: &str) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

pub(crate) fn send(node: &Node, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    let r = support::request(node.addr(), method, path, body.map(str::as_bytes));
    (r.status, r.text())
}

pub(crate) fn map(node: &Node, this: &str, origins: &str, slots: &str) {
    let body = format!(
        r#"{{"persistent":{{"serverless.clusters.origins":"{origins}","serverless.clusters.self":"{this}","serverless.clusters.slots":"{slots}"}}}}"#
    );
    let (status, text) = send(node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(status, 200, "{text}");
}

// AC-10, AC-11, AC-12, AC-13
#[test]
fn a_request_naming_another_clusters_names_is_served_by_that_cluster() {
    let (dir_a, dir_b) = (TempDir::new("clusters-a"), TempDir::new("clusters-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // tenant-42 -> 3554 (a), globex -> 12846 (b), initech -> 11329: b by
    // a's map, a by b's, as two maps that disagree during a rollout.
    map(&a, "a", &origins, "1;_;0-8000=a;8001-16383=b");
    map(&b, "b", &origins, "1;_;0-12000=a;12001-16383=b");

    // A create sent to a lands in b, and reads through either.
    let (status, text) = send(&a, "PUT", "/globex_x", Some("{}"));
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&b, "GET", "/globex_x", None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(
        &a,
        "PUT",
        "/globex_x/_doc/1?refresh=true",
        Some(r#"{"n":1}"#),
    );
    assert!(status == 200 || status == 201, "{status} {text}");
    let (status, text) = send(&a, "GET", "/globex_x/_doc/1", None);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""n":1"#), "{text}");
    let (status, text) = send(&b, "GET", "/globex_x/_count", None);
    assert!(text.contains(r#""count":1"#), "{status} {text}");
    // A root route naming it is served by b too.
    let (status, text) = send(&a, "GET", "/_cat/indices/globex_x?h=index", None);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("globex_x"), "{text}");

    // Its own names stay here.
    let (status, text) = send(&a, "PUT", "/tenant-42_x", Some("{}"));
    assert_eq!(status, 200, "{text}");
    // b serves it through a.
    let (status, text) = send(&b, "GET", "/_cat/indices/tenant-42_x?h=index", None);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("tenant-42_x"), "{text}");

    // Two clusters' names in one request are refused, on a root route too.
    let (status, text) = send(&a, "GET", "/_cat/indices/globex_x,tenant-42_x", None);
    assert_eq!(status, 400, "{text}");
    let (status, text) = send(&a, "GET", "/globex_x,tenant-42_x/_search", None);
    assert_eq!(status, 400, "{text}");
    // The refusal lists only the names this cluster does not hold.
    assert!(text.contains("[globex_x]"), "{text}");

    // b does not own initech's slot by its map: it answers moved, and a
    // answers the client 503 to retry, never a second hop.
    let (status, text) = send(&a, "PUT", "/initech_x", Some("{}"));
    assert_eq!(status, 503, "{text}");
    assert!(text.contains("no longer owns"), "{text}");

    // A marked request at the owner is served there.
    let r = support::request_with(
        b.addr(),
        "GET",
        "/globex_x/_count",
        None,
        None,
        &[("x-serverless-hop", "a;1;16384/_")],
    );
    assert_eq!(r.status, 200, "{}", r.text());

    // A client's own marker is no hop: a refuses a name it does not own.
    let r = support::request_with(
        a.addr(),
        "GET",
        "/globex_x/_search",
        None,
        None,
        &[("x-serverless-hop", "b;1;16384/_")],
    );
    assert_eq!(r.status, 409, "{}", r.text());
}

// AC-15
#[test]
fn every_root_route_naming_indices_is_placed_by_them() {
    // Every optional surface on, so its routes are registered too.
    let config = oss_node::assemble::Config {
        index_templates: true,
        ingest_pipelines: true,
        geo: true,
        snapshots: true,
        snapshots_take: true,
        snapshots_restore: true,
        security: true,
        security_admin: Some((
            "admin".into(),
            bcrypt::hash("Adm1n!Password", 4).expect("hash"),
        )),
        security_bcrypt_cost: 4,
        plugin_upstreams: vec!["http://127.0.0.1:1".into()],
        ..crate::assemble::config()
    };
    oss_node::plugin_gates::PluginGates::set(&config.live.knn, true);
    let (node, _, _) = crate::assemble::assembled_with(&config, 256 << 20);
    let routes = node.router().routes();
    assert!(routes.len() > 100, "{}", routes.len());
    let missing: Vec<&str> = routes
        .iter()
        .map(|(_, pattern)| *pattern)
        .filter(|pattern| !oss_node::plugin_proxy::slot_route_classified(pattern))
        .collect();
    assert!(missing.is_empty(), "not placed and not listed: {missing:?}");
}
