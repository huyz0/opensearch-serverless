//! Backups of the state role's groups ([ADR 0910]): the node leading the
//! root group exports each group it holds, asks each other group's leader
//! to export and upload its own ([ADR 0909] P7), checks that the snapshots tile
//! the key space, uploads the ones that changed and writes a set naming
//! them. A round with no change makes no request.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
//! [ADR 0910]: ../../../../docs/adr/0910-the-state-role-backs-up-its-groups-to-an-object-store.md

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use oss_blob::{CreateOutcome, SliceSource};
use oss_state::backup::{self as sets, Entry, Manifest};
use oss_state::host::Export;
use oss_state::ranges::ROOT;

use super::GroupSet;

mod holder;
mod remote;
mod target;
mod upload;
mod wire;
pub use holder::{BackupHandler, Exporter, ExporterSlot};
pub use remote::Remote;
pub use target::Target;

/// Bytes read from a snapshot file, or into a download, at a time.
pub(super) const CHUNK: usize = 1 << 20;
/// Sets past the pointer looked for when a runner starts.
const PROBE: usize = 16;
/// How long a group may take to write its snapshot for a round.
const EXPORT_WAIT: Duration = Duration::from_secs(300);

/// What one round did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Round {
    /// This node does not lead the root group.
    NotLeader,
    /// No group changed since the last set: nothing was written.
    Unchanged,
    /// Set `seq` was written.
    Written(u64),
    /// The snapshots did not make a set (a split in progress, a group this
    /// node does not hold, another runner's set): tried again next round.
    Retry(String),
}

/// One node's backups: the sets it knows of and how to make the next.
pub struct Runner {
    groups: Arc<GroupSet>,
    target: Target,
    keep: usize,
    max_bytes: usize,
    // The kept sets, oldest first, read when this node first leads; `None`
    // until then, and again after it stops leading or another runner wrote.
    kept: Option<VecDeque<Manifest>>,
    // The newest set number seen.
    seq: u64,
    // Exports of the groups this node does not hold.
    remote: Option<Remote>,
    // Set when the backup stops: a round waiting on remote exports ends.
    halt: Arc<std::sync::atomic::AtomicBool>,
}

impl Runner {
    /// A runner over this node's `groups`, backing up to `target`, keeping
    /// `keep` sets; `max_bytes` is a group's byte cap.
    #[must_use]
    pub fn new(groups: Arc<GroupSet>, target: Target, keep: usize, max_bytes: usize) -> Self {
        Self {
            groups,
            target,
            keep: keep.max(1),
            max_bytes,
            kept: None,
            seq: 0,
            remote: None,
            halt: Arc::default(),
        }
    }

    /// The runner, asking each group it does not hold of its own leader.
    #[must_use]
    pub fn with_remote(mut self, remote: Remote) -> Self {
        self.remote = Some(remote);
        self
    }

    /// Runs one round.
    ///
    /// # Errors
    /// The store or a replica failed; the next round starts again.
    pub fn round(&mut self) -> Result<Round, String> {
        if !self.leads() {
            self.kept = None;
            return Ok(Round::NotLeader);
        }
        if self.kept.is_none() {
            self.load_kept()?;
        }
        let prev = self.kept.as_ref().and_then(|k| k.back()).cloned();
        let far = match self.export_remote(prev.as_ref()) {
            Ok(f) => f,
            Err(why) => return Ok(Round::Retry(why)),
        };
        let exports = match self.export_all() {
            Ok(e) => e,
            Err(why) => return Ok(Round::Retry(why)),
        };
        let root = exports
            .get(&ROOT)
            .ok_or_else(|| "the root group gave no snapshot".to_owned())?;
        let root_kv = oss_state::snapshot::load_file(root.file.as_ref(), self.max_bytes, 0)
            .ok_or_else(|| "the root snapshot does not read back".to_owned())?;
        let map = sets::root_map(&root_kv.kv);
        let ranges: BTreeMap<u64, _> = exports
            .iter()
            .filter(|(g, _)| **g != ROOT)
            .map(|(g, e)| (*g, e.range.clone()))
            .chain(far.iter().map(|(g, got)| (*g, got.range.clone())))
            .collect();
        let unnamed = match sets::tiles(&map, self.groups.first_range(), &ranges) {
            Ok(u) => u,
            Err(gap) => return Ok(Round::Retry(format!("{gap:?}"))),
        };
        let mut entries = BTreeMap::new();
        let mut changed = prev.is_none();
        let before_of = |group: u64| {
            prev.as_ref()
                .and_then(|p| p.groups.iter().find(|e| e.group == group))
        };
        for (group, got) in &far {
            if unnamed.contains(group) {
                continue;
            }
            let entry = match (&got.entry, before_of(*group)) {
                (None, Some(before)) => before.clone(),
                (Some(e), before) if before.is_none_or(|b| b.index <= e.index) => {
                    changed = true;
                    e.clone()
                }
                _ => {
                    return Ok(Round::Retry(format!(
                        "group {group} is behind the last set"
                    )));
                }
            };
            entries.insert(*group, entry);
        }
        for (group, export) in &exports {
            if unnamed.contains(group) {
                continue;
            }
            let key = sets::object_key(*group, &export.meta);
            let before = before_of(*group);
            if before.is_some_and(|e| e.index > export.meta.index) {
                // This replica is behind the set before (a follower that
                // lags its leader): a set never goes back in time, and an
                // older entry's bounds were not checked against this map.
                return Ok(Round::Retry(format!(
                    "group {group} is behind the last set"
                )));
            }
            if let Some(e) = before.filter(|e| e.key == key) {
                entries.insert(*group, e.clone());
                continue;
            }
            changed = true;
            entries.insert(*group, upload::upload(&self.target, *group, key, export)?);
        }
        let same_groups = prev
            .as_ref()
            .is_some_and(|p| p.groups.len() == entries.len());
        if !changed && same_groups {
            return Ok(Round::Unchanged);
        }
        // Exports can take minutes: a node that stopped leading meanwhile
        // leaves the set to the new leader.
        if !self.leads() {
            self.kept = None;
            return Ok(Round::NotLeader);
        }
        self.write_set(entries.into_values().collect())
    }

    // The snapshots of the groups the root map names (the first range
    // when it names none) that this node does not hold, each from its own
    // leader; none without remote exports.
    fn export_remote(&self, prev: Option<&Manifest>) -> Result<BTreeMap<u64, remote::Got>, String> {
        let Some(remote) = self.remote.as_ref() else {
            return Ok(BTreeMap::new());
        };
        let service = self
            .groups
            .get(ROOT)
            .and_then(|e| e.slot.get())
            .ok_or_else(|| "the root group is not running here".to_owned())?;
        // The map as of now: a group it gains before the root's own export
        // at the end of the round is a gap, and the round is tried again.
        let root = service.export(EXPORT_WAIT)?;
        let kv = oss_state::snapshot::load_file(root.file.as_ref(), self.max_bytes, 0)
            .ok_or_else(|| "the root snapshot does not read back".to_owned())?;
        let held = self.held();
        let mut far: Vec<u64> = sets::named(&sets::root_map(&kv.kv), self.groups.first_range())
            .into_iter()
            .filter(|g| *g != ROOT && !held.contains(g))
            .collect();
        far.sort_unstable();
        far.dedup();
        let want: Vec<(u64, Option<&Entry>)> = far
            .iter()
            .map(|g| {
                (
                    *g,
                    prev.and_then(|p| p.groups.iter().find(|e| e.group == *g)),
                )
            })
            .collect();
        remote.collect(&want, &self.halt)
    }

    fn leads(&self) -> bool {
        self.groups
            .get(ROOT)
            .and_then(|e| e.slot.get())
            .is_some_and(|s| s.status().leader)
    }

    // The groups exported here: all this node holds without remote
    // exports; with them only those it leads (a follower may lag the last
    // set), the rest asked of their leaders.
    fn held(&self) -> Vec<u64> {
        let mut ids = self.groups.ids();
        let remote = self.remote.is_some();
        ids.retain(|g| {
            let service = self.groups.get(*g).and_then(|e| e.slot.get());
            service.is_some_and(|s| {
                !s.failed() && !s.removed() && (!remote || *g == ROOT || s.status().leader)
            })
        });
        ids
    }

    // Every held group's snapshot, data groups first and the root last.
    fn export_all(&self) -> Result<BTreeMap<u64, Export>, String> {
        let mut ids = self.held();
        ids.sort_unstable_by_key(|g| (*g == ROOT, *g));
        let mut out = BTreeMap::new();
        for group in ids {
            let service = self
                .groups
                .get(group)
                .and_then(|e| e.slot.get())
                .ok_or_else(|| format!("group {group} is not running here"))?;
            let export = service
                .export(EXPORT_WAIT)
                .map_err(|e| format!("group {group}: {e}"))?;
            out.insert(group, export);
        }
        Ok(out)
    }

    fn write_set(&mut self, groups: Vec<Entry>) -> Result<Round, String> {
        let seq = self.seq.saturating_add(1);
        let manifest = Manifest { seq, groups };
        let bytes = manifest.encode();
        let mut buf = vec![0; 64 << 10];
        let made = self
            .target
            .store
            .create_if_absent(
                &self.target.key(&sets::set_key(seq)),
                &mut SliceSource::new(&bytes),
                &mut buf,
            )
            .map_err(|e| format!("writing set {seq}: {e}"))?;
        if made != CreateOutcome::Created {
            // Another runner (a leader before this one) took the number:
            // the sets are read again, past the pointer, next round.
            self.seq = seq;
            self.kept = None;
            return Ok(Round::Retry(format!(
                "set {seq} was written by another runner"
            )));
        }
        self.seq = seq;
        let text = format!("{seq}\n");
        self.target
            .store
            .put(
                &self.target.key(sets::LATEST_KEY),
                &mut SliceSource::new(text.as_bytes()),
                &mut buf,
            )
            .map_err(|e| format!("writing the latest pointer: {e}"))?;
        let kept = self.kept.get_or_insert_with(VecDeque::new);
        kept.push_back(manifest);
        // Another runner that wrote after this one may name what this one
        // would delete: prune only while this set is still the newest.
        if self.target.latest()? == seq {
            self.prune()?;
        }
        Ok(Round::Written(seq))
    }

    // Deletes the oldest sets past `keep`, and every snapshot only they name.
    fn prune(&mut self) -> Result<(), String> {
        let Some(kept) = self.kept.as_mut() else {
            return Ok(());
        };
        while kept.len() > self.keep {
            let Some(old) = kept.pop_front() else { break };
            let named: BTreeSet<&str> = kept
                .iter()
                .flat_map(|m| m.groups.iter().map(|e| e.key.as_str()))
                .collect();
            let mut doomed: Vec<String> = old
                .groups
                .iter()
                .filter(|e| !named.contains(e.key.as_str()))
                .map(|e| self.target.key(&e.key))
                .collect();
            doomed.push(self.target.key(&sets::set_key(old.seq)));
            let keys: Vec<&str> = doomed.iter().map(String::as_str).collect();
            self.target
                .store
                .delete_many(&keys)
                .map_err(|e| format!("deleting set {}: {e}", old.seq))?;
        }
        Ok(())
    }

    // The kept sets as the store holds them: the pointer, then up to `keep`
    // sets back from it, one GET each.
    fn load_kept(&mut self) -> Result<(), String> {
        let mut latest = self.target.latest()?;
        // A runner that stopped between its set and the pointer left the
        // pointer behind: the sets past it are found one GET each.
        for _ in 0..PROBE {
            if self.target.set(latest.saturating_add(1))?.is_none() {
                break;
            }
            latest = latest.saturating_add(1);
        }
        let from = latest
            .saturating_sub(u64::try_from(self.keep).unwrap_or(u64::MAX))
            .saturating_add(1)
            .max(1);
        let mut kept = VecDeque::new();
        for seq in from..=latest {
            if let Some(m) = self.target.set(seq)? {
                kept.push_back(m);
            }
        }
        self.seq = latest;
        self.kept = Some(kept);
        Ok(())
    }
}

/// Starts this node's backup: the runner, which writes sets while this node
/// leads the root group and asks each group it does not hold of that
/// group's own leader through `over`, and the exporter answering such asks
/// for the groups this node leads.
///
/// # Errors
/// A thread could not be spawned.
pub fn backup_on(
    groups: &Arc<GroupSet>,
    target: Target,
    config: &super::settings::backup::BackupConfig,
    max_bytes: usize,
    over: super::NodeGroups,
) -> std::io::Result<Backup> {
    let fingerprint = config.target.as_ref().map_or(0, Target::fingerprint);
    let exporter = Exporter::start(
        Arc::clone(groups),
        target.clone(),
        fingerprint,
        config.interval.checked_div(2).unwrap_or_default(),
    )?;
    let runner = Runner::new(Arc::clone(groups), target, config.keep, max_bytes)
        .with_remote(Remote::new(Arc::new(over), fingerprint));
    Ok(Backup::start(runner, config.interval)?.serving(exporter, groups.exporter()))
}

/// The byte form of an ask to export `group` to the target `print` names.
#[cfg(test)]
pub(super) fn wire_ask(group: u64, print: u64) -> Vec<u8> {
    wire::Ask {
        group,
        have_index: 0,
        have_key: String::new(),
        target: print,
    }
    .encode()
}

/// A thread running a [`Runner`] every interval.
pub struct Backup {
    stop: Arc<(Mutex<bool>, Condvar)>,
    // Ends a round waiting on remote exports.
    halt: Arc<std::sync::atomic::AtomicBool>,
    // The exporter answering other nodes' asks, and where it sits.
    exporter: Option<(Arc<Exporter>, Arc<ExporterSlot>)>,
    last: Arc<Mutex<Option<Result<Round, String>>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Backup {
    /// Starts `runner` every `every`.
    ///
    /// # Errors
    /// The thread could not be spawned.
    pub fn start(mut runner: Runner, every: Duration) -> std::io::Result<Self> {
        let halt = Arc::clone(&runner.halt);
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let last = Arc::new(Mutex::new(None));
        let (s, l) = (Arc::clone(&stop), Arc::clone(&last));
        let join = thread::Builder::new()
            .name("state-backup".to_owned())
            .spawn(move || {
                loop {
                    {
                        let (lock, cv) = &*s;
                        let held = lock.lock().unwrap_or_else(PoisonError::into_inner);
                        let (held, _) = cv
                            .wait_timeout_while(held, every, |stopped| !*stopped)
                            .unwrap_or_else(PoisonError::into_inner);
                        if *held {
                            break;
                        }
                    }
                    let outcome = runner.round();
                    if let Err(why) = &outcome {
                        oss_obs::warn!("state backup round failed", why = why);
                    }
                    *l.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
                }
            })?;
        Ok(Self {
            stop,
            halt,
            exporter: None,
            last,
            join: Mutex::new(Some(join)),
        })
    }

    /// The backup, with `exporter` answering the root leader's asks for
    /// the groups this node leads from `slot` until it stops.
    #[must_use]
    pub fn serving(mut self, exporter: Arc<Exporter>, slot: Arc<ExporterSlot>) -> Self {
        *slot.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&exporter));
        self.exporter = Some((exporter, slot));
        self
    }

    /// What the last round did, if one ran.
    #[must_use]
    pub fn last(&self) -> Option<Result<Round, String>> {
        self.last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stops the thread and waits for it (a round in progress finishes).
    pub fn stop(&self) {
        self.halt.store(true, std::sync::atomic::Ordering::Release);
        if let Some((exporter, slot)) = &self.exporter {
            slot.write().unwrap_or_else(PoisonError::into_inner).take();
            exporter.stop();
        }
        let (lock, cv) = &*self.stop;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        cv.notify_all();
        let join = self
            .join
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(j) = join {
            let _ = j.join();
        }
    }
}

impl Drop for Backup {
    fn drop(&mut self) {
        self.stop();
    }
}
