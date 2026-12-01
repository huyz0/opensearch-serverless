//! Where a datasource's file comes from: a manifest fetched from an
//! allow-listed host, and the file it names, downloaded under the node's
//! outbound rules (https unless the operator allows private endpoints, no
//! redirect, every resolved address checked) and verified against the
//! manifest's SHA-256 as it is read.

use std::io::{self, Read};

use ring::digest::{Context, SHA256};
use serde_json::Value;

use crate::ml_route::Outbound;

/// The longest a manifest says a file is valid, in days.
const MAX_VALID_DAYS: u64 = 3650;

/// Why a datasource's source could not be used.
#[derive(Debug, PartialEq, Eq)]
pub enum SourceError {
    /// A URL whose host is not on the allow-list.
    Host(String),
    /// A manifest that is not what the plugin writes.
    Manifest(String),
    /// The server's refusal or failure, as the outbound client words it.
    Remote {
        /// The status the client gave it.
        status: u16,
        /// What went wrong.
        reason: String,
    },
    /// A file longer than the most a datasource may download.
    TooLarge {
        /// The length the server declared.
        len: u64,
        /// The most allowed.
        max: u64,
    },
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(host) => write!(f, "host [{host}] is not allowed for a datasource"),
            Self::Manifest(why) => write!(f, "the manifest is not valid: {why}"),
            Self::Remote { status, reason } => write!(f, "{reason} ({status})"),
            Self::TooLarge { len, max } => {
                write!(f, "the file is {len} bytes, over the {max} allowed")
            }
        }
    }
}

impl std::error::Error for SourceError {}

/// What a datasource's endpoint says about its file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Where the file is.
    pub url: String,
    /// The file's SHA-256, 64 lower-case hex digits.
    pub sha256: String,
    /// How long the file is valid for, in days.
    pub valid_for_days: u64,
    /// When the provider updated it, in epoch milliseconds.
    pub updated_at_millis: i64,
}

impl Manifest {
    /// Reads the plugin's manifest: `url`, `sha256_hash`, `valid_for_in_days`
    /// and `updated_at_in_epoch_milli`.
    ///
    /// # Errors
    ///
    /// Text that is not JSON, or a missing or malformed field.
    pub fn parse(text: &str) -> Result<Self, SourceError> {
        let bad = |why: &str| SourceError::Manifest(why.to_owned());
        let v: Value = serde_json::from_str(text).map_err(|_| bad("it is not JSON"))?;
        let url = v
            .get("url")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .ok_or_else(|| bad("[url] is required"))?;
        let sha = v
            .get("sha256_hash")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| bad("[sha256_hash] must be 64 hex digits"))?;
        let valid_for_days = v
            .get("valid_for_in_days")
            .and_then(Value::as_u64)
            .filter(|d| (1..=MAX_VALID_DAYS).contains(d))
            .ok_or_else(|| bad("[valid_for_in_days] must be 1 to 3650"))?;
        let updated_at_millis = v
            .get("updated_at_in_epoch_milli")
            .and_then(Value::as_i64)
            .filter(|m| *m >= 0)
            .ok_or_else(|| bad("[updated_at_in_epoch_milli] is required"))?;
        Ok(Self {
            // ALLOC: one URL and one hash a manifest.
            url: url.to_owned(),
            sha256: sha,
            valid_for_days,
            updated_at_millis,
        })
    }

    /// The name of the table version this file makes: `v` and the first 16
    /// digits of its hash, so a refresh that finds the same file finds the
    /// same version.
    pub fn version(&self) -> String {
        // ALLOC: one short name.
        format!("v{}", &self.sha256[..16])
    }
}

/// The host of `url`, lower case, when it is on `allowed`.
fn check_host(allowed: &[String], url: &str) -> Result<(), SourceError> {
    let host = url
        .parse::<ureq::http::Uri>()
        .ok()
        .and_then(|u| u.host().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    if !host.is_empty() && allowed.iter().any(|a| a.eq_ignore_ascii_case(&host)) {
        Ok(())
    } else {
        Err(SourceError::Host(host))
    }
}

/// Fetches and reads the manifest at `url`, one GET.
///
/// # Errors
///
/// A host that is not on `allowed`, a refusal by the outbound rules or the
/// server, a status other than 200, or a manifest that is not valid.
pub fn fetch_manifest(
    outbound: &Outbound,
    allowed: &[String],
    url: &str,
) -> Result<Manifest, SourceError> {
    check_host(allowed, url)?;
    let answer = outbound
        .send("GET", url, &[], Vec::new())
        .map_err(|f| SourceError::Remote {
            status: f.status,
            reason: f.reason,
        })?;
    if answer.status != 200 {
        return Err(SourceError::Remote {
            status: answer.status,
            reason: "the manifest server did not answer 200".to_owned(),
        });
    }
    let manifest = Manifest::parse(&answer.body)?;
    check_host(allowed, &manifest.url)?;
    Ok(manifest)
}

/// A file being read, checked against its hash at its end.
pub struct Verified {
    inner: Box<dyn Read + Send>,
    hash: Option<Context>,
    expected: String,
    left: u64,
    len: u64,
}

impl Verified {
    /// The file's length, from the server's `Content-Length`.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the file is empty; a download never is.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Read for Verified {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = usize::try_from(self.left)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = if want == 0 && !buf.is_empty() {
            // The declared length is read: any more is a different file.
            let mut extra = [0u8; 1];
            if self.inner.read(&mut extra)? > 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the file is longer than its declared length",
                ));
            }
            0
        } else {
            self.inner.read(&mut buf[..want])?
        };
        if n > 0 {
            if let Some(hash) = self.hash.as_mut() {
                hash.update(&buf[..n]);
            }
            self.left = self.left.saturating_sub(n as u64);
            return Ok(n);
        }
        if self.left > 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the file is shorter than its declared length",
            ));
        }
        if let Some(hash) = self.hash.take() {
            let got: String = hash
                .finish()
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if got != self.expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the file does not match its manifest's hash",
                ));
            }
        }
        Ok(0)
    }
}

/// Starts the download of the file `manifest` names: one GET, its length known
/// and at most `max_bytes` before the first byte is read.
///
/// # Errors
///
/// A host that is not on `allowed`, a refusal by the outbound rules or the
/// server, or a file over `max_bytes`.
pub fn download(
    outbound: &Outbound,
    allowed: &[String],
    max_bytes: u64,
    manifest: &Manifest,
) -> Result<Verified, SourceError> {
    check_host(allowed, &manifest.url)?;
    let file = outbound
        .download(&manifest.url)
        .map_err(|f| SourceError::Remote {
            status: f.status,
            reason: f.reason,
        })?;
    if file.len > max_bytes {
        return Err(SourceError::TooLarge {
            len: file.len,
            max: max_bytes,
        });
    }
    Ok(Verified {
        inner: file.reader,
        hash: Some(Context::new(&SHA256)),
        expected: manifest.sha256.clone(),
        left: file.len,
        len: file.len,
    })
}
