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
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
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
        let headers: Vec<(&str, &str)> = tenant.iter().map(|t| ("securitytenant", *t)).collect();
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
    let physical = format!(
        ".kibana_{}_teama",
        oss_node::security_tenant::namespace::java_hash("team-a")
    );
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
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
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
        let headers: Vec<(&str, &str)> = tenant.iter().map(|t| ("securitytenant", *t)).collect();
        support::request_with(
            node.addr(),
            method,
            path,
            body.map(str::as_bytes),
            Some(admin),
            &headers,
        )
    };
    // A refusal names its reason in the body: keep it in the message.
    let said = |reply: &support::Reply| {
        format!("{} {}", reply.status, String::from_utf8_lossy(&reply.body))
    };
    let made = send(
        "PUT",
        "/.kibana",
        &[],
        Some(r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", said(&made));
    let on = r#"{"persistent":{"serverless.security.multitenancy.enabled":true}}"#;
    let set = send("PUT", "/_cluster/settings", &[], Some(on));
    assert_eq!(set.status, 200, "{}", said(&set));
    let total = |server: &S3Server| counts(server).iter().sum::<u64>();
    let mut firsts: Vec<(usize, u64)> = Vec::new();
    for i in 0..tenants {
        let name = format!("t{i}");
        let made = send(
            "PUT",
            &format!("/_plugins/_security/api/tenants/{name}"),
            &[],
            Some("{}"),
        );
        assert!(matches!(made.status, 200 | 201), "{name}: {}", said(&made));
        let before = total(&server);
        let wrote = send(
            "PUT",
            "/.kibana/_doc/1",
            &[name.as_str()],
            Some(r#"{"a":1}"#),
        );
        assert_eq!(wrote.status, 201, "{name}: {}", said(&wrote));
        if i % (tenants / 8).max(1) == 0 || i + 1 == tenants {
            firsts.push((i, total(&server) - before));
        }
    }
    eprintln!("first write requests by tenant ordinal: {firsts:?}");
    let mut warm = Vec::new();
    for i in [0, tenants / 2, tenants - 1] {
        let name = format!("t{i}");
        let before = total(&server);
        let read = send("GET", "/.kibana/_doc/1", &[name.as_str()], None);
        assert_eq!(read.status, 200, "{name}: {}", said(&read));
        warm.push((i, total(&server) - before));
    }
    eprintln!("warm read requests by tenant ordinal: {warm:?}");
    // Latency of a warm request through the hook against its physical twin
    // (same index addressed directly), spread over every tenant.
    let timed = |tenant: bool, method: &str, suffix: &str, body: Option<&str>| {
        let mut micros: Vec<u128> = Vec::new();
        for round in 0..(600 / tenants.max(1)).max(2) {
            for i in 0..tenants {
                let name = format!("t{i}");
                let physical = format!(
                    ".kibana_{}_{}",
                    oss_node::security_tenant::namespace::java_hash(&name),
                    name
                );
                let path = if tenant {
                    format!("/.kibana{suffix}")
                } else {
                    format!("/{physical}{suffix}")
                };
                let headers: &[&str] = if tenant { &[name.as_str()] } else { &[] };
                let started = std::time::Instant::now();
                let reply = send(method, &path, headers, body);
                micros.push(started.elapsed().as_micros());
                assert!(
                    reply.status < 300,
                    "{method} {path} round {round}: {}",
                    said(&reply)
                );
            }
        }
        micros.sort_unstable();
        let at = |q: f64| micros[((micros.len() as f64 * q) as usize).min(micros.len() - 1)];
        (at(0.5), at(0.99))
    };
    for (label, method, suffix, body) in [
        ("get", "GET", "/_doc/1", None),
        ("put", "PUT", "/_doc/2", Some(r#"{"a":2}"#)),
        (
            "search",
            "POST",
            "/_search",
            Some(r#"{"query":{"match_all":{}}}"#),
        ),
    ] {
        // Twin first, then through the hook, then the twin again: the second
        // twin run shows whether order (cold indexes) explains a difference.
        let twin = timed(false, method, suffix, body);
        let via = timed(true, method, suffix, body);
        let twin2 = timed(false, method, suffix, body);
        eprintln!("latency {label} second twin run {twin2:?}");
        eprintln!("latency {label} (p50, p99 micros) through hook {via:?} twin {twin:?}");
    }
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
