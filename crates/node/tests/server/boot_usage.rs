//! docs/specs/store-usage-wiring: a node's store usage over REST.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &std::path::Path, usage: Option<&str>) -> Node {
    boot_with(root, usage, None)
}

/// A node over `root`, with `extensions` percent of the page cache for modules when given.
fn boot_with(root: &std::path::Path, usage: Option<&str>, extensions: Option<&str>) -> Node {
    boot_as(root, usage, extensions, None)
}

/// As [`boot_with`], with security on and `admin` (a user and a bcrypt hash) when given.
fn boot_as(
    root: &std::path::Path,
    usage: Option<&str>,
    extensions: Option<&str>,
    admin: Option<(&str, &str)>,
) -> Node {
    let root = root.display().to_string();
    let lookup = |key: &str| match key {
        "OSS_SECURITY_ADMIN_USER" => admin.map(|(user, _)| user.to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => admin.map(|(_, hash)| hash.to_owned()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        "OSS_STORE_USAGE" => usage.map(str::to_owned),
        "OSS_TENANT_TICK_MS" => Some("20".to_owned()),
        "OSS_EXTENSIONS_PERCENT" => extensions.map(str::to_owned),
        _ => None,
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

// AC-2
#[test]
fn a_node_with_store_usage_on_charges_an_index_and_the_node() {
    let dir = TempDir::new("boot-usage");
    let node = boot(dir.path(), Some("true"));
    assert_eq!(call(&node, "PUT", "/logs", None).status, 200);
    assert_eq!(
        call(&node, "PUT", "/logs/_doc/1", Some(r#"{"n":1}"#)).status,
        201
    );
    assert_eq!(call(&node, "POST", "/logs/_refresh", None).status, 200);
    let usage = call(&node, "GET", "/_serverless/usage", None);
    assert_eq!(usage.status, 200, "{}", usage.text());
    let body = usage.text();
    assert!(body.contains("\"node_id\":\"n1\""), "{body}");
    assert!(body.contains("\"metered\":true"), "{body}");
    // The index's descriptor register was written for it; the leases and
    // members were the node's.
    assert!(body.contains("\"logs\":{\"cost_units\":"), "{body}");
    assert!(body.contains("\"_node\":{\"cost_units\":"), "{body}");
    assert!(body.contains("\"_other\":{\"cost_units\":0.000"), "{body}");
}

// AC-3
#[test]
fn a_node_without_store_usage_serves_no_usage_route() {
    let dir = TempDir::new("boot-usage-off");
    let node = boot(dir.path(), Some("false"));
    let reply = call(&node, "GET", "/_serverless/usage", None);
    assert_ne!(reply.status, 200, "{}", reply.text());
    assert!(!reply.text().contains("cost_units"));
    // docs/specs/prometheus-metrics AC-5: no ledger, no metrics route.
    let metrics = call(&node, "GET", "/_prometheus/metrics", None);
    assert_ne!(metrics.status, 200, "{}", metrics.text());
}

// AC-3
#[test]
fn a_node_with_no_store_usage_setting_serves_the_usage_route() {
    let dir = TempDir::new("boot-usage-default");
    let node = boot(dir.path(), None);
    let reply = call(&node, "GET", "/_serverless/usage", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(reply.text().contains("cost_units"), "{}", reply.text());
    // docs/specs/prometheus-metrics: the node's own request counts and pools.
    let metrics = call(&node, "GET", "/_prometheus/metrics", None);
    assert_eq!(metrics.status, 200, "{}", metrics.text());
    let text = metrics.text();
    assert!(text.contains("oss_s3_requests_total{op=\"put\"}"), "{text}");
    assert!(
        text.contains("oss_memory_pool_limit_bytes{pool=\"page_cache\"}"),
        "{text}"
    );
}

// docs/specs/prometheus-metrics AC-5: the usage and metrics routes are the administrator's.
#[test]
fn a_user_without_the_administrator_role_is_refused_the_usage_and_metrics_routes() {
    let dir = TempDir::new("boot-usage-authz");
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let node = boot_as(dir.path(), None, None, Some(("admin", &hash)));
    let as_user = |who: &str, method: &str, target: &str, body: Option<&str>| {
        support::request_as(
            node.addr(),
            method,
            target,
            body.map(str::as_bytes),
            Some(who),
        )
    };
    let admin = "admin:Adm1n!Password";
    let made = as_user(
        admin,
        "PUT",
        "/_plugins/_security/api/internalusers/u",
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    assert_eq!(made.status, 201, "{}", made.text());
    for target in ["/_serverless/usage", "/_prometheus/metrics"] {
        let allowed = as_user(admin, "GET", target, None);
        assert_eq!(allowed.status, 200, "{target}: {}", allowed.text());
        let refused = as_user("u:Zz9!longEnough", "GET", target, None);
        assert_eq!(refused.status, 403, "{target}: {}", refused.text());
        assert!(!refused.text().contains("cost_units"), "{}", refused.text());
        let anonymous = support::request(node.addr(), "GET", target, None);
        assert_eq!(anonymous.status, 401, "{target}: {}", anonymous.text());
    }
}

// docs/specs/tenant-levels-wiring AC-8
#[test]
fn an_index_created_with_a_bucket_group_bills_to_that_tenant() {
    let dir = TempDir::new("boot-tenants");
    let node = boot(dir.path(), Some("true"));
    let made = call(
        &node,
        "PUT",
        "/logs-a",
        Some(r#"{"settings":{"index.serverless.bucket_group":"acme"}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    assert_eq!(call(&node, "PUT", "/plain", None).status, 200);
    for index in ["logs-a", "plain"] {
        let put = call(
            &node,
            "PUT",
            &format!("/{index}/_doc/1"),
            Some(r#"{"n":1}"#),
        );
        assert_eq!(put.status, 201, "{}", put.text());
    }
    let started = std::time::Instant::now();
    loop {
        let body = call(&node, "GET", "/_serverless/usage", None).text();
        if body.contains("\"acme\":{\"level\"") && body.contains("\"plain\":{\"level\"") {
            assert!(!body.contains("\"tenants\":{\"logs-a\""), "{body}");
            assert!(!body.contains("\"logs-a\":{\"level\""), "{body}");
            return;
        }
        assert!(started.elapsed().as_secs() < 10, "{body}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A module that follows the ABI and answers every call with the three bytes
/// `abc`.
#[cfg(feature = "extensions")]
fn answering_module() -> Vec<u8> {
    const DESCRIPTOR: &str = r#"{"name":"usage_test","version":"1.0.0","abi":"1.0","io_bytes":1024,"max_concurrent_calls":4,"points":[{"id":"echo","version":"1.0.0"}]}"#;
    let escaped: String = DESCRIPTOR.bytes().map(|b| format!("\\{b:02x}")).collect();
    wat::parse_str(format!(
        r#"(module
  (memory (export "memory") 4)
  (data (i32.const 0) "{escaped}")
  (data (i32.const 1000) "abc")
  (func (export "oss_abi_version") (result i32) (i32.const 65536))
  (func (export "oss_describe") (result i32)
    (memory.copy (i32.const 131072) (i32.const 0) (i32.const {len})) (i32.const {len}))
  (func (export "oss_input_region") (result i32) (i32.const 65536))
  (func (export "oss_output_region") (result i32) (i32.const 131072))
  (func (export "oss_result_len") (result i32) (i32.const 3))
  (func (export "oss_call") (param i32 i32 i32) (result i32)
    (memory.copy (i32.const 131072) (i32.const 1000) (i32.const 3)) (i32.const 0)))"#,
        len = DESCRIPTOR.len()
    ))
    .expect("valid module")
}

// docs/specs/extension-analyzer AC-17: the counters are on the usage route
#[cfg(feature = "extensions")]
#[test]
fn a_tenants_module_calls_appear_on_the_usage_route_of_a_running_node() {
    let dir = TempDir::new("boot-usage-extensions");
    let node = boot(dir.path(), Some("true"));
    let before = call(&node, "GET", "/_serverless/usage", None).text();
    assert!(
        !before.contains("usage-route-tenant"),
        "no calls yet for this tenant: {before}"
    );
    let module = oss_node::extension_host::host()
        .load(
            &answering_module(),
            std::sync::Arc::new(oss_ext_wasm::Unbounded),
        )
        .expect("loads");
    for _ in 0..3 {
        assert_eq!(
            module
                .call("usage-route-tenant", 0, b"hello")
                .expect("call"),
            b"abc"
        );
    }
    let body = call(&node, "GET", "/_serverless/usage", None).text();
    let at = body
        .find("\"usage-route-tenant\":{\"calls\":3,")
        .unwrap_or_else(|| panic!("the tenant's counters are in the body: {body}"));
    let counters = &body[at..];
    assert!(
        counters.contains("\"input_bytes\":15,\"output_bytes\":9}"),
        "{counters}"
    );
}

// docs/specs/tenant-cost-settings-update AC-1, AC-2, AC-3
#[test]
fn a_settings_update_moves_a_tenant_to_another_budget_at_once() {
    let dir = TempDir::new("boot-tenant-budget");
    let node = boot(dir.path(), Some("true"));
    let made = call(
        &node,
        "PUT",
        "/costly",
        Some(r#"{"settings":{"index.serverless.cost.tier":"small"}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let put = call(&node, "PUT", "/costly/_doc/1", Some(r#"{"n":1}"#));
    assert_eq!(put.status, 201, "{}", put.text());
    let budget_is = |wanted: &str| {
        let started = std::time::Instant::now();
        loop {
            let body = call(&node, "GET", "/_serverless/usage", None).text();
            if body.contains("\"costly\":{\"level\"") && body.contains(wanted) {
                return;
            }
            assert!(started.elapsed().as_secs() < 10, "{wanted}: {body}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    budget_is("\"budget_per_minute\":20,");
    let update = |body: &str| call(&node, "PUT", "/costly/_settings", Some(body));
    let moved = update(r#"{"index.serverless.cost.budget":"7"}"#);
    assert_eq!(moved.status, 200, "{}", moved.text());
    budget_is("\"budget_per_minute\":7,");
    for bad in [
        r#"{"index.serverless.cost.tier":"huge"}"#,
        r#"{"index.serverless.cost.budget":"0"}"#,
        r#"{"index.serverless.cost.budget":"lots"}"#,
    ] {
        let refused = update(bad);
        assert_eq!(refused.status, 400, "{bad}: {}", refused.text());
    }
    let group = update(r#"{"index.serverless.bucket_group":"other"}"#);
    assert_eq!(group.status, 501, "{}", group.text());
    let cleared = update(r#"{"index.serverless.cost.budget":null}"#);
    assert_eq!(cleared.status, 200, "{}", cleared.text());
    budget_is("\"budget_per_minute\":20,");
}

/// One request on its own connection with extra request headers; the reply's
/// head, lowercased, and its status.
fn with_headers(node: &Node, method: &str, target: &str, extra: &str, body: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(node.addr()).expect("connects");
    let head = format!(
        "{method} {target} HTTP/1.1\r\nhost: test\r\nconnection: close\r\n{extra}content-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).expect("sends");
    s.write_all(body.as_bytes()).expect("sends");
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
        }
    }
    let text = String::from_utf8_lossy(&raw).to_lowercase();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("a status");
    let head_end = text.find("\r\n\r\n").unwrap_or(text.len());
    (status, text[..head_end].to_owned())
}

fn cost_of(head: &str) -> Option<&str> {
    head.lines()
        .find_map(|l| l.strip_prefix("x-opensearch-serverless-cost: "))
}

const ASK: &str = "x-opensearch-serverless-cost: report\r\n";

// docs/specs/request-cost-header AC-1, AC-2, AC-3, AC-5
#[test]
fn a_request_that_asks_is_told_what_its_store_requests_cost() {
    let dir = TempDir::new("boot-cost-header");
    let node = boot(dir.path(), Some("true"));
    assert_eq!(call(&node, "PUT", "/costs", None).status, 200);
    let put = call(&node, "PUT", "/costs/_doc/1", Some(r#"{"n":1}"#));
    assert_eq!(put.status, 201, "{}", put.text());
    assert_eq!(call(&node, "POST", "/costs/_refresh", None).status, 200);
    let (status, head) = with_headers(&node, "POST", "/costs/_search", ASK, "{}");
    assert_eq!(status, 200, "{head}");
    let value = cost_of(&head).unwrap_or_else(|| panic!("a cost header: {head}"));
    assert!(
        value.starts_with("get=") && value.contains(";bytes_read="),
        "{value}"
    );
    assert!(value.ends_with(";node=n1;scope=node"), "{value}");
    assert!(
        !value.contains("units=0.000"),
        "a search reads the store: {value}"
    );
    let (status, head) = with_headers(&node, "POST", "/costs/_search", "", "{}");
    assert_eq!(status, 200, "{head}");
    assert!(cost_of(&head).is_none(), "no ask, no header: {head}");
    let msearch = "{\"index\":\"costs\"}\n{}\n";
    let (status, head) = with_headers(&node, "POST", "/_msearch", ASK, msearch);
    assert_eq!(status, 200, "{head}");
    assert!(
        cost_of(&head).is_none(),
        "a streamed head carries none: {head}"
    );
}

// docs/specs/request-cost-window AC-8
#[test]
fn a_write_that_asks_is_told_its_share_of_the_log_put() {
    let dir = TempDir::new("boot-cost-write");
    let node = boot(dir.path(), Some("true"));
    assert_eq!(call(&node, "PUT", "/costs", None).status, 200);
    assert_eq!(
        call(&node, "PUT", "/costs/_doc/1", Some(r#"{"n":1}"#)).status,
        201
    );
    let (status, head) = with_headers(&node, "PUT", "/costs/_doc/2", ASK, r#"{"n":2}"#);
    assert_eq!(status, 201, "{head}");
    let value = cost_of(&head).unwrap_or_else(|| panic!("a cost header: {head}"));
    // Alone in its window, the write's share of the log's one PUT is whole.
    assert!(value.contains(";put=1;"), "{value}");
    assert!(value.contains(";bytes_written="), "{value}");
    assert!(!value.contains(";bytes_written=0;"), "{value}");
}

// docs/specs/request-cost-header AC-4
#[test]
fn a_node_with_store_usage_off_sends_no_cost_header() {
    let dir = TempDir::new("boot-cost-header-off");
    let node = boot(dir.path(), Some("false"));
    assert_eq!(call(&node, "PUT", "/costs", None).status, 200);
    let (status, head) = with_headers(&node, "POST", "/costs/_search", ASK, "{}");
    assert_eq!(status, 200, "{head}");
    assert!(cost_of(&head).is_none(), "{head}");
}

// docs/specs/extension-refusal-metric: the count a booted node's writer makes
#[cfg(feature = "extensions")]
#[test]
fn a_write_to_an_index_pinning_a_module_the_store_lacks_moves_the_refusal_metric() {
    use oss_blob::{BlobStore, FsStore};

    let dir = TempDir::new("boot-refusal-metric");
    let absent = "f".repeat(64);
    FsStore::new(dir.path())
        .expect("store")
        .create_register(
            "indices/logs",
            super::pinned_read::descriptor(&absent, 10_000_000, 10_000).as_bytes(),
        )
        .expect("descriptor");
    let node = boot_with(dir.path(), Some("true"), Some("5"));
    let sample = |node: &Node| {
        let body = call(node, "GET", "/_prometheus/metrics", None).text();
        let line = body
            .lines()
            .find(|l| l.starts_with(r#"oss_extension_open_refused_total{reason="unavailable"}"#))
            .unwrap_or_else(|| panic!("the family is served: {body}"));
        line.rsplit(' ')
            .next()
            .expect("value")
            .parse::<u64>()
            .expect("a count")
    };
    let before = sample(&node);
    let wrote = call(&node, "PUT", "/logs/_doc/1", Some(r#"{"t":"hello"}"#));
    assert_ne!(wrote.status, 200, "{}", wrote.text());
    assert!(
        wrote.text().contains("extension_unavailable"),
        "{}",
        wrote.text()
    );
    assert!(sample(&node) > before, "the refusal was counted");
}

// docs/specs/request-counters AC-1, AC-2, AC-4
#[test]
fn a_booted_node_counts_its_requests_by_kind_and_times_them() {
    let dir = TempDir::new("boot-request-counters");
    let node = boot(dir.path(), Some("true"));
    assert_eq!(call(&node, "PUT", "/logs", None).status, 200);
    for id in ["1", "2"] {
        let doc = call(
            &node,
            "PUT",
            &format!("/logs/_doc/{id}"),
            Some(r#"{"n":1}"#),
        );
        assert_eq!(doc.status, 201, "{}", doc.text());
    }
    assert_eq!(call(&node, "GET", "/logs/_doc/1", None).status, 200);
    assert_eq!(call(&node, "POST", "/logs/_refresh", None).status, 200);
    for _ in 0..3 {
        let body = Some(r#"{"query":{"match_all":{}}}"#);
        assert_eq!(call(&node, "POST", "/logs/_search", body).status, 200);
    }
    let text = call(&node, "GET", "/_prometheus/metrics", None).text();
    let line = |want: &str| text.lines().any(|l| l == want);
    assert!(line("oss_http_requests_total{kind=\"search\"} 3"), "{text}");
    assert!(line("oss_http_requests_total{kind=\"write\"} 2"), "{text}");
    assert!(line("oss_http_requests_total{kind=\"get\"} 1"), "{text}");
    assert!(line("oss_http_requests_total{kind=\"bulk\"} 0"), "{text}");
    assert!(
        line("oss_http_request_failures_total{kind=\"search\"} 0"),
        "{text}"
    );
    assert!(
        line("oss_http_request_duration_seconds_bucket{kind=\"search\",le=\"+Inf\"} 3"),
        "{text}"
    );
    assert!(
        line("oss_http_request_duration_seconds_count{kind=\"search\"} 3"),
        "{text}"
    );
    // The scrape itself and the index creation are other requests.
    assert!(
        text.lines()
            .any(|l| l.starts_with("oss_http_requests_total{kind=\"other\"} ")),
        "{text}"
    );
}
