//! Detached branch security on live HTTP servers: a branch starts from the
//! source's security at the fork and diverges from it after (ADR 0216).
use super::*;

const ADMIN: Option<&str> = Some("admin:Adm1n!Password");
const USER: Option<&str> = Some("u:Zz9!longEnough");

#[track_caller]
fn put(node: &Node, path: &str, body: &str) {
    let r = support::request_as(node.addr(), "PUT", path, Some(body.as_bytes()), ADMIN);
    assert!(
        matches!(r.status, 200 | 201),
        "{path} {} {}",
        r.status,
        r.text()
    );
}

/// A new API token on `node` that reads `logs`, as an authorization value.
fn api_token(node: &Node) -> String {
    let made = support::request_as(
        node.addr(),
        "POST",
        "/_plugins/_security/api/apitokens",
        Some(br#"{"name":"ci","roles":["ci-role"]}"#),
        ADMIN,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let value: serde_json::Value = serde_json::from_str(&made.text()).unwrap();
    format!("raw:Bearer {}", value["token"].as_str().unwrap())
}

fn token_status(node: &Node, auth: &str) -> u16 {
    support::request_as(node.addr(), "GET", "/logs/_doc/1", None, Some(auth)).status
}

fn read_status(node: &Node) -> u16 {
    support::request_as(node.addr(), "GET", "/logs/_doc/1", None, USER).status
}

#[test]
fn a_branch_carries_security_at_the_fork_and_then_diverges() {
    let dir = TempDir::new("detached-security");
    let root = dir.path().display().to_string();
    let hash = bcrypt::hash("Adm1n!Password", 4).unwrap();
    let settings = |key: &str| match key {
        "OSS_BRANCH_CATALOG" => Some("main/".into()),
        "OSS_SECURITY_ADMIN_USER" => Some("admin".into()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        _ => env(&root, key),
    };
    let command =
        |s: &str| boot::branch::command(s.split_whitespace().map(str::to_owned), settings).unwrap();
    let start = |name: Option<&str>| {
        let config = NodeConfig::from_lookup(|key| match key {
            "OSS_BASE" if name.is_none() => Some("main/".into()),
            "OSS_BRANCH" => name.map(str::to_owned),
            "OSS_NODE_ID" => Some(name.unwrap_or("source").into()),
            _ => settings(key),
        })
        .unwrap();
        boot::start(&config).unwrap()
    };
    command("init-live main/ --logical");
    // A source provisioned today journals security from the start.
    command("journal-security");
    let source = start(None);
    put(
        &source,
        "/_plugins/_security/api/internalusers/u",
        r#"{"password":"Zz9!longEnough"}"#,
    );
    put(
        &source,
        "/_plugins/_security/api/roles/r",
        r#"{"index_permissions":[{"index_patterns":["logs"],"allowed_actions":["read"]}]}"#,
    );
    put(
        &source,
        "/_plugins/_security/api/rolesmapping/r",
        r#"{"users":["u"],"backend_roles":["ci-role"]}"#,
    );
    put(&source, "/logs/_doc/1?refresh=true", r#"{"v":1}"#);
    assert_eq!(read_status(&source), 200);
    let source_token = api_token(&source);
    assert_eq!(token_status(&source, &source_token), 200);
    command("create dev --live-base main/ --recoverable");
    let child = start(Some("dev"));
    // The fork carries the user, role and mapping as they were at the cut.
    assert_eq!(read_status(&child), 200);
    // Credentials do not cross: a source API token admits no one on the
    // branch, and a token made on the branch admits no one on the source.
    assert_eq!(token_status(&child, &source_token), 401);
    let child_token = api_token(&child);
    assert_eq!(token_status(&child, &child_token), 200);
    assert_eq!(token_status(&source, &child_token), 401);
    // A later revoke on the source stays on the source.
    put(
        &source,
        "/_plugins/_security/api/rolesmapping/r",
        r#"{"users":[]}"#,
    );
    assert_eq!(read_status(&source), 403);
    // Restarted, the child reads its own configuration afresh: still its own.
    drain(child);
    let child = start(Some("dev"));
    assert_eq!(read_status(&child), 200);
    // A change on the branch stays on the branch: the source grants again,
    // the branch adds a user the source never had.
    put(
        &source,
        "/_plugins/_security/api/rolesmapping/r",
        r#"{"users":["u"]}"#,
    );
    put(
        &child,
        "/_plugins/_security/api/internalusers/v",
        r#"{"password":"Zz9!longEnough"}"#,
    );
    put(
        &child,
        "/_plugins/_security/api/rolesmapping/r",
        r#"{"users":["v"]}"#,
    );
    let as_v = |node: &Node| {
        support::request_as(
            node.addr(),
            "GET",
            "/logs/_doc/1",
            None,
            Some("v:Zz9!longEnough"),
        )
        .status
    };
    assert_eq!(as_v(&child), 200);
    assert_eq!(read_status(&child), 403);
    assert_eq!(as_v(&source), 401);
    assert_eq!(read_status(&source), 200);
    drain(child);
    drain(source);
}

#[test]
fn a_managed_child_without_security_serves_only_a_local_test() {
    let dir = TempDir::new("open-child");
    let root = dir.path().display().to_string();
    let settings = |key: &str| match key {
        "OSS_BRANCH_CATALOG" => Some("main/".into()),
        _ => env(&root, key),
    };
    let command =
        |s: &str| boot::branch::command(s.split_whitespace().map(str::to_owned), settings).unwrap();
    command("init-live main/ --logical");
    command("create dev --live-base main/ --recoverable");
    let child = |http: &'static str| {
        NodeConfig::from_lookup(|key| match key {
            "OSS_BRANCH" => Some("dev".into()),
            "OSS_HTTP_ADDR" => Some(http.into()),
            _ => settings(key),
        })
        .unwrap()
    };
    let refused = boot::start(&child("0.0.0.0:0"))
        .err()
        .expect("open child served");
    assert!(
        refused.to_string().contains("require security"),
        "{refused}"
    );
    drain(boot::start(&child("127.0.0.1:0")).unwrap());
}

#[test]
fn a_source_with_gateway_era_registrations_refuses_to_open() {
    use oss_blob::{BlobStore, FsStore};
    let dir = TempDir::new("gateway-era");
    let root = dir.path().display().to_string();
    let settings = |key: &str| match key {
        "OSS_BRANCH_CATALOG" | "OSS_BASE" => Some("main/".into()),
        _ => env(&root, key),
    };
    boot::branch::command(
        ["init-live", "main/", "--logical"]
            .map(str::to_owned)
            .into_iter(),
        settings,
    )
    .unwrap();
    let store = FsStore::new(dir.path()).unwrap();
    let key = "main/branch-live-v1-access";
    // A grant alone, as a gateway-era source left it, is inert.
    store.create_register(key, b"open\nr:dev:logs:u\n").unwrap();
    let config = NodeConfig::from_lookup(settings).unwrap();
    drain(boot::start(&config).unwrap());
    // A registration a gateway that died left behind is not.
    let g = store
        .read_register(key, &mut [0; 256])
        .unwrap()
        .unwrap()
        .generation;
    store
        .swap_register(
            key,
            g,
            b"open\n+0123456789abcdef0123456789abcdef\nr:dev:logs:u\n",
        )
        .unwrap();
    let refused = boot::start(&config)
        .err()
        .expect("gateway-era source opened");
    assert!(refused.to_string().contains("gateway"), "{refused}");
}

#[test]
fn branch_administration_rejects_ambiguous_commands() {
    let dir = TempDir::new("branch-command");
    let root = dir.path().display().to_string();
    let settings = |key: &str| match key {
        "OSS_BRANCH_CATALOG" => Some("main/".into()),
        _ => env(&root, key),
    };
    let command =
        |s: &str| boot::branch::command(s.split_whitespace().map(str::to_owned), settings);
    for args in [
        "init-live other/",
        "init-live main/ --typo",
        "init-live main/ --logical extra",
        "journal-security extra",
    ] {
        assert!(command(args).is_err(), "{args}");
    }
    command("init-live main/ --logical").unwrap();
    for args in [
        "access-status",
        "finish-drain 1 --all-gateways-fenced",
        "access dev logs user read",
        "recover-policy 1",
        "supervise",
        "status --after dev extra",
        "status bad",
        "expire dev 123 extra",
        "create dev --live-base wrong/",
        "create dev --live-base main/ --global",
        "create dev --live-base main/ --recoverable --recoverable",
        "create dev --live-base main/ --index logs --index logs",
        "create dev --live-base main/ --index Logs",
    ] {
        assert!(command(args).is_err(), "{args}");
    }
    command("create dev --live-base main/ --recoverable").unwrap();
    command("expire dev 4102444800").unwrap();
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_BRANCH" => Some("dev".into()),
        "OSS_EDGE_H2C_ADDR" => Some("127.0.0.1:0".into()),
        _ => settings(key),
    })
    .unwrap();
    // A managed child no longer needs a gateway's front restrictions.
    drain(boot::start(&config).unwrap());
}

#[test]
fn branch_catalog_bindings_and_offline_commands_are_distinct() {
    let dir = TempDir::new("branch-binding");
    let root = dir.path().display().to_string();
    let command = |s: &str, live: bool| {
        boot::branch::command(s.split_whitespace().map(str::to_owned), |key| match key {
            "OSS_BRANCH_CATALOG" if live => Some("main/".into()),
            _ => env(&root, key),
        })
    };
    command("init-live main/ --writers w1,w2", true).unwrap();
    assert!(command("create dev --live-base main/ --via w1", true).is_err());
    for s in [
        "create dev --live-base main/",
        "create dev --sealed-base sealed/ --typo",
        "create dev --sealed-base sealed/ --index logs extra",
        "seal sealed/",
    ] {
        assert!(command(s, false).is_err(), "{s}");
    }
    for live in [false, true] {
        let config = NodeConfig::from_lookup(|key| match key {
            "OSS_BRANCH_CATALOG" if live => Some("main/".into()),
            "OSS_BRANCH" if !live => Some("dev".into()),
            "OSS_BASE" => Some("other/".into()),
            _ => env(&root, key),
        });
        if let Ok(config) = config {
            assert!(boot::start(&config).is_err());
        }
    }
}

#[test]
fn warm_recreate_retires_the_current_writer_without_releasing_a_replacement() {
    let dir = TempDir::new("warm-recreate");
    let root = dir.path().display().to_string();
    let settings = |key: &str| match key {
        "OSS_BRANCH_CATALOG" | "OSS_BASE" => Some("main/".into()),
        _ => env(&root, key),
    };
    let command =
        |s: &str| boot::branch::command(s.split_whitespace().map(str::to_owned), settings).unwrap();
    command("init-live main/ --logical");
    let config = NodeConfig::from_lookup(settings).unwrap();
    let n = boot::start(&config).unwrap();
    write(&n, "logs", "old");
    command("create dev --live-base main/ --recoverable");
    assert_eq!(
        support::request(n.addr(), "DELETE", "/logs", None).status,
        200
    );
    write(&n, "logs", "new");
    let pass = n.retire(60_000);
    assert_eq!(pass.busy, 0, "{pass:?}");
    assert!(pass.failed.is_empty() && pass.unfinished == 0);
    assert_eq!(pass.given_back, 1);
    let reopened = boot::start(&config).unwrap();
    assert_eq!(
        support::request(reopened.addr(), "GET", "/logs/_doc/new", None).status,
        200
    );
    assert_eq!(
        support::request(reopened.addr(), "GET", "/logs/_doc/old", None).status,
        404
    );
    drain(reopened);
}
