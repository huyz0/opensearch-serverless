//! A manifest's `settings` (docs/specs/plugin-settings AC-1).

use oss_ext::manifest::{Manifest, ManifestError, SettingKind};

fn doc(settings: &str) -> String {
    format!(
        r#"{{"plugin":{{"id":"geo","version":"1.0.0","api":"1.0"}},
"points":[{{"name":"lifecycle","version":1}}],
"events":["settings.changed"],
"settings":{settings}}}"#
    )
}

fn parse(text: &str) -> Result<Manifest, ManifestError> {
    Manifest::parse(text.as_bytes())
}

fn key_of(text: &str) -> String {
    match parse(text).expect_err("refused") {
        ManifestError::Invalid(e) => e.key().to_owned(),
        other => panic!("not a structural refusal: {other:?}"),
    }
}

#[test]
fn three_kinds_are_read_with_their_bounds() {
    let m = parse(&doc(
        r#"[{"key":"plugins.geo.on","type":"bool","default":true,"dynamic":true,"doc":"switch"},
{"key":"plugins.geo.size","type":"int","default":5,"min":1,"max":10,"doc":"size"},
{"key":"plugins.geo.mode","type":"choice","default":"a","choices":["a","b"],"dynamic":true,"doc":"mode"}]"#,
    ))
    .expect("parses");
    let s = m.settings();
    assert_eq!(s.len(), 3);
    assert_eq!(s[0].key(), "plugins.geo.on");
    assert!(s[0].dynamic());
    assert_eq!(s[0].kind(), &SettingKind::Bool { default: true });
    assert!(!s[1].dynamic(), "dynamic defaults to false");
    assert_eq!(
        s[1].kind(),
        &SettingKind::Int {
            default: 5,
            min: 1,
            max: 10
        }
    );
    assert_eq!(s[2].doc(), "mode");
    assert_eq!(
        s[2].kind(),
        &SettingKind::Choice {
            default: "a".to_owned(),
            choices: vec!["a".to_owned(), "b".to_owned()]
        }
    );
}

#[test]
fn a_manifest_without_settings_has_none() {
    let text = doc("[]").replace(r#","settings":[]"#, "");
    assert!(parse(&text).expect("parses").settings().is_empty());
}

#[test]
fn a_setting_that_is_not_a_bound_is_refused_naming_it() {
    let one = |body: &str| doc(&format!("[{{{body}}}]"));
    for (body, key) in [
        (
            r#""key":"serverless.sql.enabled","type":"bool","default":true,"doc":"x""#,
            "settings[0].key",
        ),
        (
            r#""key":"plugins.other.x","type":"bool","default":true,"doc":"x""#,
            "settings[0].key",
        ),
        (
            r#""key":"plugins.geo.","type":"bool","default":true,"doc":"x""#,
            "settings[0].key",
        ),
        (
            r#""key":"plugins.geo.Big","type":"bool","default":true,"doc":"x""#,
            "settings[0].key",
        ),
        (
            r#""key":"plugins.geo.x","type":"float","default":true,"doc":"x""#,
            "settings[0].type",
        ),
        (
            r#""key":"plugins.geo.x","type":"bool","default":"yes","doc":"x""#,
            "settings[0].default",
        ),
        (
            r#""key":"plugins.geo.x","type":"int","default":11,"min":1,"max":10,"doc":"x""#,
            "settings[0].default",
        ),
        (
            r#""key":"plugins.geo.x","type":"int","default":5,"min":9,"max":1,"doc":"x""#,
            "settings[0].min",
        ),
        (
            r#""key":"plugins.geo.x","type":"int","default":5,"doc":"x""#,
            "settings[0].min",
        ),
        (
            r#""key":"plugins.geo.x","type":"choice","default":"c","choices":["a","b"],"doc":"x""#,
            "settings[0].default",
        ),
        (
            r#""key":"plugins.geo.x","type":"choice","default":"a","choices":[],"doc":"x""#,
            "settings[0].choices",
        ),
        (
            r#""key":"plugins.geo.x","type":"bool","default":true"#,
            "settings[0].doc",
        ),
        (
            r#""key":"plugins.geo.x","type":"bool","default":true,"doc":"x","extra":1"#,
            "settings[0].extra",
        ),
    ] {
        assert_eq!(key_of(&one(body)), key, "{body}");
    }
}

#[test]
fn counts_duplicates_and_the_event_are_checked() {
    let item = |n: usize| {
        format!(r#"{{"key":"plugins.geo.k{n}","type":"bool","default":false,"doc":"x"}}"#)
    };
    let many = |n: usize| format!("[{}]", (0..n).map(item).collect::<Vec<_>>().join(","));
    assert!(parse(&doc(&many(16))).is_ok(), "sixteen is the ceiling");
    assert_eq!(key_of(&doc(&many(17))), "settings");
    let twice = format!("[{},{}]", item(1), item(1));
    assert_eq!(key_of(&doc(&twice)), "settings[1].key");
    let no_event = doc(&many(1)).replace(r#""events":["settings.changed"],"#, "");
    assert_eq!(key_of(&no_event), "settings");
    let no_point = doc(&many(1)).replace(
        r#"{"name":"lifecycle","version":1}"#,
        r#"{"name":"rest","version":1}"#,
    );
    assert_eq!(key_of(&no_point), "events");
}
