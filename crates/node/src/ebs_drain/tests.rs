//! docs/specs/ebs-drain AC-5 to AC-9: a drain over fakes of the held
//! shards, the registers and the holdings record, and a scripted link;
//! compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_cluster::copies::CopyRule;
use oss_cluster::pins::CommitKey;
use oss_cluster::placement::ROLE_SEARCH;
use oss_format::NodeLease;
use oss_transport::actions::copy_confirm::{
    CopyConfirmRequest, CopyConfirmResponse, CopyFile, Refusal,
};

use super::{
    BARRIER, Commits, DrainConfig, Evacuation, Held, Look, Phase, Quiet, Record, Seams, Waiting,
};
use crate::copy_gate::{ConfirmLink, CopyGates, GateConfig, LinkError, Mode};
use crate::push_link::Leases;

const NOW: i64 = 1_000_000;

fn lease(node: &str, zone: &str) -> NodeLease {
    let mut lease = NodeLease::new(node, &format!("e-{node}"), "127.0.0.1:9300", NOW + 60_000);
    lease.set_zone(Some(zone.to_owned()));
    lease.set_roles([ROLE_SEARCH.to_owned()]);
    lease
}

/// The drainer `d` and holders in three zones. The drainer keeps the
/// search role here, so only its own node id keeps it from being asked.
fn fleet() -> Vec<NodeLease> {
    vec![
        lease("d", "a"),
        lease("a1", "a"),
        lease("b1", "b"),
        lease("c1", "c"),
    ]
}

struct Fixed(Vec<NodeLease>);

impl Leases for Fixed {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.clone().into()
    }
}

type Answer = dyn Fn(&NodeLease, &CopyConfirmRequest) -> CopyConfirmResponse + Send + Sync;

/// A link that answers by `answer` and records every request.
struct Link {
    answer: Box<Answer>,
    sent: Mutex<Vec<(String, CopyConfirmRequest)>>,
}

impl Link {
    fn new(answer: Box<Answer>) -> Arc<Self> {
        Arc::new(Self {
            answer,
            sent: Mutex::default(),
        })
    }

    fn confirming() -> Arc<Self> {
        Self::new(Box::new(|lease, _| CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        }))
    }

    fn sent(&self) -> Vec<(String, CopyConfirmRequest)> {
        self.sent.lock().expect("sent").clone()
    }

    /// The keys asked, (term, generation), in order, once each.
    fn keys(&self) -> Vec<(u64, u64)> {
        let mut keys: Vec<(u64, u64)> = Vec::new();
        for (_, r) in self.sent() {
            if keys.last() != Some(&(r.term, r.generation)) {
                keys.push((r.term, r.generation));
            }
        }
        keys
    }
}

impl ConfirmLink for Link {
    fn confirm(
        &self,
        holder: &NodeLease,
        request: &CopyConfirmRequest,
        _deadline: Instant,
    ) -> Result<CopyConfirmResponse, LinkError> {
        self.sent
            .lock()
            .expect("sent")
            .push((holder.node_id.clone(), request.clone()));
        Ok((self.answer)(holder, request))
    }
}

fn files(n: u64) -> Arc<[CopyFile]> {
    (0..n)
        .map(|i| CopyFile {
            key: format!("seg/{i}"),
            offset: 0,
            len: 10,
        })
        .collect()
}

fn commit(term: u64, generation: u64) -> Look {
    Look::Commit {
        term,
        generation,
        files: files(2),
        on_disks: None,
    }
}

/// A held shard's index name and kept sets.
type Shard = (Option<Arc<str>>, Vec<(CommitKey, Arc<[CopyFile]>)>);

#[derive(Default)]
struct FakeHeld {
    shards: Mutex<BTreeMap<String, Shard>>,
    released: Mutex<Vec<String>>,
}

impl FakeHeld {
    fn with(shards: &[(&str, Option<&str>)]) -> Arc<Self> {
        let held = Self::default();
        for (shard, index) in shards {
            held.shards
                .lock()
                .expect("held")
                .insert((*shard).to_owned(), (index.map(Arc::from), Vec::new()));
        }
        Arc::new(held)
    }

    fn keep(&self, shard: &str, key: (u64, u64), extents: Arc<[CopyFile]>) {
        let mut shards = self.shards.lock().expect("held");
        let sets = &mut shards.get_mut(shard).expect("held shard").1;
        sets.push((
            CommitKey {
                term: key.0,
                generation: key.1,
            },
            extents,
        ));
        sets.sort_by_key(|(k, _)| (k.generation, k.term));
    }

    fn released(&self) -> Vec<String> {
        self.released.lock().expect("released").clone()
    }
}

impl Held for FakeHeld {
    fn held_shards(&self) -> Vec<(String, Option<Arc<str>>)> {
        self.shards
            .lock()
            .expect("held")
            .iter()
            .map(|(s, (i, _))| (s.clone(), i.clone()))
            .collect()
    }

    fn sets_from(&self, shard: &str, generation: u64) -> Vec<(CommitKey, Arc<[CopyFile]>)> {
        self.shards
            .lock()
            .expect("held")
            .get(shard)
            .map_or_else(Vec::new, |(_, sets)| {
                sets.iter()
                    .filter(|(k, _)| k.generation >= generation)
                    .cloned()
                    .collect()
            })
    }

    fn release_held(&self, shard: &str) {
        self.shards.lock().expect("held").remove(shard);
        self.released
            .lock()
            .expect("released")
            .push(shard.to_owned());
    }
}

/// Quiet answers in turn, the last one kept.
struct FakeQuiet(Mutex<VecDeque<Option<Duration>>>);

impl FakeQuiet {
    fn after(answers: &[Option<Duration>]) -> Arc<Self> {
        Arc::new(Self(Mutex::new(answers.iter().copied().collect())))
    }

    fn quiet() -> Arc<Self> {
        Self::after(&[Some(Duration::MAX)])
    }
}

impl Quiet for FakeQuiet {
    fn quiet_for(&self) -> Option<Duration> {
        let mut answers = self.0.lock().expect("quiet");
        if answers.len() > 1 {
            answers.pop_front().flatten()
        } else {
            answers.front().copied().flatten()
        }
    }
}

/// Each uuid's looks in turn, the last one kept; counts every look.
#[derive(Default)]
struct FakeCommits {
    looks: Mutex<HashMap<String, VecDeque<Look>>>,
    reads: AtomicUsize,
}

impl FakeCommits {
    fn with(looks: &[(&str, Vec<Look>)]) -> Arc<Self> {
        let commits = Self::default();
        for (uuid, seq) in looks {
            commits
                .looks
                .lock()
                .expect("looks")
                .insert((*uuid).to_owned(), seq.iter().cloned().collect());
        }
        Arc::new(commits)
    }
}

impl Commits for FakeCommits {
    fn look(&self, index: &str, uuid: &str, shard: u32) -> Look {
        assert_eq!(
            (index, shard),
            ("logs", 0),
            "the shard's own name and number"
        );
        self.reads.fetch_add(1, Ordering::SeqCst);
        let mut looks = self.looks.lock().expect("looks");
        let seq = looks.get_mut(uuid).expect("a known uuid");
        if seq.len() > 1 {
            seq.pop_front().expect("a look")
        } else {
            seq.front().cloned().expect("a look")
        }
    }
}

/// Reconciles as `results` say in turn, then true.
#[derive(Default)]
struct FakeRecord {
    results: Mutex<VecDeque<bool>>,
    seen: Mutex<Vec<String>>,
    calls: AtomicUsize,
}

impl Record for FakeRecord {
    fn reconcile(&self, released: &[String]) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.seen.lock().expect("seen") = released.to_vec();
        self.results
            .lock()
            .expect("record")
            .pop_front()
            .unwrap_or(true)
    }
}

struct Run {
    drain: Arc<Evacuation>,
    slept: Arc<Mutex<Vec<Duration>>>,
}

fn drain(
    held: &Arc<FakeHeld>,
    quiet: Arc<FakeQuiet>,
    commits: &Arc<FakeCommits>,
    record: &Arc<FakeRecord>,
    link: &Arc<Link>,
    rule: (usize, usize),
    regional: bool,
) -> Run {
    drain_over(fleet(), held, quiet, commits, record, link, rule, regional)
}

#[allow(clippy::too_many_arguments)]
fn drain_over(
    leases: Vec<NodeLease>,
    held: &Arc<FakeHeld>,
    quiet: Arc<FakeQuiet>,
    commits: &Arc<FakeCommits>,
    record: &Arc<FakeRecord>,
    link: &Arc<Link>,
    rule: (usize, usize),
    regional: bool,
) -> Run {
    let config = GateConfig {
        mode: Mode::Enforce,
        rule: CopyRule::new(rule.0, rule.1).expect("rule"),
        deadline: Duration::from_secs(10),
        rate: 0,
        spare: 0,
    };
    let gates = CopyGates::with_clock(
        "d",
        "",
        Arc::new(Fixed(leases)) as Arc<dyn Leases>,
        Arc::clone(link) as Arc<dyn ConfirmLink>,
        config,
        Box::new(|| NOW),
    );
    let slept: Arc<Mutex<Vec<Duration>>> = Arc::default();
    let recorded = Arc::clone(&slept);
    let drain = Evacuation::with_time(
        Seams {
            held: Arc::clone(held) as Arc<dyn Held>,
            quiet,
            commits: Arc::clone(commits) as Arc<dyn Commits>,
            record: Arc::clone(record) as Arc<dyn Record>,
            gates,
        },
        DrainConfig {
            shards: 8,
            budget: Duration::from_secs(10),
            regional,
        },
        Box::new(move |d| recorded.lock().expect("slept").push(d)),
        Box::new(|| NOW),
    );
    Run { drain, slept }
}

/// A drain of one held shard `u1/0` of `logs`, over S3 as one copy.
fn one(looks: Vec<Look>, link: &Arc<Link>) -> (Run, Arc<FakeHeld>, Arc<FakeCommits>) {
    let held = FakeHeld::with(&[("u1/0", Some("logs"))]);
    let commits = FakeCommits::with(&[("u1", looks)]);
    let run = drain(
        &held,
        FakeQuiet::quiet(),
        &commits,
        &Arc::default(),
        link,
        (2, 2),
        true,
    );
    (run, held, commits)
}

/// A drain over a node that holds nothing: started, it ends `drained` at
/// once.
pub(crate) fn nothing_held() -> Arc<Evacuation> {
    let run = drain(
        &FakeHeld::with(&[]),
        FakeQuiet::quiet(),
        &FakeCommits::with(&[]),
        &Arc::default(),
        &Link::confirming(),
        (2, 2),
        true,
    );
    run.drain
}

/// A drain sleeping on its thread over one held shard whose index cannot
/// be read: it walks and waits until stopped. Returns a count of its
/// looks too.
pub(crate) fn waiting_on_the_thread() -> (Arc<Evacuation>, Box<dyn Fn() -> usize>) {
    let held = FakeHeld::with(&[("u1/0", Some("logs"))]);
    let commits = FakeCommits::with(&[("u1", vec![Look::Wait(Waiting::Error)])]);
    let config = GateConfig {
        mode: Mode::Enforce,
        rule: CopyRule::new(2, 2).expect("rule"),
        deadline: Duration::from_secs(10),
        rate: 0,
        spare: 0,
    };
    let gates = CopyGates::with_clock(
        "d",
        "",
        Arc::new(Fixed(fleet())) as Arc<dyn Leases>,
        Link::confirming() as Arc<dyn ConfirmLink>,
        config,
        Box::new(|| NOW),
    );
    let drain = Evacuation::new(
        Seams {
            held: held as Arc<dyn Held>,
            quiet: FakeQuiet::quiet(),
            commits: Arc::clone(&commits) as Arc<dyn Commits>,
            record: Arc::<FakeRecord>::default() as Arc<dyn Record>,
            gates,
        },
        DrainConfig {
            shards: 8,
            budget: Duration::from_secs(10),
            regional: true,
        },
    );
    (
        drain,
        Box::new(move || commits.reads.load(Ordering::SeqCst)),
    )
}

mod asks;
mod pause;
mod quorum;
mod shed;
mod start;
mod walks;
mod wiring;
mod writer;
