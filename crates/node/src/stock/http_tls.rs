//! The member's HTTPS to the Java nodes, read from the security plugin's
//! own HTTP settings as a Java node of the cluster has them
//! (`plugins.security.ssl.http.*`, docs/specs/stock-rest/SPEC.md): with
//! `plugins.security.ssl.http.enabled`, every Java node serves HTTPS, and
//! the member checks each node's certificate against
//! `pemtrustedcas_filepath`, and its address against it unless the
//! transport's hostname verification is off. The member never presents a
//! certificate: the plugin takes a client certificate as the request's
//! user, and the member's is a node's. A setting that would change how the
//! member must talk to the nodes and that it does not implement is refused
//! by name; `pemcert_filepath` and `pemkey_filepath`, the nodes' own server
//! side, are not used here.

use std::sync::Arc;

use rustls::ClientConfig;

use super::tls::{config_dir, flag, read_bounded, resolve, verify_hostname};
use crate::boot::persisted::node_settings::NodeSettings;

const PREFIX: &str = "plugins.security.ssl.http.";

/// Settings the member refuses whenever they are set, and why.
const REFUSED: &[(&str, &str)] = &[
    ("keystore_filepath", "a keystore"),
    ("keystore_type", "a keystore"),
    ("keystore_alias", "a keystore"),
    ("keystore_password", "a keystore"),
    ("keystore_keypassword", "a keystore"),
    ("truststore_filepath", "a truststore"),
    ("truststore_type", "a truststore"),
    ("truststore_alias", "a truststore"),
    ("truststore_password", "a truststore"),
    ("pemkey_password", "an encrypted key"),
    ("enabled_ciphers", "a chosen cipher list"),
    ("enabled_protocols", "a chosen protocol list"),
    ("crl.file_path", "certificate revocation"),
    ("crl.validate", "certificate revocation"),
    ("crl.prefer_crlfile_over_ocsp", "certificate revocation"),
    ("crl.check_only_end_entities", "certificate revocation"),
    ("crl.disable_crldp", "certificate revocation"),
    ("crl.disable_ocsp", "certificate revocation"),
    ("crl.validation_date", "certificate revocation"),
];

/// The client side of the member's HTTPS to the Java nodes, or none when
/// they serve plain HTTP.
///
/// # Errors
///
/// A refused setting, `clientauth_mode: REQUIRE`, a missing or unreadable
/// CA file, or CAs that do not read, each named.
pub(crate) fn read(settings: &NodeSettings) -> Result<Option<Arc<ClientConfig>>, String> {
    let get = |key: &str| settings.get(key).filter(|v| !v.trim().is_empty());
    for (suffix, what) in REFUSED {
        // ALLOC: one key name, once at start.
        let key = format!("{PREFIX}{suffix}");
        if get(&key).is_some() {
            return Err(format!(
                "[{key}] is set: a stock member does not support {what} for HTTPS; give it PEM files"
            ));
        }
    }
    if flag(settings, "plugins.security.disabled")? == Some(true)
        || flag(settings, "plugins.security.ssl.http.enabled")? != Some(true)
    {
        return Ok(None);
    }
    let mode = "plugins.security.ssl.http.clientauth_mode";
    if get(mode).is_some_and(|m| m.trim().eq_ignore_ascii_case("REQUIRE")) {
        return Err(format!(
            "[{mode}] is REQUIRE: the Java nodes would take only a client certificate, and a \
             stock member forwards no client's certificate and presents none of its own"
        ));
    }
    let key = "plugins.security.ssl.http.pemtrustedcas_filepath";
    let path = get(key).ok_or_else(|| {
        format!("[{key}] is not set: a stock member checks the Java nodes' HTTPS certificates against it")
    })?;
    let path = resolve(&config_dir(settings), &path);
    let cas = read_bounded(&path).map_err(|e| format!("[{key}] {}: {e}", path.display()))?;
    oss_stock_tls::http_client(&cas, verify_hostname(settings)?).map(Some)
}

#[cfg(test)]
#[path = "http_tls_tests.rs"]
mod tests;
