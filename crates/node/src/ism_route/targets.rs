//! An alias or data stream named in an ISM request stands for its member
//! indices. A pattern is not served; an alias is the scalable form, one
//! register read for up to [`MAX_NAMES`] members, never a listing of the
//! tenant's indices. Only a name with no index record is looked up as an
//! alias, so a literal index costs what it always did.

use oss_meta::{MetaError, Target};
use oss_rest::{Request, RestError};

use super::managed::{MAX_NAMES, index_missing};
use super::{IsmService, bad, failed};

/// The most indices an index-less explain lists.
const MAX_PAGE: usize = 100;

/// A named index and its uuid and creation date, `None` when it has no record.
type Named = (String, Option<(String, i64)>);

impl IsmService {
    /// The member indices of the alias or data stream `name`, `None` when
    /// it is neither.
    ///
    /// # Errors
    ///
    /// 400 for an alias over [`MAX_NAMES`] members or with none; a failed read.
    pub(super) fn alias_members(
        &self,
        name: &str,
        marker: &mut [u8],
    ) -> Result<Option<Vec<String>>, RestError> {
        let Some(descriptors) = self.descriptors.as_ref() else {
            return Ok(None);
        };
        match descriptors.resolve(name, marker) {
            Ok(found) => match found.target {
                Target::Alias(a) if a.indices.is_empty() => {
                    Err(bad(format!("alias [{name}] has no indices")))
                }
                Target::Alias(a) if a.indices.len() > MAX_NAMES => Err(bad(format!(
                    "an alias expands to at most {MAX_NAMES} indices"
                ))),
                // ALLOC: one name a member, at most MAX_NAMES.
                Target::Alias(a) => Ok(Some(a.indices.iter().map(|m| m.to_string()).collect())),
                _ => Ok(None),
            },
            Err(MetaError::InvalidName(_)) => Ok(None),
            Err(e) => Err(failed(&e)),
        }
    }

    /// Each name's record: a name with no index record that is an alias
    /// stands for its members, whose records are read in its place. A name
    /// that is neither has `None`. A literal index costs its one read.
    pub(super) fn records(
        &self,
        names: &[String],
        marker: &mut [u8],
    ) -> Result<Vec<Named>, RestError> {
        // ALLOC: one entry a name or an alias member, at most MAX_NAMES.
        let mut out: Vec<Named> = Vec::with_capacity(names.len());
        for name in names {
            if let Some(record) = self.index_record(name, marker)? {
                out.push((name.clone(), Some(record)));
                continue;
            }
            let Some(members) = self.alias_members(name, marker)? else {
                out.push((name.clone(), None));
                continue;
            };
            for member in members {
                if out.iter().any(|(n, _)| *n == member) {
                    continue;
                }
                let record = self.index_record(&member, marker)?;
                out.push((member, record));
            }
        }
        Ok(out)
    }

    /// The indices `names` all have records, with their uuids; a missing one
    /// is the plugin's 404.
    pub(super) fn existing(
        &self,
        names: &[String],
        marker: &mut [u8],
    ) -> Result<Vec<(String, String)>, RestError> {
        self.records(names, marker)?
            .into_iter()
            .map(|(name, record)| {
                record
                    .map(|(uuid, _)| (name.clone(), uuid))
                    .ok_or_else(|| index_missing(&name))
            })
            .collect()
    }

    /// The managed indices an index-less explain lists: a page of the names
    /// in the managed set (one read of its marker), in name order, and how
    /// many indices are managed in all.
    ///
    /// # Errors
    ///
    /// 400 for a `queryString` or a paging value that is not a number.
    pub(super) fn managed_page(
        &self,
        req: &Request<'_>,
        marker: &mut [u8],
    ) -> Result<(Vec<String>, u32), RestError> {
        let number = |name: &str, default: usize| -> Result<usize, RestError> {
            req.param(name).map_or(Ok(default), |v| {
                v.parse::<usize>()
                    .map_err(|_| bad(format!("[{name}] must be a number")))
            })
        };
        if req.param("queryString").is_some_and(|q| !q.is_empty()) {
            return Err(bad("queryString is not served: name the indices"));
        }
        let (from, size) = (number("from", 0)?, number("size", 20)?.min(MAX_PAGE));
        let mut names = self
            .set_of(oss_format::DocKind::IsmManaged)?
            .names(marker)
            .map_err(|e| failed(&e))?;
        names.sort_unstable();
        if req.param("sortOrder").is_some_and(|o| o == "desc") {
            names.reverse();
        }
        let all = u32::try_from(names.len()).unwrap_or(u32::MAX);
        // ALLOC: one name a listed index, at most MAX_PAGE.
        Ok((names.into_iter().skip(from).take(size).collect(), all))
    }
}
