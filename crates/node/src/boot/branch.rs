//! Administrative commands for live and offline writable deployments.
//! The node uses the same mount for configuration and the serving roles.

use super::{BootError, NodeConfig, support::store_of};
use oss_blob::{
    BlobStore,
    branch::{BranchStore, live::LiveStore},
};
use oss_format::{DescriptorRecord, ShardHead};
use std::sync::Arc;
#[path = "branch_supervisor.rs"]
mod supervisor;

// The old term fences the first writer, but no owner or WAL from the
// source deployment participates in the new membership.
fn inherited(
    view: &BranchStore,
    key: &str,
    buf: &mut [u8],
    len: usize,
) -> oss_blob::BlobResult<usize> {
    if !key.starts_with("shards/") || key.starts_with("shards/templates/") {
        return Ok(len);
    }
    let invalid = |_| oss_blob::BlobError::Protocol("invalid inherited shard head");
    let mut head = ShardHead::parse(&buf[..len]).map_err(invalid)?;
    if let Some(uuid) = head.index_uuid.as_deref() {
        let shard = oss_format::ShardRef {
            index: &head.index,
            uuid,
            shard: head.shard,
        };
        if view.unpublished(
            &shard
                .manifest_key("")
                .map_err(|_| oss_blob::BlobError::Protocol("invalid shard key"))?,
        )? {
            // Keep the term to fence already uploaded files. An empty
            // incarnation cannot match a published index UUID.
            head.index_uuid = Some(String::new());
        }
    }
    head.owner_node_id = None;
    head.owner_ephemeral_id = None;
    head.writers.clear();
    head.lease_expires_at_millis = 0;
    head.write(buf).map_err(invalid)
}

fn descriptor(index: Option<&str>, bytes: &[u8]) -> oss_blob::BlobResult<()> {
    if let Ok(DescriptorRecord::Index(record)) = DescriptorRecord::parse(bytes)
        && Some(record.name.as_ref()) == index
        && record.bucket.is_none()
    {
        return Ok(());
    }
    Err(oss_blob::BlobError::InvalidArgument(
        "a single-index branch requires a standalone index",
    ))
}

pub(super) fn recover(catalog: &LiveStore, config: &NodeConfig) {
    if let Err(error) = catalog.expire_due() {
        oss_obs::warn!("branch expiration pending", error = &error.to_string());
    }
    if let Err(error) = catalog.reap_closed(config.branch_drain_seconds) {
        oss_obs::warn!("branch drain pending", error = &error.to_string());
    }
    if !catalog.recovery_due() {
        return;
    }
    let source = catalog.clone().recoverable();
    let mut attempts = 0u8;
    let result = source.unfinished(|name, index, global| {
        if attempts >= 4 {
            return Err(oss_blob::BlobError::Conflict);
        }
        attempts = attempts.saturating_add(1);
        let check = |bytes: &[u8]| descriptor(index, bytes);
        let result = if global {
            match super::checkpoint::Fleet::connect_config(&source, &config.node_id, config) {
                Ok(fleet) => source.fork_global(name, index, check, |phase, id, answer| {
                    fleet.global(phase, id, answer)
                }),
                Err(_) => Err(oss_blob::BlobError::Unavailable),
            }
        } else {
            source.fork(name, index, check)
        };
        if let Err(error) = result {
            oss_obs::warn!(
                "branch recovery pending",
                branch = name,
                error = &error.to_string()
            );
        }
        Ok(())
    });
    if let Err(error) = result {
        oss_obs::warn!("branch recovery scan failed", error = &error.to_string());
    }
}

pub(super) struct Mount {
    pub child: Option<Arc<BranchStore>>,
    pub store: Arc<dyn BlobStore>,
    pub collector: Option<LiveStore>,
    pub origin: Option<LiveStore>,
}

// Bound the work on each existing janitor tick. Skip idle sources.
pub(super) fn collect(catalog: Option<&LiveStore>, dry_run: bool) {
    if !dry_run
        && let Some(catalog) = catalog
        && catalog.take_dirty()
        && let Err(error) = catalog.collect_observed()
    {
        oss_obs::warn!("live branch collection failed", error = &error.to_string());
        catalog.request_collection();
    }
}

impl Mount {
    pub(super) fn source(&self, budget: &oss_mem::MemoryBudget) -> Option<&LiveStore> {
        let source = self.collector.as_ref()?;
        source.cache_metadata(budget);
        Some(source)
    }
}

pub(super) fn mounted(config: &NodeConfig) -> Result<Mount, BootError> {
    let store = store_of(&config.store)?;
    let child = |view: BranchStore| {
        if config.node_packs.is_some() {
            view.check_pack_writer(&config.node_id)?;
        }
        let child = Arc::new(view.with_adapter(inherited));
        Ok(Mount {
            child: Some(child.clone()),
            store: child,
            collector: None,
            origin: None,
        })
    };
    if let Some(path) = &config.branch_catalog {
        let open = if config.branch.is_some() {
            LiveStore::open_view
        } else {
            LiveStore::open
        };
        let catalog = open(store, path)
            .and_then(LiveStore::supervised)
            .map_err(|e| BootError::Config(e.to_string()))?;
        return match config.branch.as_deref() {
            None if config.base == catalog.base() => Ok(Mount {
                child: None,
                store: Arc::new(catalog.clone()),
                collector: Some(catalog),
                origin: None,
            }),
            Some(name) if config.base.is_empty() => catalog
                .mount(name)
                .and_then(child)
                .map(|mut result| {
                    result.origin = Some(catalog);
                    result
                })
                .map_err(|e| BootError::Config(e.to_string())),
            _ => Err(BootError::Config(
                "live source prefix does not match catalog".into(),
            )),
        };
    }
    match config.branch.as_deref() {
        None => {
            if !config.base.is_empty()
                && BranchStore::sealed(store.as_ref(), &config.base)
                    .map_err(|e| BootError::Config(e.to_string()))?
            {
                return Err(BootError::Config(
                    "sealed deployment requires a writable branch".into(),
                ));
            }
            Ok(Mount {
                child: None,
                store,
                collector: None,
                origin: None,
            })
        }
        Some(name) if config.base.is_empty() => BranchStore::open(store, name)
            .and_then(child)
            .map_err(|e| BootError::Config(e.to_string())),
        Some(_) => Err(BootError::Config("cannot combine branch and base".into())),
    }
}

/// Provision or fork a live deployment, or manage an offline branch.
///
/// # Errors
/// Invalid arguments, unavailable storage, or a missing or unsupported index.
pub fn command(
    mut args: impl Iterator<Item = String>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    dispatch(&mut args, &env)
}

// Keep the administrative parser shared by the CLI and embedded callers.
fn dispatch(
    args: &mut dyn Iterator<Item = String>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let usage = "branch recover-policy GENERATION | branch recover-host HOST | branch supervise [--host HOST] [access NAME INDEX USER (read | write | revoke)] | branch access-status | branch finish-drain GENERATION --all-gateways-fenced | branch access NAME INDEX USER (read | write | revoke) | branch init-live PREFIX/ [--versioned | --logical | --logical-retain-small | --wide | --writers ID,ID,...] | branch expire NAME UNIX_SECONDS | branch status [--after NAME] | branch gc [--reclaim-metadata] | branch seal PREFIX/ --drained | branch create NAME (--live-base | --sealed-base) PREFIX/ [--index INDEX] [--recoverable] [--via SEED [--global]] | branch drop NAME | branch purge NAME";
    let action = args.next().ok_or(usage)?;
    let choice = super::StoreChoice::read(&|key| {
        env(key)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{key} is required"))
    })?;
    let store = store_of(&choice).map_err(|e| e.to_string())?;
    if let Some(path) = env("OSS_BRANCH_CATALOG").filter(|s| !s.is_empty()) {
        if action == "recover-policy" {
            let observed = args.next().ok_or(usage)?.parse().map_err(|_| usage)?;
            if args.next().is_some() {
                return Err(usage.into());
            }
            return LiveStore::access_at(store, &path)
                .and_then(|a| a.recover_policy(observed))
                .map_err(|e| e.to_string());
        }
        if action == "recover-host" {
            let host = args.next().ok_or(usage)?;
            if args.next().is_some() {
                return Err(usage.into());
            }
            return LiveStore::access_at(store, &path)
                .and_then(|a| a.recover_host(&host))
                .map_err(|e| e.to_string());
        }
        if action == "supervise" {
            return supervisor::run(store, &path, args, usage);
        }
        if action == "init-live" {
            let base = args.next().ok_or(usage)?;
            let flag = args.next();
            let ids = if flag.as_deref() == Some("--writers") {
                Some(args.next().ok_or(usage)?)
            } else {
                None
            };
            if args.next().is_some() || path != base {
                return Err(usage.into());
            }
            return match (flag.as_deref(), ids) {
                (Some("--writers"), Some(ids)) => {
                    LiveStore::initialize_writers(&*store, &base, &ids)
                }
                (Some("--versioned"), _) => LiveStore::initialize_versioned(&*store, &base),
                (Some("--logical"), _) => LiveStore::initialize_logical(&*store, &base),
                (Some("--logical-retain-small"), _) => {
                    LiveStore::initialize_retained(&*store, &base)
                }
                (Some("--wide"), _) => LiveStore::initialize_wide(&*store, &base),
                (None, _) => LiveStore::initialize_serverless(&*store, &base),
                _ => return Err(usage.into()),
            }
            .map_err(|e| e.to_string());
        }

        if action == "status" {
            let after = match args.next().as_deref() {
                None => None,
                Some("--after") => Some(args.next().ok_or(usage)?),
                _ => return Err(usage.into()),
            };
            if args.next().is_some() {
                return Err(usage.into());
            }
            let more = LiveStore::status_at(store.as_ref(), &path, after.as_deref(), |s| {
                oss_obs::info!(
                    "live branch",
                    branch = s.name,
                    index = s.index,
                    phase = s.phase,
                    mounts = s.mounts,
                    expires = s.expires,
                    purged = s.purged
                );
            })
            .map_err(|e| e.to_string())?;
            if more {
                oss_obs::info!(
                    "more branches available using --after with the last displayed name"
                );
            }
            return supervisor::registry(store.as_ref(), &path);
        }
        if action == "finish-drain" {
            let generation = args.next().ok_or(usage)?.parse().map_err(|_| usage)?;
            if args.next().as_deref() != Some("--all-gateways-fenced") || args.next().is_some() {
                return Err(usage.into());
            }
            return LiveStore::access_at(store, &path)
                .and_then(|access| access.finish_offline_drain(generation))
                .map_err(|e| e.to_string());
        }
        if action == "access-status" {
            if args.next().is_some() {
                return Err(usage.into());
            }
            let access = LiveStore::access_at(store, &path).map_err(|e| e.to_string())?;
            let state = access.status().map_err(|e| e.to_string())?;
            oss_obs::info!(
                "branch access",
                deployment = access.deployment_id(),
                phase = state.phase,
                generation = &state.generation.to_string(),
                registrations = state.registrations,
                overflow = state.overflow
            );
            return Ok(());
        }
        if action == "access" {
            let name = args.next().ok_or(usage)?;
            let index = args.next().ok_or(usage)?;
            let user = args.next().ok_or(usage)?;
            let permission = match args.next().as_deref() {
                Some("read") => Some(false),
                Some("write") => Some(true),
                Some("revoke") => None,
                _ => return Err(usage.into()),
            };
            if args.next().is_some() {
                return Err(usage.into());
            }
            return LiveStore::access_at(store, &path)
                .and_then(|a| a.supervised())
                .map_err(|e| e.to_string())?
                .set(
                    &name,
                    &index,
                    &user,
                    permission,
                    std::time::Duration::from_secs(10),
                )
                .map_err(|e| e.to_string());
        }
        if action == "gc" {
            let (examined, deleted) = match args.next().as_deref() {
                None => LiveStore::open(store, &path).and_then(|c| c.collect()),
                Some("--reclaim-metadata") if args.next().is_none() => {
                    LiveStore::open_view(store, &path).and_then(|c| c.reclaim_metadata())
                }
                _ => return Err(usage.into()),
            }
            .map_err(|e| e.to_string())?;
            oss_obs::info!(
                "live branch collection",
                examined = examined,
                deleted = deleted
            );
            return Ok(());
        }
        let catalog = LiveStore::open(store, &path).map_err(|e| e.to_string())?;
        let name = args.next().ok_or(usage)?;
        if action == "expire" {
            let seconds = args.next().ok_or(usage)?.parse().map_err(|_| usage)?;
            if args.next().is_some() {
                return Err(usage.into());
            }
            return catalog.expire_at(&name, seconds).map_err(|e| e.to_string());
        }
        if action == "drop" && args.next().is_none() {
            return catalog.retire(&name).map_err(|e| e.to_string());
        }
        if action == "purge" && args.next().is_none() {
            return catalog.purge(&name).map_err(|e| e.to_string());
        }
        if action != "create"
            || args.next().as_deref() != Some("--live-base")
            || args.next().as_deref() != Some(catalog.base())
        {
            return Err(usage.into());
        }
        let mut durable = false;
        let (mut index, mut via, mut global) = (None, None, false);
        while let Some(flag) = args.next() {
            match flag.as_str() {
                "--index" if index.is_none() => index = Some(args.next().ok_or(usage)?),
                "--recoverable" if !durable => durable = true,
                "--global" if !global => global = true,
                "--via" if via.is_none() => via = Some(args.next().ok_or(usage)?),
                _ => return Err(usage.into()),
            }
        }
        if let Some(index) = &index {
            oss_meta::validate_index_or_alias(index).map_err(|e| e.to_string())?;
        }
        let check = |bytes: &[u8]| descriptor(index.as_deref(), bytes);
        let catalog = if durable {
            catalog.recoverable()
        } else {
            catalog
        };
        return if let Some(seed) = via {
            if catalog.partitions() != Some(oss_blob::branch::live::Partitions::Wide) {
                return Err("--via requires a wide source".into());
            }
            // Use the same logical config namespace as every source peer.
            let fleet = match super::checkpoint::Fleet::connect(&catalog, &seed, &env) {
                Ok(fleet) => fleet,
                Err(_)
                    if durable
                        && catalog
                            .completed(&name, index.as_deref(), global)
                            .map_err(|e| e.to_string())? =>
                {
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            if global {
                let mut result = Err(oss_blob::BlobError::Conflict);
                for delay in [0, 25, 100] {
                    if delay != 0 {
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                    }
                    result =
                        catalog.fork_global(&name, index.as_deref(), check, |phase, id, answer| {
                            fleet.global(phase, id, answer)
                        });
                    if !durable
                        || !matches!(
                            result,
                            Err(oss_blob::BlobError::Conflict | oss_blob::BlobError::Unavailable)
                        )
                    {
                        break;
                    }
                }
                result
            } else {
                catalog.fork_with_peers(&name, index.as_deref(), check, |msg, answer| {
                    fleet.exchange(msg, answer)
                })
            }
        } else if global {
            return Err("--global requires --via and a logical source".into());
        } else {
            catalog.fork(&name, index.as_deref(), check)
        }
        .map_err(|e| e.to_string());
    }
    let name = args.next().ok_or(usage)?;
    if action == "seal" && args.next().as_deref() == Some("--drained") && args.next().is_none() {
        return BranchStore::seal(store.as_ref(), &name).map_err(|e| e.to_string());
    }
    if action == "drop" && args.next().is_none() {
        return BranchStore::retire(store.as_ref(), &name).map_err(|e| e.to_string());
    }
    if action == "purge" && args.next().is_none() {
        return BranchStore::purge(store.as_ref(), &name).map_err(|e| e.to_string());
    }
    if action != "create" || args.next().as_deref() != Some("--sealed-base") {
        return Err(usage.into());
    }
    let source = args.next().ok_or(usage)?;
    let index = match args.next().as_deref() {
        Some("--index") => Some(args.next().ok_or(usage)?),
        None => None,
        _ => return Err(usage.into()),
    };
    if args.next().is_some() {
        return Err(usage.into());
    }
    if let Some(index) = index.as_deref() {
        oss_meta::validate_index_or_alias(index).map_err(|e| e.to_string())?;
        let key = oss_format::descriptor_key(&source, index).map_err(|e| e.to_string())?;
        // ALLOC: one bounded register scratch buffer in the offline command.
        let mut buf = vec![0; oss_blob::register::MAX_REGISTER_VALUE];
        let read = store
            .read_register(&key, &mut buf)
            .map_err(|e| e.to_string())?
            .ok_or("index missing")?;
        let DescriptorRecord::Index(record) =
            DescriptorRecord::parse(&buf[..read.len]).map_err(|e| e.to_string())?
        else {
            return Err("a branch requires a concrete index".into());
        };
        if record.name != index || record.bucket.is_some() {
            return Err("a single-index branch requires a standalone index".into());
        }
    }
    BranchStore::fork(store.as_ref(), &name, &source, index.as_deref()).map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "branch_checks.rs"]
mod checks;
