//! A plugin's scheduled jobs for one tenant: `<namespace>/jobs/<tenant>` holds
//! one `<id> <interval_s>` line a job, in byte order. The tenant's name is in
//! the namespace's schedule registry; this register says what to run for it
//! (docs/specs/job-framework, slice 5b).

use crate::error::{FormatError, corrupt};
use crate::schedule_registry::{check_base, check_namespace, check_tenant_id};

const WHAT: &str = "plugin jobs";

/// The most jobs one tenant holds of one kind, whatever a manifest allows.
pub const MAX_PLUGIN_JOBS: usize = 1000;
/// The most bytes of a job id.
pub const MAX_JOB_ID_BYTES: usize = 128;
/// The longest period a job may ask for, in seconds.
const MAX_INTERVAL_S: u32 = 86_400;
/// The most bytes of the register: an id, a space, up to five digits and a newline.
pub const MAX_PLUGIN_JOBS_BYTES: usize = MAX_PLUGIN_JOBS * (MAX_JOB_ID_BYTES + 7);

/// The key of a tenant's job register under `namespace`.
///
/// # Errors
///
/// [`FormatError::Corrupt`] for a base that is not empty and does not end in
/// `/`, or a namespace or tenant that is not a plain path segment.
pub fn plugin_jobs_key_in(
    base: &str,
    namespace: &str,
    tenant: &str,
) -> Result<String, FormatError> {
    check_base(base)?;
    check_namespace(namespace)?;
    check_tenant_id(tenant)?;
    // ALLOC: one key, the length of its parts.
    Ok([base, namespace, "/jobs/", tenant].concat())
}

fn check_id(id: &str) -> Result<(), FormatError> {
    if id.len() > MAX_JOB_ID_BYTES {
        return Err(FormatError::TooLarge {
            what: WHAT,
            limit: MAX_JOB_ID_BYTES as u64,
            actual: id.len() as u64,
        });
    }
    if id.is_empty() || id.chars().any(char::is_control) {
        return Err(corrupt(WHAT, "an id is printable and not empty"));
    }
    Ok(())
}

fn check_interval(interval: u32) -> Result<(), FormatError> {
    if (1..=MAX_INTERVAL_S).contains(&interval) {
        Ok(())
    } else {
        Err(corrupt(WHAT, "a period is 1 to 86,400 seconds"))
    }
}

/// A tenant's jobs of one kind and their periods, in byte order of id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PluginJobs {
    entries: Vec<(String, u32)>,
}

impl PluginJobs {
    /// No job.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads a register's value.
    ///
    /// # Errors
    ///
    /// [`FormatError::Corrupt`] for a line that is not `<id> <seconds>`, ids
    /// out of order or repeated, or a period that is not a plain decimal in
    /// range; [`FormatError::TooLarge`] past the bounds.
    pub fn parse(bytes: &[u8]) -> Result<Self, FormatError> {
        if bytes.len() > MAX_PLUGIN_JOBS_BYTES {
            return Err(FormatError::TooLarge {
                what: WHAT,
                limit: MAX_PLUGIN_JOBS_BYTES as u64,
                actual: bytes.len() as u64,
            });
        }
        let text = std::str::from_utf8(bytes).map_err(|_| corrupt(WHAT, "text is UTF-8"))?;
        // ALLOC: entries, at most MAX_PLUGIN_JOBS.
        let mut entries: Vec<(String, u32)> = Vec::new();
        if text.is_empty() {
            return Ok(Self { entries });
        }
        let body = text
            .strip_suffix('\n')
            .ok_or_else(|| corrupt(WHAT, "every line ends in a newline"))?;
        for line in body.split('\n') {
            // The period is digits only, so the last space ends the id even
            // when the id holds spaces.
            let (id, count) = line
                .rsplit_once(' ')
                .ok_or_else(|| corrupt(WHAT, "a line is an id, a space and a period"))?;
            check_id(id)?;
            if count.len() > 5
                || !count.bytes().all(|b| b.is_ascii_digit())
                || count.starts_with('0')
            {
                return Err(corrupt(WHAT, "a period is a plain decimal"));
            }
            let interval: u32 = count.parse().map_err(|_| corrupt(WHAT, "a period"))?;
            check_interval(interval)?;
            if entries.last().is_some_and(|(last, _)| last.as_str() >= id) {
                return Err(corrupt(WHAT, "ids are in byte order, each once"));
            }
            if entries.len() >= MAX_PLUGIN_JOBS {
                return Err(FormatError::TooLarge {
                    what: WHAT,
                    limit: MAX_PLUGIN_JOBS as u64,
                    actual: (entries.len() as u64).saturating_add(1),
                });
            }
            // ALLOC: one id each, at most MAX_PLUGIN_JOBS.
            entries.push((id.to_owned(), interval));
        }
        Ok(Self { entries })
    }

    /// The value, as the bytes of a register.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        use std::fmt::Write as _;
        // ALLOC: one value, at most MAX_PLUGIN_JOBS_BYTES.
        let mut out = String::with_capacity(self.entries.len().saturating_mul(24));
        for (id, interval) in &self.entries {
            let _ = writeln!(out, "{id} {interval}");
        }
        out.into_bytes()
    }

    /// The job's period.
    #[must_use]
    pub fn interval(&self, id: &str) -> Option<u32> {
        self.entries
            .binary_search_by(|(have, _)| have.as_str().cmp(id))
            .ok()
            .and_then(|at| self.entries.get(at))
            .map(|(_, interval)| *interval)
    }

    /// Adds the job or replaces its period; the period it had.
    ///
    /// # Errors
    ///
    /// [`FormatError::TooLarge`] for a new job past [`MAX_PLUGIN_JOBS`] or an
    /// id past [`MAX_JOB_ID_BYTES`]; [`FormatError::Corrupt`] for an id or a
    /// period out of range.
    pub fn put(&mut self, id: &str, interval: u32) -> Result<Option<u32>, FormatError> {
        check_id(id)?;
        check_interval(interval)?;
        match self
            .entries
            .binary_search_by(|(have, _)| have.as_str().cmp(id))
        {
            Ok(at) => Ok(self
                .entries
                .get_mut(at)
                .map(|entry| std::mem::replace(&mut entry.1, interval))),
            Err(at) => {
                if self.entries.len() >= MAX_PLUGIN_JOBS {
                    return Err(FormatError::TooLarge {
                        what: WHAT,
                        limit: MAX_PLUGIN_JOBS as u64,
                        actual: (self.entries.len() as u64).saturating_add(1),
                    });
                }
                // ALLOC: one id, at most MAX_PLUGIN_JOBS kept.
                self.entries.insert(at, (id.to_owned(), interval));
                Ok(None)
            }
        }
    }

    /// Drops the job: whether it was there.
    pub fn remove(&mut self, id: &str) -> bool {
        match self
            .entries
            .binary_search_by(|(have, _)| have.as_str().cmp(id))
        {
            Ok(at) => {
                self.entries.remove(at);
                true
            }
            Err(_) => false,
        }
    }

    /// The jobs and their periods, in byte order of id.
    pub fn entries(&self) -> impl Iterator<Item = (&str, u32)> {
        self.entries.iter().map(|(id, n)| (id.as_str(), *n))
    }

    /// How many jobs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is no job.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
