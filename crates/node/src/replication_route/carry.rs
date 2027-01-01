//! The target's copy of an alias or data stream a slot move carries
//! (`docs/specs/serverless-clusters` AC-43), on a route no slot divert
//! places:
//!
//! - `POST /_serverless/slot_moves/_carry?name=<name>&remote=<alias>`:
//!   once the name's slot is frozen moving here, reads the alias or data
//!   stream `<name>` from the source's store and creates it here as the
//!   source published it (its members, write member, a stream's generation
//!   and timestamp field), the place check asked in its arriving form. A
//!   member of a plain alias the source no longer holds as an index is
//!   left out (not its write member); every other member must be an index
//!   here whose move's follow landed. A name here holding another record
//!   is refused. Asked again with the same record, answered.
//! - `&drop=true` (no `remote`), while the slot moves here: deletes the
//!   carried record, so a move called off leaves no alias naming a dropped
//!   copy; answered only once the name holds none.
//!
//! Cost of a carry: one GET of the source's register, one GET here and,
//! per member, one GET of its record here and one of its follow's record
//! (one source GET more for a member not here); a create: the
//! reservation's read and create, one GET and swap each member's hint,
//! the publishing swap. A drop: one GET, the conditional delete, one GET and
//! swap each member's hint.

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

/// The most a record read here takes, as the source's read: a data stream
/// with many members, an index with a large mapping.
const RECORD_BYTES: usize = 1 << 20;
/// What a carry holds at once: three alias buffers, a read here, the
/// source's read, and about three copies of the record.
const CARRY_BYTES: usize = RECORD_BYTES * 8;
/// The tries of a drop whose record changed under it.
const DROP_TRIES: usize = 4;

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
        // ALLOC: error path; one message.
        MetaError::Format(e) => carry_refused(format!("a record does not fit a carry: {e}")),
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
            NameRecord::Alias(record) => record.into_owned(),
            NameRecord::Index(_) | NameRecord::Tombstone(_) => {
                return Err(carry_refused(format!(
                    "[{name}] at the source is not an alias or data stream"
                )));
            }
        };
        std::mem::drop(value);
        // Never published: no reader saw it, so nothing is carried.
        if record.creation_pending() {
            return resp.send(200, JSON, br#"{"carried":false}"#);
        }
        let Some(carried) = self.members_here(&source, record.published())? else {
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

    /// `record` with only the members that stand: each an index here whose
    /// move's follow landed, or, in a plain alias, left out when the source
    /// no longer holds it as an index (an alias keeps naming its last index
    /// once deleted); `None` with none left. A data stream loses no
    /// backing index, and a plain alias not its write member.
    fn members_here(
        &self,
        source: &RemoteStore,
        mut record: AliasRecord<'static>,
    ) -> Result<Option<AliasRecord<'static>>, RestError> {
        // ALLOC: one record's bytes, within CARRY_BYTES.
        let mut buf = vec![0u8; RECORD_BYTES];
        // ALLOC: one entry a member, bounded by the record.
        let mut kept = Vec::with_capacity(record.indices.len());
        let name = record.name.clone();
        for member in std::mem::take(&mut record.indices) {
            let here = self
                .descriptors
                .resolve_raw(&member, &mut buf)
                .map_err(unavailable)?;
            if matches!(here.target, Target::Index(_)) {
                self.landed(&member, &name)?;
                kept.push(member);
                continue;
            }
            let held = match source
                .name_value(&member)
                .map_err(|e| unavailable(format!("{e:?}")))?
            {
                Some(value) => matches!(NameRecord::parse(&value), Ok(NameRecord::Index(_))),
                None => false,
            };
            if held {
                return Err(carry_refused(format!(
                    "[{member}] of [{name}] is not here yet; land it first"
                )));
            }
            if record.data_stream || record.write_member.as_ref() == Some(&member) {
                return Err(carry_refused(format!(
                    "[{name}] names [{member}], which is gone at the source; a data stream or write member is carried only whole"
                )));
            }
        }
        if kept.is_empty() {
            return Ok(None);
        }
        record.indices = kept;
        Ok(Some(record))
    }

    /// Refuses 409 unless `member`, an index here, is a move's follower in
    /// a slot moving here and landed: an alias names only what the move
    /// took.
    fn landed(&self, member: &str, name: &str) -> Result<(), RestError> {
        if self.live.arriving(member) != Some(true) {
            return Err(carry_refused(format!(
                "[{member}] of [{name}] is not in a slot moving to this cluster"
            )));
        }
        let follow = crate::writer::migrate::follow::read(&*self.store, &self.base, member)
            .map_err(unavailable)?;
        match follow {
            Some((record, _)) if record.state != crate::writer::migrate::follow::State::Stopped => {
                Err(carry_refused(format!(
                    "[{member}] of [{name}] is still followed here; land it first"
                )))
            }
            Some(_) => Ok(()),
            None => Err(carry_refused(format!(
                "[{member}] of [{name}] is here but was not followed by a move"
            ))),
        }
    }

    /// Whether `carried` stands here already, published as it is; refused
    /// when the name holds anything else. A carry half made here is left to
    /// the create to recover once its reservation lapsed (503 until then).
    fn already_carried(&self, carried: &AliasRecord<'_>) -> Result<bool, RestError> {
        // ALLOC: one record's bytes, within CARRY_BYTES.
        let mut buf = vec![0u8; RECORD_BYTES];
        let name = &carried.name;
        match self
            .descriptors
            .resolve_raw(name, &mut buf)
            .map_err(unavailable)?
            .target
        {
            Target::Absent => Ok(false),
            Target::Alias(here) if !here.mutation_pending() && same(&here, carried) => Ok(true),
            Target::Alias(here) if here.creation_pending() => {
                let now = i64::try_from(crate::clock::now_millis()).unwrap_or(i64::MAX);
                if here.mutation_until() <= now {
                    return Ok(false);
                }
                Err(refuse(
                    503,
                    "serverless_slot_unavailable_exception",
                    format!(
                        "a carry of [{name}] is half made here; ask again once it is recovered"
                    ),
                ))
            }
            Target::Alias(_) | Target::Index(_) => Err(carry_refused(format!(
                "[{name}] here holds another record than the source's"
            ))),
        }
    }

    /// Deletes the alias or data stream `name` a carry made here; `false`
    /// when there is none. A change pending on it is recovered and the
    /// delete asked again; one not yet recoverable answers 503.
    fn drop_carried(&self, name: &str) -> Result<bool, RestError> {
        // ALLOC: one record's bytes, within CARRY_BYTES.
        let mut buf = vec![0u8; RECORD_BYTES];
        for _ in 0..DROP_TRIES {
            let read = self
                .descriptors
                .resolve_raw(name, &mut buf)
                .map_err(unavailable)?;
            let here = match read.target {
                Target::Absent => return Ok(false),
                Target::Index(_) => {
                    return Err(carry_refused(format!(
                        "[{name}] here is an index; a drop of a carry deletes only an alias or data stream"
                    )));
                }
                Target::Alias(here) => here.into_owned(),
            };
            let generation = read.generation;
            if self
                .aliases(|a| a.delete_alias(&here, generation))
                .map_err(meta_refused)?
            {
                return Ok(true);
            }
            let now = i64::try_from(crate::clock::now_millis()).unwrap_or(i64::MAX);
            if here.mutation_pending() && here.mutation_until() > now {
                return Err(refuse(
                    503,
                    "serverless_slot_unavailable_exception",
                    format!("a change to [{name}] is pending here; ask again once it is recovered"),
                ));
            }
        }
        Err(refuse(
            503,
            "serverless_slot_unavailable_exception",
            format!("[{name}] kept changing here; ask again"),
        ))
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

/// Whether `here` holds what `carried` says, field by field as the record
/// is written: members in order, a stream's generation and timestamp field,
/// the write member kept.
fn same(here: &AliasRecord<'_>, carried: &AliasRecord<'_>) -> bool {
    here.indices == carried.indices
        && here.data_stream == carried.data_stream
        && (!here.data_stream
            || (here.generation == carried.generation
                && here.timestamp_field == carried.timestamp_field))
        && here.kept_write_member() == carried.kept_write_member()
}
