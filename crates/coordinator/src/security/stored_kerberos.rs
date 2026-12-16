//! A stored Kerberos domain's own fields (docs/adr/0192).

use oss_doc::mapping::json::Json;

use super::Answer;
use super::stored_config::{DomainKind, bad};

/// A Kerberos domain's `http_authenticator.config`: `strip_realm_from_principal` (default
/// true) and `krb_debug`, each a boolean; any other key is refused, since its keytab and
/// acceptor principals are a node secret and cluster settings (docs/adr/0192). Gives `true`
/// for any other domain.
pub(super) fn kerberos_config(name: &str, kind: DomainKind, doc: &Json) -> Result<bool, Answer> {
    let config = doc.get("http_authenticator").and_then(|a| a.get("config"));
    if kind != DomainKind::Kerberos {
        return Ok(true);
    }
    let mut strip = true;
    let Some(config) = config else {
        return Ok(strip);
    };
    let Json::Obj(members) = config else {
        // ALLOC: error path; one message.
        return Err(bad(&format!(
            "the config of kerberos domain [{name}] is not an object"
        )));
    };
    for (key, value) in members {
        match (key.as_str(), value) {
            ("strip_realm_from_principal", Json::Bool(b)) => strip = *b,
            ("krb_debug", Json::Bool(_)) => {}
            // ALLOC: error path; one message.
            _ => {
                return Err(bad(&format!(
                    "[{key}] of kerberos domain [{name}] is not served: the domain takes strip_realm_from_principal and krb_debug (booleans); the keytab is OSS_SECURITY_KERBEROS_KEYTAB and the acceptor principals the plugins.security.kerberos.acceptor_principal cluster setting"
                )));
            }
        }
    }
    Ok(strip)
}
