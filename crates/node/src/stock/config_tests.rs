use crate::boot::persisted::node_settings::{Inputs, NodeSettings};

use super::MemberConfig;

/// The member's configuration from `-E` arguments, as `opensearch.yml`
/// keys a stock node would read.
fn read(args: &[&str]) -> Result<MemberConfig, String> {
    read_with(args, &[])
}

/// As [`read`], with `env` as the process's variables.
fn read_with(args: &[&str], env: &[(&str, &str)]) -> Result<MemberConfig, String> {
    let args: Vec<String> = args.iter().map(|a| format!("-E{a}")).collect();
    let settings = NodeSettings::load(&Inputs {
        args: &args,
        env: env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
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

#[test]
fn a_member_serving_a_mode_reads_its_object_store_under_its_own_id() {
    let base = [
        "discovery.seed_hosts=java-1",
        "serverless.node.stock_storage=hybrid",
    ];
    let refused = read(&[base[0], base[1], "node.name=rust-1"]).unwrap_err();
    assert!(refused.contains("writes to an object store"), "{refused}");
    assert!(refused.contains("OSS_STORE"), "{refused}");
    let config = read(&[
        base[0],
        base[1],
        "serverless.node.store=fs",
        "serverless.node.fs_root=/tmp/member",
        "node.name=rust-1",
    ])
    .unwrap();
    let data = config.data.as_ref().unwrap();
    assert_eq!(data.node_id, "rust-1");
    assert_eq!(config.name, "rust-1");
    // Unnamed, its lease would be new each start: refused.
    let unnamed = read(&[
        base[0],
        base[1],
        "serverless.node.store=fs",
        "serverless.node.fs_root=/tmp/member",
    ])
    .unwrap_err();
    assert!(unnamed.contains("[node.name]"), "{unnamed}");
    // A member serving nothing reads no store.
    assert!(read(&[base[0]]).unwrap().data.is_none());
}

#[test]
fn what_a_member_does_not_run_is_refused_by_name() {
    let args = [
        "discovery.seed_hosts=java-1",
        "serverless.node.stock_storage=hybrid",
        "serverless.node.store=fs",
        "serverless.node.fs_root=/tmp/member",
        "node.name=rust-1",
    ];
    for (env, named) in [
        (("OSS_BRANCH", "b1"), "on a branch"),
        (("OSS_BUCKETS_ENABLED", "true"), "shared buckets"),
        (
            ("OSS_ADVERTISE_ADDR", "10.0.0.9:9300"),
            "advertised address",
        ),
    ] {
        let refused = read_with(&args, &[env]).unwrap_err();
        assert!(refused.contains(named), "{refused}");
    }
    let mut copies = args.to_vec();
    copies.push("serverless.node.local_copy_dir=/tmp/copies");
    copies.push("serverless.node.local_copy_bytes=1073741824");
    let refused = read(&copies).unwrap_err();
    assert!(refused.contains("local copies"), "{refused}");
}

// docs/specs/stock-ebs AC-2
#[test]
fn a_member_serving_ebs_with_a_copy_directory_runs_the_quorum_log_and_holds_copies() {
    let args = [
        "discovery.seed_hosts=java-1",
        "serverless.node.stock_storage=hybrid,ebs",
        "serverless.node.store=fs",
        "serverless.node.fs_root=/tmp/member",
        "node.name=rust-1",
        "serverless.node.attributes=zone:az1",
        "serverless.node.local_copy_dir=/tmp/copies",
        "serverless.node.local_copy_bytes=1073741824",
    ];
    let config = read(&args).unwrap();
    let data = config.data.as_ref().unwrap();
    let quorum = data.quorum_log.expect("the replica runs");
    assert!(quorum.writes, "the writer logs ebs shards to it");
    let copies = data.local_copy.as_ref().expect("copies are kept");
    assert!(copies.confirm.is_some(), "it holds copies writers ask for");
    assert!(data.peer_reads.is_some(), "it serves peer reads");
    assert_eq!(data.zone.as_deref(), Some("az1"), "the zone it announces");
    assert!(
        data.publish_after_copies.is_none(),
        "hybrid shards keep no gate"
    );
    // Without a directory it is refused: Java would place ebs copies on it.
    let refused = read(&args[..6]).unwrap_err();
    assert!(
        refused.contains("serverless.node.local_copy_dir"),
        "{refused}"
    );
    // A hybrid-only member keeps no copies.
    let mut hybrid = args.to_vec();
    hybrid[1] = "serverless.node.stock_storage=hybrid";
    let refused = read(&hybrid).unwrap_err();
    assert!(
        refused.contains("local copies") && refused.contains("ebs"),
        "{refused}"
    );
    // A stock zone attribute that differs from the announced one is refused.
    let mut two = args.to_vec();
    two.push("node.attr.zone=az2");
    let refused = read(&two).unwrap_err();
    assert!(
        refused.contains("serverless.node.attributes") && refused.contains("az2"),
        "{refused}"
    );
    // One that agrees, padded, is fine; a hybrid member with only stock's
    // keeps it as its zone, as before.
    let mut same = args.to_vec();
    same.push("node.attr.zone= az1 ");
    assert_eq!(
        read(&same).unwrap().data.unwrap().zone.as_deref(),
        Some("az1")
    );
    let hybrid = read(&[
        "discovery.seed_hosts=java-1",
        "serverless.node.stock_storage=hybrid",
        "serverless.node.store=fs",
        "serverless.node.fs_root=/tmp/member",
        "node.name=rust-1",
        "node.attr.zone=az3",
    ])
    .unwrap();
    let hybrid = hybrid.data.unwrap();
    assert_eq!(hybrid.zone.as_deref(), Some("az3"));
    assert!(hybrid.quorum_log.is_none() && hybrid.local_copy.is_none());
}

#[test]
fn a_member_holding_stock_shards_keeps_them_under_its_local_copy_directory() {
    let base = [
        "serverless.node.transport_addr=10.0.0.5:9300",
        "discovery.seed_hosts=java-1",
        "serverless.node.stock_shards=true",
    ];
    let refused = read(&base).err().unwrap();
    assert!(
        refused.contains("serverless.node.local_copy_dir"),
        "{refused}"
    );
    let mut named = base.to_vec();
    named.push("serverless.node.local_copy_dir=/data/rust-1");
    let config = read(&named).unwrap();
    assert_eq!(
        config.stock_dir.as_deref(),
        Some(std::path::Path::new("/data/rust-1/stock"))
    );
    assert!(config.placement.holds_stock());
    // Its stock searches take the query share of the node's memory.
    assert_eq!(config.stock_query_bytes, (1 << 30) / 100 * 15);
    let sized = read(&[&named[..], &["serverless.node.memory_bytes=2147483648"]].concat()).unwrap();
    assert_eq!(sized.stock_query_bytes, (2usize << 30) / 100 * 15);
    let small = read(&[&named[..], &["serverless.node.memory_bytes=1024"]].concat())
        .err()
        .unwrap();
    assert!(small.contains("below"), "{small}");
    // Unset, a copy directory and no storage mode is enough.
    let unset = read(&[
        "serverless.node.transport_addr=10.0.0.5:9300",
        "discovery.seed_hosts=java-1",
        "serverless.node.local_copy_dir=/data/rust-1",
    ])
    .unwrap();
    assert!(unset.placement.holds_stock());
    assert_eq!(
        unset.stock_dir.as_deref(),
        Some(std::path::Path::new("/data/rust-1/stock"))
    );
    let refused = read(&[&base[..], &["serverless.node.stock_storage=ebs"]].concat())
        .err()
        .unwrap();
    assert!(refused.contains("not served together"), "{refused}");
}

#[test]
fn a_member_off_by_its_settings_with_stock_copies_left_does_not_start() {
    let root = oss_testkit::TempDir::new("stock-config-copies-left");
    let dir = root.path().to_str().unwrap().to_owned();
    let base = [
        "serverless.node.transport_addr=10.0.0.5:9300".to_owned(),
        "discovery.seed_hosts=java-1".to_owned(),
        format!("serverless.node.local_copy_dir={dir}"),
    ];
    let with = |more: &[&str]| -> Vec<String> {
        base.iter()
            .cloned()
            .chain(more.iter().map(|m| (*m).to_owned()))
            .collect()
    };
    let start = |args: &[String]| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        read(&args)
    };
    let off = with(&["serverless.node.stock_shards=false"]);
    let stock = root.path().join("stock");
    // Nothing held: no directory, an empty one, empty index directories.
    assert!(!start(&off).unwrap().placement.holds_stock());
    std::fs::create_dir_all(stock.join("uuid/0")).unwrap();
    assert!(!start(&off).unwrap().placement.holds_stock());
    // A copy left: refused, set false or serving ebs.
    std::fs::create_dir_all(stock.join("uuid/0/index")).unwrap();
    let refused = start(&off).err().unwrap();
    assert!(
        refused.contains("holds stock copies") && refused.contains("set it true"),
        "{refused}"
    );
    let ebs = start(&with(&["serverless.node.stock_storage=ebs"]))
        .err()
        .unwrap();
    assert!(
        ebs.contains("holds stock copies") && !ebs.contains("set it true"),
        "{ebs}"
    );
    assert!(start(&base).unwrap().placement.holds_stock());
    // A directory that does not read refuses too.
    std::fs::remove_dir_all(&stock).unwrap();
    std::fs::write(&stock, b"not a directory").unwrap();
    let unreadable = start(&off).err().unwrap();
    assert!(unreadable.contains("does not read"), "{unreadable}");
}

#[test]
fn a_member_with_no_copy_directory_holds_no_stock_shards_unless_set() {
    let none = read(&[
        "serverless.node.transport_addr=10.0.0.5:9300",
        "discovery.seed_hosts=java-1",
    ])
    .unwrap();
    assert!(!none.placement.holds_stock() && none.stock_dir.is_none());
}
