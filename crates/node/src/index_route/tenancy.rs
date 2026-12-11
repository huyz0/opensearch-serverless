//! A create's tenancy settings: whether the index joins a bucket, the
//! group it names, and its cost tier and budget.

use oss_rest::RestError;
use oss_writer::bucket::policy;

use super::refuse;

/// What a create's bucket settings say: whether the index opts out of
/// buckets, and the group it names.
pub(super) fn bucket_settings(
    settings: &[(String, Option<String>)],
) -> Result<(bool, Option<String>), RestError> {
    let mut off = false;
    let mut group = None;
    for (key, value) in settings {
        let value = value.as_deref().unwrap_or("");
        if key == policy::INDEX_POLICY.key() {
            policy::check(value)
                .map_err(|e| refuse(400, "illegal_argument_exception", e.to_string()))?;
            off = value.eq_ignore_ascii_case("off");
        } else if key == policy::GROUP.key() && !value.is_empty() {
            // ALLOC: error-free path; one group name a create.
            group = Some(value.to_owned());
        }
    }
    Ok((off, group))
}

/// The cost tier and budget a create names; a tier that is none of the
/// three, or a budget that is not a positive whole number, is refused.
pub(super) fn cost_settings(
    settings: &[(String, Option<String>)],
) -> Result<crate::writer::Tenancy, RestError> {
    let mut out = crate::writer::Tenancy::default();
    for (key, value) in settings {
        let value = value.as_deref().unwrap_or("");
        if key == crate::writer::COST_TIER {
            if crate::tenants::Tier::parse(value).is_none() {
                return Err(refuse(
                    400,
                    "illegal_argument_exception",
                    format!("{key} is [{value}], not small, standard or large"),
                ));
            }
            out.tier = Some(value.to_owned()); // ALLOC: one name a create.
        } else if key == crate::writer::COST_BUDGET {
            match value.trim().parse::<u64>() {
                Ok(budget) if budget > 0 => out.budget = Some(budget),
                _ => {
                    return Err(refuse(
                        400,
                        "illegal_argument_exception",
                        format!("{key} is [{value}], not a positive whole number"),
                    ));
                }
            }
        }
    }
    Ok(out)
}
