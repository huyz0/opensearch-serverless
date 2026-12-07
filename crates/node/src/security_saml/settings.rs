//! What configures the SAML domain, read from its settings by `security_setting::saml_settings`.

use super::token::Expiry;

/// Where the IdP metadata comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Metadata {
    /// Fetched in the background from this URL.
    Url(String),
    /// Given inline.
    Content(Vec<u8>),
}

/// The SAML domain's settings; `Debug` leaves the key out.
#[derive(Clone)]
pub struct SamlSettings {
    /// The metadata source.
    pub metadata: Metadata,
    /// `idp.entity_id`.
    pub idp_entity_id: String,
    /// `sp.entity_id`.
    pub sp_entity_id: String,
    /// `kibana_url`: Dashboards' base URL.
    pub dashboards_url: String,
    /// The HS512 key derived from `exchange_key`.
    pub key: Vec<u8>,
    /// `roles_key`: the attribute holding the roles.
    pub roles_key: Option<String>,
    /// `roles_separator`: a pattern splitting each roles value.
    pub roles_separator: Option<regex::Regex>,
    /// `subject_key`: the attribute naming the user, else the `NameID`.
    pub subject_key: Option<String>,
    /// `jwt.expiry`.
    pub expiry: Expiry,
    /// `sp.forceAuthn`; unset, forced only when the IdP has no logout endpoint.
    pub force_authn: Option<bool>,
    /// The metadata URL may reach private, loopback and link-local addresses.
    pub allow_private: bool,
}

impl PartialEq for SamlSettings {
    fn eq(&self, other: &Self) -> bool {
        self.metadata == other.metadata
            && self.idp_entity_id == other.idp_entity_id
            && self.sp_entity_id == other.sp_entity_id
            && self.dashboards_url == other.dashboards_url
            && self.key == other.key
            && self.roles_key == other.roles_key
            && self.roles_separator.as_ref().map(regex::Regex::as_str)
                == other.roles_separator.as_ref().map(regex::Regex::as_str)
            && self.subject_key == other.subject_key
            && self.expiry == other.expiry
            && self.force_authn == other.force_authn
            && self.allow_private == other.allow_private
    }
}

impl Eq for SamlSettings {}

impl std::fmt::Debug for SamlSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SamlSettings")
            .field("metadata", &self.metadata)
            .field("idp_entity_id", &self.idp_entity_id)
            .field("sp_entity_id", &self.sp_entity_id)
            .field("dashboards_url", &self.dashboards_url)
            .field("key", &"<redacted>")
            .field("roles_key", &self.roles_key)
            .field("roles_separator", &self.roles_separator)
            .field("subject_key", &self.subject_key)
            .field("expiry", &self.expiry)
            .field("force_authn", &self.force_authn)
            .field("allow_private", &self.allow_private)
            .finish()
    }
}
