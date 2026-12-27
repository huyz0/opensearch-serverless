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
        ("index.blocks.write", "true"),
        ("index.replication.type", "DOCUMENT"),
    ];
    all.extend_from_slice(settings);
    JavaIndex {
        uuid: "U".to_owned(),
        open: true,
        shards: 2,
        routing_shards: 1024,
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
            ("index.number_of_routing_shards", "1024"),
            ("index.serverless.storage.mode", "hybrid"),
        ]
    );
}

#[test]
fn a_one_shard_index_carries_no_routing_count_and_another_replication_type_is_kept() {
    let mut one = java(&[]);
    one.shards = 1;
    one.settings.retain(|(k, _)| k != "index.replication.type");
    one.settings
        .push(("index.replication.type".to_owned(), "SEGMENT".to_owned()));
    let asked = plan("logs", &one, &[]).expect("planned");
    assert_eq!(keys(&asked), [("index.replication.type", "SEGMENT")]);
}

#[test]
fn every_reason_is_found_at_once() {
    let mut bad = java(&[
        ("index.default_pipeline", "p"),
        ("index.final_pipeline", "q"),
        ("index.plugins.index_state_management.policy_id", "hot"),
        ("index.routing.allocation.require.oss_storage_ebs", "true"),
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
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert_eq!(refused.0.len(), 12, "{text}");
}

#[test]
fn an_unmarked_index_and_empty_pipelines_are_told_apart() {
    let mut plain = java(&[]);
    plain
        .settings
        .retain(|(k, _)| !k.ends_with("oss_storage_hybrid"));
    assert!(plan("logs", &plain, &[]).is_err(), "no marker");
    let mut wrong = java(&[]);
    for (k, v) in &mut wrong.settings {
        if k.ends_with("oss_storage_hybrid") {
            *v = "false".to_owned();
        }
    }
    assert!(plan("logs", &wrong, &[]).is_err(), "marker not true");
    let none = java(&[
        ("index.default_pipeline", "_none"),
        ("index.final_pipeline", ""),
        ("index.plugins.index_state_management.policy_id", ""),
    ]);
    let asked = plan(
        "logs",
        &none,
        &record(&[("index.serverless.write_log", "s3")]),
    )
    .expect("no pipeline, no policy");
    assert!(
        keys(&asked).contains(&("index.default_pipeline", "_none")),
        "{:?}",
        keys(&asked)
    );
}
