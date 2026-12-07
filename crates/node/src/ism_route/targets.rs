//! The indices an ISM request names: literal names, and each alias or data
//! stream among them replaced by its member indices. A pattern is not
//! served; an alias is the scalable form, one register read for any number
//! of members, never a listing of the tenant's indices.

use oss_meta::{MetaError, Target};
use oss_rest::{Request, RestError};

use super::managed::{MAX_NAMES, literals};
use super::{IsmService, bad, failed};

impl IsmService {
    /// The indices `req` names, aliases expanded to their members: one read
    /// a name, in addition to the reads the route makes for the indices.
    ///
    /// # Errors
    ///
    /// 400 for a pattern, no name or more than the bound; a failed read.
    pub(super) fn targets(
        &self,
        req: &Request<'_>,
        marker: &mut [u8],
    ) -> Result<Vec<String>, RestError> {
        let names = literals(req)?;
        let Some(descriptors) = self.descriptors.as_ref() else {
            return Ok(names);
        };
        // ALLOC: the indices named, at most MAX_NAMES.
        let mut out: Vec<String> = Vec::with_capacity(names.len());
        for name in names {
            let members = match descriptors.resolve(&name, marker) {
                Ok(found) => match found.target {
                    // ALLOC: one name a member, at most MAX_NAMES in all.
                    Target::Alias(a) if a.indices.len() > MAX_NAMES => {
                        return Err(bad(format!(
                            "an alias expands to at most {MAX_NAMES} indices"
                        )));
                    }
                    Target::Alias(a) => Some(a.indices.iter().map(|m| m.to_string()).collect()),
                    _ => None,
                },
                Err(MetaError::InvalidName(_)) => None,
                Err(e) => return Err(failed(&e)),
            };
            if members.as_ref().is_some_and(Vec::is_empty) {
                return Err(bad(format!("alias [{name}] has no indices")));
            }
            for index in members.unwrap_or_else(|| vec![name]) {
                if !out.contains(&index) {
                    out.push(index);
                }
            }
            if out.len() > MAX_NAMES {
                return Err(bad(format!(
                    "an alias expands to at most {MAX_NAMES} indices"
                )));
            }
        }
        Ok(out)
    }
}
