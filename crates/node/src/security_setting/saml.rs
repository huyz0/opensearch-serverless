//! The SAML domain's settings (docs/adr/0146): persisted `plugins.security.saml.*` cluster
//! settings, followed live, and two node-local variables read at start: the exchange key, a
//! secret, and a metadata file.

use crate::security_runtime::SAML_PREFIX;
use crate::security_saml::metadata::MAX_METADATA;
use crate::security_saml::settings::{Metadata, SamlSettings};
use crate::security_saml::token::{Expiry, derive_key};

/// `idp.metadata_url`: fetched in the background.
pub const METADATA_URL: &str = "plugins.security.saml.idp.metadata_url";
/// `idp.metadata_content`: the metadata inline, at most [`MAX_INLINE`] bytes.
pub const METADATA_CONTENT: &str = "plugins.security.saml.idp.metadata_content";
/// Whether the metadata URL may reach private, loopback and link-local addresses.
pub const METADATA_PRIVATE: &str = "plugins.security.saml.idp.metadata_allow_private";
/// `idp.entity_id`.
pub const IDP_ENTITY_ID: &str = "plugins.security.saml.idp.entity_id";
/// `sp.entity_id`.
pub const SP_ENTITY_ID: &str = "plugins.security.saml.sp.entity_id";
/// `kibana_url`: Dashboards' base URL.
pub const KIBANA_URL: &str = "plugins.security.saml.kibana_url";
/// `roles_key`.
pub const ROLES_KEY: &str = "plugins.security.saml.roles_key";
/// `roles_separator`, a pattern.
pub const ROLES_SEPARATOR: &str = "plugins.security.saml.roles_separator";
/// `subject_key`.
pub const SUBJECT_KEY: &str = "plugins.security.saml.subject_key";
/// `jwt.expiry`.
pub const JWT_EXPIRY: &str = "plugins.security.saml.jwt.expiry";
/// `sp.forceAuthn`.
pub const FORCE_AUTHN: &str = "plugins.security.saml.sp.forceAuthn";

/// Every SAML setting; any other key under the prefix is refused.
pub const KNOWN: [&str; 11] = [
    METADATA_URL,
    METADATA_CONTENT,
    METADATA_PRIVATE,
    IDP_ENTITY_ID,
    SP_ENTITY_ID,
    KIBANA_URL,
    ROLES_KEY,
    ROLES_SEPARATOR,
    SUBJECT_KEY,
    JWT_EXPIRY,
    FORCE_AUTHN,
];

/// The longest inline metadata: the cluster register is 256 KiB for every setting.
pub const MAX_INLINE: usize = 32 * 1024;
/// The longest value of any other SAML setting.
pub const MAX_VALUE: usize = 2048;

/// The variable holding the exchange key.
pub const KEY_VAR: &str = "OSS_SECURITY_SAML_EXCHANGE_KEY";
/// The variable naming a metadata file on the node.
pub const FILE_VAR: &str = "OSS_SECURITY_SAML_METADATA_FILE";

/// The variables that configured SAML before its settings were persisted, and the setting
/// each moved to: named in a warning at start, never read.
pub const MOVED: [(&str, &str); 10] = [
    ("OSS_SECURITY_SAML_METADATA_URL", METADATA_URL),
    ("OSS_SECURITY_SAML_METADATA_CONTENT", METADATA_CONTENT),
    ("OSS_SECURITY_SAML_IDP_ENTITY_ID", IDP_ENTITY_ID),
    ("OSS_SECURITY_SAML_SP_ENTITY_ID", SP_ENTITY_ID),
    ("OSS_SECURITY_SAML_DASHBOARDS_URL", KIBANA_URL),
    ("OSS_SECURITY_SAML_ROLES_KEY", ROLES_KEY),
    ("OSS_SECURITY_SAML_ROLES_SEPARATOR", ROLES_SEPARATOR),
    ("OSS_SECURITY_SAML_SUBJECT_KEY", SUBJECT_KEY),
    ("OSS_SECURITY_SAML_JWT_EXPIRY", JWT_EXPIRY),
    ("OSS_SECURITY_SAML_FORCE_AUTHN", FORCE_AUTHN),
];

/// What a node reads at start for SAML; `Debug` leaves the key out.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SamlBoot {
    /// The HS512 key derived from [`KEY_VAR`].
    pub key: Option<Vec<u8>>,
    /// The content of the file [`FILE_VAR`] names.
    pub file: Option<Vec<u8>>,
}

impl std::fmt::Debug for SamlBoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SamlBoot")
            .field("key", &self.key.as_ref().map(|_| "<redacted>"))
            .field("file", &self.file.as_ref().map(Vec::len))
            .finish()
    }
}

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

/// The variables of the SAML domain that stay node-local: the exchange key and a metadata
/// file.
///
/// # Errors
///
/// A key that does not derive, or a file that cannot be read.
pub fn read_saml_boot(get: &impl Fn(&str) -> Option<String>) -> Result<SamlBoot, String> {
    let set = |key: &str| get(key).filter(|v| !v.trim().is_empty());
    for moved in MOVED {
        if set(moved.0).is_some() {
            oss_obs::warn!(
                "an environment variable is no longer read: set the persisted cluster setting",
                variable = moved.0,
                setting = moved.1
            );
        }
    }
    let key = set(KEY_VAR).map(|k| derive_key(&k)).transpose()?;
    let file = set(FILE_VAR)
        .map(|path| read_bounded(&path).map_err(|e| format!("{FILE_VAR} {path}: {e}")))
        .transpose()?;
    Ok(SamlBoot { key, file })
}

/// The refusal of `value` for the SAML setting `key`, in the words of the update's `400`;
/// `None` for a value it accepts, a removal and any other key.
#[must_use]
pub fn refusal(key: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    if !key.starts_with(SAML_PREFIX) {
        return None;
    }
    if !KNOWN.contains(&key) {
        return Some(format!(
            "[{key}] is not a SAML setting; they are {}",
            KNOWN.join(", ")
        ));
    }
    let limit = if key == METADATA_CONTENT {
        MAX_INLINE
    } else {
        MAX_VALUE
    };
    if value.len() > limit {
        return Some(format!("[{key}] is longer than {limit} bytes"));
    }
    match key {
        METADATA_URL if !value.is_empty() && !crate::security_fetch::allowed(value) => {
            Some(format!(
                "[{key}] [{value}] must be https, or http to a loopback host (which also needs [{METADATA_PRIVATE}])"
            ))
        }
        METADATA_PRIVATE | FORCE_AUTHN if value != "true" && value != "false" => {
            Some(format!("[{key}] is [{value}], not true or false"))
        }
        ROLES_SEPARATOR => regex::Regex::new(value)
            .err()
            .map(|e| format!("[{key}] [{value}] is not a pattern: {e}")),
        JWT_EXPIRY => Expiry::parse(value).err(),
        KIBANA_URL => kibana_url(value).err(),
        _ => None,
    }
}

fn kibana_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(format!("[{KIBANA_URL}] [{url}] is not an http(s) URL"));
    }
    crate::security_saml::exchange::acs_url(url, None)
        .and_then(|acs| crate::security_saml::exchange::acs_url(url, Some(&acs)))
        .map(drop)
        .map_err(|e| format!("[{KIBANA_URL}]: {e}"))
}

/// The SAML domain that the settings `get` gives and `boot` describe, if a metadata source is
/// set: [`METADATA_URL`], [`METADATA_CONTENT`] or the node's file.
///
/// # Errors
///
/// A message naming the setting that is missing, conflicting or unusable.
pub fn saml_settings(
    get: &dyn Fn(&str) -> Option<String>,
    boot: &SamlBoot,
) -> Result<Option<SamlSettings>, String> {
    let set = |key: &str| get(key).filter(|v| !v.trim().is_empty());
    // With no setting at all there is no domain, whatever the node holds.
    if KNOWN.iter().all(|k| set(k).is_none()) {
        return Ok(None);
    }
    for (key, value) in [
        METADATA_URL,
        METADATA_CONTENT,
        METADATA_PRIVATE,
        IDP_ENTITY_ID,
    ]
    .into_iter()
    .chain([
        SP_ENTITY_ID,
        KIBANA_URL,
        ROLES_SEPARATOR,
        JWT_EXPIRY,
        FORCE_AUTHN,
    ])
    .filter_map(|k| set(k).map(|v| (k, v)))
    {
        if let Some(why) = refusal(key, Some(&value)) {
            return Err(why);
        }
    }
    let sources = [
        set(METADATA_URL).map(Metadata::Url),
        set(METADATA_CONTENT).map(|c| Metadata::Content(c.into_bytes())),
        boot.file.clone().map(Metadata::Content),
    ];
    let mut sources = sources.into_iter().flatten();
    let Some(metadata) = sources.next() else {
        return Ok(None);
    };
    if sources.next().is_some() {
        return Err(format!(
            "set one of [{METADATA_URL}], [{METADATA_CONTENT}] and the node's {FILE_VAR}"
        ));
    }
    let required =
        |key: &str| set(key).ok_or_else(|| format!("[{key}] is required with SAML metadata"));
    let idp_entity_id = required(IDP_ENTITY_ID)?;
    let sp_entity_id = required(SP_ENTITY_ID)?;
    let dashboards_url = required(KIBANA_URL)?;
    let key = boot
        .key
        .clone()
        .ok_or_else(|| format!("SAML needs {KEY_VAR} on every node"))?;
    let roles_separator = set(ROLES_SEPARATOR)
        .map(|s| regex::Regex::new(&s).map_err(|e| e.to_string()))
        .transpose()?;
    let expiry = set(JWT_EXPIRY).map_or_else(|| Ok(Expiry::default()), |e| Expiry::parse(&e))?;
    Ok(Some(SamlSettings {
        metadata,
        idp_entity_id,
        sp_entity_id,
        dashboards_url,
        key,
        roles_key: set(ROLES_KEY),
        roles_separator,
        subject_key: set(SUBJECT_KEY),
        expiry,
        force_authn: set(FORCE_AUTHN).map(|v| v == "true"),
        allow_private: set(METADATA_PRIVATE).is_some_and(|v| v == "true"),
    }))
}

#[cfg(test)]
#[path = "saml_tests.rs"]
mod tests;
