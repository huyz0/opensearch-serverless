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

/// When `on`, why an `ebs` create is refused now (`refused`, empty when
/// none is) answers 503 to be asked again: on such a cluster a client
/// cannot ask for another mode, so a refusal it could not fix is not one
/// it is told to change (the members not read yet, too few nodes serving
/// `ebs`).
///
/// # Errors
///
/// The refusal, retryable (503).
pub(super) fn unavailable(on: bool, refused: Option<&str>) -> Result<(), RestError> {
    match refused {
        Some(why) if on && !why.is_empty() => Err(refuse(
            503,
            "ebs_unavailable_exception",
            // ALLOC: refusal path; one message.
            format!("an index on node disks cannot be created now, try again: {why}"),
        )),
        _ => Ok(()),
    }
}
