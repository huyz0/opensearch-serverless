//! The state role's replica on this node (ADR 0904, docs/specs/ebs-state-role
//! AC-26): with `serverless.state.enabled` on, its two actions are
//! registered, each on a lane of its own, and the group's replica starts
//! once the node holds a lease so peers can be found. Off, neither action
//! exists and nothing runs.

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::lease::LeaseClock;
use oss_state::NodeId;
use oss_state::fsdisk::FsDisk;
use oss_state::host::Host;
use oss_transport::actions::state::{ACTIONS, BACKUP_ACTION, CALL_ACTION, REPLICA_ACTION};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_transport::server::{Lane, ServerConfig};

use crate::boot::BootError;
use crate::boot::config::NodeConfig;
use crate::boot::config::local_copy::state_role::StateConfig;
use crate::boot::renew::Renewal;
use oss_state::ranges::RangeStore;

use crate::state_role::{
    BackupHandler, CallHandler, ChildSettings, ChildStarter, ClientSettings, GroupSet, Members,
    NodeGroups, ReplicaHandler, ReplicaOutbound, Service, ServiceSlot, Splitter,
};

/// The root group every voter runs: the map of ranges.
const GROUP: u64 = crate::state_role::BOOT_GROUP;

/// How long a replica message or a client call may take on the wire.
const WIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// Messages a peer's send lane holds before dropping the oldest.
const PEER_LANE_CAP: usize = 256;

mod backup;
use backup::{backup_target, restore_first};

/// Registers the actions over a slot, when the role is on.
pub(super) fn register(
    registry: &mut crate::handlers::Registry,
    config: &NodeConfig,
) -> Result<Option<Arc<GroupSet>>, BootError> {
    let Some(state) = config.state_role.role.as_ref() else {
        return Ok(None);
    };
    let slot = Arc::new(ServiceSlot::default());
    let members = Members {
        group: GROUP,
        voters: state.voters.clone(),
        learned: slot.learned(),
    };
    let groups = GroupSet::single(GROUP, Some(members), slot);
    let cluster = |e: crate::handlers::Duplicate| BootError::Cluster(e.to_string());
    // A replica message is a Raft message, which takes a redelivered one
    // as the network's duplicate: its nonce is not remembered, so the
    // groups' message rate never fills the replay cache (ADR 0016
    // amendment). Calls keep the once-only check.
    registry
        .add_redelivery_safe(REPLICA_ACTION, ReplicaHandler::over(Arc::clone(&groups)))
        .map_err(cluster)?;
    registry
        .add(
            CALL_ACTION,
            CallHandler::over(Arc::clone(&groups), call_wait()),
        )
        .map_err(cluster)?;
    // Asks from the root's leader for a backup export: refused until this
    // node's backup starts.
    let root = state.voters.iter().map(|(_, n)| n.clone()).collect();
    let backup = BackupHandler::new(groups.exporter(), Arc::clone(&groups), root);
    registry.add(BACKUP_ACTION, backup).map_err(cluster)?;
    Ok(Some(groups))
}

impl super::Slots {
    /// Starts this node's replica now, when it runs one and the leases are
    /// on the group (they cannot be read before); `copy_confirm::wire`
    /// then starts none. Errors as [`wire`].
    pub(in crate::boot) fn start_state_early(
        &self,
        config: &NodeConfig,
        at: (&crate::state_role::LeaseView, &Arc<dyn LeaseClock>),
        transport: (&Arc<Client>, &Arc<Authenticator>),
        cost: &crate::cost_stats::CostParts,
    ) -> Result<Option<Renewal>, BootError> {
        let Some(state) = self.state.as_ref().filter(|_| config.state_role.members) else {
            return Ok(None);
        };
        let admin = Arc::clone(&self.early_admin);
        let hand = move |made| drop(admin.set(made));
        wire(state, config, at, transport, (Some(cost), &hand)).map(Some)
    }
}

/// Whether this node runs a state replica on a disk no replica has run on.
pub(in crate::boot) fn fresh_voter(config: &NodeConfig) -> bool {
    config.state_role.role.as_ref().is_some_and(fresh)
}

/// How long a call waits for the driver: no longer than a client attempt.
fn call_wait() -> Duration {
    crate::state_role::ClientSettings::default().attempt
}

/// `transport` with a lane for each action, when the role is on.
pub(super) fn with_lane(config: &NodeConfig, mut transport: ServerConfig) -> ServerConfig {
    let Some(state) = config.state_role.role.as_ref() else {
        return transport;
    };
    debug_assert_eq!(ACTIONS.len(), 2);
    let service = &state.resolved.service;
    let peers = state.voters.len();
    for (action, workers, queue) in [
        (
            REPLICA_ACTION,
            peers.saturating_mul(2).max(2),
            service.peer_queue,
        ),
        (CALL_ACTION, 8, service.client_queue),
    ] {
        transport.lanes.push(Lane {
            // ALLOC: one or two action names, once a node.
            actions: if action == CALL_ACTION {
                vec![action.to_owned(), BACKUP_ACTION.to_owned()]
            } else {
                vec![action.to_owned()]
            },
            workers,
            queue,
            header: None,
        });
    }
    transport
}

/// A guard that stops the service and its senders when the node stops.
struct Running {
    service: Arc<Service>,
    out: Arc<ReplicaOutbound>,
    starter: Arc<ChildStarter>,
    splitter: Option<Splitter>,
    members: Option<crate::state_role::MemberDriver>,
    backup: Option<crate::state_role::Backup>,
    watchdog: crate::state_role::Watchdog,
}

/// Opens the replica's directory and starts its driver and senders, then
/// sets the service in `slot`. The returned guard stops them on drop.
///
/// # Errors
/// The directory cannot be opened, is not this voter's, or a thread cannot
/// start.
pub(super) fn wire(
    groups: &Arc<GroupSet>,
    config: &NodeConfig,
    (view, clock): (&crate::state_role::LeaseView, &Arc<dyn LeaseClock>),
    (client, auth): (&Arc<Client>, &Arc<Authenticator>),
    (cost, admin): (
        Option<&crate::cost_stats::CostParts>,
        &dyn Fn(Arc<crate::state_role::StateAdmin>),
    ),
) -> Result<Renewal, BootError> {
    let state = config
        .state_role
        .role
        .as_ref()
        .ok_or_else(|| BootError::Cluster("the state role is off".to_owned()))?;
    let slot = &groups
        .get(GROUP)
        .ok_or_else(|| BootError::Cluster("the state group is not registered".to_owned()))?
        .slot;
    let fail = |what: &str, e: &dyn std::fmt::Display| BootError::Cluster(format!("{what}: {e}"));
    restore_first(state, config).map_err(|e| fail("the state restore", &e))?;
    // A restored voter starts from the set's groups, never empty ones.
    let first_boot = fresh(state);
    let disk = open_dir(state).map_err(|e| fail("the state directory", &e))?;
    // A joiner starts with no configuration; its leader sends it.
    let voters: Vec<NodeId> = if state.joiner {
        Vec::new()
    } else {
        state.voters.iter().map(|(id, _)| *id).collect()
    };
    let mut cfg = state.resolved.config.clone();
    cfg.seed = seed(&config.node_id);
    // The root never goes quiet: every node reads it every few seconds.
    cfg.quiesce_ticks = 0;
    let (disk, disk_clock) = crate::state_role::watched(disk);
    let host = Host::open(state.me, voters, cfg, state.resolved.host.clone(), disk)
        .map_err(|e| fail("the state replica", &format!("{e:?}")))?;
    let peers: Vec<(NodeId, String)> = state
        .voters
        .iter()
        .filter(|(id, _)| *id != state.me)
        .cloned()
        .collect();
    let link = crate::state_role::transport_link(
        (view, clock),
        (client, auth),
        &config.state_role.addresses,
    );
    // With the leases on the group, a voter's messages count only from the
    // process confirmed at its listed address.
    let gate = crate::state_role::ProcessGate::when(link.addresses(), config.state_role.members);
    if let Some(gate) = gate {
        groups.set_gate(gate);
    }
    let out = ReplicaOutbound::start(
        GROUP,
        peers,
        Arc::clone(&link) as _,
        WIRE_TIMEOUT,
        PEER_LANE_CAP,
        slot.learned(),
    )
    .map_err(|e| fail("the state senders", &e))?;
    let service = (state.resolved.service.clone())
        .with_snapshot_writers()
        .map_err(|e| fail("the state snapshot writers", &e))?;
    let mut child_config = state.resolved.config.clone();
    child_config.seed = seed(&config.node_id);
    let starter = ChildStarter::new(
        Arc::clone(groups),
        Arc::clone(&link) as _,
        ChildSettings {
            dir: state.dir.clone(),
            me: state.me,
            node_id: config.node_id.clone(),
            names: state.voters.clone(),
            config: child_config,
            host: state.resolved.host.clone(),
            service: service.clone(),
            wire_timeout: WIRE_TIMEOUT,
            lane_cap: PEER_LANE_CAP,
            max_groups: state.resolved.split.max_groups,
        },
    );
    out.set_splits(Arc::clone(&starter) as _);
    groups.set_joiner(Arc::clone(&starter) as _);
    // A group no one told this node of, and a child found on disk, are
    // checked against the root's map.
    let roots: Arc<dyn crate::state_role::Roots> = Arc::new(crate::state_role::RootsOver::new(
        Arc::new(RangeStore::new(NodeGroups::new(
            state.voters.clone(),
            Arc::clone(&link) as _,
            ClientSettings::default(),
        ))),
    ));
    starter.set_roots(Arc::clone(&roots));
    let service = Arc::new(
        Service::start(
            host,
            Arc::clone(&out) as _,
            crate::state_role::ServiceSettings {
                disk_clock: Some(disk_clock),
                ..service
            },
        )
        .map_err(|e| fail("the state driver", &e))?,
    );
    slot.set(Arc::clone(&service));
    starter.adopt(
        1,
        state.dir.clone(),
        Arc::clone(&service),
        Arc::clone(&out),
        Arc::clone(slot),
    );
    // Children cut before a restart run again from their directories.
    let reopened = starter
        .reopen()
        .map_err(|e| fail("the state child groups", &e))?;
    // The first range group, beside the root: on the voter list at the first
    // boot, from its directory after. A joiner learns its groups from its
    // leaders instead.
    if !state.joiner {
        let ids: Vec<NodeId> = state.voters.iter().map(|(id, _)| *id).collect();
        if let Err(e) = starter.start_first(crate::state_role::FIRST_RANGE, &ids, first_boot) {
            stop_all(slot, &service, &out, &starter);
            return Err(fail("the first range group", &e));
        }
    }
    // Every boot group is up: children on disk are checked against the root.
    if let Some(cost) = cost {
        cost.set_state_groups(starter.health());
    }
    admin(Arc::new(
        crate::state_role::StateAdmin::new(NodeGroups::new(
            state.voters.clone(),
            Arc::clone(&link) as _,
            ClientSettings::default(),
        ))
        .with_max_groups(state.resolved.split.max_groups),
    ));
    starter.reconcile(reopened);
    // Written last: a crash before it leaves a first boot to repeat.
    if let Err(e) = mark(state) {
        stop_all(slot, &service, &out, &starter);
        return Err(fail("the state marker", &e));
    }
    // A group whose driver fails on a disk error starts again from its disk, once the boot is marked complete.
    if let Err(e) = starter.supervise(std::time::Duration::from_secs(1)) {
        stop_all(slot, &service, &out, &starter);
        return Err(fail("the state supervisor", &e));
    }
    // Leaders split a range that fills, when the setting says so.
    let splitter = if state.resolved.split.enabled {
        let names = state.voters.clone();
        let groups_over = NodeGroups::new(names, Arc::clone(&link) as _, ClientSettings::default());
        Some(
            Splitter::start(
                Arc::clone(groups),
                RangeStore::new(groups_over),
                state.resolved.split.clone(),
            )
            .map_err(|e| fail("the state splitter", &e))?,
        )
    } else {
        None
    };
    // Leaders of data groups bring them to the root's members.
    let members = if state.resolved.member.auto {
        Some(
            crate::state_role::MemberDriver::start(
                Arc::clone(groups),
                Arc::new(NodeGroups::new(
                    state.voters.clone(),
                    Arc::clone(&link) as _,
                    ClientSettings::default(),
                )),
                roots,
                state.me,
                state.resolved.member.clone(),
            )
            .map_err(|e| fail("the state member driver", &e))?,
        )
    } else {
        None
    };
    // The leader of the root group backs every group up, when asked to.
    let backup = match (&state.resolved.backup, backup_target(state, config)) {
        (b, Ok(Some(target))) if b.enabled => Some(
            crate::state_role::backup_on(
                groups,
                target,
                b,
                state.resolved.config.max_bytes,
                NodeGroups::new(
                    state.voters.clone(),
                    Arc::clone(&link) as _,
                    ClientSettings::default(),
                ),
            )
            .map_err(|e| fail("the state backup", &e))?,
        ),
        (_, Err(e)) => return Err(fail("the state backup store", &e)),
        _ => None,
    };
    let running = Running {
        service,
        out,
        starter,
        splitter,
        members,
        backup,
        // A stuck leader tells its group (ADR 0909 P8).
        watchdog: crate::state_role::Watchdog::start(Arc::clone(groups))
            .map_err(|e| fail("the state watchdog", &e))?,
    };
    let slot = Arc::clone(slot);
    // A guard that does nothing until the node stops: then the slot is
    // emptied first, so no call reaches a stopping driver.
    Renewal::spawn_closing(
        "state-role-close",
        Duration::from_secs(3600),
        || {},
        move || {
            running.watchdog.stop();
            if let Some(backup) = &running.backup {
                backup.stop();
            }
            slot.clear();
            if let Some(splitter) = &running.splitter {
                splitter.stop();
            }
            if let Some(members) = &running.members {
                members.stop();
            }
            running.starter.stop();
            running.service.stop();
            running.out.stop();
        },
    )
    .map_err(|e| fail("the state closer", &e))
}

/// Whether no replica has run in `state`'s directory: neither the marker a
/// run leaves nor a restore's is there.
pub(super) fn fresh(state: &StateConfig) -> bool {
    !marker_of(&state.dir).exists() && !crate::state_role::restored_marker(&state.dir).exists()
}

/// Stops what a failed boot started, so its directory is free again.
fn stop_all(
    slot: &Arc<ServiceSlot>,
    service: &Service,
    out: &ReplicaOutbound,
    starter: &ChildStarter,
) {
    slot.clear();
    starter.stop();
    service.stop();
    out.stop();
}

/// The directory, with the wiped-voter check (ADR 0904 T6): a marker beside
/// the directory, not in it, says this voter has run here; a directory
/// with no identity file (empty, gone, or only a lock file or a volume's
/// `lost+found`) while the marker stands is refused, because a voter that
/// forgot its log could vote twice in a term. The marker must live on a
/// filesystem as durable as the directory's volume.
fn open_dir(state: &StateConfig) -> std::io::Result<Arc<FsDisk>> {
    let marker = marker_of(&state.dir);
    if marker.exists() && !state.dir.join("identity").exists() {
        return Err(std::io::Error::other(format!(
            "{} was a replica's directory and holds no replica now: restore it, or remove {} to bring a new voter in by hand",
            state.dir.display(),
            marker.display()
        )));
    }
    std::fs::create_dir_all(&state.dir)?;
    FsDisk::open(&state.dir)
}

/// Records that this voter has run here.
fn mark(state: &StateConfig) -> std::io::Result<()> {
    crate::state_role::write_marker(&marker_of(&state.dir), state.me)
}

/// `<dir>.opened`, beside the directory.
fn marker_of(dir: &std::path::Path) -> std::path::PathBuf {
    crate::state_role::marker_of(dir)
}

/// A seed for the election jitter that differs between nodes.
fn seed(node_id: &str) -> u64 {
    node_id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_role::settings;

    fn state(dir: &std::path::Path) -> StateConfig {
        StateConfig {
            resolved: settings::read(&oss_types::settings::Empty).unwrap(),
            dir: dir.to_owned(),
            voters: vec![(1, "a".into())],
            me: 1,
            joiner: false,
        }
    }

    #[test]
    fn a_directory_that_lost_its_replica_after_it_was_used_is_refused() {
        let tmp = std::env::temp_dir().join(format!("oss-state-boot-{}", std::process::id()));
        std::fs::remove_dir_all(&tmp).ok();
        std::fs::create_dir_all(&tmp).unwrap();
        let dir = tmp.join("state");
        let s = state(&dir);
        // Before any use there is no marker, so anything goes.
        drop(open_dir(&s).unwrap());
        std::fs::write(dir.join("identity"), "x").unwrap();
        mark(&s).unwrap();
        drop(open_dir(&s).unwrap());
        // Wiped but for the lock file and a volume's lost+found.
        std::fs::remove_file(dir.join("identity")).unwrap();
        std::fs::create_dir_all(dir.join("lost+found")).unwrap();
        assert!(open_dir(&s).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(open_dir(&s).is_err());
        std::fs::remove_file(marker_of(&dir)).unwrap();
        assert!(open_dir(&s).is_ok());
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn seeds_differ_by_node() {
        assert_ne!(seed("a"), seed("b"));
    }
}
