//! The create a release makes, and the refusals found before any block.

use super::*;

fn java(settings: &[(&str, &str)]) -> JavaIndex {
    let mut all = vec![
        ("index.uuid", "U"),
        ("index.number_of_shards", "2"),
        ("index.number_of_replicas", "0"),
        ("index.creation_date", "1"),
        ("index.provided_name", "logs"),
        ("index.version.created", "137247827"),
        (
            "index.routing.allocation.require.oss_storage_hybrid",
            "true",
        ),
        ("index.routing.allocation.exclude.oss_settings_record", "r1"),
        ("index.blocks.read_only_allow_delete", "true"),
        ("index.replication.type", "DOCUMENT"),
    ];
    all.extend_from_slice(settings);
    JavaIndex {
        uuid: "U".to_owned(),
        open: true,
        shards: 2,
        routing_shards: 1024,
        versions: [1, 1, 1],
        mapping: Some(r#"{"properties":{}}"#.to_owned()),
        settings: all
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        aliases: Vec::new(),
        write_block: true,
    }
}

fn record(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn keys(asked: &CreateRequest) -> Vec<(&str, &str)> {
    asked
        .settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_deref().unwrap_or("")))
        .collect()
}

#[test]
fn a_release_carries_the_users_settings_the_routing_count_and_the_record() {
    let asked = plan(
        "logs",
        &java(&[("index.refresh_interval", "5s")]),
        &record(&[("index.serverless.storage.mode", "hybrid")]),
        Stage::BeforeBlock,
    )
    .expect("planned");
    assert_eq!(asked.shards, 2);
    assert!(asked.explicit_shards);
    assert_eq!(asked.mapping.as_deref(), Some(r#"{"properties":{}}"#));
    assert!(asked.aliases.is_empty());
    assert_eq!(
        keys(&asked),
        [
            ("index.refresh_interval", "5s"),
            ("index.serverless.storage.mode", "hybrid"),
        ],
        "Java's implicit routing count is the create's own default"
    );
    let mut odd = java(&[]);
    odd.routing_shards = 8;
    let asked = plan("logs", &odd, &[], Stage::BeforeBlock).expect("planned");
    assert_eq!(keys(&asked), [("index.number_of_routing_shards", "8")]);
    let set = java(&[("index.number_of_routing_shards", "1024")]);
    let asked = plan("logs", &set, &[], Stage::BeforeBlock).expect("planned");
    assert_eq!(
        keys(&asked),
        [("index.number_of_routing_shards", "1024")],
        "a count the user set stays set"
    );
}

#[test]
fn a_one_shard_index_carries_no_routing_count_and_no_replication_type() {
    let mut one = java(&[]);
    one.shards = 1;
    one.settings.retain(|(k, _)| k != "index.replication.type");
    one.settings
        .push(("index.replication.type".to_owned(), "SEGMENT".to_owned()));
    one.routing_shards = 1024;
    let asked = plan("logs", &one, &[], Stage::BeforeBlock).expect("planned");
    assert!(keys(&asked).is_empty(), "{:?}", keys(&asked));
}

#[test]
fn every_reason_is_found_at_once() {
    let mut bad = java(&[
        ("index.default_pipeline", "p"),
        ("index.final_pipeline", "q"),
        ("index.plugins.index_state_management.policy_id", "hot"),
        ("index.routing.allocation.require.oss_storage_ebs", "true"),
        ("index.opendistro.index_state_management.policy_id", "old"),
        ("index.blocks.read_only", "true"),
        ("index.blocks.write", "true"),
        ("index.serverless.storage.mode", "hybrid"),
    ]);
    bad.open = false;
    bad.aliases = vec!["a".to_owned(), "b".to_owned()];
    let refused = plan(
        ".logs",
        &bad,
        &record(&[
            ("index.serverless.storage.mode", "ebs"),
            ("index.serverless.write_log", "quorum"),
            ("index.serverless.copies.min", "2"),
            ("index.serverless.shard_mode", "unit"),
            ("index.other", "x"),
        ]),
        Stage::BeforeBlock,
    )
    .expect_err("refused");
    let text = refused.to_string();
    for part in [
        "dot name",
        "not open",
        "not a hybrid index",
        "aliases [a,b]",
        "[index.default_pipeline]",
        "[index.final_pipeline]",
        "index state management",
        "storage mode other than hybrid",
        "quorum log",
        "[index.serverless.copies.min]",
        "[index.serverless.shard_mode]",
        "holds [index.other]",
        "[index.blocks.read_only] set",
        "[index.blocks.write] set",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert_eq!(refused.0.len(), 14, "{text}");
}

#[test]
fn an_unmarked_index_and_empty_pipelines_are_told_apart() {
    let mut plain = java(&[]);
    plain
        .settings
        .retain(|(k, _)| !k.ends_with("oss_storage_hybrid"));
    assert!(
        plan("logs", &plain, &[], Stage::BeforeBlock).is_err(),
        "no marker"
    );
    let mut wrong = java(&[]);
    for (k, v) in &mut wrong.settings {
        if k.ends_with("oss_storage_hybrid") {
            *v = "false".to_owned();
        }
    }
    assert!(
        plan("logs", &wrong, &[], Stage::BeforeBlock).is_err(),
        "marker not true"
    );
    let none = java(&[
        ("index.default_pipeline", "_none"),
        ("index.final_pipeline", ""),
        ("index.plugins.index_state_management.policy_id", ""),
    ]);
    let asked = plan(
        "logs",
        &none,
        &record(&[("index.serverless.write_log", "s3")]),
        Stage::BeforeBlock,
    )
    .expect("no pipeline, no policy");
    assert!(
        keys(&asked).contains(&("index.default_pipeline", "_none")),
        "{:?}",
        keys(&asked)
    );
}

#[test]
fn once_blocked_only_the_write_block_is_the_releases() {
    let blocked = java(&[("index.blocks.write", "true")]);
    assert!(plan("logs", &blocked, &[], Stage::BeforeBlock).is_err());
    let asked = plan("logs", &blocked, &[], Stage::Blocked).expect("the release's block");
    assert!(
        keys(&asked).is_empty(),
        "no block is carried: {:?}",
        keys(&asked)
    );
    for key in [
        "index.blocks.read_only",
        "index.blocks.read",
        "index.blocks.metadata",
    ] {
        let user = java(&[("index.blocks.write", "true"), (key, "true")]);
        let refused = plan("logs", &user, &[], Stage::Blocked).expect_err(key);
        assert!(refused.to_string().contains(key), "{refused}");
    }
    let off = java(&[("index.blocks.read_only", "false")]);
    assert!(plan("logs", &off, &[], Stage::BeforeBlock).is_ok());
}
