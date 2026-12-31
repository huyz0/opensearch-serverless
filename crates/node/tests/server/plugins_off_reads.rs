//! docs/specs/live-plugin-switches AC-8: while ISM and anomaly detection are
//! off, their loops read nothing from the store; turned on, they read again.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{BlobStore, Emulator};
use oss_meta::ClusterConfig;
use oss_node::boot::{Node, NodeConfig, start};

use crate::support;

const BUCKET: &str = "pluginsoff";
const REGION: &str = "us-east-1";
const ACCESS: &str = "offaccess";
const SECRET: &str = "offsecret";

/// The loops tick every 5 s; two ticks and a margin.
const WINDOW: Duration = Duration::from_secs(12);

fn boot(endpoint: &str) -> Node {
    support::no_lone_change_hook();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint,
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => REGION,
                "OSS_S3_ACCESS_KEY" => ACCESS,
                "OSS_S3_SECRET_KEY" => SECRET,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The requests the server received after the first `from`, by target.
fn targets_since(server: &S3Server, from: u64) -> Vec<String> {
    let new = usize::try_from(server.requests().saturating_sub(from)).unwrap_or(usize::MAX);
    let seen = server.seen();
    let skip = seen.len().saturating_sub(new);
    seen.into_iter().skip(skip).map(|s| s.target).collect()
}

/// The ISM and AD registry requests among `targets`.
fn plugin_reads(targets: &[String]) -> Vec<&String> {
    targets
        .iter()
        .filter(|t| t.contains("/ism/") || t.contains("/ad/"))
        .collect()
}

#[test]
fn ism_and_ad_read_nothing_while_off_and_read_again_once_on() {
    let emulator = Arc::new(Emulator::new(1 << 28, 9));
    let server = S3Server::start(
        Arc::clone(&emulator),
        BUCKET,
        REGION,
        Credentials::new(ACCESS, SECRET),
    )
    .expect("the S3 front end");
    let store: Arc<dyn BlobStore> = emulator;
    let mut buf = vec![0u8; 1 << 16];
    ClusterConfig::new(Arc::clone(&store), "")
        .expect("config")
        .update(
            &[
                ("serverless.ism.enabled", Some("false")),
                ("serverless.ad.enabled", Some("false")),
            ],
            &mut buf,
        )
        .expect("off in the register");
    let node = boot(&server.endpoint());

    let from = server.requests();
    std::thread::sleep(WINDOW);
    let off = targets_since(&server, from);
    assert!(
        plugin_reads(&off).is_empty(),
        "read while off: {:?}",
        plugin_reads(&off)
    );

    let body = r#"{"persistent":{"serverless.ism.enabled":true,"serverless.ad.enabled":true}}"#;
    let reply = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let from = server.requests();
    let until = Instant::now() + WINDOW;
    let mut on = Vec::new();
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(250));
        on = targets_since(&server, from);
        let reads = plugin_reads(&on);
        if reads.iter().any(|t| t.contains("/ism/")) && reads.iter().any(|t| t.contains("/ad/")) {
            return;
        }
    }
    panic!("on, ISM and AD did not both read: {:?}", plugin_reads(&on));
}
