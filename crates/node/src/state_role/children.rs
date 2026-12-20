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

mod sink;

/// Told of a split by the group that applied it.
pub trait SplitSink: Send + Sync {
    /// Group `parent` applied a split: start `child` on `replicas` from `kv`.
    fn split(&self, parent: u64, child: u64, replicas: Vec<NodeId>, kv: Box<Kv>);

    /// Group `parent` took its split back: drop `child`.
    fn split_cancelled(&self, parent: u64, child: u64);
}

pub(super) struct Running {
    pub(super) group: u64,
    pub(super) dir: PathBuf,
    pub(super) service: Arc<Service>,
    pub(super) out: Arc<ReplicaOutbound>,
    pub(super) slot: Arc<ServiceSlot>,
    // When this node started it.
    pub(super) started: std::time::Instant,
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
    /// The most groups this node holds; a joiner is refused past it.
    pub max_groups: usize,
}

/// Starts and holds the child groups of a node.
pub struct ChildStarter {
    pub(super) me: Weak<Self>,
    pub(super) groups: Arc<GroupSet>,
    link: Arc<dyn Peer>,
    pub(super) settings: ChildSettings,
    pub(super) running: Mutex<Vec<Running>>,
    pub(super) starting: Mutex<HashSet<u64>>,
    // Groups whose driver failed and that are not running: when to try
    // again, and the pause after that.
    pub(super) down: Mutex<std::collections::HashMap<u64, (PathBuf, std::time::Instant, Duration)>>,
    pub(super) health: Arc<super::Health>,
    pub(super) supervisor: Mutex<Option<thread::JoinHandle<()>>>,
    // Children dropped after a taken-back split: never joined again.
    pub(super) dropped: Mutex<HashSet<u64>>,
    // Children whose split this node was told of, with their replicas.
    pub(super) known: Mutex<std::collections::HashMap<u64, Vec<NodeId>>>,
    // Joins started and not yet finished.
    pub(super) joining: Mutex<HashSet<u64>>,
    // The pool node that introduced a group this node joins, when it is not
    // one of the configured nodes ([ADR 0909] P3): the joiner talks to it
    // until the group's own configuration names the rest.
    //
    // [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
    pub(super) introduced: Mutex<std::collections::HashMap<u64, (NodeId, String)>>,
    pub(super) stopped: AtomicBool,
    // What the root says of a group this node was not told of.
    pub(super) verify: super::reconcile::Verify,
}

impl ChildStarter {
    /// The health of the groups this starter supervises.
    #[must_use]
    pub fn health(&self) -> Arc<super::Health> {
        Arc::clone(&self.health)
    }

    /// A starter for `groups`, sending through `link`.
    #[must_use]
    pub fn new(groups: Arc<GroupSet>, link: Arc<dyn Peer>, settings: ChildSettings) -> Arc<Self> {
        let health = Arc::new(super::Health::watching(&groups));
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            groups,
            link,
            settings,
            running: Mutex::new(Vec::new()),
            starting: Mutex::new(HashSet::new()),
            down: Mutex::new(std::collections::HashMap::new()),
            health,
            supervisor: Mutex::new(None),
            dropped: Mutex::new(HashSet::new()),
            known: Mutex::new(std::collections::HashMap::new()),
            joining: Mutex::new(HashSet::new()),
            introduced: Mutex::new(std::collections::HashMap::new()),
            stopped: AtomicBool::new(false),
            verify: super::reconcile::Verify::default(),
        })
    }

    /// The directory of group `child`: `<dir>-g<child>`.
    #[must_use]
    pub fn dir_of(dir: &Path, child: u64) -> PathBuf {
        let mut name = dir.as_os_str().to_owned();
        name.push(format!("-g{child}"));
        name.into()
    }

    /// Starts every child whose directory holds a replica, after a restart,
    /// and returns their ids for [`Self::reconcile`], which the caller runs
    /// once every boot group is up.
    ///
    /// # Errors
    /// A directory could not be read or a child could not start.
    pub fn reopen(&self) -> std::io::Result<Vec<u64>> {
        let dir = &self.settings.dir;
        let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
            return Ok(Vec::new());
        };
        let prefix = format!("{}-g", name.to_string_lossy());
        let mut reopened = Vec::new();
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
            if self.start(id, &[], None).is_ok() {
                reopened.push(id);
            }
        }
        Ok(reopened)
    }

    /// Starts group `child`: from `cut` on a first start, from its own
    /// directory when it already holds a replica. A directory with a
    /// snapshot and no identity is an unfinished seed and is cleared first.
    ///
    /// # Errors
    /// The directory or a thread failed.
    pub fn start(&self, child: u64, replicas: &[NodeId], cut: Option<&Kv>) -> std::io::Result<()> {
        self.start_as(child, replicas, cut, false)
    }

    // `join`: with no cut and no directory, start empty as a joiner, which
    // never elects and takes its configuration and data from the leader.
    pub(super) fn start_as(
        &self,
        child: u64,
        replicas: &[NodeId],
        cut: Option<&Kv>,
        join: bool,
    ) -> std::io::Result<()> {
        if self.groups.get(child).is_some()
            || self.stopped.load(Ordering::SeqCst)
            || self.is_dropped(child)
        {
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
        let done = self.start_held(child, replicas, cut, join);
        self.starting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&child);
        done
    }

    fn start_held(
        &self,
        child: u64,
        replicas: &[NodeId],
        cut: Option<&Kv>,
        join: bool,
    ) -> std::io::Result<()> {
        let dir = Self::dir_of(&self.settings.dir, child);
        self.start_in(&dir, child, replicas, cut, join)
    }

    // [`Self::start_held`] in `dir`, which the root group does not take from
    // the child naming.
    pub(super) fn start_in(
        &self,
        dir: &Path,
        child: u64,
        replicas: &[NodeId],
        cut: Option<&Kv>,
        join: bool,
    ) -> std::io::Result<()> {
        let s = &self.settings;
        let marker = marker_of(dir);
        // A replica that ran here and lost its directory could vote twice
        // in a term it already voted in: never started again under its id.
        if marker.exists() && !dir.join("identity").exists() {
            return Err(std::io::Error::other(format!(
                "group {child} ran here and its directory is gone: remove {} to bring a new voter in by hand",
                marker.display()
            )));
        }
        if dir.exists() && !dir.join("identity").exists() {
            std::fs::remove_dir_all(dir)?;
        }
        std::fs::create_dir_all(dir)?;
        let disk = FsDisk::open(dir)?;
        if !dir.join("identity").exists() {
            // With nothing to start from there is nothing to do: a replica
            // never makes a child empty.
            match cut {
                Some(kv) => {
                    Host::seed(disk.as_ref(), s.me, replicas, kv)
                        .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
                    // The identity exists now: from here a wiped directory
                    // is refused, whatever happens before the host opens.
                    write_marker(&marker, s.me)?;
                }
                None if join => {}
                None => return Ok(()),
            }
        }
        let mut cfg = s.config.clone();
        cfg.seed = fnv(&s.node_id, child);
        if child == oss_state::ranges::ROOT {
            // The root never goes quiet: every node reads it every few seconds.
            cfg.quiesce_ticks = 0;
        }
        let (disk, clock) = super::watched(disk);
        let host = Host::open(s.me, replicas.to_vec(), cfg, s.host.clone(), disk)
            .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        write_marker(&marker, s.me)?;
        let mut names = s.names.clone();
        let introduced = self
            .introduced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&child);
        if let Some(pair) = introduced
            && !names.iter().any(|(id, n)| *id == pair.0 || *n == pair.1)
        {
            // ALLOC: one name beside the configured ones.
            names.push(pair);
        }
        let mut voters: Vec<NodeId> = host.raft().members().voters.iter().copied().collect();
        if voters.is_empty() {
            // A joiner does not know the group yet: it talks to every node
            // that may hold it, and the group's own list takes over.
            voters = names.iter().map(|(id, _)| *id).collect();
        }
        let peers: Vec<(NodeId, String)> = names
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
        let service = Arc::new(
            Service::start(
                host,
                Arc::clone(&out) as _,
                ServiceSettings {
                    disk_clock: Some(clock),
                    ..s.service.clone()
                },
            )
            .inspect_err(|_| {
                out.stop();
            })?,
        );
        slot.set(Arc::clone(&service));
        let members = Members {
            group: child,
            voters: names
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
            running.push(Running {
                group: child,
                dir: dir.to_path_buf(),
                service,
                out,
                slot,
                started: std::time::Instant::now(),
            });
        }
        Ok(())
    }

    /// Starts group `id` at this node's first boot: from the voter list with
    /// nothing in it (the one place a replica starts empty, because no one
    /// has written to the group yet), and from its own directory ever after.
    ///
    /// # Errors
    /// The replica ran here and its directory is gone, an earlier layout ran
    /// here without this group, or the directory failed.
    pub fn start_first(&self, id: u64, voters: &[NodeId], first_boot: bool) -> std::io::Result<()> {
        let dir = Self::dir_of(&self.settings.dir, id);
        if dir.join("identity").exists() {
            return self.start(id, &[], None);
        }
        if marker_of(&dir).exists() || !first_boot {
            return Err(std::io::Error::other(format!(
                "group {id} has no replica here but the node has run before: wipe the state directories, or remove {} to bring a new voter in by hand",
                marker_of(&dir).display()
            )));
        }
        let empty = Kv::new(self.settings.config.max_bytes);
        self.start(id, voters, Some(&empty))
    }

    /// Stops `child`, forgets it and deletes its directory: its split was
    /// taken back, so it never served and holds nothing a client wrote.
    pub fn drop_child(&self, child: u64) {
        self.drop_group(child, false);
    }

    /// [`Self::drop_child`]; with `keep_marker` the id stays refused after
    /// the directory goes (a drop this replica worked out for itself).
    pub(super) fn drop_group(&self, child: u64, keep_marker: bool) {
        self.dropped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(child);
        // No start of this child runs while it is taken apart: claim it,
        // waiting out one that is under way.
        let until = std::time::Instant::now()
            .checked_add(Duration::from_secs(10))
            .unwrap_or_else(std::time::Instant::now);
        while !self
            .starting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(child)
        {
            if std::time::Instant::now() > until {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let gone = {
            let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            running
                .iter()
                .position(|r| r.slot.get().is_some() && self.groups.has_slot(child, &r.slot))
                .map(|i| running.remove(i))
        };
        self.groups.remove(child);
        if let Some(r) = gone {
            r.slot.clear();
            r.service.stop();
            r.out.stop();
        }
        // A dropped group is not down: nothing will open it again.
        self.down
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&child);
        self.health.forget(child);
        let dir = Self::dir_of(&self.settings.dir, child);
        let _ = std::fs::remove_dir_all(&dir);
        if !keep_marker {
            let _ = std::fs::remove_file(marker_of(&dir));
        }
        self.starting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&child);
    }

    pub(super) fn is_dropped(&self, child: u64) -> bool {
        self.dropped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&child)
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
        let handle = self
            .supervisor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(h) = handle
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
    }
}

fn fnv(node_id: &str, group: u64) -> u64 {
    node_id
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64 ^ group, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// `<dir>.opened`, beside the directory: this voter has run in `dir`.
pub fn marker_of(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(".opened");
    name.into()
}

/// Writes `marker` once the replica opened (so its identity file exists),
/// synced, and its directory synced.
///
/// # Errors
/// The file could not be written.
pub fn write_marker(marker: &Path, me: NodeId) -> std::io::Result<()> {
    if marker.exists() {
        return Ok(());
    }
    let file = std::fs::File::create(marker)?;
    std::io::Write::write_all(&mut &file, format!("voter {me}\n").as_bytes())?;
    file.sync_all()?;
    match marker.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => std::fs::File::open(parent)?.sync_all(),
        _ => Ok(()),
    }
}
