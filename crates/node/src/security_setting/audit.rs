//! The audit log's settings: which categories are written and how many
//! events may wait for the sink (docs/specs/security-complete/SPEC.md, slice 9).

/// The kinds of event the audit log records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// Credentials were refused, or none were sent where a user is needed.
    FailedLogin,
    /// A request was admitted.
    Authenticated,
    /// A route was refused to an identity.
    MissingPrivileges,
    /// A route was allowed to an identity.
    GrantedPrivileges,
    /// An `Authorization` header that is neither basic nor bearer.
    BadHeaders,
}

impl Category {
    /// Every category, in the order the settings list them.
    pub const ALL: [Category; 5] = [
        Category::FailedLogin,
        Category::Authenticated,
        Category::MissingPrivileges,
        Category::GrantedPrivileges,
        Category::BadHeaders,
    ];

    /// The name the log and the settings use.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Category::FailedLogin => "FAILED_LOGIN",
            Category::Authenticated => "AUTHENTICATED",
            Category::MissingPrivileges => "MISSING_PRIVILEGES",
            Category::GrantedPrivileges => "GRANTED_PRIVILEGES",
            Category::BadHeaders => "BAD_HEADERS",
        }
    }

    fn bit(self) -> u8 {
        match self {
            Category::FailedLogin => 1,
            Category::Authenticated => 2,
            Category::MissingPrivileges => 4,
            Category::GrantedPrivileges => 8,
            Category::BadHeaders => 16,
        }
    }
}

/// The default number of events that may wait for the sink.
pub const DEFAULT_QUEUE: usize = 4096;

/// The most events that may wait for the sink.
pub const MAX_QUEUE: usize = 16_384;

/// Where audit lines go and what is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditSettings {
    mask: u8,
    /// Events that may wait for the sink.
    pub queue: usize,
    /// The file lines are appended to; standard error when none.
    pub file: Option<String>,
}

impl Default for AuditSettings {
    fn default() -> Self {
        Self {
            mask: Category::FailedLogin.bit() | Category::MissingPrivileges.bit(),
            queue: DEFAULT_QUEUE,
            file: None,
        }
    }
}

impl AuditSettings {
    /// Settings that record nothing.
    #[must_use]
    pub fn none() -> Self {
        Self {
            mask: 0,
            ..Self::default()
        }
    }

    /// Whether `category` is written.
    #[must_use]
    pub fn enabled(&self, category: Category) -> bool {
        self.mask & category.bit() != 0
    }

    /// Whether any category is written.
    #[must_use]
    pub fn any(&self) -> bool {
        self.mask != 0
    }

    /// The enabled categories' names.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        // ALLOC: at most the four category names, once a configuration read.
        Category::ALL
            .into_iter()
            .filter(|c| self.enabled(*c))
            .map(Category::name)
            .collect()
    }
}

/// `OSS_SECURITY_AUDIT_CATEGORIES`, `OSS_SECURITY_AUDIT_QUEUE` and
/// `OSS_SECURITY_AUDIT_FILE`.
///
/// # Errors
///
/// A message naming the variable that is unusable.
pub fn read_audit(get: &impl Fn(&str) -> Option<String>) -> Result<AuditSettings, String> {
    let set = |key: &str| get(key).filter(|v| !v.is_empty());
    let mut settings = AuditSettings::default();
    if let Some(list) = set("OSS_SECURITY_AUDIT_CATEGORIES") {
        settings.mask = 0;
        for item in list.split(',').map(str::trim) {
            if item.eq_ignore_ascii_case("NONE") {
                continue;
            }
            let category = Category::ALL
                .into_iter()
                .find(|c| c.name().eq_ignore_ascii_case(item))
                .ok_or_else(|| {
                    format!("OSS_SECURITY_AUDIT_CATEGORIES names an unknown category [{item}]")
                })?;
            settings.mask |= category.bit();
        }
    }
    if let Some(text) = set("OSS_SECURITY_AUDIT_QUEUE") {
        settings.queue = text
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MAX_QUEUE).contains(n))
            .ok_or_else(|| format!("OSS_SECURITY_AUDIT_QUEUE is 1 to {MAX_QUEUE}"))?;
    }
    settings.file = set("OSS_SECURITY_AUDIT_FILE");
    Ok(settings)
}
