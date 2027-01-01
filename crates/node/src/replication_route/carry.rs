//! The target's copy of an alias or data stream a slot move carries
//! (`docs/specs/serverless-clusters` AC-43), on a route no slot divert
//! places:
//!
//! - `POST /_serverless/slot_moves/_carry?name=<name>&remote=<alias>`:
//!   once the name's slot is frozen moving here, reads the alias or data
//!   stream `<name>` from the source's store and creates it here as the
//!   source published it (its members, write member, a stream's generation
//!   and timestamp field), the place check asked in its arriving form. A
//!   member the source no longer holds as an index is left out; one it
//!   holds that is no index here is refused, as is a name here already
//!   holding another record. Asked again with the same record, answered.
//! - `&drop=true` (no `remote`), while the slot moves here: deletes the carried record,
//!   so a move called off leaves no alias naming a dropped copy.
//!
//! Cost of a carry: one GET of the source's register, one GET here; a
//! create: the reservation's create, one GET and swap each member's hint,
//! the publishing swap; one source GET more for each member not here. A
//! drop: one GET, the conditional delete, one GET and swap each member's
//! hint.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_format::{AliasRecord, NameRecord};
use oss_meta::{AliasClock, AliasMutations, MetaError, Target};
use oss_replication::RemoteStore;
use oss_rest::{JSON, Request, Response, RestError};

use super::{ReplicationService, refuse, unavailable};
use crate::index_assemble::ALIAS_LEASE_TTL_MILLIS;

/// The query parameters the route takes.
pub(super) const PARAMS: &[&str] = &["name", "remote", "drop"];

/// The most a record read here takes, a data stream with many members.
const RECORD_BYTES: usize = 256 << 10;
/// What a carry holds: three alias buffers, two reads here, and the
/// source's read of at most 1 MiB.
const CARRY_BYTES: usize = RECORD_BYTES * 5 + (1 << 20);

fn carry_refused(reason: String) -> RestError {
    refuse(409, "serverless_slot_move_exception", reason)
}

fn meta_refused(e: MetaError) -> RestError {
    match e {
        MetaError::Refused {
            status,
            kind,
            reason,
        } => refuse(status, kind, reason),
        // ALLOC: error path; one message.
        MetaError::AlreadyExists => carry_refused("the name was taken here first".to_owned()),
        // ALLOC: error path; one message.
        MetaError::MissingMember(m) => carry_refused(format!("[{m}] is no index here")),
        other => unavailable(other),
    }
}

impl ReplicationService {
    /// `POST /_serverless/slot_moves/_carry`.
    pub(super) fn carry(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let param = |key: &str| {
            req.param(key)
                .map(|v| v.into_owned())
                // ALLOC: error path; one message.
                .ok_or_else(|| RestError::illegal_argument(format!("[{key}] is required")))
        };
        let name = param("name")?;
        let remote = req.param("remote").map(|v| v.into_owned());
        let drop = match req.param("drop").as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => return Err(RestError::illegal_argument("[drop] is true or false")),
        };
        oss_coordinator::indices::admin::check_name(&name, true)
            .map_err(|r| refuse(r.status, r.kind, r.reason))?;
        req.body().reserve(CARRY_BYTES)?;
        let arriving = self.live.arriving(&name);
        if drop {
            if arriving.is_none() {
                return Err(super::moving::not_arriving(&name));
            }
            let dropped = self.drop_carried(&name)?;
            let answer: &[u8] = if dropped {
                br#"{"dropped":true}"#
            } else {
                br#"{"dropped":false}"#
            };
            return resp.send(200, JSON, answer);
        }
        if arriving != Some(true) {
            return Err(carry_refused(format!(
                "[{name}] is not in a slot frozen moving to this cluster, as this node's map reads; freeze the move first"
            )));
        }
        let remote = remote
            .ok_or_else(|| RestError::illegal_argument("[remote] names the source's remote"))?;
        let source = self.source_of(&remote)?;
        let Some(value) = source
            .name_value(&name)
            .map_err(|e| unavailable(format!("{e:?}")))?
        else {
            return Err(refuse(
                404,
                "resource_not_found_exception",
                format!("no alias or data stream [{name}] at the source"),
            ));
        };
        let record = match NameRecord::parse(&value).map_err(|e| unavailable(e.to_string()))? {
            NameRecord::Alias(record) => record,
            NameRecord::Index(_) | NameRecord::Tombstone(_) => {
                return Err(carry_refused(format!(
                    "[{name}] at the source is not an alias or data stream"
                )));
            }
        };
        // Never published: no reader saw it, so nothing is carried.
        if record.creation_pending() {
            return resp.send(200, JSON, br#"{"carried":false}"#);
        }
        let Some(carried) = self.members_here(&source, record.published().into_owned())? else {
            return resp.send(200, JSON, br#"{"carried":false}"#);
        };
        if self.already_carried(&carried)? {
            return resp.send(200, JSON, br#"{"carried":true}"#);
        }
        self.aliases(|a| a.create_alias_arriving(&carried))
            .map_err(meta_refused)?;
        resp.send(200, JSON, br#"{"carried":true}"#)
    }

    /// The source's store, read-only, as remote `alias` names it.
    fn source_of(&self, alias: &str) -> Result<RemoteStore, RestError> {
        let (remote, base) = self.remote(alias)?;
        let store: Arc<dyn BlobStore> = Arc::new(remote);
        RemoteStore::new(store, &base).map_err(|e| unavailable(format!("{e:?}")))
    }

    /// `record` with only the members that stand: each an index here, or
    /// left out when the source no longer holds it as an index (an alias
    /// keeps naming its last index once deleted); `None` with none left.
    fn members_here(
        &self,
        source: &RemoteStore,
        mut record: AliasRecord<'static>,
    ) -> Result<Option<AliasRecord<'static>>, RestError> {
        // ALLOC: one record's bytes, reserved with the request.
        let mut buf = vec![0u8; RECORD_BYTES];
        let mut kept = Vec::with_capacity(record.indices.len());
        for member in std::mem::take(&mut record.indices) {
            let here = self
                .descriptors
                .resolve_raw(&member, &mut buf)
                .map_err(unavailable)?;
            if matches!(here.target, Target::Index(_)) {
                kept.push(member);
                continue;
            }
            let there = source
                .name_value(&member)
                .map_err(|e| unavailable(format!("{e:?}")))?;
            let held = match there {
                Some(value) => matches!(NameRecord::parse(&value), Ok(NameRecord::Index(_))),
                None => false,
            };
            if held {
                return Err(carry_refused(format!(
                    "[{member}] of [{}] is not here yet; land it first",
                    record.name
                )));
            }
        }
        if kept.is_empty() {
            return Ok(None);
        }
        if record
            .write_member
            .as_ref()
            .is_some_and(|w| !kept.contains(w))
        {
            record.write_member = None;
        }
        record.indices = kept;
        Ok(Some(record))
    }

    /// Whether `carried` stands here already, published as it is; refused
    /// when the name holds anything else.
    fn already_carried(&self, carried: &AliasRecord<'_>) -> Result<bool, RestError> {
        // ALLOC: one record's bytes, reserved with the request.
        let mut buf = vec![0u8; RECORD_BYTES];
        let name = &carried.name;
        match self
            .descriptors
            .resolve_raw(name, &mut buf)
            .map_err(unavailable)?
            .target
        {
            Target::Absent => Ok(false),
            Target::Alias(here) if !here.mutation_pending() && here == *carried => Ok(true),
            Target::Alias(here) if here.creation_pending() => Err(refuse(
                503,
                "serverless_slot_unavailable_exception",
                format!("a carry of [{name}] is half made here; ask again once it is recovered"),
            )),
            Target::Alias(_) | Target::Index(_) => Err(carry_refused(format!(
                "[{name}] here holds another record than the source's"
            ))),
        }
    }

    /// Deletes the alias or data stream `name` a carry made here; `false`
    /// when there is none, or a change to it was recovered first.
    fn drop_carried(&self, name: &str) -> Result<bool, RestError> {
        // ALLOC: one record's bytes, reserved with the request.
        let mut buf = vec![0u8; RECORD_BYTES];
        let read = self
            .descriptors
            .resolve_raw(name, &mut buf)
            .map_err(unavailable)?;
        match read.target {
            Target::Absent => Ok(false),
            Target::Index(_) => Err(carry_refused(format!(
                "[{name}] here is an index; a drop of a carry deletes only an alias or data stream"
            ))),
            Target::Alias(here) => {
                let here = here.into_owned();
                let generation = read.generation;
                self.aliases(|a| a.delete_alias(&here, generation))
                    .map_err(meta_refused)
            }
        }
    }

    /// Runs `run` over this cluster's aliases.
    fn aliases<R>(
        &self,
        run: impl FnOnce(&mut AliasMutations<'_>) -> Result<R, MetaError>,
    ) -> Result<R, MetaError> {
        let now = || i64::try_from(crate::clock::now_millis()).unwrap_or(i64::MAX);
        let pause = |d: Duration| std::thread::sleep(d);
        let mut mutations = AliasMutations::new(
            &self.descriptors,
            AliasClock {
                now_millis: &now,
                pause: &pause,
            },
            ALIAS_LEASE_TTL_MILLIS,
            RECORD_BYTES,
        );
        run(&mut mutations)
    }
}
