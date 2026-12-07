//! docs/specs/security-parity slice 15: with tenancy on, each tenant's saved
//! objects live in its own index and no other tenant or the global namespace
//! sees them (ADR 0180).

use serde_json::Value;

use super::boot_security_dls::{USER, admin};
use super::boot_security_tenants::{node, with};
use oss_node::boot::Node;
use oss_testkit::TempDir;

fn tenancy_on() -> &'static str {
    r#"{"persistent":{"serverless.security.multitenancy.enabled":true}}"#
}

/// A node with the shared `.kibana` index and tenancy on.
fn isolated(dir: &TempDir) -> Node {
    let n = node(dir);
    let mapping = r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#;
    assert_eq!(admin(&n, "PUT", "/.kibana", Some(mapping)).0, 200);
    let on = admin(&n, "PUT", "/_cluster/settings", Some(tenancy_on()));
    assert_eq!(on.0, 200, "{on:?}");
    n
}

fn found(reply: &(u16, String)) -> bool {
    serde_json::from_str::<Value>(&reply.1)
        .map(|v| v["found"] == true)
        .unwrap_or(false)
}

#[test]
fn a_tenants_objects_are_its_own() {
    let dir = TempDir::new("tenant-isolation");
    let n = isolated(&dir);
    let wrote = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/1",
        &["team-a"],
        Some(r#"{"a":1}"#),
    );
    assert_eq!(wrote.0, 201, "{wrote:?}");
    let read = with(&n, USER, "GET", "/.kibana/_doc/1", &["team-a"], None);
    assert!(found(&read), "{read:?}");
    // another tenant, the global namespace and the shared index do not see it
    let other = with(&n, USER, "GET", "/.kibana/_doc/1", &["team-b"], None);
    assert_eq!(other.0, 404, "{other:?}");
    let global = with(&n, USER, "GET", "/.kibana/_doc/1", &["global"], None);
    assert_eq!(global.0, 404, "{global:?}");
    assert_eq!(admin(&n, "GET", "/.kibana/_doc/1", None).0, 404);
    // a read-only tenant cannot write
    let refused = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/2",
        &["team-b"],
        Some(r#"{"a":2}"#),
    );
    assert_eq!(refused.0, 403, "{refused:?}");
    // the tenant's index exists under its derived name and holds the document
    let cat = admin(&n, "GET", "/_cat/indices/.kibana_*?format=json", None);
    assert!(cat.1.contains("teama"), "{cat:?}");
}

#[test]
fn bulk_and_mget_bodies_read_the_same_namespace() {
    let dir = TempDir::new("tenant-bodies");
    let n = isolated(&dir);
    let bulk = "{\"index\":{\"_index\":\".kibana\",\"_id\":\"3\"}}\n{\"a\":3}\n";
    let done = with(
        &n,
        USER,
        "POST",
        "/_bulk?refresh=true",
        &["team-a"],
        Some(bulk),
    );
    assert_eq!(done.0, 200, "{done:?}");
    assert!(done.1.contains("\"errors\":false"), "{done:?}");
    let mget = r#"{"docs":[{"_index":".kibana","_id":"3"}]}"#;
    let mine = with(&n, USER, "POST", "/_mget", &["team-a"], Some(mget));
    assert!(mine.1.contains("\"found\":true"), "{mine:?}");
    let theirs = with(&n, USER, "POST", "/_mget", &["team-b"], Some(mget));
    assert!(!theirs.1.contains("\"found\":true"), "{theirs:?}");
    assert_eq!(admin(&n, "GET", "/.kibana/_doc/3", None).0, 404);
}

#[test]
fn another_tenants_index_and_unlisted_routes_are_refused() {
    let dir = TempDir::new("tenant-refusals");
    let n = isolated(&dir);
    for (method, path) in [
        ("GET", "/.kibana_1234_teamb/_search"),
        ("GET", "/.kibana_x/_search"),
        ("PUT", "/.kibana/_settings"),
        ("POST", "/.kibana/_pit?keep_alive=1m"),
        ("GET", "/.kibana,.kibana_9_x/_search"),
    ] {
        let r = with(
            &n,
            "admin:Adm1n!Password",
            method,
            path,
            &["team-a"],
            Some("{}"),
        );
        assert_eq!(r.0, 501, "{method} {path}: {r:?}");
    }
}

#[test]
fn the_capability_answers_follow_the_cluster_setting() {
    let dir = TempDir::new("tenant-capability");
    let n = node(&dir);
    let off = admin(&n, "GET", "/_plugins/_security/api/tenancy/config", None);
    assert!(off.1.contains("\"multitenancy_enabled\":false"), "{off:?}");
    let body = r#"{"persistent":{"serverless.security.multitenancy.enabled":true}}"#;
    assert_eq!(admin(&n, "PUT", "/_cluster/settings", Some(body)).0, 200);
    let on = admin(&n, "GET", "/_plugins/_security/api/tenancy/config", None);
    assert!(on.1.contains("\"multitenancy_enabled\":true"), "{on:?}");
    assert!(on.1.contains("\"private_tenant_enabled\":true"), "{on:?}");
    let info = with(
        &n,
        USER,
        "GET",
        "/_plugins/_security/dashboardsinfo",
        &[],
        None,
    );
    assert!(
        info.1.contains("\"opensearch_dashboards_mt_enabled\":true"),
        "{info:?}"
    );
}

#[test]
fn two_tenants_whose_names_collide_never_share_an_index() {
    let dir = TempDir::new("tenant-collision");
    let n = node(&dir);
    let admin_put = |path: &str, body: &str| {
        let r = admin(&n, "PUT", path, Some(body));
        assert!(r.0 == 200 || r.0 == 201, "{path}: {r:?}");
    };
    // "x-_y" and "x.@y" share a Java hash and a sanitised suffix.
    let role = r#"{"index_permissions":[{"index_patterns":[".kibana*"],"allowed_actions":["indices_all"]}],
        "tenant_permissions":[{"tenant_patterns":["x-_y","x.@y"],"allowed_actions":["kibana_all_write"]}]}"#;
    admin_put("/_plugins/_security/api/roles/dash", role);
    admin_put("/_plugins/_security/api/tenants/x-_y", "{}");
    admin_put("/_plugins/_security/api/tenants/x.@y", "{}");
    admin_put(
        "/_plugins/_security/api/rolesmapping/dash",
        r#"{"users":["u"]}"#,
    );
    admin_put(
        "/.kibana",
        r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#,
    );
    let on = admin(&n, "PUT", "/_cluster/settings", Some(tenancy_on()));
    assert_eq!(on.0, 200, "{on:?}");
    let first = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/1",
        &["x-_y"],
        Some(r#"{"a":1}"#),
    );
    assert_eq!(first.0, 201, "{first:?}");
    for method in ["GET", "PUT"] {
        let body = (method == "PUT").then_some(r#"{"a":2}"#);
        let clash = with(&n, USER, method, "/.kibana/_doc/1", &["x.@y"], body);
        assert_eq!(clash.0, 409, "{method}: {clash:?}");
    }
}

#[test]
fn concurrent_first_writes_make_one_index_and_all_succeed() {
    let dir = TempDir::new("tenant-concurrent");
    let n = isolated(&dir);
    let addr = n.addr();
    let statuses: Vec<u16> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                scope.spawn(move || {
                    crate::support::request_with(
                        addr,
                        "PUT",
                        &format!("/.kibana/_doc/{i}"),
                        Some(br#"{"a":1}"#),
                        Some("admin:Adm1n!Password"),
                        &[("securitytenant", "team-a")],
                    )
                    .status
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("thread"))
            .collect()
    });
    assert!(statuses.iter().all(|s| *s == 201), "{statuses:?}");
    let cat = admin(&n, "GET", "/_cat/indices/.kibana_*?format=json", None);
    assert_eq!(cat.1.matches("teama").count(), 1, "{cat:?}");
}

#[test]
fn a_deleted_tenant_index_is_recreated_as_the_same_tenants_own_index() {
    let dir = TempDir::new("tenant-deleted");
    let n = isolated(&dir);
    let wrote = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/1",
        &["team-a"],
        Some(r#"{"a":1}"#),
    );
    assert_eq!(wrote.0, 201, "{wrote:?}");
    let physical = format!(".kibana_{}_teama", java_hash("team-a"));
    let gone = admin(&n, "DELETE", &format!("/{physical}"), None);
    assert_eq!(gone.0, 200, "{gone:?}");
    // The write recreates the tenant's own index; it never lands in another.
    let after = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/2",
        &["team-a"],
        Some(r#"{"a":2}"#),
    );
    assert_eq!(after.0, 201, "{after:?}");
    assert!(after.1.contains(&physical), "{after:?}");
}

mod warm_cost {
    //! A warm tenant request makes the store requests its physical-index twin
    //! makes: the hook adds none (ADR 0180, AC-15.4).

    use std::sync::Arc;

    use oss_blob::emulator::http::S3Server;
    use oss_blob::s3::sigv4::Credentials;
    use oss_blob::{BlobStore, Emulator, S3Op};
    use oss_node::boot::{NodeConfig, start};
    use oss_testkit::TempDir;

    use crate::support;

    fn counts(server: &S3Server) -> Vec<u64> {
        S3Op::ALL
            .iter()
            .map(|op| server.store().meter().count(*op))
            .collect()
    }

    /// The fewest of each store operation a request made over three tries.
    fn fewest(server: &S3Server, mut request: impl FnMut() -> u16) -> Vec<u64> {
        let mut best: Option<Vec<u64>> = None;
        for _ in 0..3 {
            let before = counts(server);
            assert_eq!(request(), 200);
            let spent: Vec<u64> = counts(server)
                .iter()
                .zip(&before)
                .map(|(a, b)| a.saturating_sub(*b))
                .collect();
            best = Some(match best {
                None => spent,
                Some(b) => b.iter().zip(&spent).map(|(x, y)| *x.min(y)).collect(),
            });
        }
        best.expect("three tries")
    }

    #[test]
    fn a_warm_tenant_request_makes_the_requests_of_its_physical_twin() {
        let server = S3Server::start(
            Arc::new(Emulator::new(1 << 28, 9)),
            "tenantcost",
            "us-east-1",
            Credentials::new("tenantaccess", "tenantsecret"),
        )
        .expect("the S3 front end");
        let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
        let endpoint = server.endpoint();
        let config = NodeConfig::from_lookup(|key| {
            Some(
                match key {
                    "OSS_NODE_ID" => "n1",
                    "OSS_STORE" => "s3",
                    "OSS_S3_ENDPOINT" => endpoint.as_str(),
                    "OSS_S3_BUCKET" => "tenantcost",
                    "OSS_S3_REGION" => "us-east-1",
                    "OSS_S3_ACCESS_KEY" => "tenantaccess",
                    "OSS_S3_SECRET_KEY" => "tenantsecret",
                    "OSS_SECURITY_ADMIN_USER" => "admin",
                    "OSS_SECURITY_ADMIN_HASH" => hash.as_str(),
                    "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                    _ => return None,
                }
                .to_owned(),
            )
        })
        .expect("valid");
        support::no_lone_change_hook();
        let _dir = TempDir::new("tenant-cost");
        let node = start(&config).expect("starts");
        let admin = "admin:Adm1n!Password";
        let send = |who: &str, method: &str, path: &str, tenant: &[&str], body: Option<&str>| {
            let headers: Vec<(&str, &str)> =
                tenant.iter().map(|t| ("securitytenant", *t)).collect();
            support::request_with(
                node.addr(),
                method,
                path,
                body.map(str::as_bytes),
                Some(who),
                &headers,
            )
            .status
        };
        assert_eq!(
            send(
                admin,
                "PUT",
                "/.kibana",
                &[],
                Some(r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#)
            ),
            200
        );
        assert_eq!(
            send(
                admin,
                "PUT",
                "/_cluster/settings",
                &[],
                Some(r#"{"persistent":{"serverless.security.multitenancy.enabled":true}}"#)
            ),
            200
        );
        let tenant = ["team-a"];
        let _ = send(
            admin,
            "PUT",
            "/_plugins/_security/api/tenants/team-a",
            &[],
            Some("{}"),
        );
        let wrote = send(
            admin,
            "PUT",
            "/.kibana/_doc/1?refresh=true",
            &tenant,
            Some(r#"{"a":1}"#),
        );
        assert_eq!(wrote, 201);
        let physical = format!(".kibana_{}_teama", super::java_hash("team-a"));
        let twin = format!("/{physical}/_doc/1");
        let viewed = fewest(&server, || {
            send(admin, "GET", "/.kibana/_doc/1", &tenant, None)
        });
        let direct = fewest(&server, || send(admin, "GET", &twin, &[], None));
        assert_eq!(viewed, direct, "the hook added store requests");
    }

    /// Tenants made one after another: the store requests of a tenant's first
    /// write and of a warm read do not grow with the tenants already made.
    /// Run by hand: `cargo test ... a_sweep_of_tenants -- --ignored --nocapture`.
    #[test]
    #[ignore = "a sweep, run by hand"]
    fn a_sweep_of_tenants_costs_the_same_requests_each() {
        let tenants: usize = std::env::var("OSS_TENANT_SWEEP")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(400);
        let server = S3Server::start(
            Arc::new(Emulator::new(1 << 30, 9)),
            "tenantsweep",
            "us-east-1",
            Credentials::new("sweepaccess", "sweepsecret"),
        )
        .expect("the S3 front end");
        let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
        let endpoint = server.endpoint();
        let config = NodeConfig::from_lookup(|key| {
            Some(
                match key {
                    "OSS_NODE_ID" => "n1",
                    "OSS_STORE" => "s3",
                    "OSS_S3_ENDPOINT" => endpoint.as_str(),
                    "OSS_S3_BUCKET" => "tenantsweep",
                    "OSS_S3_REGION" => "us-east-1",
                    "OSS_S3_ACCESS_KEY" => "sweepaccess",
                    "OSS_S3_SECRET_KEY" => "sweepsecret",
                    "OSS_SECURITY_ADMIN_USER" => "admin",
                    "OSS_SECURITY_ADMIN_HASH" => hash.as_str(),
                    "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                    _ => return None,
                }
                .to_owned(),
            )
        })
        .expect("valid");
        support::no_lone_change_hook();
        let _dir = TempDir::new("tenant-sweep");
        let node = start(&config).expect("starts");
        let admin = "admin:Adm1n!Password";
        let send = |method: &str, path: &str, tenant: &[&str], body: Option<&str>| {
            let headers: Vec<(&str, &str)> =
                tenant.iter().map(|t| ("securitytenant", *t)).collect();
            support::request_with(
                node.addr(),
                method,
                path,
                body.map(str::as_bytes),
                Some(admin),
                &headers,
            )
            .status
        };
        assert_eq!(
            send(
                "PUT",
                "/.kibana",
                &[],
                Some(r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#)
            ),
            200
        );
        let on = r#"{"persistent":{"serverless.security.multitenancy.enabled":true}}"#;
        assert_eq!(send("PUT", "/_cluster/settings", &[], Some(on)), 200);
        let total = |server: &S3Server| counts(server).iter().sum::<u64>();
        let mut firsts: Vec<(usize, u64)> = Vec::new();
        for i in 0..tenants {
            let name = format!("t{i}");
            assert!(matches!(
                send(
                    "PUT",
                    &format!("/_plugins/_security/api/tenants/{name}"),
                    &[],
                    Some("{}")
                ),
                200 | 201
            ));
            let before = total(&server);
            let status = send(
                "PUT",
                "/.kibana/_doc/1",
                &[name.as_str()],
                Some(r#"{"a":1}"#),
            );
            assert_eq!(status, 201, "{name}");
            if i % (tenants / 8).max(1) == 0 || i + 1 == tenants {
                firsts.push((i, total(&server) - before));
            }
        }
        eprintln!("first write requests by tenant ordinal: {firsts:?}");
        let mut warm = Vec::new();
        for i in [0, tenants / 2, tenants - 1] {
            let name = format!("t{i}");
            let before = total(&server);
            assert_eq!(send("GET", "/.kibana/_doc/1", &[name.as_str()], None), 200);
            warm.push((i, total(&server) - before));
        }
        eprintln!("warm read requests by tenant ordinal: {warm:?}");
        let first = firsts.first().map_or(0, |f| f.1);
        let last = firsts.last().map_or(0, |f| f.1);
        assert!(
            last <= first + first / 2 + 4,
            "first-write cost grew: {firsts:?}"
        );
        let cheapest = warm.iter().map(|w| w.1).min().unwrap_or(0);
        let dearest = warm.iter().map(|w| w.1).max().unwrap_or(0);
        assert!(dearest <= cheapest + 2, "warm read cost grew: {warm:?}");
    }
}

fn java_hash(text: &str) -> i32 {
    oss_node::security_tenant::namespace::java_hash(text)
}

#[test]
fn msearch_headers_read_the_same_namespace() {
    let dir = TempDir::new("tenant-msearch");
    let n = isolated(&dir);
    let wrote = with(
        &n,
        "admin:Adm1n!Password",
        "PUT",
        "/.kibana/_doc/1?refresh=true",
        &["team-a"],
        Some(r#"{"a":1}"#),
    );
    assert_eq!(wrote.0, 201, "{wrote:?}");
    let body = "{\"index\":\".kibana\"}\n{\"query\":{\"match_all\":{}}}\n";
    let mine = with(
        &n,
        "admin:Adm1n!Password",
        "POST",
        "/.kibana/_msearch",
        &["team-a"],
        Some(body),
    );
    assert!(mine.1.contains("\"value\":1"), "{mine:?}");
    let theirs = with(
        &n,
        "admin:Adm1n!Password",
        "POST",
        "/.kibana/_msearch",
        &["team-b"],
        Some(body),
    );
    assert!(!theirs.1.contains("\"value\":1"), "{theirs:?}");
    let named = "{\"index\":\".kibana_1_other\"}\n{}\n";
    let refused = with(
        &n,
        "admin:Adm1n!Password",
        "POST",
        "/.kibana/_msearch",
        &["team-a"],
        Some(named),
    );
    assert!(
        refused.1.contains("not available under a tenant"),
        "{refused:?}"
    );
}

#[test]
fn put_tenancy_config_stores_the_settings_and_securityconfig_follows_them() {
    let dir = TempDir::new("tenant-put-config");
    let n = node(&dir);
    let tenancy = "/_plugins/_security/api/tenancy/config";
    let put = admin(
        &n,
        "PUT",
        tenancy,
        Some(
            r#"{"multitenancy_enabled":true,"private_tenant_enabled":false,"default_tenant":"","preferred_tenants":[]}"#,
        ),
    );
    assert_eq!(put.0, 200, "{put:?}");
    assert!(put.1.contains("\"multitenancy_enabled\":true"), "{put:?}");
    assert!(
        put.1.contains("\"private_tenant_enabled\":false"),
        "{put:?}"
    );
    let config = admin(&n, "GET", "/_plugins/_security/api/securityconfig", None);
    let json: Value = serde_json::from_str(&config.1).expect("json");
    let kibana = &json["config"]["dynamic"]["kibana"];
    assert_eq!(kibana["multitenancy_enabled"], true, "{config:?}");
    assert_eq!(kibana["private_tenant_enabled"], false, "{config:?}");
    // the private tenant is switched off, a stored tenant is served
    let private = with(&n, USER, "GET", "/docs/_count", &["private"], None);
    assert_eq!(private.0, 403, "{private:?}");
    let named = with(&n, USER, "GET", "/docs/_count", &["team-a"], None);
    assert_eq!(named.0, 200, "{named:?}");
    for bad in [
        r#"{"default_tenant":"team-a"}"#,
        r#"{"preferred_tenants":["private"]}"#,
        r#"{"surprise":true}"#,
        r#"{"multitenancy_enabled":"yes"}"#,
    ] {
        let r = admin(&n, "PUT", tenancy, Some(bad));
        assert_eq!(r.0, 400, "{bad}: {r:?}");
    }
    let denied = with(&n, USER, "PUT", tenancy, &[], Some("{}"));
    assert_eq!(denied.0, 403, "{denied:?}");
}
