//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::path::PathBuf;

use crate::boot::persisted::node_settings::{Inputs, NodeSettings, transport_tls_key};

fn settings(yml: &str, conf: Option<&PathBuf>) -> NodeSettings {
    let env = conf
        .map(|d| vec![("OPENSEARCH_PATH_CONF".to_owned(), d.display().to_string())])
        .unwrap_or_default();
    NodeSettings::load(&Inputs {
        args: &[],
        env,
        file: Some(("opensearch.yml".to_owned(), yml.to_owned())),
        is_persisted: &|_| false,
        is_node_local: &transport_tls_key,
    })
    .unwrap()
}

fn read(yml: &str, conf: Option<&PathBuf>) -> Result<bool, String> {
    super::read(&settings(yml, conf), "rig").map(|s| s.is_some())
}

/// A config directory holding a CA, a node certificate and its key.
fn conf_dir(tag: &str) -> PathBuf {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let dir = std::env::temp_dir().join(format!("oss-stock-tls-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let node = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&key, &ca_cert, &ca_key)
        .unwrap();
    std::fs::write(dir.join("root-ca.pem"), ca_cert.pem()).unwrap();
    std::fs::write(dir.join("node.pem"), node.pem()).unwrap();
    std::fs::write(dir.join("node-key.pem"), key.serialize_pem()).unwrap();
    dir
}

const PEMS: &str = "plugins.security.ssl.transport.pemcert_filepath: node.pem\n\
plugins.security.ssl.transport.pemkey_filepath: node-key.pem\n\
plugins.security.ssl.transport.pemtrustedcas_filepath: root-ca.pem\n";

// docs/specs/stock-transport-tls AC-8
#[test]
fn tls_is_off_until_the_plugin_settings_turn_it_on() {
    assert_eq!(read("cluster.name: rig\n", None), Ok(false));
    assert_eq!(
        read(
            "plugins.security.ssl.transport.enabled: false\ntransport.ssl.resolve_hostname: false\n",
            None
        ),
        Ok(false)
    );
}

// docs/specs/stock-transport-tls AC-8
#[test]
fn the_pem_files_and_a_list_of_node_names_turn_it_on() {
    let dir = conf_dir("on");
    let yml = format!(
        "{PEMS}plugins.security.nodes_dn:\n  - \"CN=node-*,O=Acme\\\\, Inc.\"\n  - CN=other\n\
         plugins.security.ssl.transport.enforce_hostname_verification: false\n"
    );
    assert_eq!(read(&yml, Some(&dir)), Ok(true));
    let s = settings(&yml, Some(&dir));
    assert_eq!(
        crate::boot::persisted::node_settings::list::items(
            &s.get("plugins.security.nodes_dn").unwrap()
        ),
        ["CN=node-*,O=Acme\\, Inc.", "CN=other"]
    );
}

// docs/specs/stock-transport-tls AC-8
#[test]
fn a_missing_file_is_named() {
    let dir = std::env::temp_dir().join("oss-stock-tls-none");
    let err = read(PEMS, Some(&dir)).unwrap_err();
    assert!(
        err.contains("[plugins.security.ssl.transport.pemcert_filepath]")
            && err.contains("node.pem"),
        "{err}"
    );
    let err = read("plugins.security.ssl.transport.enabled: true\n", None).unwrap_err();
    assert!(err.contains("pemcert_filepath] is not set"), "{err}");
}

// docs/specs/stock-transport-tls AC-8
#[test]
fn every_setting_the_member_does_not_implement_is_refused_by_name() {
    for (suffix, _) in super::REFUSED {
        let key = format!("plugins.security.ssl.transport.{suffix}");
        let err = read(&format!("{key}: x\n"), None).unwrap_err();
        assert!(err.starts_with(&format!("[{key}] is set")), "{err}");
    }
    for (key, _) in super::REFUSED_WHEN_TRUE {
        let err = read(&format!("{key}: true\n"), None).unwrap_err();
        assert!(err.starts_with(&format!("[{key}] is true")), "{err}");
        assert_eq!(read(&format!("{key}: false\n"), None), Ok(false));
    }
    for (core, plugin) in super::PAIRS {
        let err = read(&format!("{core}: true\n{plugin}: true\n"), None).unwrap_err();
        assert!(err.contains("are both set"), "{err}");
    }
    let dir = conf_dir("off");
    assert_eq!(
        read(
            &format!("{PEMS}plugins.security.disabled: true\n"),
            Some(&dir)
        ),
        Ok(false),
        "no plugin, no TLS"
    );
    assert_eq!(
        read(
            &format!("{PEMS}plugins.security.ssl.transport.resolve_hostname: true\n"),
            Some(&dir)
        ),
        Ok(true),
        "the member checks IP names either way"
    );
    let err = read("plugins.security.ssl.transport.enabled: yes\n", None).unwrap_err();
    assert!(err.contains("not true or false"), "{err}");
}
