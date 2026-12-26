use super::*;

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn none(_: &str) -> bool {
    false
}

fn load(args: &[&str], env: &[(&str, &str)], file: Option<&str>) -> Result<NodeSettings, String> {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    NodeSettings::load(&Inputs {
        args: &args,
        env: pairs(env),
        file: file.map(|text| ("opensearch.yml".to_owned(), text.to_owned())),
        is_persisted: &none,
        is_node_local: &none,
    })
}

#[test]
fn a_file_value_answers_under_its_environment_name() {
    let s = load(&[], &[], Some("serverless:\n  node:\n    fs_root: /data\n")).unwrap();
    assert_eq!(s.get("OSS_FS_ROOT").as_deref(), Some("/data"));
    let flat = load(&[], &[], Some("serverless.node.fs_root: /data\n")).unwrap();
    assert_eq!(flat.get("OSS_FS_ROOT").as_deref(), Some("/data"));
}

#[test]
fn the_layers_answer_in_order() {
    let file = "serverless.node.fs_root: file\n";
    let env = [("OSS_FS_ROOT", "legacy")];
    let all = load(&["-Eserverless.node.fs_root=arg"], &env, Some(file)).unwrap();
    assert_eq!(all.get("OSS_FS_ROOT").as_deref(), Some("arg"));
    let file_over_env = load(&[], &env, Some(file)).unwrap();
    assert_eq!(file_over_env.get("OSS_FS_ROOT").as_deref(), Some("file"));
    let env_only = load(&[], &env, None).unwrap();
    assert_eq!(env_only.get("OSS_FS_ROOT").as_deref(), Some("legacy"));
    assert_eq!(load(&[], &[], None).unwrap().get("OSS_FS_ROOT"), None);
}

#[test]
fn a_docker_style_variable_acts_as_e_and_clashes_with_one() {
    let env = [("serverless.node.fs_root", "docker")];
    let s = load(&[], &env, Some("serverless.node.fs_root: file\n")).unwrap();
    assert_eq!(s.get("OSS_FS_ROOT").as_deref(), Some("docker"));
    let err = load(&["-Eserverless.node.fs_root=arg"], &env, None).unwrap_err();
    assert!(err.contains("serverless.node.fs_root"), "{err}");
}

#[test]
fn placeholders_resolve_in_every_layer_from_the_environment() {
    let env = [("DATA", "/mnt")];
    let s = load(
        &["-Eserverless.node.base=${DATA}/b/"],
        &env,
        Some("serverless.node.fs_root: ${DATA}/fs\ncluster.name: ${NAME:dflt}\n"),
    )
    .unwrap();
    assert_eq!(s.get("OSS_FS_ROOT").as_deref(), Some("/mnt/fs"));
    assert_eq!(s.get("OSS_BASE").as_deref(), Some("/mnt/b/"));
    assert_eq!(s.get("OSS_CLUSTER").as_deref(), Some("dflt"));
    let err = load(&[], &[], Some("cluster.name: ${NAME}\n")).unwrap_err();
    assert!(err.contains("NAME"), "{err}");
}

#[test]
fn force_overrides_the_key_under_it() {
    let s = load(
        &[],
        &[],
        Some("cluster.name: a\nforce.cluster.name: forced\n"),
    )
    .unwrap();
    assert_eq!(s.get("OSS_CLUSTER").as_deref(), Some("forced"));
}

#[test]
fn stock_names_and_addresses_fill_the_node_values() {
    let s = load(
        &[],
        &[],
        Some("node.name: n1\ncluster.name: c\nnetwork.host: 0.0.0.0\nhttp.port: 9201\ntransport.port: 9301-9400\n"),
    )
    .unwrap();
    assert_eq!(s.get("OSS_NODE_ID").as_deref(), Some("n1"));
    assert_eq!(s.get("OSS_CLUSTER").as_deref(), Some("c"));
    assert_eq!(s.get("OSS_HTTP_ADDR").as_deref(), Some("0.0.0.0:9201"));
    assert_eq!(s.get("OSS_TRANSPORT_ADDR").as_deref(), Some("0.0.0.0:9301"));
    let err = load(
        &[],
        &[],
        Some("http.port: 9201\nserverless.node.http_addr: 1.2.3.4:5\n"),
    )
    .unwrap_err();
    assert!(err.contains("http_addr"), "{err}");
}

#[test]
fn the_kubernetes_values_read_through_the_membership_keys() {
    let s = load(
        &[],
        &[],
        Some(
            "serverless.membership.k8s.token_file: /t\nserverless.membership.k8s.api: https://k\n",
        ),
    )
    .unwrap();
    assert_eq!(
        s.get("OSS_MEMBERSHIP_K8S_TOKEN_FILE").as_deref(),
        Some("/t")
    );
    assert_eq!(
        s.get("OSS_MEMBERSHIP_K8S_API").as_deref(),
        Some("https://k")
    );
}

#[test]
fn legacy_variables_are_warned_about_without_their_values() {
    let env = [
        ("OSS_FS_ROOT", "s3cret-path"),
        ("OSS_BASE", "b/"),
        ("OTHER", "x"),
    ];
    let s = load(&[], &env, Some("serverless.node.base: new/\n")).unwrap();
    let all = s.warnings().join("\n");
    assert!(
        all.contains("OSS_FS_ROOT is deprecated") && all.contains("serverless.node.fs_root"),
        "{all}"
    );
    assert!(
        all.contains("OSS_BASE is ignored") && all.contains("serverless.node.base"),
        "{all}"
    );
    assert!(
        !all.contains("s3cret-path") && !all.contains("OTHER"),
        "{all}"
    );
}

#[test]
fn a_persisted_or_unknown_serverless_key_is_refused_and_a_foreign_one_ignored() {
    let persisted = |k: &str| k == "serverless.search.refresh_visibility";
    let run = |file: &str| {
        NodeSettings::load(&Inputs {
            args: &[],
            env: Vec::new(),
            file: Some(("opensearch.yml".to_owned(), file.to_owned())),
            is_persisted: &persisted,
            is_node_local: &none,
        })
    };
    let err = run("serverless.search.refresh_visibility: true\n").unwrap_err();
    assert!(
        err.contains("PUT /_cluster/settings") && !err.contains("true"),
        "{err}"
    );
    let err = run("index.serverless.anything: 1\n").unwrap_err();
    assert!(err.contains("PUT /_cluster/settings"), "{err}");
    let err = run("serverless.node.typo: 1\n").unwrap_err();
    assert!(
        err.contains("unknown setting [serverless.node.typo]"),
        "{err}"
    );
    let ok = run("path.data: /x\n").unwrap();
    assert!(
        ok.warnings().iter().any(|w| w.contains("[path.data]")),
        "{:?}",
        ok.warnings()
    );
}

#[test]
fn a_key_set_and_never_read_is_reported_once_the_node_is_configured() {
    let s = load(
        &[],
        &[],
        Some("serverless.node.fs_root: a\nserverless.node.base: b/\n"),
    )
    .unwrap();
    let _ = s.get("OSS_FS_ROOT");
    assert_eq!(s.unread(), vec!["serverless.node.base".to_owned()]);
}

#[test]
fn a_node_starts_from_a_file_and_an_argument_alone() {
    let root = std::env::temp_dir().join(format!("oss-node-settings-boot-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("root");
    let file = format!(
        "node.name: from-file\nserverless.node.store: fs\nserverless.node.fs_root: {}\n",
        root.display()
    );
    let s = load(&["-Ecluster.name=from-arg"], &[], Some(&file)).expect("valid");
    let (config, warnings) =
        crate::boot::persisted::node_config(|name| s.get(name)).expect("a node config");
    assert_eq!(config.node_id, "from-file");
    assert_eq!(config.cluster, "from-arg");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(s.unread().is_empty(), "{:?}", s.unread());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_node_local_key_is_set_by_the_file_or_an_argument_under_its_own_key() {
    // The registry lists the key too, so it is also "persisted": node-local wins.
    let local = |k: &str| k == "serverless.state.enabled" || k == "serverless.state.voters";
    let run = |args: &[String], file: &str, is_node_local: &dyn Fn(&str) -> bool| {
        NodeSettings::load(&Inputs {
            args,
            env: Vec::new(),
            file: Some(("opensearch.yml".to_owned(), file.to_owned())),
            is_persisted: &local,
            is_node_local,
        })
    };
    let args = ["-Eserverless.state.voters=1=a,2=b,3=c".to_owned()];
    let file = "serverless:\n  state:\n    enabled: true\n";
    let s = run(&args, file, &local).unwrap();
    assert_eq!(
        s.unread(),
        ["serverless.state.enabled", "serverless.state.voters"]
    );
    assert_eq!(s.get("serverless.state.enabled").as_deref(), Some("true"));
    assert_eq!(
        s.get("serverless.state.voters").as_deref(),
        Some("1=a,2=b,3=c")
    );
    assert!(s.unread().is_empty());
    // A key that is not node-local is still refused as a cluster setting.
    let err = run(&args, file, &none).unwrap_err();
    assert!(err.contains("PUT /_cluster/settings"), "{err}");
}

// docs/specs/node-settings-file AC-16
#[test]
fn a_node_attribute_is_read_as_stock_sets_it() {
    let file = "node.attr.zone: us-east-1a\nnode:\n  attr:\n    rack_id: r7\n";
    let s = load(&[], &[], Some(file)).unwrap();
    assert_eq!(s.get("OSS_NODE_ATTR_ZONE").as_deref(), Some("us-east-1a"));
    assert_eq!(s.get("OSS_NODE_ATTR_RACK_ID").as_deref(), Some("r7"));
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    // -E and the stock image's dotted variable win over the file.
    let arg = load(&["-Enode.attr.zone=b"], &[], Some(file)).unwrap();
    assert_eq!(arg.get("OSS_NODE_ATTR_ZONE").as_deref(), Some("b"));
    let docker = load(&[], &[("node.attr.zone", "c")], Some(file)).unwrap();
    assert_eq!(docker.get("OSS_NODE_ATTR_ZONE").as_deref(), Some("c"));
    // The legacy variable still answers, named as deprecated; set beside
    // the stock key it is ignored and named so.
    let legacy = [("OSS_NODE_ATTR_ZONE", "legacy")];
    let old = load(&[], &legacy, None).unwrap();
    assert_eq!(old.get("OSS_NODE_ATTR_ZONE").as_deref(), Some("legacy"));
    assert!(
        old.warnings()
            .iter()
            .any(|w| w.contains("OSS_NODE_ATTR_ZONE is deprecated") && w.contains("node.attr.")),
        "{:?}",
        old.warnings()
    );
    let both = load(&[], &legacy, Some(file)).unwrap();
    assert_eq!(
        both.get("OSS_NODE_ATTR_ZONE").as_deref(),
        Some("us-east-1a")
    );
    assert!(
        both.warnings()
            .iter()
            .any(|w| w.contains("OSS_NODE_ATTR_ZONE is ignored")),
        "{:?}",
        both.warnings()
    );
    // An attribute the node does not read is no unread-setting warning.
    assert!(!s.unread().iter().any(|k| k.starts_with("node.attr.")));
}

// docs/specs/stock-transport-tls AC-7
#[test]
fn a_node_that_does_not_read_the_transport_tls_keys_starts_and_names_them_unread() {
    let args: Vec<String> = vec!["-Ecluster.name=c".to_owned()];
    let s = NodeSettings::load(&Inputs {
        args: &args,
        env: Vec::new(),
        file: Some((
            "opensearch.yml".to_owned(),
            "plugins.security.ssl.transport.pemcert_filepath: node.pem\n\
             plugins.security.nodes_dn: [\"CN=a,O=b\", \"CN=c\"]\n\
             plugins.security.ssl.http.enabled: false\n\
             plugins.security.audit.type: internal_opensearch\n"
                .to_owned(),
        )),
        is_persisted: &none,
        is_node_local: &transport_tls_key,
    })
    .unwrap();
    let _ = s.get("OSS_CLUSTER");
    assert_eq!(
        s.unread(),
        [
            "plugins.security.nodes_dn",
            "plugins.security.ssl.http.enabled",
            "plugins.security.ssl.transport.pemcert_filepath"
        ]
    );
    assert_eq!(
        s.warnings(),
        ["[plugins.security.audit.type] is ignored: this node does not use it"]
    );
}
