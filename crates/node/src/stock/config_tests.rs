use crate::boot::persisted::node_settings::{Inputs, NodeSettings};

use super::MemberConfig;

/// The member's configuration from `-E` arguments, as `opensearch.yml`
/// keys a stock node would read.
fn read(args: &[&str]) -> Result<MemberConfig, String> {
    let args: Vec<String> = args.iter().map(|a| format!("-E{a}")).collect();
    let settings = NodeSettings::load(&Inputs {
        args: &args,
        env: Vec::new(),
        file: None,
        is_persisted: &|_| false,
        is_node_local: &|_| false,
    })?;
    MemberConfig::read(&settings)
}

#[test]
fn the_stock_keys_name_the_cluster_the_node_and_its_seeds() {
    let config = read(&[
        "cluster.name=prod",
        "node.name=rust-1",
        "serverless.node.transport_addr=10.0.0.5:9300",
        "discovery.seed_hosts=java-1, java-2:9301,[::1]:9302",
    ])
    .unwrap();
    assert_eq!(config.cluster, "prod");
    assert_eq!(config.name, "rust-1");
    assert_eq!(config.seeds, ["java-1:9300", "java-2:9301", "[::1]:9302"]);
    let local = config.local(config.bind);
    assert!(
        local.roles.is_empty(),
        "no role: the manager places no shard"
    );
    assert_eq!(local.address.port, 9300);
    assert_eq!(local.id.len(), 22);
    assert_ne!(local.id, local.ephemeral_id);
}

#[test]
fn an_address_the_manager_cannot_reach_back_is_refused() {
    for bind in ["0.0.0.0:9300", "[::]:9300", "127.0.0.1:0"] {
        let refused = read(&[
            &format!("serverless.node.transport_addr={bind}"),
            "discovery.seed_hosts=java-1",
        ])
        .unwrap_err();
        assert!(
            refused.contains("advertises the address it binds"),
            "{bind}: {refused}"
        );
    }
}

#[test]
fn no_seed_or_a_seed_that_is_no_address_is_refused() {
    let none = read(&["serverless.node.transport_addr=127.0.0.1:9300"]).unwrap_err();
    assert!(none.contains("names no host"), "{none}");
    let bad = read(&[
        "serverless.node.transport_addr=127.0.0.1:9300",
        "discovery.seed_hosts=java-1:x",
    ])
    .unwrap_err();
    assert!(bad.contains("java-1:x"), "{bad}");
}
