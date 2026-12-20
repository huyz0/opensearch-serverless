//! Creates on a cluster that keeps its shards' registers on the state group
//! (`serverless.state.shards.backend: group`): every index there is `ebs`.
//! A create that names no storage mode makes one, `hybrid` is refused, and
//! a create the node cannot place on node disks yet is asked again later.

use oss_rest::RestError;

use super::{IndexService, refuse};
use crate::create_settings::STORAGE_MODE;

impl IndexService {
    /// Makes every create an `ebs` index when `on`: the cluster keeps its
    /// shards' registers on the state group.
    #[must_use]
    pub fn with_ebs_only(self, on: bool) -> Self {
        Self {
            ebs_only: on,
            ..self
        }
    }
}

/// When `on`, writes `ebs` as the storage mode of a create that names none
/// (or names it null), and refuses one that names `hybrid`. `settings` are
/// the create's, templates already layered under it.
///
/// # Errors
///
/// `hybrid` named by the request or a matching template (400).
pub(super) fn settle(
    on: bool,
    settings: &mut Vec<(String, Option<String>)>,
) -> Result<(), RestError> {
    if !on {
        return Ok(());
    }
    let bucket = oss_writer::bucket::policy::INDEX_POLICY.key();
    if let Some((_, Some(value))) = settings.iter().find(|(k, _)| k == bucket)
        && !value.trim().eq_ignore_ascii_case("off")
    {
        return Err(refuse(
            400,
            "illegal_argument_exception",
            // ALLOC: refusal path; one message.
            format!(
                "{bucket} [{value}] is refused: this cluster keeps every index on node disks \
                 (serverless.state.shards.backend [group]), and none joins a shared bucket"
            ),
        ));
    }
    match settings.iter_mut().find(|(k, _)| k == STORAGE_MODE) {
        None => {
            // ALLOC: one setting a create, two short strings.
            settings.push((STORAGE_MODE.to_owned(), Some("ebs".to_owned())));
        }
        Some((_, value @ None)) => {
            // ALLOC: one short string a create.
            *value = Some("ebs".to_owned());
        }
        Some((_, Some(value))) => {
            if crate::copies_setting::STORAGE_MODE.parse(value.trim()) == Ok("hybrid") {
                return Err(refuse(
                    400,
                    "illegal_argument_exception",
                    // ALLOC: refusal path; one message.
                    format!(
                        "{STORAGE_MODE} [hybrid], from the request or a matching index template, \
                         is refused: this cluster keeps its shards' registers on the state group \
                         (serverless.state.shards.backend [group]), where every index is [ebs]"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// When `on`, takes why an `ebs` create is refused now out of `refused`
/// (empty when none is), so the create's own checks run as if it were
/// accepted; [`unavailable`] answers it once they pass. On such a cluster a
/// client cannot ask for another mode, so a refusal it could not fix is
/// asked again later (the members not read yet, a live node not serving
/// `ebs`), and one it can fix comes first.
pub(super) fn deferred(on: bool, refused: &mut Option<String>) -> Option<String> {
    match refused {
        Some(why) if on && !why.is_empty() => refused.take(),
        _ => None,
    }
}

/// The deferred refusal, retryable (503).
///
/// # Errors
///
/// `why` is some.
pub(super) fn unavailable(why: Option<String>) -> Result<(), RestError> {
    why.map_or(Ok(()), |why| {
        Err(refuse(
            503,
            "ebs_unavailable_exception",
            // ALLOC: refusal path; one message.
            format!("an index on node disks cannot be created now, try again: {why}"),
        ))
    })
}
