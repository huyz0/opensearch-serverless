//! A member serving `ebs` started whole: its replica on its transport.

use super::*;

/// Asks the replica of the member at `address` for its incarnation, signed
/// with the secret of the bucket under `root`, until it answers.
fn replica_answers(root: &std::path::Path, address: SocketAddr) -> [u8; 16] {
    use oss_writer::log::quorum::LogPeer;
    let store = crate::boot::support::store_of(&crate::boot::StoreChoice::Fs {
        root: root.to_path_buf(),
    })
    .unwrap();
    let clock: std::sync::Arc<dyn oss_cluster::lease::LeaseClock> =
        std::sync::Arc::new(oss_cluster::lease::SystemClock);
    let secrets = oss_cluster::transport_secret::TransportSecretStore::new(
        store,
        "",
        std::sync::Arc::clone(&clock),
    )
    .unwrap();
    let auth = oss_transport::auth::Authenticator::new(
        oss_transport::auth::AuthConfig {
            identity: oss_transport::auth::identity("rust-writer", "w1"),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        std::sync::Arc::new(oss_cluster::transport_secret::CachedTransportSecrets::new(
            secrets, 60_000,
        )),
        std::sync::Arc::new(move || clock.now_millis()),
    );
    let process = crate::quorum_peer::PeerProcess {
        node_id: "rust-member".to_owned(),
        ephemeral_id: "rust-member-ephemeral".to_owned(),
        address,
        zone: None,
    };
    let peer = crate::quorum_peer::TransportLogPeer::new(
        std::sync::Arc::new(Client::new(ClientConfig::default(), budget())),
        std::sync::Arc::new(auth),
        Box::new(move |id: &str| (id == "rust-member").then(|| process.clone())),
        Duration::from_secs(5),
        budget(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match peer.incarnation("rust-member") {
            Ok(id) => return id,
            Err(e) => {
                assert!(
                    Instant::now() < deadline,
                    "the replica never answered: {e:?}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

// docs/specs/stock-ebs AC-8
#[test]
fn an_ebs_members_replica_answers_on_its_transport_and_reopens_after_a_stop() {
    let manager = Manager::start();
    let root = Scratch(std::env::temp_dir().join(format!("stock-ebs-member-{}", free_port())));
    let copies = root.0.join("copies");
    let store = root.0.join("store");
    std::fs::create_dir_all(&store).unwrap();
    let data = std::sync::Arc::new(
        crate::boot::NodeConfig::from_lookup(|key| match key {
            "OSS_STORE" => Some("fs".into()),
            "OSS_FS_ROOT" => Some(store.display().to_string()),
            "OSS_NODE_ID" => Some("rust-member".into()),
            "OSS_LOCAL_COPY_DIR" => Some(copies.display().to_string()),
            "OSS_LOCAL_COPY_BYTES" => Some("16777216".into()),
            "OSS_NODE_ATTR_ZONE" => Some("az1".into()),
            "OSS_EBS_COPY_CONFIRM"
            | "serverless.wal.node_log.quorum.replica.enabled"
            | "serverless.wal.node_log.quorum.enabled" => Some("true".into()),
            _ => None,
        })
        .unwrap(),
    );
    let config = |port: u16| MemberConfig {
        cluster: manager.state.cluster_name.clone(),
        name: "rust-member".into(),
        id: "rust-member-id".into(),
        ephemeral: "rust-member-ephemeral".into(),
        bind: SocketAddr::from(([127, 0, 0, 1], port)),
        seeds: vec![format!("127.0.0.1:{}", manager.manager().address.port)],
        coordination: CoordinationSettings::default(),
        tls: None,
        placement: crate::profile::stock::placement::Placement::parse("hybrid,ebs", "zone:az1")
            .unwrap(),
        data: Some(std::sync::Arc::clone(&data)),
        manager: None,
        stock_dir: None,
        stock_query_bytes: 0,
        stock_merge: crate::writer::MergeConfig::off(),
    };
    let running = start(&config(free_port())).unwrap();
    let first = replica_answers(&store, running.address());
    running.stop();
    // Stopped, the journal was let go: a member started again in this
    // process opens it, the same incarnation.
    let again = start(&config(free_port())).unwrap();
    assert_eq!(replica_answers(&store, again.address()), first);
    again.stop();
}
