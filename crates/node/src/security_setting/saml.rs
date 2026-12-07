//! The SAML domain's settings (docs/adr/0146): the variables that configure it.

use crate::security_saml::metadata::MAX_METADATA;
use crate::security_saml::settings::{Metadata, SamlSettings};
use crate::security_saml::token::{Expiry, derive_key};

/// `path` read in chunks, refused past [`MAX_METADATA`].
fn read_bounded(path: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = [0u8; 8192];
    // ALLOC: one metadata file, once at start, at most MAX_METADATA.
    let mut out = Vec::new();
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(n) > MAX_METADATA {
            return Err(std::io::Error::other("larger than 1 MiB"));
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// The SAML domain from the variables `get` names, if a metadata source is set.
///
/// # Errors
///
/// A message naming the variable that is missing or unusable.
pub fn read_saml(get: &impl Fn(&str) -> Option<String>) -> Result<Option<SamlSettings>, String> {
    let set = |key: &str| get(key).filter(|v| !v.trim().is_empty());
    let sources = [
        set("OSS_SECURITY_SAML_METADATA_URL").map(Metadata::Url),
        set("OSS_SECURITY_SAML_METADATA_FILE").map(Metadata::File),
        set("OSS_SECURITY_SAML_METADATA_CONTENT").map(|c| Metadata::Content(c.into_bytes())),
    ];
    let mut sources = sources.into_iter().flatten();
    let Some(metadata) = sources.next() else {
        for key in [
            "IDP_ENTITY_ID",
            "SP_ENTITY_ID",
            "DASHBOARDS_URL",
            "EXCHANGE_KEY",
        ] {
            if set(&format!("OSS_SECURITY_SAML_{key}")).is_some() {
                return Err(format!(
                    "OSS_SECURITY_SAML_{key} needs a metadata source: OSS_SECURITY_SAML_METADATA_URL, _FILE or _CONTENT"
                ));
            }
        }
        return Ok(None);
    };
    if sources.next().is_some() {
        return Err("set one of OSS_SECURITY_SAML_METADATA_URL, _FILE and _CONTENT".to_owned());
    }
    let metadata = match metadata {
        Metadata::Url(url) if !crate::security_fetch::allowed(&url) => {
            return Err(format!(
                "OSS_SECURITY_SAML_METADATA_URL [{url}] must be https, or http to a loopback host"
            ));
        }
        Metadata::File(path) => Metadata::Content(
            read_bounded(&path)
                .map_err(|e| format!("OSS_SECURITY_SAML_METADATA_FILE {path}: {e}"))?,
        ),
        other => other,
    };
    let required = |key: &str| {
        set(key).ok_or_else(|| format!("{key} is required with a SAML metadata source"))
    };
    let idp_entity_id = required("OSS_SECURITY_SAML_IDP_ENTITY_ID")?;
    let sp_entity_id = required("OSS_SECURITY_SAML_SP_ENTITY_ID")?;
    let dashboards_url = required("OSS_SECURITY_SAML_DASHBOARDS_URL")?;
    if !dashboards_url.starts_with("https://") && !dashboards_url.starts_with("http://") {
        return Err(format!(
            "OSS_SECURITY_SAML_DASHBOARDS_URL [{dashboards_url}] is not an http(s) URL"
        ));
    }
    crate::security_saml::exchange::acs_url(&dashboards_url, None)
        .and_then(|acs| crate::security_saml::exchange::acs_url(&dashboards_url, Some(&acs)))
        .map_err(|e| format!("OSS_SECURITY_SAML_DASHBOARDS_URL: {e}"))?;
    let key = derive_key(&required("OSS_SECURITY_SAML_EXCHANGE_KEY")?)?;
    let roles_separator = set("OSS_SECURITY_SAML_ROLES_SEPARATOR")
        .map(|s| {
            regex::Regex::new(&s).map_err(|e| {
                format!("OSS_SECURITY_SAML_ROLES_SEPARATOR [{s}] is not a pattern: {e}")
            })
        })
        .transpose()?;
    let expiry = set("OSS_SECURITY_SAML_JWT_EXPIRY")
        .map_or_else(|| Ok(Expiry::default()), |e| Expiry::parse(&e))?;
    let force_authn = match set("OSS_SECURITY_SAML_FORCE_AUTHN").as_deref() {
        None => None,
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(other) => {
            return Err(format!(
                "OSS_SECURITY_SAML_FORCE_AUTHN is [{other}], not true or false"
            ));
        }
    };
    Ok(Some(SamlSettings {
        metadata,
        idp_entity_id,
        sp_entity_id,
        dashboards_url,
        key,
        roles_key: set("OSS_SECURITY_SAML_ROLES_KEY"),
        roles_separator,
        subject_key: set("OSS_SECURITY_SAML_SUBJECT_KEY"),
        expiry,
        force_authn,
    }))
}

#[cfg(test)]
#[path = "saml_tests.rs"]
mod tests;
