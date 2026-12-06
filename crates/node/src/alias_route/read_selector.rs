//! HEAD alias requests whose index selector is itself a literal alias.

use oss_format::AliasRecord;
use oss_meta::Target;
use oss_rest::{JSON, Request, Response, RestError};

use super::{AliasService, missing, read_failed, refuse};

/// Bound the possible live descriptor probes within one alias selector.
const MAX_TARGETS: usize = 64;

impl AliasService {
    /// Decode only after charging the strings and arrays that can use the register.
    pub(super) fn admitted_head_target<'b>(
        &self,
        req: &mut Request<'_>,
        name: &str,
        buf: &'b mut [u8],
    ) -> Result<Target<'b>, RestError> {
        self.descriptors
            .resolve_admitted(
                name,
                buf,
                |scratch| req.body().reserve(scratch),
                read_failed,
            )
            .map(|resolution| resolution.target)
    }

    pub(super) fn head_alias_selector(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        selector: &AliasRecord<'_>,
        only: Option<&str>,
    ) -> Result<(), RestError> {
        if selector.indices.len() > MAX_TARGETS {
            return Err(refuse(
                429,
                "circuit_breaking_exception",
                "an alias HEAD request may verify at most 64 index descriptors",
            ));
        }
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one reserved register buffer reused for the filter and member lookups.
        let mut scratch = vec![0; self.buffer_bytes];
        let mut selected = [true; MAX_TARGETS];
        if let Some(name) = only.filter(|name| *name != selector.name) {
            let before_decode = req.body().reserved();
            let matches = match self.admitted_head_target(req, name, &mut scratch)? {
                Target::Alias(alias) if !alias.data_stream => {
                    for (keep, index) in selected.iter_mut().zip(&selector.indices) {
                        *keep = alias.indices.contains(index);
                    }
                    true
                }
                _ => false,
            };
            let decoded = req.body().reserved().saturating_sub(before_decode);
            req.body().release(decoded);
            if !matches {
                return missing(resp, name);
            }
        }
        for (index, keep) in selector.indices.iter().zip(selected) {
            if !keep {
                continue;
            }
            let before_decode = req.body().reserved();
            let present = matches!(
                self.admitted_head_target(req, index, &mut scratch)?,
                Target::Index(_)
            );
            let decoded = req.body().reserved().saturating_sub(before_decode);
            req.body().release(decoded);
            if present {
                return resp.send_head(200, JSON);
            }
        }
        if let Some(name) = only {
            return missing(resp, name);
        }
        // ALLOC: one unavailable selector in the response.
        Err(refuse(
            404,
            "index_not_found_exception",
            format!("no such index [{}]", selector.name),
        ))
    }
}
