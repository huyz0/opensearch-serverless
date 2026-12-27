//! The aliases a create body names: parsed before the index is made, added to
//! it once it is, each with the same step `POST /_aliases` runs
//! ([create-aliases](../../../../docs/specs/create-aliases/SPEC.md)).

use std::time::Duration;

use oss_coordinator::indices::create::CreateRequest;
use oss_ext::pin::{Pin, ResolvedLimits};
use oss_meta::{AliasClock, AliasMutations, Target};
use oss_rest::RestError;

use super::{Caller, IndexService};
use crate::route_util::refuse;

/// The most aliases one create names.
const MAX_ALIASES: usize = 100;

/// The alias a create adds, and whether it is the write index.
pub(super) type Plan = Vec<(String, Option<bool>)>;

/// Takes the aliases out of `asked` as a plan, each name a literal and each
/// option one this node honours.
pub(super) fn plan(asked: &mut CreateRequest) -> Result<Plan, RestError> {
    let named = std::mem::take(&mut asked.aliases);
    if named.len() > MAX_ALIASES {
        return Err(refuse(
            400,
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("a create names at most {MAX_ALIASES} aliases"),
        ));
    }
    // ALLOC: one entry an alias of the body, at most MAX_ALIASES.
    named
        .iter()
        .map(|(name, props)| crate::alias_route::body_alias(name, props))
        .collect()
}

impl IndexService {
    /// Holds an alias's reservation `millis` while a create adds it.
    #[must_use]
    pub fn with_alias_lease(mut self, millis: i64) -> Self {
        self.alias_lease_millis = millis;
        self
    }

    /// Reserves what adding `plan` holds, as a rollover's alias steps do:
    /// three buffers. Nothing when the plan is empty.
    pub(super) fn reserve_aliases(
        &self,
        caller: &mut Caller<'_>,
        plan: &Plan,
    ) -> Result<usize, RestError> {
        if plan.is_empty() {
            return Ok(0);
        }
        if caller.identity.is_some() {
            // The create permission does not cover adding the aliases.
            return Err(refuse(
                501,
                "unsupported_alias_option",
                "aliases at create are not supported with security on: create the index, then add them with POST /_aliases",
            ));
        }
        let held = self.buffer_bytes.saturating_mul(3);
        caller.scratch.reserve(held)?;
        Ok(held)
    }

    /// Refuses, before the index is made, an alias that stock refuses: one
    /// named as the index, as an existing index or data stream, or marked the
    /// write index while another member is. One read an alias.
    pub(super) fn check_aliases(&self, index: &str, plan: &Plan) -> Result<(), RestError> {
        if plan.is_empty() {
            return Ok(());
        }
        // ALLOC: one buffer a create, buffer_bytes, reserved with the alias steps'.
        let mut buf = vec![0u8; self.buffer_bytes];
        for (alias, write) in plan {
            self.check_create(alias)?;
            let same = || {
                refuse(
                    400,
                    "invalid_alias_name_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "Invalid alias name [{alias}]: an index or data stream exists with the same name as the alias"
                    ),
                )
            };
            if alias == index {
                return Err(same());
            }
            let found = self.descriptors.resolve(alias, &mut buf).map_err(|e| {
                // ALLOC: error path; one message.
                refuse(500, "index_create_failure", format!("alias [{alias}]: {e}"))
            })?;
            match found.target {
                Target::Index(_) => return Err(same()),
                Target::Alias(a) if a.data_stream => return Err(same()),
                Target::Alias(a) if *write == Some(true) && a.write_member.is_some() => {
                    return Err(refuse(
                        400,
                        "illegal_state_exception",
                        // ALLOC: error path; one message.
                        format!(
                            "alias [{alias}] already has a write index; make this one the write index with POST /_aliases"
                        ),
                    ));
                }
                Target::Alias(_) | Target::Absent => {}
            }
        }
        Ok(())
    }

    /// Builds the index, tells the hooks, adds the aliases, and gives back
    /// the `held` reservation of [`IndexService::reserve_aliases`].
    pub(super) fn build_with_aliases(
        &self,
        caller: &mut Caller<'_>,
        index: &str,
        asked: CreateRequest,
        pins: &[(Pin, ResolvedLimits)],
        aliases: &Plan,
        held: usize,
    ) -> Result<String, RestError> {
        let uuid = match self.build(caller, index, asked, pins, None) {
            Ok(uuid) => uuid,
            Err(e) => {
                caller.scratch.release(held);
                return Err(e);
            }
        };
        self.notify_created(caller, index, &uuid);
        let added = self.add_aliases(index, aliases);
        caller.scratch.release(held);
        added.map(|()| uuid)
    }

    /// Adds `index` to each alias of `plan`; the first that fails is told,
    /// with the index named as made, and the rest are not tried.
    pub(super) fn add_aliases(&self, index: &str, plan: &Plan) -> Result<(), RestError> {
        if plan.is_empty() {
            return Ok(());
        }
        let now = || i64::try_from((self.clock)()).unwrap_or(i64::MAX);
        let pause = |d: Duration| std::thread::sleep(d);
        let mut mutations = AliasMutations::new(
            &self.descriptors,
            AliasClock {
                now_millis: &now,
                pause: &pause,
            },
            self.alias_lease_millis,
            self.buffer_bytes,
        );
        for (alias, write) in plan {
            if let Err(cause) = crate::alias_route::add_alias(&mut mutations, index, alias, *write)
            {
                let reason = cause
                    .as_exception()
                    .map_or_else(|| "failed".to_owned(), |e| e.reason().to_owned());
                return Err(refuse(
                    cause.status(),
                    "create_alias_failure",
                    // ALLOC: error path; one message.
                    format!(
                        "index [{index}] was created but adding it to alias [{alias}] failed: {reason}; add it with POST /_aliases"
                    ),
                ));
            }
        }
        Ok(())
    }
}
