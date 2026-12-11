//! Starting a child group on this node ([ADR 0906]): when a group applies a
//! split, each replica that is one of the child's cuts it into a new
//! directory beside the state directory and runs it as a group of its own.
//!
//! A replica only ever starts a child from its own cut. An empty replica
//! must not: with no log it could win an election and lose the cut.
//!
//! [ADR 0906]: ../../../../docs/adr/0906-the-state-role-splits-its-keys-into-ranges.md

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use oss_state::fsdisk::FsDisk;
use oss_state::host::{self, Host};
use oss_state::{Config, Kv, NodeId};

use super::groups::{GroupEntry, GroupSet};
use super::handlers::{Members, ServiceSlot};
use super::link::{Peer, ReplicaOutbound};
use super::service::{Service, ServiceSettings};

/// Told of a split by the group that applied it.
pub trait SplitSink: Send + Sync {
    /// Group `parent` applied a split: start `child` on `replicas` from `kv`.
    fn split(&self, parent: u64, child: u64, replicas: Vec<NodeId>, kv: Box<Kv>);
}

struct Running {
    service: Arc<Service>,
    out: Arc<ReplicaOutbound>,
    slot: Arc<ServiceSlot>,
}

/// What a child group's replica is made from.
pub struct ChildSettings {
    /// The state directory the root group runs in; children sit beside it.
    pub dir: PathBuf,
    /// This replica's voter id, the same in every group.
    pub me: NodeId,
    /// The node's own id, for the election jitter.
    pub node_id: String,
    /// The node each voter id runs on.
    pub names: Vec<(NodeId, String)>,
    /// The core's settings.
    pub config: Config,
    /// The host's settings.
    pub host: host::Settings,
    /// The driver's settings.
    pub service: ServiceSettings,
    /// How long a replica message may take on the wire.
    pub wire_timeout: Duration,
    /// Messages a peer's send lane holds.
    pub lane_cap: usize,
}

/// Starts and holds the child groups of a node.
pub struct ChildStarter {
    me: Weak<Self>,
    groups: Arc<GroupSet>,
    link: Arc<dyn Peer>,
    settings: ChildSettings,
    running: Mutex<Vec<Running>>,
    starting: Mutex<HashSet<u64>>,
    stopped: AtomicBool,
}

impl ChildStarter {
    /// A starter for `groups`, sending through `link`.
    #[must_use]
    pub fn new(groups: Arc<GroupSet>, link: Arc<dyn Peer>, settings: ChildSettings) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            groups,
            link,
            settings,
            running: Mutex::new(Vec::new()),
            starting: Mutex::new(HashSet::new()),
            stopped: AtomicBool::new(false),
        })
    }

    /// The directory of group `child`: `<dir>-g<child>`.
    #[must_use]
    pub fn dir_of(dir: &Path, child: u64) -> PathBuf {
        let mut name = dir.as_os_str().to_owned();
        name.push(format!("-g{child}"));
        name.into()
    }

    /// Starts every child whose directory holds a replica, after a restart.
    ///
    /// # Errors
    /// A directory could not be read or a child could not start.
    pub fn reopen(&self) -> std::io::Result<()> {
        let dir = &self.settings.dir;
        let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
            return Ok(());
        };
        let prefix = format!("{}-g", name.to_string_lossy());
        for entry in std::fs::read_dir(parent)? {
            let entry = entry?;
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = file
                .strip_prefix(&prefix)
                .and_then(|n| n.parse::<u64>().ok())
            else {
                continue;
            };
            // One child that cannot start (removed, damaged) must not keep
            // the node or its other groups from starting.
            let _ = self.start(id, &[], None);
        }
        Ok(())
    }

    /// Starts group `child`: from `cut` on a first start, from its own
    /// directory when it already holds a replica. A directory with a
    /// snapshot and no identity is an unfinished seed and is cleared first.
    ///
    /// # Errors
    /// The directory or a thread failed.
    pub fn start(&self, child: u64, replicas: &[NodeId], cut: Option<&Kv>) -> std::io::Result<()> {
        if self.groups.get(child).is_some() || self.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        // One start of a child at a time, whoever asks.
        if !self
            .starting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(child)
        {
            return Ok(());
        }
        let done = self.start_held(child, replicas, cut);
        self.starting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&child);
        done
    }

    fn start_held(&self, child: u64, replicas: &[NodeId], cut: Option<&Kv>) -> std::io::Result<()> {
        let s = &self.settings;
        let dir = Self::dir_of(&s.dir, child);
        if dir.exists() && !dir.join("identity").exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        let disk = FsDisk::open(&dir)?;
        if !dir.join("identity").exists() {
            // With nothing to start from there is nothing to do: a replica
            // never makes a child empty.
            let Some(kv) = cut else {
                return Ok(());
            };
            Host::seed(disk.as_ref(), s.me, replicas, kv)
                .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        }
        let mut cfg = s.config.clone();
        cfg.seed = fnv(&s.node_id, child);
        let host = Host::open(s.me, replicas.to_vec(), cfg, s.host.clone(), disk)
            .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        let voters: Vec<NodeId> = host.raft().members().voters.iter().copied().collect();
        let peers: Vec<(NodeId, String)> = s
            .names
            .iter()
            .filter(|(id, _)| *id != s.me && voters.contains(id))
            .cloned()
            .collect();
        let slot = Arc::new(ServiceSlot::default());
        let out = ReplicaOutbound::start(
            child,
            peers,
            Arc::clone(&self.link),
            s.wire_timeout,
            s.lane_cap,
            slot.learned(),
        )?;
        if let Some(me) = self.me.upgrade() {
            out.set_splits(me);
        }
        let service = Arc::new(Service::start(
            host,
            Arc::clone(&out) as _,
            s.service.clone(),
        )?);
        slot.set(Arc::clone(&service));
        let members = Members {
            group: child,
            voters: s
                .names
                .iter()
                .filter(|(id, _)| voters.contains(id))
                .cloned()
                .collect(),
            learned: slot.learned(),
        };
        self.groups.add(
            child,
            GroupEntry {
                members: Some(members),
                slot: Arc::clone(&slot),
            },
        );
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let late = self.stopped.load(Ordering::SeqCst);
        if late {
            // Stopped while this child started: nothing will stop it later.
            slot.clear();
            service.stop();
            out.stop();
        } else {
            running.push(Running { service, out, slot });
        }
        Ok(())
    }

    /// Stops every child.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let all = std::mem::take(&mut *self.running.lock().unwrap_or_else(PoisonError::into_inner));
        for r in all {
            r.slot.clear();
            r.service.stop();
            r.out.stop();
        }
    }
}

impl SplitSink for ChildStarter {
    fn split(&self, _parent: u64, child: u64, replicas: Vec<NodeId>, kv: Box<Kv>) {
        if !replicas.contains(&self.settings.me) || self.groups.get(child).is_some() {
            return;
        }
        let Some(me) = self.me.upgrade() else {
            return;
        };
        // The driver must not wait for a disk: the child starts on a thread
        // of its own.
        let _ = thread::Builder::new()
            .name(format!("state-child-{child}"))
            .spawn(move || {
                let _ = me.start(child, &replicas, Some(&kv));
            });
    }
}

fn fnv(node_id: &str, group: u64) -> u64 {
    node_id
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64 ^ group, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}
