//! A real SDK library loaded through node boot, using its granted state API.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use oss_blob::Emulator;
use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_node::boot::{Node, NodeConfig, start};
use serde_json::{Value, json};

use crate::support;

const BUCKET: &str = "preferences";
const REGION: &str = "us-east-1";
const ACCESS: &str = "test-access";
const SECRET: &str = "test-secret";
const ADMIN: &str = "admin:Adm1n!Password";
const OTHER: &str = "other:An0ther!Password";
const STATUS_PATH: &str = "/_plugins/_serverless/plugins";
const KEY: &str = "/_plugins/preferences/layout";

fn library() -> PathBuf {
    // A plain `cargo build` puts the library in the target directory's dev
    // profile; the test binary's own path depends on Cargo's build layout.
    let target = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("target directory");
    let profile = target.join("debug");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let result = std::process::Command::new(cargo)
        .args([
            "build",
            "--locked",
            "-p",
            "oss-plugin-preferences",
            "--target-dir",
        ])
        .arg(target)
        .status()
        .expect("cargo runs");
    assert!(result.success(), "the example library builds");
    profile.join(format!(
        "{}oss_plugin_preferences{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn boot(endpoint: &str, admin_hash: &str, policy: &Value, id: &str) -> Node {
    let policy = policy.to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint,
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => REGION,
                "OSS_S3_ACCESS_KEY" => ACCESS,
                "OSS_S3_SECRET_KEY" => SECRET,
                "OSS_LEASE_TTL_MS" | "OSS_INDEX_CONFIRM_MS" => "3600000",
                "OSS_EXTENSIONS_PERCENT" => "20",
                "OSS_PLUGINS" => &policy,
                "OSS_SECURITY_ADMIN_USER" => "admin",
                "OSS_SECURITY_ADMIN_HASH" => admin_hash,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid node config");
    start(&config).expect("node starts")
}

fn call(node: &Node, user: &str, method: &str, path: &str, body: Option<&str>) -> support::Reply {
    support::request_as(
        node.addr(),
        method,
        path,
        body.map(str::as_bytes),
        Some(user),
    )
}

fn status(node: &Node) -> Value {
    let reply = call(node, ADMIN, "GET", STATUS_PATH, None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body: Value = serde_json::from_str(&reply.text()).expect("plugin status");
    body["plugins"]
        .as_array()
        .and_then(|plugins| plugins.iter().find(|p| p["id"] == "preferences"))
        .expect("preferences is listed")
        .clone()
}

fn add_other_caller(node: &Node) {
    for (path, body) in [
        ("internalusers/other", r#"{"password":"An0ther!Password"}"#),
        (
            "roles/preferences_operator",
            r#"{"cluster_permissions":["*"],"index_permissions":[{"index_patterns":["*"],"allowed_actions":["*"]}]}"#,
        ),
        (
            "rolesmapping/preferences_operator",
            r#"{"users":["other"]}"#,
        ),
    ] {
        let path = format!("/_plugins/_security/api/{path}");
        let reply = call(node, ADMIN, "PUT", &path, Some(body));
        assert_eq!(reply.status, 201, "{path}: {}", reply.text());
    }
}

fn state_requests(server: &S3Server) -> Vec<String> {
    server
        .seen()
        .into_iter()
        .filter(|request| request.target.contains("/plugins/preferences/"))
        .map(|request| request.method)
        .collect()
}

#[test]
#[ignore = "slow"]
fn booted_sdk_preferences_enforce_policy_isolate_callers_and_meter_state() {
    support::no_lone_change_hook();
    let library = library();
    let hash = oss_ext_native::trust::hash_reader(std::fs::File::open(&library).expect("library"))
        .expect("hash");
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 9)),
        BUCKET,
        REGION,
        Credentials::new(ACCESS, SECRET),
    )
    .expect("S3 emulator");
    let admin_hash = bcrypt::hash("Adm1n!Password", 4).expect("admin hash");
    let policy = |grants: &[&str]| {
        json!({"plugins":[{
            "id": "preferences", "tier": "native", "library": library, "sha256": hash,
            "grants": grants
        }]})
    };
    let node = boot(
        &server.endpoint(),
        &admin_hash,
        &policy(&["state.read", "state.write"]),
        "ready",
    );
    let loaded = status(&node);
    assert_eq!(loaded["state"], "ready", "{loaded}");
    let startup_allocs = loaded["host_allocs"]
        .as_u64()
        .expect("native allocation meter");
    add_other_caller(&node);
    assert!(
        state_requests(&server).is_empty(),
        "boot and status never touch plugin state"
    );
    let too_large = "x".repeat(4097);
    let refused = call(&node, ADMIN, "PUT", KEY, Some(&too_large));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        state_requests(&server).is_empty(),
        "the limit refuses before writing state"
    );

    let at_limit = "x".repeat(4096);
    let put = call(&node, ADMIN, "PUT", KEY, Some(&at_limit));
    assert_eq!(put.status, 204, "{}", put.text());
    assert_eq!(state_requests(&server), ["GET", "PUT", "PUT"]);

    let get = call(&node, ADMIN, "GET", KEY, None);
    assert_eq!(get.status, 200, "{}", get.text());
    assert_eq!(get.text(), at_limit);
    assert_eq!(state_requests(&server), ["GET", "PUT", "PUT", "GET", "GET"]);

    let hidden = call(&node, OTHER, "GET", KEY, None);
    assert_eq!(hidden.status, 404, "{}", hidden.text());
    assert_eq!(
        state_requests(&server),
        ["GET", "PUT", "PUT", "GET", "GET", "GET"]
    );

    let removed = call(&node, ADMIN, "DELETE", KEY, None);
    assert_eq!(removed.status, 204, "{}", removed.text());
    assert_eq!(
        state_requests(&server),
        [
            "GET", "PUT", "PUT", "GET", "GET", "GET", "GET", "PUT", "DELETE"
        ]
    );
    let metered = status(&node);
    assert!(
        metered["host_allocs"]
            .as_u64()
            .is_some_and(|count| count > startup_allocs),
        "{metered}"
    );
    drop(node);

    // The SDK installs its allocator on the first load in a process, so the
    // serving node must load the library before the refusal scenario.
    let denied = boot(
        &server.endpoint(),
        &admin_hash,
        &policy(&["state.read"]),
        "denied",
    );
    let refused = status(&denied);
    assert_eq!(refused["state"], "refused", "{refused}");
    assert_eq!(
        refused["reason"],
        "asks for state.write which the policy does not grant"
    );
}
