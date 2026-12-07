//! The SAML settings: one metadata source, the required names, each value refused at write,
//! and the node-local key and file read at start.

use std::collections::HashMap;

use super::*;

const KEY: &str = "dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA";

fn boot() -> SamlBoot {
    SamlBoot {
        key: Some(derive_key(KEY).unwrap()),
        file: None,
    }
}

fn read_with(vars: &[(&str, &str)], boot: &SamlBoot) -> Result<Option<SamlSettings>, String> {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    saml_settings(&|k: &str| map.get(k).cloned(), boot)
}

fn read(vars: &[(&str, &str)]) -> Result<Option<SamlSettings>, String> {
    read_with(vars, &boot())
}

const BASE: [(&str, &str); 4] = [
    (METADATA_URL, "https://idp.example.com/md"),
    (IDP_ENTITY_ID, "http://idp"),
    (SP_ENTITY_ID, "https://dash"),
    (KIBANA_URL, "https://dash.example.com"),
];

fn with(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let mut v: Vec<_> = BASE.to_vec();
    for (k, val) in extra {
        v.retain(|(key, _)| key != k);
        v.push((k, val));
    }
    v
}

fn without(key: &str) -> Vec<(&'static str, &'static str)> {
    BASE.iter().copied().filter(|(k, _)| *k != key).collect()
}

// docs/specs/security-parity AC-59
#[test]
fn no_metadata_source_is_no_domain() {
    assert!(read(&[]).unwrap().is_none());
    let filed = SamlBoot {
        file: Some(b"<md/>".to_vec()),
        ..boot()
    };
    assert!(
        read_with(&[], &filed).unwrap().is_none(),
        "a node file alone"
    );
    assert!(read(&[(METADATA_URL, " ")]).unwrap().is_none());
    assert!(read(&without(METADATA_URL)).unwrap().is_none());
}

// docs/specs/security-parity AC-59
#[test]
fn a_full_domain_is_read_with_its_defaults() {
    let s = read(&BASE).unwrap().unwrap();
    assert_eq!(
        s.metadata,
        Metadata::Url("https://idp.example.com/md".to_owned())
    );
    assert_eq!(
        (s.idp_entity_id.as_str(), s.sp_entity_id.as_str()),
        ("http://idp", "https://dash")
    );
    assert_eq!(s.key, derive_key(KEY).unwrap());
    assert_eq!(s.expiry, Expiry::default());
    assert_eq!(
        (s.roles_key, s.subject_key, s.force_authn, s.allow_private),
        (None, None, None, false)
    );
    assert!(s.roles_separator.is_none());
    let s = read(&with(&[
        (ROLES_KEY, "groups"),
        (ROLES_SEPARATOR, ",\\s*"),
        (SUBJECT_KEY, "uid"),
        (JWT_EXPIRY, "now + 5"),
        (FORCE_AUTHN, "false"),
        (METADATA_PRIVATE, "true"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(s.roles_key.as_deref(), Some("groups"));
    assert_eq!(s.roles_separator.unwrap().split("a, b").count(), 2);
    assert_eq!(s.subject_key.as_deref(), Some("uid"));
    assert_eq!(s.expiry, Expiry::parse("now+5").unwrap());
    assert_eq!(s.force_authn, Some(false));
    assert!(s.allow_private);
    assert_eq!(
        read(&with(&[(FORCE_AUTHN, "true")]))
            .unwrap()
            .unwrap()
            .force_authn,
        Some(true)
    );
}

// docs/specs/security-parity AC-59
#[test]
fn metadata_comes_from_exactly_one_source() {
    let mut inline = without(METADATA_URL);
    inline.push((METADATA_CONTENT, "<x/>"));
    assert_eq!(
        read(&inline).unwrap().unwrap().metadata,
        Metadata::Content(b"<x/>".to_vec())
    );
    let err = read(&with(&[(METADATA_CONTENT, "<x/>")])).unwrap_err();
    assert!(err.contains("set one of"), "{err}");
    let filed = SamlBoot {
        file: Some(b"<md/>".to_vec()),
        ..boot()
    };
    assert_eq!(
        read_with(&without(METADATA_URL), &filed)
            .unwrap()
            .unwrap()
            .metadata,
        Metadata::Content(b"<md/>".to_vec())
    );
    assert!(read_with(&BASE, &filed).unwrap_err().contains("set one of"));
    let err = read(&with(&[(METADATA_URL, "http://idp.example.com/md")])).unwrap_err();
    assert!(err.contains("must be https"), "{err}");
}

// docs/specs/security-parity AC-59
#[test]
fn every_required_name_is_named_when_missing() {
    for key in [IDP_ENTITY_ID, SP_ENTITY_ID, KIBANA_URL] {
        let err = read(&without(key)).unwrap_err();
        assert!(err.contains(key), "{err}");
    }
    let err = read_with(&BASE, &SamlBoot::default()).unwrap_err();
    assert!(err.contains(KEY_VAR), "{err}");
}

// docs/specs/security-parity AC-59
#[test]
fn a_bad_value_is_refused_at_write() {
    for (key, value, why) in [
        (KIBANA_URL, "dash.example.com", "not an http(s) URL"),
        (KIBANA_URL, "https://dash example", KIBANA_URL),
        (ROLES_SEPARATOR, "(", "not a pattern"),
        (JWT_EXPIRY, "later", JWT_EXPIRY),
        (FORCE_AUTHN, "yes", "not true or false"),
        (METADATA_PRIVATE, "1", "not true or false"),
        (METADATA_URL, "ftp://idp/md", "must be https"),
    ] {
        let err = refusal(key, Some(value)).unwrap_or_default();
        assert!(err.contains(why), "{key}: {err}");
        let err = read(&with(&[(key, value)])).unwrap_err();
        assert!(err.contains(why), "{key}: {err}");
    }
    let big = "x".repeat(MAX_INLINE + 1);
    assert!(
        refusal(METADATA_CONTENT, Some(&big)).is_some_and(|e| e.contains("32768")),
        "inline metadata is capped"
    );
    assert_eq!(refusal(METADATA_CONTENT, Some(&big[..MAX_INLINE])), None);
    assert!(refusal(IDP_ENTITY_ID, Some(&"x".repeat(MAX_VALUE + 1))).is_some());
    assert_eq!(refusal(METADATA_URL, None), None, "a removal");
    assert_eq!(refusal("plugins.security.other", Some("(")), None);
    assert!(
        refusal("plugins.security.saml.idp.metadata_urll", Some("x"))
            .is_some_and(|e| e.contains("not a SAML setting")),
        "an unknown key under the prefix"
    );
    assert_eq!(refusal(METADATA_URL, Some("")), None);
}

// docs/specs/security-parity AC-59
#[test]
fn the_key_and_file_are_read_at_start_and_moved_variables_are_not() {
    let vars: HashMap<&str, String> = [
        (KEY_VAR, KEY.to_owned()),
        ("OSS_SECURITY_SAML_IDP_ENTITY_ID", "http://idp".to_owned()),
    ]
    .into_iter()
    .collect();
    let got = read_saml_boot(&|k: &str| vars.get(k).cloned()).unwrap();
    assert_eq!(got.key, Some(derive_key(KEY).unwrap()));
    assert_eq!(got.file, None);
    assert_eq!(
        read_saml_boot(&|_: &str| None).unwrap(),
        SamlBoot::default()
    );
    let err = read_saml_boot(&|k: &str| (k == KEY_VAR).then(|| "!!".to_owned())).unwrap_err();
    assert!(err.contains("base64url"), "{err}");
    let dir = std::env::temp_dir().join(format!("saml-md-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("md.xml");
    #[allow(clippy::disallowed_methods)]
    std::fs::write(&file, b"<md/>").unwrap();
    let path = file.to_string_lossy().into_owned();
    let get = |k: &str| (k == FILE_VAR).then(|| path.clone());
    assert_eq!(read_saml_boot(&get).unwrap().file, Some(b"<md/>".to_vec()));
    #[allow(clippy::disallowed_methods)]
    std::fs::write(&file, vec![b' '; MAX_METADATA + 1]).unwrap();
    assert!(
        read_saml_boot(&get)
            .unwrap_err()
            .contains("larger than 1 MiB")
    );
    let _ = std::fs::remove_dir_all(&dir);
    let err = read_saml_boot(&|k: &str| (k == FILE_VAR).then(|| "/nonexistent/md".to_owned()))
        .unwrap_err();
    assert!(err.contains(FILE_VAR), "{err}");
    assert_eq!(MOVED.len(), 10);
    assert!(MOVED.iter().all(|(var, key)| var.starts_with("OSS_SECURITY_SAML_")
        && key.starts_with(SAML_PREFIX)));
}

#[test]
fn settings_compare_by_value_and_print_no_key() {
    let a = read(&with(&[(ROLES_SEPARATOR, ",")])).unwrap().unwrap();
    let b = read(&with(&[(ROLES_SEPARATOR, ",")])).unwrap().unwrap();
    assert_eq!(a, b);
    let c = read(&with(&[(ROLES_SEPARATOR, ";")])).unwrap().unwrap();
    assert_ne!(a, c);
    let other = SamlBoot {
        key: Some(derive_key("YW5vdGhlciBzYW1sIGV4Y2hhbmdlIGtleSwgZm9yIGNvbXBhcmluZw").unwrap()),
        file: None,
    };
    assert_ne!(
        a,
        read_with(&with(&[(ROLES_SEPARATOR, ",")]), &other)
            .unwrap()
            .unwrap()
    );
    let shown = format!("{a:?}");
    assert!(
        shown.contains("<redacted>") && !shown.contains("115, 101, 99"),
        "{shown}"
    );
    let shown = format!("{:?}", boot());
    assert!(shown.contains("<redacted>"), "{shown}");
}
