//! Managed branch identity and cancellation on live HTTP servers.
use super::*;

fn token_access(source: &Node, child: &Node, command: &impl Fn(&str)) {
    let path = "/_plugins/_security/api/apitokens";
    let admin = Some("admin:Adm1n!Password");
    let made = support::request_as(
        source.addr(),
        "POST",
        path,
        Some(br#"{"name":"branch-ci","roles":["ci-role"]}"#),
        admin,
    );
    assert_eq!(made.status, 200);
    let value: serde_json::Value = serde_json::from_str(&made.text()).unwrap();
    let id = value["id"].as_str().unwrap();
    let auth = format!("raw:Bearer {}", value["token"].as_str().unwrap());
    let read =
        || support::request_as(child.addr(), "GET", "/logs/_search", None, Some(&auth)).status;
    assert_eq!(read(), 403);
    command(&format!("access dev logs api_token:{id} read"));
    assert_eq!(read(), 200);
    let deleted = support::request_as(
        source.addr(),
        "DELETE",
        &format!("{path}/{id}"),
        None,
        admin,
    );
    assert_eq!(deleted.status, 200);
    assert_eq!(read(), 401);
}

#[test]
fn branch_source_revocation_interrupts_a_waiting_gateway() {
    waiting_gateway(false);
}

#[test]
fn branch_source_revocation_interrupts_a_waiting_gateway_with_relay() {
    waiting_gateway(true);
}

fn waiting_gateway(relay: bool) {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    let dir = TempDir::new("secured-branch");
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
    #[cfg(feature = "edge")]
    let tls = Tls::new();
    let start = |name: Option<&str>| {
        let config = NodeConfig::from_lookup(|key| match key {
            #[cfg(feature = "edge")]
            "OSS_EDGE_TLS_ADDR" | "OSS_EDGE_TLS_CERT" | "OSS_EDGE_TLS_KEY"
                if name == Some("scoped") =>
            {
                tls.setting(key)
            }
            "OSS_BASE" if name.is_none() => Some("main/".into()),
            "OSS_BRANCH_CHECK_PEER" if relay && name.is_some() => Some("source".into()),
            "OSS_BRANCH" => name.map(str::to_owned),
            "OSS_NODE_ID" => Some(name.unwrap_or("source").into()),
            _ => settings(key),
        })
        .unwrap();
        boot::start(&config).unwrap()
    };
    command("init-live main/ --logical");
    let source = start(None);
    let put = |path: &str, body: &str| {
        let r = support::request_as(
            source.addr(),
            "PUT",
            path,
            Some(body.as_bytes()),
            Some("admin:Adm1n!Password"),
        );
        assert!(
            matches!(r.status, 200 | 201),
            "{path} {} {}",
            r.status,
            r.text()
        );
    };
    put(
        "/_plugins/_security/api/internalusers/u",
        r#"{"password":"Zz9!longEnough"}"#,
    );
    put(
        "/_plugins/_security/api/roles/r",
        r#"{"index_permissions":[{"index_patterns":["logs"],"allowed_actions":["indices:data/read/*"]}]}"#,
    );
    put(
        "/_plugins/_security/api/rolesmapping/r",
        r#"{"users":["u"],"backend_roles":["ci-role"]}"#,
    );
    put("/logs/_doc/1?refresh=true", r#"{"v":1}"#);
    command("create dev --live-base main/ --recoverable");
    let child = start(Some("dev"));
    let call = |m: &str, p: &str, b: Option<&[u8]>| {
        support::request_as(child.addr(), m, p, b, Some("u:Zz9!longEnough"))
    };
    assert_eq!(call("GET", "/logs/_search", None).status, 403);
    command("access-status");
    token_access(&source, &child, &command);
    command("access dev logs u read");
    assert_eq!(call("GET", "/logs/_doc/1", None).status, 200);
    assert_eq!(call("GET", "/.internal/_search", None).status, 403);
    assert_eq!(call("GET", "/_cluster/health", None).status, 403);
    let r = call("GET", "/logs/_search", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(call("PUT", "/logs/_doc/2", Some(b"{}")).status, 403);
    command("access dev logs u write");
    let r = call("PUT", "/logs/_doc/2?refresh=true", Some(b"{}"));
    assert!(matches!(r.status, 200 | 201), "{} {}", r.status, r.text());
    command("create scoped --live-base main/ --index logs --recoverable");
    command("access scoped logs u read");
    let scoped = start(Some("scoped"));
    #[cfg(feature = "edge")]
    let mut encrypted = tls.connect(&scoped);
    let stalled = |node: &Node| {
        let mut socket = TcpStream::connect(node.addr()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        socket.write_all(b"POST /logs/_search HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic dTpaejkhbG9uZ0Vub3VnaA==\r\nContent-Type: application/json\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n").unwrap();
        let mut response = [0; 25];
        socket.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"HTTP/1.1 100 Continue\r\n\r\n");
        socket
    };
    let sockets = [stalled(&child), stalled(&scoped)];
    put("/_plugins/_security/api/rolesmapping/r", r#"{"users":[]}"#);
    #[cfg(feature = "edge")]
    match encrypted.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
            ) => {}
        result => panic!("TLS response still pending {result:?}"),
    }
    for mut socket in sockets {
        let mut response = [0; 25];
        match socket.read(&mut response) {
            Ok(0) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) => {}
            other => panic!("expected a closed gateway, received {other:?}"),
        }
    }
    assert_eq!(
        support::request_as(
            scoped.addr(),
            "GET",
            "/logs/_search",
            None,
            Some("u:Zz9!longEnough")
        )
        .status,
        403
    );
    drain(scoped);
    assert_eq!(call("GET", "/logs/_search", None).status, 403);
    put(
        "/_plugins/_security/api/roles/r",
        r#"{"index_permissions":[{"index_patterns":["logs"],"allowed_actions":["read"],"dls":"{\"term\":{\"v\":17}}"}]}"#,
    );
    put(
        "/_plugins/_security/api/rolesmapping/r",
        r#"{"users":["u"]}"#,
    );
    let filtered = call("GET", "/logs/_search", None);
    assert_eq!(filtered.status, 200, "{}", filtered.text());
    let body: serde_json::Value = serde_json::from_str(&filtered.text()).unwrap();
    assert!(body["hits"]["hits"].as_array().unwrap().is_empty());
    assert_eq!(call("PUT", "/logs/_doc/3", Some(b"{}")).status, 403);
    assert_eq!(call("GET", "/logs/_doc/1", None).status, 403);
    // The original grant must not follow the name onto a new source UUID.
    drain(source);
    let source = start(None);
    let deleted = support::request_as(
        source.addr(),
        "DELETE",
        "/logs",
        None,
        Some("admin:Adm1n!Password"),
    );
    assert_eq!(deleted.status, 200);
    assert_eq!(call("GET", "/logs/_search", None).status, 403);
    let created = support::request_as(
        source.addr(),
        "PUT",
        "/logs",
        Some(b"{}"),
        Some("admin:Adm1n!Password"),
    );
    assert_eq!(created.status, 200);
    assert_eq!(call("GET", "/logs/_search", None).status, 403);
    command("access dev logs u revoke");
    assert_eq!(call("GET", "/logs/_search", None).status, 403);
    drain(child);
    drain(source);
}

#[cfg(feature = "edge")]
struct Tls {
    dir: TempDir,
    roots: rustls::RootCertStore,
}

#[cfg(feature = "edge")]
impl Tls {
    fn new() -> Self {
        let dir = TempDir::new("branch-tls");
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        std::fs::write(dir.path().join("cert.pem"), cert.cert.pem()).unwrap();
        std::fs::write(dir.path().join("key.pem"), cert.key_pair.serialize_pem()).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        Self { dir, roots }
    }
    fn setting(&self, key: &str) -> Option<String> {
        Some(match key {
            "OSS_EDGE_TLS_ADDR" => "127.0.0.1:0".into(),
            "OSS_EDGE_TLS_CERT" => self.dir.path().join("cert.pem").display().to_string(),
            _ => self.dir.path().join("key.pem").display().to_string(),
        })
    }
    fn connect(
        &self,
        node: &Node,
    ) -> rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream> {
        use std::io::{Read, Write};
        use std::sync::Arc;
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(self.roots.clone())
        .with_no_client_auth();
        let connection =
            rustls::ClientConnection::new(Arc::new(config), "localhost".try_into().unwrap())
                .unwrap();
        let socket = std::net::TcpStream::connect(node.tls_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(15)))
            .unwrap();
        let mut stream = rustls::StreamOwned::new(connection, socket);
        stream.write_all(b"POST /logs/_search HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic dTpaejkhbG9uZ0Vub3VnaA==\r\nContent-Type: application/json\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n").unwrap();
        let mut response = [0; 25];
        stream.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"HTTP/1.1 100 Continue\r\n\r\n");
        stream
    }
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
        "access-status",
    ] {
        assert!(command(args).is_err(), "{args}");
    }
    command("init-live main/ --logical").unwrap();
    for args in [
        "access-status extra",
        "finish-drain 1",
        "finish-drain 1 --all-gateways-fenced",
        "finish-drain 1 --all-gateways-fenced extra",
        "access dev logs user unknown",
        "access dev logs user write extra",
        "access dev logs api_token:xyz read",
        "access dev logs api_token:000000000000000g write",
        "access dev logs invalid:user read",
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
    assert!(boot::start(&config).is_err());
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

#[test]
fn supervisor_cli_forwards_only_grants_and_propagates_failure() {
    use oss_blob::{
        BlobStore, Credentials, Emulator, SliceSource, branch::live::LiveStore,
        emulator::http::S3Server,
    };
    use std::{process::Command, sync::Arc, time::Duration};
    let e = Arc::new(Emulator::new(16 << 20, 23));
    let server = S3Server::start(
        e.clone(),
        "branch-test",
        "us-east-1",
        Credentials::new("test", "test"),
    )
    .unwrap();
    LiveStore::initialize(&*e, "main/").unwrap();
    let admin = LiveStore::access_at(e.clone(), "main/").unwrap();
    for i in 0..40 {
        admin
            .set(
                "dev",
                "logs",
                &format!("reader{i:0120}"),
                Some(false),
                Duration::ZERO,
            )
            .unwrap();
    }
    assert!(admin.status().unwrap().overflow);
    let execute = |action: &str, args: &str| {
        Command::new(env!("CARGO_BIN_EXE_oss-node"))
            .args(["branch", action])
            .args(args.split_whitespace())
            .env("OSS_STORE", "s3")
            .env("OSS_S3_ENDPOINT", server.endpoint())
            .env("OSS_S3_BUCKET", "branch-test")
            .env("OSS_S3_REGION", "us-east-1")
            .env("OSS_S3_ACCESS_KEY", "test")
            .env("OSS_S3_SECRET_KEY", "test")
            .env("OSS_BRANCH_CATALOG", "main/")
            .status()
            .unwrap()
            .success()
    };
    let run = |args: &str| execute("supervise", args);
    let key = "main/branch-live-v1-access";
    let mut page = [0; 65536];
    let r = e.read_register(key, &mut page).unwrap().unwrap();
    let owner = format!(
        "!p{:032x}.{:032x}{}",
        1,
        2,
        std::str::from_utf8(&page[4..r.len]).unwrap()
    );
    e.swap_register(key, r.generation, owner.as_bytes())
        .unwrap();
    let generation = admin.status().unwrap().generation.to_string();
    assert!(execute("recover-policy", &generation));
    assert!(!execute("recover-policy", &generation));
    assert!(admin.accepting().unwrap());
    #[cfg(target_os = "linux")]
    {
        assert!(run("--host worker-1 access dev logs another read"));
        assert!(admin.enter("dev", "logs", "another", false).is_ok());
        assert!(run("--host worker-1 access dev logs another revoke"));
        assert!(admin.enter("dev", "logs", "another", false).is_err());
    }
    assert!(!execute("recover-host", "worker-1"));
    let receipt = format!(
        "main/branch-live-v1-terminated/{}/worker-1",
        admin.deployment_id()
    );
    e.put(&receipt, &mut SliceSource::new(b""), &mut [0; 64])
        .unwrap();
    assert!(execute("recover-host", "worker-1"));
    assert!(execute("recover-host", "worker-1"));
    assert!(!run("--host worker-1 access dev logs another read"));
    assert!(!run("drop dev"));
    assert!(!run("access dev logs sam read extra"));
    assert!(!run("access dev logs sam invalid"));
    assert!(run("access dev logs sam write"));
    assert!(admin.enter("dev", "logs", "sam", true).is_ok());
    assert!(run("access dev logs sam revoke"));
    assert!(admin.enter("dev", "logs", "sam", false).is_err());
}
