//! The member's transport TLS, read from the security plugin's own settings as a Java node
//! of the cluster has them (docs/specs/stock-transport-tls): PEM certificate, key and
//! trusted CAs, `plugins.security.nodes_dn`, `plugins.security.cert.oid` and hostname
//! verification. A plugin setting the member does not implement is refused by name, never
//! ignored: a member that joined with a weaker check than its cluster's would be worse than
//! one that did not start.
//!
//! With hostname verification on, the member checks the address it dialed against the
//! peer certificate's IP names, whatever `resolve_hostname` says: Java checks the name a
//! reverse lookup gives when it is true (its default). A cluster whose node certificates
//! carry only DNS names fails closed: the member does not join.

use std::path::{Path, PathBuf};

use oss_stock_tls::{DEFAULT_NODE_OID, Pems, StockTls, TlsSettings};
use oss_transport::secure::Security;

use crate::boot::persisted::node_settings::NodeSettings;
use crate::boot::persisted::node_settings::list;

const PREFIX: &str = "plugins.security.ssl.transport.";

/// Settings the member refuses whenever they are set, and why.
const REFUSED: &[(&str, &str)] = &[
    ("pemkey_password", "an encrypted key"),
    ("keystore_filepath", "a keystore"),
    ("keystore_type", "a keystore"),
    ("keystore_alias", "a keystore"),
    ("keystore_password", "a keystore"),
    ("keystore_keypassword", "a keystore"),
    ("truststore_filepath", "a truststore"),
    ("truststore_type", "a truststore"),
    ("truststore_alias", "a truststore"),
    ("truststore_password", "a truststore"),
    (
        "extended_key_usage_enabled",
        "separate server and client certificates",
    ),
    (
        "server.pemcert_filepath",
        "separate server and client certificates",
    ),
    (
        "client.pemcert_filepath",
        "separate server and client certificates",
    ),
    ("enabled_protocols", "a chosen protocol list"),
    ("enabled_ciphers", "a chosen cipher list"),
    ("principal_extractor_class", "a custom principal extractor"),
];

/// Settings the member refuses when they are true.
const REFUSED_WHEN_TRUE: &[(&str, &str)] = &[
    ("plugins.security_config.ssl_dual_mode_enabled", "dual mode"),
    ("transport.ssl.dual_mode.enabled", "dual mode"),
    (
        "plugins.security.nodes_dn_dynamic_config_enabled",
        "node names from the security index",
    ),
    (
        "plugins.security.ssl_only",
        "TLS without the plugin's node check",
    ),
];

/// Core's key and the plugin's deprecated one for the same value: stock refuses both set.
const PAIRS: &[(&str, &str)] = &[
    (
        "transport.ssl.enforce_hostname_verification",
        "plugins.security.ssl.transport.enforce_hostname_verification",
    ),
    (
        "transport.ssl.resolve_hostname",
        "plugins.security.ssl.transport.resolve_hostname",
    ),
];

/// The member's transport TLS, or none when the settings leave it off.
///
/// # Errors
///
/// A refused setting, a missing or unreadable file, or a certificate, key or pattern that does
/// not read, each named.
pub(crate) fn read(settings: &NodeSettings, cluster: &str) -> Result<Option<Security>, String> {
    let get = |key: &str| settings.get(key).filter(|v| !v.trim().is_empty());
    let flag = |key: &str| -> Result<Option<bool>, String> {
        get(key)
            .map(|v| match v.trim() {
                "true" => Ok(true),
                "false" => Ok(false),
                other => Err(format!("[{key}] is [{other}], not true or false")),
            })
            .transpose()
    };
    for (suffix, what) in REFUSED {
        // ALLOC: one key name, once at start.
        let key = format!("{PREFIX}{suffix}");
        if get(&key).is_some() {
            return Err(format!(
                "[{key}] is set: a stock member does not support {what}; give it PEM files"
            ));
        }
    }
    for (key, what) in REFUSED_WHEN_TRUE {
        if flag(key)? == Some(true) {
            return Err(format!(
                "[{key}] is true: a stock member does not support {what}"
            ));
        }
    }
    for (core, plugin) in PAIRS {
        if get(core).is_some() && get(plugin).is_some() {
            return Err(format!(
                "[{core}] and [{plugin}] are both set: set [{core}] only"
            ));
        }
    }
    // Without the plugin a Java node runs its transport in the clear.
    if flag("plugins.security.disabled")? == Some(true) {
        return Ok(None);
    }
    let cert = get("plugins.security.ssl.transport.pemcert_filepath");
    let on = flag("plugins.security.ssl.transport.enabled")?.unwrap_or(cert.is_some());
    if !on {
        return Ok(None);
    }
    let conf = config_dir(settings);
    let file = |key: &str| -> Result<Vec<u8>, String> {
        let path = get(key).ok_or_else(|| format!("[{key}] is not set: transport TLS needs it"))?;
        let path = resolve(&conf, &path);
        read_bounded(&path).map_err(|e| format!("[{key}] {}: {e}", path.display()))
    };
    let pems = Pems {
        certificate: file("plugins.security.ssl.transport.pemcert_filepath")?,
        key: file("plugins.security.ssl.transport.pemkey_filepath")?,
        trusted_cas: file("plugins.security.ssl.transport.pemtrustedcas_filepath")?,
    };
    let verify_hostname = verify_hostname(settings)?;
    let tls = StockTls::new(&TlsSettings {
        pems,
        nodes_dn: list::items(&get("plugins.security.nodes_dn").unwrap_or_default()),
        node_oid: get("plugins.security.cert.oid").unwrap_or_else(|| DEFAULT_NODE_OID.to_owned()),
        verify_hostname,
        // ALLOC: the cluster name, once at start.
        cluster: cluster.to_owned(),
    })?;
    Ok(Some(tls.security()))
}

/// Whether a server's certificate must name the address dialed: the transport's
/// `enforce_hostname_verification` (core's key, else the plugin's), on unless set false. The
/// member's HTTPS to the Java nodes follows it too, as the plugin has no HTTP counterpart.
///
/// # Errors
///
/// A value that is not true or false, named.
pub(super) fn verify_hostname(settings: &NodeSettings) -> Result<bool, String> {
    for key in [
        "transport.ssl.enforce_hostname_verification",
        "plugins.security.ssl.transport.enforce_hostname_verification",
    ] {
        if let Some(on) = flag(settings, key)? {
            return Ok(on);
        }
    }
    Ok(true)
}

/// A true or false setting, `None` when unset.
///
/// # Errors
///
/// Any other value, named.
pub(super) fn flag(settings: &NodeSettings, key: &str) -> Result<Option<bool>, String> {
    settings
        .get(key)
        .filter(|v| !v.trim().is_empty())
        .map(|v| match v.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(format!("[{key}] is [{other}], not true or false")),
        })
        .transpose()
}

/// The most bytes a certificate, key or CA file may hold.
const MAX_PEM_BYTES: u64 = 1024 * 1024;

/// A PEM file, read up to one byte past [`MAX_PEM_BYTES`] so a larger one is refused unread.
pub(super) fn read_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    // ALLOC: one PEM file, at most MAX_PEM_BYTES, once at start.
    let mut out = Vec::new();
    let bounded = std::fs::File::open(path)?.take(MAX_PEM_BYTES.saturating_add(1));
    // The read is bounded by the `take` above (1 MiB and a byte), once at start.
    #[allow(clippy::disallowed_methods)]
    let read = { bounded }.read_to_end(&mut out);
    read?;
    if out.len() as u64 > MAX_PEM_BYTES {
        return Err(std::io::Error::other(format!("over {MAX_PEM_BYTES} bytes")));
    }
    Ok(out)
}

/// Where stock resolves a relative certificate path: its configuration directory.
pub(super) fn config_dir(settings: &NodeSettings) -> PathBuf {
    settings
        .get("OPENSEARCH_PATH_CONF")
        .filter(|v| !v.trim().is_empty())
        .map_or_else(|| PathBuf::from("config"), PathBuf::from)
}

pub(super) fn resolve(conf: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        conf.join(path)
    }
}

#[cfg(test)]
#[path = "tls_tests.rs"]
mod tests;
