//! Stateless continuation for explicit catalog walks. A candidate consumes
//! budget even when its record is a tombstone or no longer exists.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use oss_rest::{Exception, Request, RestError};
const MAX: usize = 16;

pub(crate) struct Cursor {
    pub(crate) size: usize,
    pub(crate) after: Option<String>,
    scope: String,
}

pub(crate) fn unscoped(req: &Request<'_>) -> Result<(), RestError> {
    if req.index_map().is_some() || !matches!(req.tenant(), oss_rest::RequestedTenant::Absent) {
        return Err(RestError::exception(
            403,
            Exception::new(
                "security_exception",
                "catalog walks require an unscoped administrator",
            ),
        ));
    }
    Ok(())
}

impl Cursor {
    pub(crate) fn read(req: &mut Request<'_>) -> Result<Self, RestError> {
        unscoped(req)?;
        // ALLOC: token, decoded selectors and at most MAX raw keys.
        let bytes = req
            .raw_path()
            .len()
            .saturating_add(req.raw_query().len())
            .saturating_mul(8);
        req.body().reserve((128usize << 10).saturating_add(bytes))?;
        let size = req
            .param("size")
            .as_deref()
            .unwrap_or("8")
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MAX).contains(n))
            .ok_or_else(|| RestError::illegal_argument("size must be between 1 and 16"))?;
        // This is a position, never an authorization grant. Bind it to the
        // original route and selectors, and reauthorize every request.
        let selector = req.param("repository");
        let scope = oss_format::sha256_hex(
            &[
                req.raw_path(),
                "\0",
                selector.as_deref().unwrap_or_default(),
            ]
            .concat(),
        );
        let after = if let Some(value) = req.param("next_token") {
            let invalid =
                || RestError::illegal_argument("invalid next_token for this catalog path");
            if value.len() > 2048 {
                return Err(invalid());
            }
            let decoded = URL_SAFE_NO_PAD
                .decode(value.as_bytes())
                .map_err(|_| invalid())?;
            let text = std::str::from_utf8(&decoded).map_err(|_| invalid())?;
            let position = text
                .strip_prefix(&scope)
                .filter(|v| {
                    !v.is_empty()
                        && v.len() <= oss_blob::MAX_KEY_BYTES.saturating_add(2)
                        && !v.contains('\0')
                })
                .ok_or_else(invalid)?;
            Some(position.to_owned())
        } else {
            None
        };
        Ok(Self { size, after, scope })
    }

    pub(crate) fn token(&self, after: &str) -> String {
        // ALLOC: one key plus a fixed path digest, covered by read.
        URL_SAFE_NO_PAD.encode([self.scope.as_str(), after].concat())
    }
}
