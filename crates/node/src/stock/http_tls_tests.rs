//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::path::Path;

use crate::boot::persisted::node_settings::{Inputs, NodeSettings, transport_tls_key};

fn settings(yml: &str, conf: &Path) -> NodeSettings {
    NodeSettings::load(&Inputs {
        args: &[],
        env: vec![(
            "OPENSEARCH_PATH_CONF".to_owned(),
            conf.display().to_string(),
        )],
        file: Some(("opensearch.yml".to_owned(), yml.to_owned())),
        is_persisted: &|_| false,
        is_node_local: &transport_tls_key,
    })
    .unwrap()
}

fn read(yml: &str, conf: &Path) -> Result<bool, String> {
    super::read(&settings(yml, conf)).map(|c| c.is_some())
}

/// A config directory holding a CA.
fn conf_dir(tag: &str) -> oss_testkit::TempDir {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let dir = oss_testkit::TempDir::new(&format!("stock-https-{tag}"));
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    std::fs::write(
        dir.path().join("root-ca.pem"),
        ca.self_signed(&key).unwrap().pem(),
    )
    .unwrap();
    dir
}

const ON: &str = "plugins.security.ssl.http.enabled: true\nplugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem\n";

#[test]
fn https_is_read_only_when_the_plugin_serves_it() {
    let dir = conf_dir("on");
    let conf = dir.path();
    assert!(read(ON, conf).unwrap());
    // Relative to the configuration directory, as stock resolves it.
    assert!(read("", conf).is_ok_and(|on| !on));
    assert!(!read("plugins.security.ssl.http.enabled: false\n", conf).unwrap());
    assert!(!read(&format!("{ON}plugins.security.disabled: true\n"), conf).unwrap());
    // Optional client auth is what the plugin defaults to: the member sends no certificate.
    assert!(
        read(
            &format!("{ON}plugins.security.ssl.http.clientauth_mode: OPTIONAL\n"),
            conf
        )
        .unwrap()
    );
}

#[test]
fn what_the_member_cannot_do_is_refused_by_name() {
    let dir = conf_dir("refused");
    let conf = dir.path();
    for (line, says) in [
        (
            "plugins.security.ssl.http.clientauth_mode: REQUIRE",
            "clientauth_mode] is REQUIRE",
        ),
        (
            "plugins.security.ssl.http.keystore_filepath: k.jks",
            "keystore_filepath] is set",
        ),
        (
            "plugins.security.ssl.http.truststore_filepath: t.jks",
            "truststore_filepath] is set",
        ),
        (
            "plugins.security.ssl.http.enabled_ciphers: [a]",
            "enabled_ciphers] is set",
        ),
        (
            "plugins.security.ssl.http.crl.validate: true",
            "crl.validate] is set",
        ),
    ] {
        let error = read(&format!("{ON}{line}\n"), conf).unwrap_err();
        assert!(error.contains(says), "{line}: {error}");
    }
    let error = read("plugins.security.ssl.http.enabled: yes\n", conf).unwrap_err();
    assert!(error.contains("is [yes], not true or false"), "{error}");
    let error = read("plugins.security.ssl.http.enabled: true\n", conf).unwrap_err();
    assert!(
        error.contains("pemtrustedcas_filepath] is not set"),
        "{error}"
    );
    let error = read(
        "plugins.security.ssl.http.enabled: true\nplugins.security.ssl.http.pemtrustedcas_filepath: none.pem\n",
        conf,
    )
    .unwrap_err();
    assert!(error.contains("none.pem"), "{error}");
    let error = read(
        &format!("{ON}transport.ssl.enforce_hostname_verification: maybe\n"),
        conf,
    )
    .unwrap_err();
    assert!(error.contains("not true or false"), "{error}");
}
