//! `PUT /_plugins/_replication/{index}/_start` (`docs/specs/replication`
//! AC-10): checks the leader, creates the follower with its write block,
//! writes the registry entry and then the record, and starts the copy.
//!
//! Cost: one GET of the cluster settings and one of the follower's name;
//! one of the leader's descriptor; the create's; the registry entry's
//! page walk and write; one conditional create of the record (a GET and a
//! swap more over a stale record of an earlier follow).

use std::sync::Arc;

use oss_blob::{BlobStore, ReadOnlyStore};
use oss_coordinator::indices::create::CreateRequest;
use oss_doc::mapping::json::{Json, parse};
use oss_meta::{CreateCheck, DescriptorStore, MetaError};
use oss_replication::{LeaderIndex, Location, RemoteError, RemoteStore};
use oss_rest::{JSON, Request, Response, RestError};
use oss_types::settings::Source;

use super::bootstrap::Job;
use super::{ReplicationService, refuse, unavailable};
use crate::doc_route::scratch::{Detached, Scratch};
use crate::index_route::Released;
use crate::route_util::read_body;
use crate::stock_s3::{RepoPlace, SourceRefused, open_source};
use crate::writer::migrate::bucket::{self, Entry, Kind};
use crate::writer::migrate::follow::{self, Follow, State};

/// The most bytes of a start body.
const MAX_BODY_BYTES: usize = 64 << 10;

/// The tries at writing the record over a stale one.
const TRIES: usize = 3;

/// The descriptor store's own create check, asked for a follower as for
/// any create; for a copy arriving in a slot move (the second field), with
/// the place check's exemption for a slot moving here.
struct StoreCheck<'a>(&'a DescriptorStore, bool);

impl CreateCheck for StoreCheck<'_> {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        if self.1 {
            return self.0.check_create_arriving(name);
        }
        self.0.check_create(name)
    }
}

/// The leader a start body names: its remote's alias and its index.
fn asked(body: &[u8]) -> Result<(String, String), RestError> {
    let doc = parse(body).map_err(|e| RestError::illegal_argument(e.reason))?;
    let Json::Obj(fields) = &doc else {
        return Err(RestError::illegal_argument("the body is not an object"));
    };
    for (key, _) in fields {
        // `use_roles` names security roles, which a follow here does not
        // act as: accepted and unused, as with security off.
        if !matches!(key.as_str(), "leader_alias" | "leader_index" | "use_roles") {
            return Err(RestError::illegal_argument(
                // ALLOC: error path; one message.
                format!("[{key}] is not a field of a replication start"),
            ));
        }
    }
    let text = |key: &str| match doc.get(key) {
        Some(Json::Str(s)) if !s.is_empty() => Ok(s.clone()),
        // ALLOC: error path; one message.
        _ => Err(RestError::illegal_argument(format!("[{key}] is required"))),
    };
    Ok((text("leader_alias")?, text("leader_index")?))
}

fn leader_refused(e: RemoteError, index: &str) -> RestError {
    match e {
        RemoteError::Missing => crate::get_route::index_not_found(index),
        RemoteError::OnNodeDisks => refuse(
            501,
            "unsupported_operation_exception",
            // ALLOC: error path; one message.
            format!("[{index}] keeps its segments on node disks (ebs): it cannot be followed yet"),
        ),
        RemoteError::Format(why) => refuse(500, "replication_exception", why),
        RemoteError::Store(why) => unavailable(why),
    }
}

impl ReplicationService {
    /// The store remote `alias` is read from, read-only, and the leader
    /// deployment's base in it: one GET of the cluster settings.
    pub(super) fn remote(&self, alias: &str) -> Result<(ReadOnlyStore, String), RestError> {
        self.cluster.read().map_err(unavailable)?;
        self.remote_in(alias, &self.cluster.live().current())
    }

    /// [`Self::remote`] as the cluster settings `current` name it, read
    /// already.
    pub(super) fn remote_in(
        &self,
        alias: &str,
        current: &oss_types::settings::Snapshot,
    ) -> Result<(ReadOnlyStore, String), RestError> {
        // ALLOC: one prefix and one entry a setting of the remote, at most 16 remotes' worth.
        let prefix = format!("cluster.remote.{alias}.");
        let named: Vec<(String, Option<String>)> = current
            .with_prefix(&prefix)
            .into_iter()
            .map(|(k, v)| (k.to_owned(), Some(v.to_owned())))
            .collect();
        let remotes = oss_replication::remotes(&named).map_err(|e| unavailable(e.0))?;
        let Some(remote) = remotes.into_iter().find(|r| r.alias == alias) else {
            return Err(refuse(
                404,
                "no_such_remote_cluster_exception",
                // ALLOC: error path; one message.
                format!("no such remote cluster: [{alias}]"),
            ));
        };
        let place = match &remote.location {
            Location::S3 { bucket, prefix } => RepoPlace {
                kind: "s3",
                location: "",
                bucket,
                base_path: prefix,
            },
            Location::Fs { root } => RepoPlace {
                kind: "fs",
                location: root,
                bucket: "",
                base_path: "",
            },
        };
        let s3 = self.s3.as_ref().map(|s3| (s3, self.base.as_str()));
        open_source(&place, &self.roots, s3).map_err(|e| match e {
            SourceRefused::Unsupported(why) => refuse(501, "unsupported_operation_exception", why),
            SourceRefused::Bad(why) => refuse(400, "illegal_argument_exception", why),
        })
    }

    pub(super) fn start(
        self: &Arc<Self>,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let follower = Self::follower(req)?;
        let body = read_body(req, MAX_BODY_BYTES, "the body is larger than 64 KiB")?;
        let (alias, leader_index) = asked(&body)?;
        self.begin(req, follower, (alias, leader_index), false)?;
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// Starts the follow of `leader_index` in remote `alias` into
    /// `follower`, created as a copy arriving in a slot move when
    /// `arriving`.
    pub(super) fn begin(
        self: &Arc<Self>,
        req: &mut Request<'_>,
        follower: String,
        (alias, leader_index): (String, String),
        arriving: bool,
    ) -> Result<(), RestError> {
        if self.indices.held_uuid(req.body(), &follower)?.is_some() {
            return Err(refuse(
                400,
                "resource_already_exists_exception",
                // ALLOC: error path; one message.
                format!("index [{follower}] already exists"),
            ));
        }
        // The first copy's buffers, before anything is written: a node
        // without the memory answers 429, to be asked again, and starts
        // nothing.
        let mut reserved = Detached::new(self.budget.clone());
        reserved.reserve(super::bootstrap::copy_reservation())?;
        let (remote, leader_base) = self.remote(&alias)?;
        let leader: Arc<dyn BlobStore> = Arc::new(remote);
        let read = RemoteStore::new(Arc::clone(&leader), &leader_base)
            .map_err(|e| leader_refused(e, &leader_index))?;
        let described = read
            .index_descriptor(&leader_index)
            .map_err(|e| leader_refused(e, &leader_index))?;
        let uuid = oss_meta::new_id().map_err(unavailable)?;
        // ALLOC: one mark a start, as stock writes it: `<alias>:<index>`.
        let mark = format!("{alias}:{leader_index}");
        self.create_follower(req, &follower, &uuid, (&mark, &described), arriving)?;
        let started_millis = crate::clock::now_millis();
        let entry = Entry {
            // ALLOC: one entry a start.
            id: follower.clone(),
            kind: Kind::Replication,
            // ALLOC: as above.
            source: format!("{alias}:{leader_index}"),
            target: follower.clone(),
            state: bucket::State::Active,
            started_millis,
            runner: Some((self.node.clone(), self.ephemeral.clone())),
        };
        let count = self.bucket_count().map_err(unavailable)?;
        bucket::put(
            &*self.store,
            &bucket::replications(&self.base),
            count,
            &entry,
        )
        .map_err(unavailable)?;
        let record = Follow {
            follower,
            follower_uuid: uuid,
            leader_alias: alias,
            leader_index,
            leader_uuid: described.uuid,
            leader_bucket: described.bucket,
            shards: described.number_of_shards,
            state: State::Bootstrapping,
            reason: None,
            reason_kind: None,
            epoch: 0,
            started_millis,
            node: Some(self.node.clone()),
            ephemeral: Some(self.ephemeral.clone()),
            claimed_millis: None,
        };
        let generation = self.write_record(&record)?;
        // ALLOC: one name a start, for the nudge.
        let follower = record.follower.clone();
        self.spawn_bootstrap(Job {
            record,
            generation,
            leader,
            leader_base,
            _reserved: reserved,
        })?;
        self.nudge_server(&follower);
        Ok(())
    }

    /// Creates `follower` under `uuid` with the leader's shard count and
    /// mapping, the write block a release holds, and the mark of the leader
    /// it follows, which keeps writers off its shards.
    fn create_follower(
        &self,
        req: &mut Request<'_>,
        follower: &str,
        uuid: &str,
        (mark, leader): (&str, &LeaderIndex),
        arriving: bool,
    ) -> Result<(), RestError> {
        let asked = CreateRequest {
            shards: leader.number_of_shards,
            explicit_shards: true,
            // ALLOC: one mapping a start.
            mapping: leader.mapping.clone(),
            settings: if arriving {
                super::moving::carried(&leader.settings)?
            } else {
                Vec::new()
            },
            aliases: Vec::new(),
        };
        let check = StoreCheck(&self.descriptors, arriving);
        let released = Released {
            uuid,
            check: &check,
            dry: false,
            following: Some(mark),
            arriving,
        };
        self.indices
            .create_released(req.body(), follower, asked, &released)
    }

    /// Writes the record of a new follow: a create, or a swap over the
    /// record of an earlier follow into a name that no index holds now.
    fn write_record(&self, record: &Follow) -> Result<u64, RestError> {
        for _ in 0..TRIES {
            if let Some(generation) =
                follow::create(&*self.store, &self.base, record).map_err(unavailable)?
            {
                return Ok(generation);
            }
            let Some((_, held)) =
                follow::read(&*self.store, &self.base, &record.follower).map_err(unavailable)?
            else {
                continue;
            };
            if let Some(generation) =
                follow::swap(&*self.store, &self.base, held, record).map_err(unavailable)?
            {
                return Ok(generation);
            }
        }
        Err(refuse(
            409,
            "version_conflict_engine_exception",
            // ALLOC: error path; one message.
            format!(
                "the replication record of [{}] kept changing",
                record.follower
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{RemoteError, asked, leader_refused};

    #[test]
    fn each_leader_refusal_has_its_status() {
        for (e, status) in [
            (RemoteError::Missing, 404),
            (RemoteError::OnNodeDisks, 501),
            (RemoteError::Format("f".into()), 500),
            (RemoteError::Store("s".into()), 503),
        ] {
            assert_eq!(leader_refused(e.clone(), "logs").status(), status, "{e:?}");
        }
    }

    #[test]
    fn a_start_body_names_the_leader_and_nothing_unknown() {
        let (alias, index) =
            asked(br#"{"leader_alias":"east","leader_index":"logs","use_roles":{}}"#).unwrap();
        assert_eq!((alias.as_str(), index.as_str()), ("east", "logs"));
        for bad in [
            &br#"{"leader_alias":"east"}"#[..],
            br#"{"leader_index":"logs"}"#,
            br#"{"leader_alias":"","leader_index":"logs"}"#,
            br#"{"leader_alias":"east","leader_index":"logs","other":1}"#,
            br#"[]"#,
        ] {
            assert!(asked(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }
}
