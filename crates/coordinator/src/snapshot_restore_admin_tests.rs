//! Restore request parsing and planning: tests, compiled only under
//! `#[cfg(test)]` from `snapshot_restore_admin`.

use super::*;

fn ask(body: &str) -> Result<RestoreRequest, Refusal> {
    request("backups", "daily", Some(body.as_bytes()))
}

fn refused(body: &str) -> (u16, &'static str) {
    let r = ask(body).unwrap_err();
    (r.status, r.kind)
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn no_body_restores_everything_and_indices_come_as_a_list_or_a_string() {
    assert!(request("backups", "daily", None).unwrap().indices.is_none());
    assert!(ask("{}").unwrap().indices.is_none());
    assert_eq!(
        ask(r#"{"indices":["a","b","a"]}"#).unwrap().indices,
        Some(names(&["a", "b"]))
    );
    assert_eq!(
        ask(r#"{"indices":" a, b ,,a "}"#).unwrap().indices,
        Some(names(&["a", "b"]))
    );
    // Empty, as `_all`, is every index (`isAllIndices`), not none.
    for all in [
        r#"{"indices":""}"#,
        r#"{"indices":[]}"#,
        r#"{"indices":"_all"}"#,
    ] {
        assert!(ask(all).unwrap().indices.is_none(), "{all}");
    }
    // Neither a string nor a list is refused, as core's
    // `RestoreSnapshotRequest.source` does, never read as every index.
    for bad in [
        r#"{"indices":5}"#,
        r#"{"indices":true}"#,
        r#"{"indices":{"a":1}}"#,
    ] {
        let r = ask(bad).unwrap_err();
        assert_eq!(
            (r.status, r.kind),
            (400, "illegal_argument_exception"),
            "{bad}"
        );
        assert_eq!(
            r.reason,
            "malformed indices section, should be an array of strings"
        );
    }
}

#[test]
fn what_the_shell_refuses_is_refused_with_its_reason() {
    for key in crate::snapshot_restore_keys::REFUSED.map(|(k, _)| k) {
        let (status, kind) = refused(&format!(r#"{{"{key}":true}}"#));
        assert_eq!((status, kind), (501, "unsupported_restore"), "{key}");
    }
    let r = ask(r#"{"ignore_unavailable":true}"#).unwrap_err();
    assert!(
        r.reason
            .starts_with("ignore_unavailable is not supported: "),
        "{}",
        r.reason
    );
    assert_eq!(refused(r#"{"nope":1}"#), (400, "unknown_parameter"));
    assert_eq!(refused("[]"), (400, "malformed_body"));
    assert_eq!(refused("{"), (400, "malformed_body"));
    assert_eq!(
        request("_bad", "daily", None).unwrap_err().kind,
        "invalid_snapshot_name_exception"
    );
    assert_eq!(
        request("backups", "a,b", None).unwrap_err().kind,
        "invalid_snapshot_name_exception"
    );
}

#[test]
fn a_rename_needs_both_halves() {
    assert!(ask(r#"{"rename_pattern":"a"}"#).unwrap().rename.is_none());
    assert!(
        ask(r#"{"rename_replacement":"b"}"#)
            .unwrap()
            .rename
            .is_none()
    );
    let both = ask(r#"{"rename_pattern":"a","rename_replacement":"b"}"#).unwrap();
    assert_eq!(both.rename.unwrap().apply("cat"), "cbt");
    let bad = ask(r#"{"rename_pattern":"(","rename_replacement":"b"}"#).unwrap_err();
    assert_eq!(bad.kind, "illegal_argument_exception");
}

#[test]
fn targets_are_resolved_whole_before_anything_is_written() {
    let captured = names(&["a", "b"]);
    let all = RestoreRequest {
        settings: crate::snapshot_restore_settings::SettingsChange::default(),
        partial: false,
        include_aliases: false,
        include_global_state: false,
        alias_rename: None,
        indices: None,
        rename: None,
    };
    let got = plan(&all, &captured).unwrap();
    assert_eq!(
        got,
        [
            Target {
                source: "a".into(),
                target: "a".into()
            },
            Target {
                source: "b".into(),
                target: "b".into()
            }
        ]
    );
    let missing = RestoreRequest {
        settings: crate::snapshot_restore_settings::SettingsChange::default(),
        partial: false,
        include_aliases: false,
        include_global_state: false,
        alias_rename: None,
        indices: Some(names(&["a", "zzz"])),
        rename: None,
    };
    let r = plan(&missing, &captured).unwrap_err();
    assert_eq!((r.status, r.kind), (404, "index_not_found"));
    let collide = ask(r#"{"rename_pattern":".","rename_replacement":"x"}"#).unwrap();
    let r = plan(&collide, &captured).unwrap_err();
    assert_eq!((r.status, r.kind), (400, "index_already_exists"));
    let reserved = ask(r#"{"rename_pattern":"a","rename_replacement":"_a"}"#).unwrap();
    assert_eq!(plan(&reserved, &captured).unwrap_err().status, 501);
    let many: Vec<String> = (0..=MAX_TAKE_INDICES).map(|i| format!("i{i}")).collect();
    let big = RestoreRequest {
        settings: crate::snapshot_restore_settings::SettingsChange::default(),
        partial: false,
        include_aliases: false,
        include_global_state: false,
        alias_rename: None,
        indices: None,
        rename: None,
    };
    let exactly: Vec<String> = many.iter().take(MAX_TAKE_INDICES).cloned().collect();
    assert_eq!(plan(&big, &exactly).unwrap().len(), MAX_TAKE_INDICES);
    let r = plan(&big, &many).unwrap_err();
    assert_eq!(r.kind, "snapshot_too_large");
}

#[test]
fn each_answer_is_the_shells() {
    for (r, status, kind) in [
        (index_not_captured("i"), 404, "index_not_found"),
        (target_exists("i"), 400, "index_already_exists"),
        (in_progress("r", "s"), 409, "snapshot_in_progress"),
        (restore_conflict("i", 2), 409, "restore_conflict"),
        (
            unsupported_content("i", "why"),
            501,
            "unsupported_snapshot_content",
        ),
        (restore_disabled(), 501, "unsupported_operation"),
    ] {
        assert_eq!((r.status, r.kind), (status, kind));
        assert!(!r.reason.is_empty());
    }
    assert!(restore_conflict("i", 2).reason.contains("shard 2 of [i]"));
    let targets = [
        Target {
            source: "a".into(),
            target: "b\"".into(),
        },
        Target {
            source: "c".into(),
            target: "d".into(),
        },
    ];
    assert_eq!(
        render_restored("s", &targets, 3),
        r#"{"snapshot":{"snapshot":"s","indices":["b\"","d"],"shards":{"total":3,"failed":0,"successful":3}}}"#
    );
}

#[test]
fn a_pattern_restores_the_captured_indices_it_matches_and_a_plain_name_must_be_captured() {
    let captured = names(&["logs-1", "logs-2", "other"]);
    let asking = |indices: &[&str]| RestoreRequest {
        settings: crate::snapshot_restore_settings::SettingsChange::default(),
        partial: false,
        include_aliases: false,
        include_global_state: false,
        alias_rename: None,
        indices: Some(names(indices)),
        rename: None,
    };
    let sources = |r: &RestoreRequest| -> Vec<String> {
        plan(r, &captured)
            .unwrap()
            .into_iter()
            .map(|t| t.source)
            .collect()
    };
    assert_eq!(sources(&asking(&["logs-*"])), ["logs-1", "logs-2"]);
    assert_eq!(
        sources(&asking(&["other", "logs-*", "logs-2"])),
        ["other", "logs-1", "logs-2"]
    );
    assert_eq!(sources(&asking(&["*"])), ["logs-1", "logs-2", "other"]);
    assert!(
        sources(&asking(&["nothing-*"])).is_empty(),
        "a pattern may match nothing"
    );
    assert!(sources(&asking(&["-*"])).is_empty(), "every index excluded");
    assert_eq!(sources(&asking(&["-logs-*"])), ["other"]);
    assert_eq!(sources(&asking(&["-logs-2", "logs-*"])), ["logs-1"]);
    assert_eq!(
        sources(&asking(&["+other", "+logs-1"])),
        ["other", "logs-1"]
    );
    for bad in [&["-zzz"][..], &["*", "-zzz"], &["-"]] {
        let r = plan(&asking(bad), &captured).unwrap_err();
        assert_eq!((r.status, r.kind), (404, "index_not_found"), "{bad:?}");
    }
    let r = plan(&asking(&["logs-*", "missing"]), &captured).unwrap_err();
    assert_eq!((r.status, r.kind), (404, "index_not_found"));
}
