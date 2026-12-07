//! The SAML variables: one metadata source, the required names, and each value checked at start.

use std::collections::HashMap;

use super::*;

fn read(vars: &[(&str, &str)]) -> Result<Option<SamlSettings>, String> {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    read_saml(&|k: &str| map.get(k).cloned())
}

const BASE: [(&str, &str); 5] = [
    (
        "OSS_SECURITY_SAML_METADATA_URL",
        "https://idp.example.com/md",
    ),
    ("OSS_SECURITY_SAML_IDP_ENTITY_ID", "http://idp"),
    ("OSS_SECURITY_SAML_SP_ENTITY_ID", "https://dash"),
    (
        "OSS_SECURITY_SAML_DASHBOARDS_URL",
        "https://dash.example.com",
    ),
    (
        "OSS_SECURITY_SAML_EXCHANGE_KEY",
        "dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA",
    ),
];

fn with(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let mut v: Vec<_> = BASE.to_vec();
    for (k, val) in extra {
        v.retain(|(key, _)| key != k);
        v.push((k, val));
    }
    v
}

#[test]
fn no_metadata_source_is_no_domain() {
    assert!(read(&[]).unwrap().is_none());
    assert!(
        read(&[("OSS_SECURITY_SAML_METADATA_URL", " ")])
            .unwrap()
            .is_none()
    );
    let err = read(&[(
        "OSS_SECURITY_SAML_EXCHANGE_KEY",
        "dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA",
    )])
    .unwrap_err();
    assert!(err.contains("needs a metadata source"), "{err}");
}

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
    assert_eq!(
        s.key,
        derive_key("dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA").unwrap()
    );
    assert_eq!(s.expiry, Expiry::default());
    assert_eq!(
        (s.roles_key, s.subject_key, s.force_authn),
        (None, None, None)
    );
    assert!(s.roles_separator.is_none());
    let s = read(&with(&[
        ("OSS_SECURITY_SAML_ROLES_KEY", "groups"),
        ("OSS_SECURITY_SAML_ROLES_SEPARATOR", ",\\s*"),
        ("OSS_SECURITY_SAML_SUBJECT_KEY", "uid"),
        ("OSS_SECURITY_SAML_JWT_EXPIRY", "now + 5"),
        ("OSS_SECURITY_SAML_FORCE_AUTHN", "false"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(s.roles_key.as_deref(), Some("groups"));
    assert_eq!(s.roles_separator.unwrap().split("a, b").count(), 2);
    assert_eq!(s.subject_key.as_deref(), Some("uid"));
    assert_eq!(s.expiry, Expiry::parse("now+5").unwrap());
    assert_eq!(s.force_authn, Some(false));
    assert_eq!(
        read(&with(&[("OSS_SECURITY_SAML_FORCE_AUTHN", "true")]))
            .unwrap()
            .unwrap()
            .force_authn,
        Some(true)
    );
}

#[test]
fn metadata_comes_from_exactly_one_source() {
    let inline = read(
        &with(&[])
            .into_iter()
            .filter(|(k, _)| *k != "OSS_SECURITY_SAML_METADATA_URL")
            .chain([("OSS_SECURITY_SAML_METADATA_CONTENT", "<x/>")])
            .collect::<Vec<_>>(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(inline.metadata, Metadata::Content(b"<x/>".to_vec()));
    let err = read(&with(&[("OSS_SECURITY_SAML_METADATA_CONTENT", "<x/>")])).unwrap_err();
    assert!(err.contains("set one of"), "{err}");
    let err = read(&with(&[(
        "OSS_SECURITY_SAML_METADATA_URL",
        "http://idp.example.com/md",
    )]))
    .unwrap_err();
    assert!(err.contains("must be https"), "{err}");
    let dir = std::env::temp_dir().join(format!("saml-md-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("md.xml");
    #[allow(clippy::disallowed_methods)]
    std::fs::write(&file, b"<md/>").unwrap();
    let path: &'static str = Box::leak(file.to_string_lossy().into_owned().into_boxed_str());
    let vars: Vec<_> = BASE
        .iter()
        .copied()
        .filter(|(k, _)| *k != "OSS_SECURITY_SAML_METADATA_URL")
        .chain([("OSS_SECURITY_SAML_METADATA_FILE", path)])
        .collect();
    assert_eq!(
        read(&vars).unwrap().unwrap().metadata,
        Metadata::Content(b"<md/>".to_vec())
    );
    #[allow(clippy::disallowed_methods)]
    std::fs::write(&file, vec![b' '; MAX_METADATA + 1]).unwrap();
    assert!(read(&vars).unwrap_err().contains("larger than 1 MiB"));
    let _ = std::fs::remove_dir_all(&dir);
    let vars: Vec<_> = BASE
        .iter()
        .copied()
        .filter(|(k, _)| *k != "OSS_SECURITY_SAML_METADATA_URL")
        .chain([("OSS_SECURITY_SAML_METADATA_FILE", "/nonexistent/md.xml")])
        .collect();
    assert!(
        read(&vars)
            .unwrap_err()
            .contains("OSS_SECURITY_SAML_METADATA_FILE")
    );
}

#[test]
fn every_required_name_and_bad_value_is_a_start_error() {
    for key in [
        "OSS_SECURITY_SAML_IDP_ENTITY_ID",
        "OSS_SECURITY_SAML_SP_ENTITY_ID",
        "OSS_SECURITY_SAML_DASHBOARDS_URL",
        "OSS_SECURITY_SAML_EXCHANGE_KEY",
    ] {
        let vars: Vec<_> = BASE.iter().copied().filter(|(k, _)| *k != key).collect();
        let err = read(&vars).unwrap_err();
        assert!(err.contains(key), "{err}");
    }
    for (key, value, why) in [
        (
            "OSS_SECURITY_SAML_DASHBOARDS_URL",
            "dash.example.com",
            "not an http(s) URL",
        ),
        (
            "OSS_SECURITY_SAML_DASHBOARDS_URL",
            "https://dash example",
            "OSS_SECURITY_SAML_DASHBOARDS_URL",
        ),
        ("OSS_SECURITY_SAML_EXCHANGE_KEY", "!!", "base64url"),
        ("OSS_SECURITY_SAML_ROLES_SEPARATOR", "(", "not a pattern"),
        (
            "OSS_SECURITY_SAML_JWT_EXPIRY",
            "later",
            "OSS_SECURITY_SAML_JWT_EXPIRY",
        ),
        ("OSS_SECURITY_SAML_FORCE_AUTHN", "yes", "not true or false"),
    ] {
        let err = read(&with(&[(key, value)])).unwrap_err();
        assert!(err.contains(why), "{key}: {err}");
    }
}

#[test]
fn settings_compare_by_value_and_print_no_key() {
    let a = read(&with(&[("OSS_SECURITY_SAML_ROLES_SEPARATOR", ",")]))
        .unwrap()
        .unwrap();
    let b = read(&with(&[("OSS_SECURITY_SAML_ROLES_SEPARATOR", ",")]))
        .unwrap()
        .unwrap();
    assert_eq!(a, b);
    let c = read(&with(&[("OSS_SECURITY_SAML_ROLES_SEPARATOR", ";")]))
        .unwrap()
        .unwrap();
    assert_ne!(a, c);
    assert_ne!(
        a,
        read(&with(&[(
            "OSS_SECURITY_SAML_EXCHANGE_KEY",
            "YW5vdGhlciBzYW1sIGV4Y2hhbmdlIGtleSwgZm9yIGNvbXBhcmluZw"
        )]))
        .unwrap()
        .unwrap()
    );
    let shown = format!("{a:?}");
    assert!(
        shown.contains("<redacted>") && !shown.contains("115, 101, 99"),
        "{shown}"
    );
}
