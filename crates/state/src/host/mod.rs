//! A replica running against a real [`Disk`] ([ADR 0904]): the core, its
//! log and its snapshots, driven one input at a time. Writes are grouped:
//! everything an input asks to persist is written, then synced once, then
//! the core is told, so the votes and replies it held back go out.
//!
//! Any disk failure is final for the host: it refuses every later input
//! and the caller restarts the replica from its disk.
//!
//! [ADR 0904]: ../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

mod export;
mod restore;

use std::io;
use std::sync::Arc;

pub use export::Export;
pub use restore::{RestoreError, Start, restore};

use crate::command::{NodeId, Reply};
use crate::disk::Disk;
use crate::raft::{Action, Config, Input, Msg, Raft};
use crate::snapshot::{self, Meta};
use crate::wal::{Wal, WalError};

/// What the caller must do with the result of an input.
#[derive(Debug)]
pub enum Out {
    /// Send a message to a peer.
    Send {
        /// The peer.
        to: NodeId,
        /// The message.
        msg: Msg,
    },
    /// The group's configuration changed: its peers to start or stop.
    Members(crate::members::Members),
    /// This replica applied its own removal and has stopped; its directory
    /// is marked and is not opened again.
    Removed,
    /// A split this replica applied: the group's keys from `at` up were cut
    /// into `kv`, the start of group `child`, whose replicas are `replicas`.
    /// Announced once per pending split and again after a restart, so the
    /// receiver must take a repeat as the same split.
    Split {
        /// The new group's id.
        child: u64,
        /// The voters that run it.
        replicas: Vec<NodeId>,
        /// What the child starts with.
        kv: Box<crate::kv::Kv>,
    },
    /// The split announced for `child` was taken back: the replica holding
    /// it drops it. Sent once, only by a process that announced the split.
    SplitCancelled {
        /// The child that never served.
        child: u64,
    },
    /// Answer a client request.
    Reply {
        /// The request's id.
        req: u64,
        /// The answer.
        reply: Reply,
    },
}

/// Why a host stopped.
#[derive(Debug)]
pub enum HostError {
    /// The disk failed; restart from it.
    Io(io::Error),
    /// The disk holds something that does not fit together.
    Corrupt(String),
}

impl From<WalError> for HostError {
    fn from(e: WalError) -> Self {
        match e {
            WalError::Io(e) => Self::Io(e),
            WalError::Corrupt(why) => Self::Corrupt(why.to_string()),
        }
    }
}

impl From<io::Error> for HostError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<RestoreError> for HostError {
    fn from(e: RestoreError) -> Self {
        match e {
            RestoreError::Io(e) => Self::Io(e),
            RestoreError::Finding(why) => Self::Corrupt(why),
        }
    }
}

/// How a host treats its disk.
#[derive(Clone, Debug)]
pub struct Settings {
    /// A snapshot is taken when this many entries were applied since the
    /// last (0 for never).
    pub snapshot_every: u64,
    /// Bytes of a snapshot file sent in one message.
    pub snapshot_chunk: usize,
    /// Bytes a log segment grows to.
    pub segment_bytes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            snapshot_every: 100_000,
            snapshot_chunk: 1 << 20,
            segment_bytes: crate::wal::SEGMENT_BYTES,
        }
    }
}

/// One replica and its disk.
pub struct Host {
    raft: Raft,
    disk: Arc<dyn Disk>,
    wal: Wal,
    settings: Settings,
    max_bytes: usize,
    failed: bool,
    cut_at: u64,
    announced: u64,
    announced_at: String,
}

impl Host {
    /// Starts a replica from `disk`.
    ///
    /// # Errors
    /// The disk failed or holds something that does not fit together.
    pub fn open(
        id: NodeId,
        voters: Vec<NodeId>,
        cfg: Config,
        settings: Settings,
        disk: Arc<dyn Disk>,
    ) -> Result<Self, HostError> {
        let voters = check_identity(disk.as_ref(), id, &voters)?;
        let mut settings = settings;
        settings.snapshot_chunk = settings.snapshot_chunk.clamp(1, crate::wire::MAX_WIRE / 2);
        let (mut wal, recovered) = Wal::open_with(disk.clone(), settings.segment_bytes)?;
        write_identity(disk.as_ref(), id, &voters)?;
        let max_bytes = cfg.max_bytes;
        let begin = Start {
            id,
            voters,
            cfg,
            trust_torn: false,
            known_state: &|_| None,
        };
        let raft = restore(disk.as_ref(), &mut wal, begin, recovered)?;
        Ok(Self {
            raft,
            disk,
            wal,
            settings,
            max_bytes,
            failed: false,
            cut_at: 0,
            announced: 0,
            announced_at: String::new(),
        })
    }

    /// Writes the first snapshot of a child group (index 1, term 1) holding
    /// `kv` and then the identity of replica `id` into an unused `disk`, so
    /// that [`Host::open`] on it with the same `voters` starts from the cut.
    /// A directory with a snapshot and no identity is a seed that did not
    /// finish: the caller clears it and seeds again. An empty replica must never start
    /// a child on its own: with no log it could win an election and lose
    /// the cut.
    ///
    /// # Errors
    /// The disk failed, or `voters` are not a configuration a group can hold
    /// (a seed that could not be read back would start empty).
    pub fn seed(
        disk: &dyn Disk,
        id: NodeId,
        voters: &[NodeId],
        kv: &crate::kv::Kv,
    ) -> Result<(), HostError> {
        let members = crate::members::Members::bootstrap(voters);
        if voters.is_empty() || !members.check() {
            return Err(HostError::Corrupt(
                "a seed needs one to seven distinct voters".into(),
            ));
        }
        let meta = Meta {
            index: 1,
            term: 1,
            digest: 0,
            members,
        };
        snapshot::write(disk, meta, kv, true)?;
        write_identity(disk, id, voters)?;
        Ok(disk.sync_dir()?)
    }

    /// The replica, for reading its state.
    pub fn raft(&self) -> &Raft {
        &self.raft
    }

    /// Performs `input` and everything it leads to, and returns what to
    /// send and answer.
    ///
    /// # Errors
    /// The disk failed or is corrupt; the host is finished.
    pub fn input(&mut self, input: Input) -> Result<Vec<Out>, HostError> {
        self.batch(vec![input])
    }

    /// Performs every input in order, then syncs once for all the writes
    /// they asked for (group commit), then lets the core go on.
    ///
    /// # Errors
    /// The disk failed or is corrupt; the host is finished.
    pub fn batch(&mut self, inputs: Vec<Input>) -> Result<Vec<Out>, HostError> {
        if self.failed {
            return Err(HostError::Io(io::Error::other("the host failed earlier")));
        }
        let done = self.run(inputs);
        if done.is_err() {
            self.failed = true;
        }
        done
    }

    fn run(&mut self, inputs: Vec<Input>) -> Result<Vec<Out>, HostError> {
        let mut out = Vec::new();
        let mut round = inputs;
        while !round.is_empty() {
            let mut next = Vec::new();
            let mut last_seq = None;
            for input in round {
                for action in self.raft.step(input) {
                    match action {
                        Action::Send { to, msg } => out.push(Out::Send { to, msg }),
                        Action::Respond { req, reply } => out.push(Out::Reply { req, reply }),
                        Action::Members(m) => out.push(Out::Members(m)),
                        Action::Removed => {
                            let file = self.disk.open(RETIRED, true)?;
                            file.append(b"removed\n")?;
                            file.sync()?;
                            self.disk.sync_dir()?;
                            out.push(Out::Removed);
                        }
                        Action::ReadSnapshot {
                            to,
                            term,
                            index,
                            snap_term,
                            offset,
                        } => {
                            if let Ok((data, done)) = snapshot::read_chunk(
                                self.disk.as_ref(),
                                index,
                                offset,
                                self.settings.snapshot_chunk,
                            ) {
                                let msg = Msg::SnapChunk {
                                    term,
                                    index,
                                    snap_term,
                                    offset,
                                    data,
                                    done,
                                };
                                out.push(Out::Send { to, msg });
                            }
                        }
                        Action::Persist(p) => {
                            if let Some(w) = &p.snapshot {
                                snapshot::write_chunk(
                                    self.disk.as_ref(),
                                    w.index,
                                    w.offset,
                                    &w.data,
                                )?;
                            }
                            self.wal.write(&p)?;
                            last_seq = Some(p.seq);
                            if let Some(w) = p.snapshot.filter(|w| w.done) {
                                next.push(self.finish_install(w.index)?);
                            }
                        }
                    }
                }
            }
            if let Some(seq) = last_seq {
                self.wal.sync()?;
                next.push(Input::Synced { seq });
            }
            round = next;
        }
        self.maybe_snapshot()?;
        self.announce_split(&mut out);
        Ok(out)
    }

    // A pending split whose cut this replica can make is announced once.
    fn announce_split(&mut self, out: &mut Vec<Out>) {
        let kv = self.raft.kv();
        let pending = kv.range().pending.as_ref();
        if self.announced != 0 && pending.is_none_or(|p| p.child != self.announced) {
            // The announced split ended; one that left this range's end
            // beyond its split key was taken back.
            let cancelled = kv
                .range()
                .end
                .as_deref()
                .is_none_or(|e| e > self.announced_at.as_str());
            if cancelled {
                out.push(Out::SplitCancelled {
                    child: self.announced,
                });
            }
            self.announced = 0;
        }
        let Some(p) = pending else {
            return;
        };
        if p.child == self.announced {
            return;
        }
        if let Some(cut) = kv.cut_child() {
            out.push(Out::Split {
                child: p.child,
                replicas: p.replicas.clone(),
                kv: Box::new(cut),
            });
            self.announced = p.child;
            self.announced_at.clone_from(&p.at);
        }
    }

    // The last piece arrived: load the file, or have the leader start over.
    fn finish_install(&mut self, index: u64) -> Result<Input, HostError> {
        let Some(l) = snapshot::finish(self.disk.as_ref(), index, self.max_bytes)? else {
            return Ok(Input::InstallFailed { index });
        };
        Ok(Input::Installed {
            index: l.meta.index,
            term: l.meta.term,
            digest: l.meta.digest,
            kv: l.kv,
            members: l.meta.members,
        })
    }

    fn maybe_snapshot(&mut self) -> Result<(), HostError> {
        let every = self.settings.snapshot_every;
        let (index, term, digest, members) = self.raft.snapshot_point();
        // After an install the file for its index is already on disk.
        let covered = self.raft.snapshot_index();
        if covered > self.cut_at {
            self.wal.compact_to(covered)?;
            snapshot::prune(self.disk.as_ref(), covered)?;
            self.cut_at = covered;
        }
        if every == 0 || index < covered.saturating_add(every) {
            return Ok(());
        }
        let meta = Meta {
            index,
            term,
            digest,
            members,
        };
        snapshot::write(self.disk.as_ref(), meta, self.raft.kv(), true)?;
        self.raft.compact(index);
        self.wal.compact_to(index)?;
        snapshot::prune(self.disk.as_ref(), index)?;
        self.cut_at = index;
        Ok(())
    }
}

const IDENTITY: &str = "identity";

// The replica's id and voters are fixed when its directory is first used:
// a directory that disagrees, or holds a log with no identity, is not this
// replica's. On a first start the log's first segment is made before the
// identity, so an identity with no log is a directory that lost its log.
// A fully wiped directory cannot be told from a first start here; the
// node's marker outside the directory does that (ADR 0904 T6).
//
// The member list in the file is the bootstrap list: the group changes its
// members later (ADR 0905), so a later start takes the list from the file,
// and the caller's is used only for a new directory. Returns the list to
// bootstrap from.
fn check_identity(
    disk: &dyn Disk,
    id: NodeId,
    voters: &[NodeId],
) -> Result<Vec<NodeId>, HostError> {
    if disk.names()?.iter().any(|n| n == RETIRED) {
        return Err(HostError::Corrupt(
            "this replica was removed from its group".into(),
        ));
    }
    let want = identity_text(id, voters);
    let names = disk.names()?;
    let has = |p: &str| names.iter().any(|n| n.starts_with(p));
    let held = |p: &str| -> io::Result<bool> {
        for n in names.iter().filter(|n| n.starts_with(p)) {
            if !disk.open(n, false)?.is_empty()? {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let data = held("wal-")? || has("snap-");
    if !names.iter().any(|n| n == IDENTITY) {
        return if data {
            Err(HostError::Corrupt(
                "a log with no identity file: not this replica's directory".into(),
            ))
        } else {
            Ok(voters.to_vec())
        };
    }
    let file = disk.open(IDENTITY, false)?;
    let mut buf = vec![0; usize::try_from(file.len()?).unwrap_or(0).min(4_096)];
    file.read_at(0, &mut buf)?;
    if let Some(held_voters) = parse_identity(&buf, id) {
        return if has("wal-") || has("snap-") {
            Ok(held_voters)
        } else {
            Err(HostError::Corrupt(
                "an identity file with no log: the directory lost its log".into(),
            ))
        };
    }
    if !data && want.as_bytes().starts_with(&buf) {
        // A first start that did not finish writing it.
        return Ok(voters.to_vec());
    }
    Err(HostError::Corrupt(format!(
        "this directory belongs to another replica or member list (wanted {want:?})"
    )))
}

const RETIRED: &str = "retired";

// The bootstrap list of a complete identity file for replica `id`.
fn parse_identity(buf: &[u8], id: NodeId) -> Option<Vec<NodeId>> {
    let text = std::str::from_utf8(buf).ok()?.strip_suffix('\n')?;
    let rest = text.strip_prefix("oss-state-identity 1 id=")?;
    let (file_id, list) = rest.split_once(" voters=[")?;
    if file_id.parse::<NodeId>().ok()? != id {
        return None;
    }
    let list = list.strip_suffix(']')?;
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<NodeId>().ok())
        .collect()
}

fn identity_text(id: NodeId, voters: &[NodeId]) -> String {
    let mut sorted = voters.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    format!("oss-state-identity 1 id={id} voters={sorted:?}\n")
}

// Writes the identity once the log's first segment exists.
fn write_identity(disk: &dyn Disk, id: NodeId, voters: &[NodeId]) -> Result<(), HostError> {
    let want = identity_text(id, voters);
    let file = if disk.names()?.iter().any(|n| n == IDENTITY) {
        if disk.open(IDENTITY, false)?.len()? == want.len() as u64 {
            return Ok(());
        }
        disk.remove(IDENTITY)?;
        disk.open(IDENTITY, true)?
    } else {
        disk.open(IDENTITY, true)?
    };
    file.append(want.as_bytes())?;
    file.sync()?;
    disk.sync_dir()?;
    Ok(())
}
