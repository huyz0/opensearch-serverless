//! A migration's cutover: every alias naming the source names the target in
//! its place, each in one compare-and-swap of that alias, and the target's
//! descriptor read for a caller that holds no request.

use std::borrow::Cow;

use oss_meta::{AliasMutations, Target};
use oss_rest::RestError;

use super::AliasService;
use super::parse::refuse;

/// Times one alias is swapped again when another writer moved it first.
const ATTEMPTS: usize = 4;

/// What a cutover did.
#[derive(Debug, Default)]
pub struct CutOver {
    /// The aliases moved, in the hint's order.
    pub moved: Vec<String>,
    /// The first alias that could not be moved, and why; the aliases after
    /// it were not tried.
    pub failed: Option<(String, String)>,
}

/// What a cutover reads of an index's descriptor.
pub struct IndexMeta {
    /// The mapping, as the descriptor holds it.
    pub mapping: Option<String>,
    /// The aliases the descriptor's hint names; each is read before it
    /// is trusted.
    pub aliased_by: Vec<String>,
}

fn reason(e: RestError) -> String {
    e.as_exception().map_or_else(
        || "the alias change failed".to_owned(),
        |x| x.reason().to_owned(),
    )
}

impl AliasService {
    /// The descriptor of index `name`, or none when no index has that
    /// name: one register read.
    ///
    /// # Errors
    ///
    /// The store failing, or a malformed register.
    pub fn index_meta(&self, name: &str) -> Result<Option<IndexMeta>, String> {
        // ALLOC: one buffer a read, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let read = self
            .descriptors
            .resolve(name, &mut buf)
            .map_err(|e| e.to_string())?;
        Ok(match read.target {
            Target::Index(record) => Some(IndexMeta {
                mapping: record.mapping.as_deref().map(str::to_owned),
                // ALLOC: one name a hinted alias, bounded by the descriptor.
                aliased_by: record.aliased_by.iter().map(|a| a.to_string()).collect(),
            }),
            Target::Alias(_) | Target::Absent => None,
        })
    }

    /// Makes every alias that names `source` name `target` instead, the
    /// write index moving with it: one swap an alias, so no read through one
    /// alias ever sees both indices or neither. It stops at the first alias
    /// it cannot move; the caller decides what the aliases already moved
    /// mean.
    ///
    /// # Errors
    ///
    /// The target holds the metadata block: no alias was tried.
    pub fn cut_over(
        &self,
        source: &str,
        target: &str,
        aliased_by: &[String],
    ) -> Result<CutOver, String> {
        self.unblocked(&[target]).map_err(reason)?;
        let mut done = CutOver::default();
        for alias in aliased_by {
            match self.mutate_unreserved(|m| swap_member(m, alias, source, target)) {
                // ALLOC: one name a moved alias, bounded by the hint.
                Ok(true) => done.moved.push(alias.clone()),
                Ok(false) => {}
                Err(e) => {
                    done.failed = Some((alias.clone(), reason(e)));
                    break;
                }
            }
        }
        Ok(done)
    }
}

/// Replaces `source` with `target` in `alias`; `false` when the alias is
/// gone or no longer names `source`.
fn swap_member(
    m: &mut AliasMutations<'_>,
    alias: &str,
    source: &str,
    target: &str,
) -> Result<bool, RestError> {
    let failed = |e: oss_meta::MetaError| refuse(409, "alias_cutover_exception", e.to_string());
    for _ in 0..ATTEMPTS {
        let Some(at) = m.resolve_for_mutation(alias).map_err(failed)? else {
            return Ok(false);
        };
        let before = at.alias;
        if before.data_stream || !before.indices.iter().any(|i| i == source) {
            return Ok(false);
        }
        let mut after = before.clone();
        let has_target = after.indices.iter().any(|i| i == target);
        if has_target {
            after.indices.retain(|i| i != source);
        } else {
            for member in &mut after.indices {
                if member == source {
                    *member = Cow::Owned(target.to_owned());
                }
            }
        }
        if before.write_member.as_deref() == Some(source) {
            after.write_member = Some(Cow::Owned(target.to_owned()));
        }
        match m.update_alias(&before, &after, at.generation) {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => {}
            // The swap may have been published before a later step (a hint)
            // failed: the alias as it reads now decides.
            Err(e) => {
                return match m.resolve_for_mutation(alias) {
                    Ok(Some(now))
                        if now.alias.indices.iter().any(|i| i == target)
                            && !now.alias.indices.iter().any(|i| i == source) =>
                    {
                        Ok(true)
                    }
                    _ => Err(failed(e)),
                };
            }
        }
    }
    Err(refuse(
        409,
        "alias_cutover_exception",
        format!("alias [{alias}] kept changing"),
    ))
}
