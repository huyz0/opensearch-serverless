//! The node settings of this process: its arguments, environment and `opensearch.yml`.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::PathBuf;

use super::{Inputs, NodeSettings, yaml};

/// The directory stock reads `opensearch.yml` from when `OPENSEARCH_PATH_CONF` is unset.
const DEFAULT_CONF_DIR: &str = "config";

impl NodeSettings {
    /// The settings of this process for the command line `args` (after the program name).
    ///
    /// # Errors
    ///
    /// A file that cannot be read or that stock refuses, a refused argument, and the
    /// node's settings registry failing its own rules.
    pub fn from_process(args: &[String]) -> Result<Self, String> {
        let env: Vec<(String, String)> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let registry = crate::settings::registry().map_err(|e| e.to_string())?;
        // ALLOC: one key a registered setting, once at start.
        let persisted: BTreeSet<&str> = registry.all().map(|s| s.key).collect();
        let file = read_file(&env)?;
        Self::load(&Inputs {
            args,
            env,
            file,
            is_persisted: &|key| persisted.contains(key),
            is_node_local: &node_local_key,
        })
    }
}

/// `opensearch.yml` in `OPENSEARCH_PATH_CONF` (else `config/`) and its path, or `None` when
/// there is no file, as stock starts without one.
///
/// # Errors
///
/// A file over the size cap, or one that exists and cannot be read.
pub fn read_file(env: &[(String, String)]) -> Result<Option<(String, String)>, String> {
    let dir = env
        .iter()
        .find(|(k, _)| k == "OPENSEARCH_PATH_CONF")
        .map_or_else(
            || PathBuf::from(DEFAULT_CONF_DIR),
            |(_, v)| PathBuf::from(v),
        );
    let path = dir.join("opensearch.yml");
    let shown = path.display().to_string();
    let mut text = String::new();
    let opened = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{shown}: {e}")),
    };
    // Reads one byte past the cap, so a file over it is seen without being read whole.
    let bounded = opened.take((yaml::MAX_BYTES as u64).saturating_add(1));
    // The read is bounded by the `take` above (1 MiB and a byte), once at start.
    #[allow(clippy::disallowed_methods)]
    let read = { bounded }.read_to_string(&mut text);
    read.map_err(|e| format!("{shown}: {e}"))?;
    if text.len() > yaml::MAX_BYTES {
        return Err(format!("{shown}: more than {} bytes", yaml::MAX_BYTES));
    }
    Ok(Some((shown, text)))
}

/// Whether `key` is a node-local boot value read under its own key: the state role's.
#[cfg(feature = "reader")]
fn node_local_key(key: &str) -> bool {
    transport_tls_key(key)
        || crate::state_role::settings::SETTINGS
            .iter()
            .any(|setting| setting.key == key && !setting.dynamic)
}

/// Without the reader role there is no state role to set.
#[cfg(not(feature = "reader"))]
fn node_local_key(key: &str) -> bool {
    transport_tls_key(key)
}

/// The keys under `plugins.security.ssl.http.` a stock member reads or refuses by name; the
/// plugin's others there (`enforce_cert_reload_dn_verification`) are cluster settings.
const HTTP_TLS_KEYS: &[&str] = &[
    "enabled",
    "pemcert_filepath",
    "pemkey_filepath",
    "pemkey_password",
    "pemtrustedcas_filepath",
    "clientauth_mode",
    "keystore_filepath",
    "keystore_type",
    "keystore_alias",
    "keystore_password",
    "keystore_keypassword",
    "truststore_filepath",
    "truststore_type",
    "truststore_alias",
    "truststore_password",
    "enabled_ciphers",
    "enabled_protocols",
];

/// The security plugin's transport and HTTP TLS settings, read under their own keys by a
/// stock member (docs/specs/stock-transport-tls, docs/specs/stock-rest), which refuses the
/// ones it does not implement by name: kept whole here so a list of DNs is not lost and a
/// refused key is seen.
pub fn transport_tls_key(key: &str) -> bool {
    key.starts_with("plugins.security.ssl.transport.")
        || key
            .strip_prefix("plugins.security.ssl.http.")
            .is_some_and(|rest| HTTP_TLS_KEYS.contains(&rest) || rest.starts_with("crl."))
        || matches!(
            key,
            "plugins.security.nodes_dn"
                | "plugins.security.cert.oid"
                | "plugins.security.nodes_dn_dynamic_config_enabled"
                | "plugins.security_config.ssl_dual_mode_enabled"
                | "plugins.security.ssl_only"
                | "plugins.security.disabled"
                | "transport.ssl.enforce_hostname_verification"
                | "transport.ssl.resolve_hostname"
                | "transport.ssl.dual_mode.enabled"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("oss-node-settings-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).expect("temp dir");
        d
    }

    fn conf(d: &std::path::Path) -> Vec<(String, String)> {
        vec![("OPENSEARCH_PATH_CONF".to_owned(), d.display().to_string())]
    }

    #[test]
    fn the_file_in_the_conf_dir_is_read_and_a_missing_one_is_not_an_error() {
        let d = dir("read");
        assert_eq!(read_file(&conf(&d)).unwrap(), None);
        std::fs::write(d.join("opensearch.yml"), "cluster.name: c\n").unwrap();
        let (path, text) = read_file(&conf(&d)).unwrap().expect("a file");
        assert!(path.ends_with("opensearch.yml"), "{path}");
        assert_eq!(text, "cluster.name: c\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_over_the_cap_is_refused_unread() {
        let d = dir("big");
        std::fs::write(d.join("opensearch.yml"), vec![b'#'; yaml::MAX_BYTES + 1]).unwrap();
        let err = read_file(&conf(&d)).unwrap_err();
        assert!(err.contains("more than"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_directory_where_the_file_should_be_is_an_error_not_a_silent_skip() {
        let d = dir("isdir");
        std::fs::create_dir_all(d.join("opensearch.yml")).unwrap();
        assert!(read_file(&conf(&d)).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_process_settings_load_with_no_arguments() {
        NodeSettings::from_process(&[]).expect("the test process's own environment");
    }

    #[test]
    fn the_process_settings_refuse_a_bad_argument() {
        assert!(NodeSettings::from_process(&["--nope".to_owned()]).is_err());
    }
}
