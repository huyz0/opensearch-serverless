//! A reader telling each shard's writer that it has the shard open: once a
//! writer, again for a new one, never for its own, reminded on a slow beat,
//! with a growing wait after a failure, and with the answered commits taken.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use oss_transport::actions::held::Place;

use super::*;

/// The fleet the announcer reads, changed between passes.
#[derive(Clone, Default)]
struct Fleet(Arc<Mutex<Vec<NodeLease>>>);

impl Leases for Fleet {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.lock().expect("fleet").clone().into()
    }
}

impl Fleet {
    fn set(&self, leases: Vec<NodeLease>) {
        *self.0.lock().expect("fleet") = leases;
    }
}

fn node(id: &str, ephemeral: &str, roles: &[&str]) -> NodeLease {
    let mut lease = NodeLease::new(id, ephemeral, "127.0.0.1:1", 0);
    lease.set_roles(roles.iter().map(|r| (*r).to_owned()));
    lease
}

fn writer(id: &str, ephemeral: &str) -> NodeLease {
    node(id, ephemeral, &["ingest"])
}

fn reader() -> NodeLease {
    node("r", "re", &["search"])
}

fn shard(index: &str, number: i32) -> ShardRef {
    ShardRef {
        index_name: index.to_owned(),
        index_uuid: format!("{index}-uuid"),
        shard: number,
    }
}

/// A commit taken, with its shard.
type Taken = (ShardRef, Vec<u8>);

/// A request as sent: the writer's node and ephemeral ids, whether it asked
/// for commits, and its shards.
type Sent = (String, String, bool, Vec<(String, i32)>);

/// The shards open here, the commits taken, and how often the set was read.
#[derive(Clone, Default)]
struct Open {
    shards: Arc<Mutex<Vec<ShardRef>>>,
    generation: Arc<AtomicU64>,
    reads: Arc<AtomicUsize>,
    taken: Arc<Mutex<Vec<Taken>>>,
}

impl Open {
    fn set(&self, shards: Vec<ShardRef>) {
        *self.shards.lock().expect("open") = shards;
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn taken(&self) -> Vec<Taken> {
        std::mem::take(&mut *self.taken.lock().expect("taken"))
    }
}

impl OpenShards for Open {
    fn open(&self) -> Vec<ShardRef> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.shards.lock().expect("open").clone()
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn take(&self, shard: &ShardRef, commit: &[u8]) {
        self.taken
            .lock()
            .expect("taken")
            .push((shard.clone(), commit.to_vec()));
    }
}

/// How the fake writer answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    /// A commit for each shard named, when asked for.
    Commits,
    /// One entry too few.
    Short,
    /// No handler for the action.
    Refused,
    /// The request does not arrive.
    Lost,
}

/// Records each request, answers as told, and counts the requests in flight.
#[derive(Clone)]
struct Link {
    sent: Arc<Mutex<Vec<Sent>>>,
    reply: Arc<Mutex<Reply>>,
    lost_to: Arc<Mutex<Option<String>>>,
    delay: Duration,
    in_flight: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    /// What each writer named here says of where its shards are: a shard it
    /// names nothing for is held; a writer not named says nothing.
    places: Arc<Mutex<BTreeMap<String, BTreeMap<i32, Place>>>>,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            sent: Arc::default(),
            reply: Arc::new(Mutex::new(Reply::Commits)),
            lost_to: Arc::default(),
            delay: Duration::ZERO,
            in_flight: Arc::default(),
            most: Arc::default(),
            places: Arc::default(),
        }
    }
}

impl HeldLink for Link {
    fn send(&self, lease: &NodeLease, request: &HeldRequest) -> Answer {
        let now = self
            .in_flight
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.most.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.sent.lock().expect("sent").push((
            lease.node_id.clone(),
            lease.ephemeral_id.clone(),
            request.commits,
            request
                .shards
                .iter()
                .map(|s| (s.index_name.clone(), s.shard))
                .collect(),
        ));
        assert_eq!(request.from, "r");
        if self.lost_to.lock().expect("lost").as_deref() == Some(&lease.node_id) {
            return Err(LinkError);
        }
        let commits = || {
            request
                .shards
                .iter()
                .map(|s| {
                    request.commits.then(|| {
                        format!("{}/{}@{}", s.index_name, s.shard, lease.node_id).into_bytes()
                    })
                })
                .collect::<Vec<_>>()
        };
        let places = self
            .places
            .lock()
            .expect("places")
            .get(&lease.node_id)
            .map(|says| {
                request
                    .shards
                    .iter()
                    .map(|s| says.get(&s.shard).cloned().unwrap_or(Place::Held))
                    .collect()
            })
            .unwrap_or_default();
        match *self.reply.lock().expect("reply") {
            Reply::Commits => Ok(Some(HeldResponse {
                commits: commits(),
                places,
            })),
            Reply::Short => {
                let mut commits = commits();
                commits.pop();
                Ok(Some(HeldResponse { commits, places }))
            }
            Reply::Refused => Ok(None),
            Reply::Lost => Err(LinkError),
        }
    }
}

impl Link {
    fn set(&self, reply: Reply) {
        *self.reply.lock().expect("reply") = reply;
    }

    /// Writer `node` says shard `shard` is at `place`.
    fn says(&self, node: &str, shard: i32, place: Place) {
        self.places
            .lock()
            .expect("places")
            .entry(node.to_owned())
            .or_default()
            .insert(shard, place);
    }

    /// The requests sent since the last call, in writer order.
    fn drain(&self) -> Vec<Sent> {
        let mut sent = std::mem::take(&mut *self.sent.lock().expect("sent"));
        sent.sort();
        sent
    }
}

struct Rig {
    fleet: Fleet,
    open: Open,
    link: Link,
    announcer: HeldAnnouncer<Fleet, Open, Link>,
    start: Instant,
}

impl Rig {
    /// A pass `millis` after the rig started.
    fn pass(&self, millis: u64) -> usize {
        self.announcer.pass(
            self.start
                .checked_add(Duration::from_millis(millis))
                .expect("in range"),
        )
    }
}

/// A reader `r` with `shards` of index `logs` open, among `writers`.
fn rig(writers: &[NodeLease], shards: i32) -> Rig {
    rig_with(writers, shards, Link::default())
}

fn rig_with(writers: &[NodeLease], shards: i32, link: Link) -> Rig {
    let fleet = Fleet::default();
    let mut leases = writers.to_vec();
    leases.push(reader());
    fleet.set(leases);
    let open = Open::default();
    open.set((0..shards).map(|n| shard("logs", n)).collect());
    let announcer = HeldAnnouncer::new(fleet.clone(), open.clone(), link.clone(), "r");
    Rig {
        fleet,
        open,
        link,
        announcer,
        start: Instant::now(),
    }
}

/// Each writer's shards of `logs`, by write routing over `ids`.
fn by_owner(shards: impl IntoIterator<Item = i32>, ids: &[&str]) -> BTreeMap<String, Vec<i32>> {
    let mut map: BTreeMap<String, Vec<i32>> = BTreeMap::new();
    for n in shards {
        let id = owner(ShardKey::new("logs", n), ids.iter().copied()).expect("a writer");
        map.entry(id.to_owned()).or_default().push(n);
    }
    map
}

fn sent_by_owner(sent: &[Sent]) -> BTreeMap<String, Vec<i32>> {
    sent.iter()
        .map(|(n, _, _, shards)| (n.clone(), shards.iter().map(|s| s.1).collect()))
        .collect()
}

#[test]
fn partitioned_announcement_tracks_the_publication_owner() {
    let mut r = rig(&[writer("w1", "a"), writer("w2", "b")], 16);
    r.announcer = r.announcer.with_publication_partitions(true);
    let mut want: BTreeMap<String, Vec<i32>> = BTreeMap::new();
    for n in 0..16 {
        let key = oss_cluster::placement::publication_key("logs", n);
        let id = owner(key, ["w1", "w2"]).unwrap();
        want.entry(id.to_owned()).or_default().push(n as i32);
    }
    assert_eq!(r.pass(0), want.len());
    assert_eq!(sent_by_owner(&r.link.drain()), want);
}

#[test]
fn each_open_shard_is_told_to_its_writer_in_one_request_a_writer_and_only_once() {
    let rig = rig(&[writer("w1", "a"), writer("w2", "b")], 8);
    let want = by_owner(0..8, &["w1", "w2"]);
    assert_eq!(want.len(), 2, "both writers hold some of the eight");
    assert_eq!(rig.pass(0), 2);
    let sent = rig.link.drain();
    assert_eq!(sent_by_owner(&sent), want);
    assert!(
        sent.iter().all(|s| s.2),
        "a writer new for a shard answers commits"
    );
    assert_eq!(rig.pass(1_000), 0, "nothing new: nothing sent");
    assert!(rig.link.drain().is_empty());
}

#[test]
fn a_pass_with_nothing_changed_does_not_read_the_open_shards() {
    let rig = rig(&[writer("w1", "a")], 4);
    rig.pass(0);
    let reads = rig.open.reads.load(Ordering::Relaxed);
    for second in 1..30 {
        assert_eq!(rig.pass(second * 1_000), 0);
    }
    assert_eq!(rig.open.reads.load(Ordering::Relaxed), reads);
}

#[test]
fn a_crashed_writers_shards_are_told_to_their_new_writers_and_no_other() {
    let rig = rig(
        &[writer("w1", "a"), writer("w2", "b"), writer("w3", "c")],
        16,
    );
    rig.pass(0);
    rig.link.drain();
    let lost = by_owner(0..16, &["w1", "w2", "w3"])
        .remove("w2")
        .expect("w2 holds some");
    rig.fleet
        .set(vec![writer("w3", "c"), reader(), writer("w1", "a")]);
    rig.pass(1_000);
    assert_eq!(
        sent_by_owner(&rig.link.drain()),
        by_owner(lost, &["w1", "w3"])
    );
    rig.fleet
        .set(vec![writer("w1", "a"), reader(), writer("w3", "c")]);
    assert_eq!(
        rig.pass(2_000),
        0,
        "the leases in another order are the same writers"
    );
    assert_eq!(
        rig.open.reads.load(Ordering::Relaxed),
        2,
        "and need no look"
    );
}

#[test]
fn a_restarted_writer_is_told_again_and_one_that_kept_its_lease_is_not() {
    let rig = rig(&[writer("w1", "a"), writer("w2", "b")], 8);
    rig.pass(0);
    rig.link.drain();
    rig.fleet
        .set(vec![writer("w1", "a2"), writer("w2", "b"), reader()]);
    rig.pass(1_000);
    let sent = rig.link.drain();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1.as_str()), ("w1", "a2"));
    let w1 = by_owner(0..8, &["w1", "w2"])
        .remove("w1")
        .expect("w1 holds some");
    assert_eq!(sent_by_owner(&sent)["w1"], w1);
}

#[test]
fn a_writer_a_send_failed_to_waits_longer_each_time_and_a_refusal_counts_as_told() {
    let rig = rig(&[writer("w1", "a")], 3);
    rig.link.set(Reply::Lost);
    let mut sent_at = Vec::new();
    for millis in (0..8_000).step_by(100) {
        if rig.pass(millis) > 0 {
            sent_at.push(millis);
        }
    }
    assert_eq!(sent_at, [0, 1_000, 3_000, 7_000], "waits of 1, 2 and 4 s");
    rig.link.set(Reply::Refused);
    assert_eq!(rig.pass(15_000), 1);
    assert_eq!(rig.pass(16_000), 0, "no handler: not asked again");
    assert!(rig.open.taken().is_empty());
}

#[test]
fn a_lost_request_to_a_new_writer_is_sent_again_until_it_arrives() {
    let rig = rig(&[writer("w1", "a")], 2);
    rig.pass(0);
    rig.link.drain();
    rig.link.set(Reply::Lost);
    rig.fleet.set(vec![writer("w1", "a2"), reader()]);
    assert_eq!(rig.pass(1_000), 1);
    assert_eq!(rig.pass(2_000), 1, "the writers did not change: sent again");
    rig.link.set(Reply::Commits);
    assert_eq!(rig.pass(4_000), 1);
    assert_eq!(rig.pass(5_000), 0);
    assert!(rig.link.drain().iter().all(|s| s.1 == "a2"));
}

#[test]
fn a_writer_that_fails_does_not_hold_back_the_others() {
    let link = Link::default();
    *link.lost_to.lock().expect("lost") = Some("w1".to_owned());
    let rig = rig_with(&[writer("w1", "a"), writer("w2", "b")], 8, link);
    assert_eq!(rig.pass(0), 2);
    assert_eq!(rig.pass(100), 0, "w1 waits, w2 was told");
    rig.link.drain();
    assert_eq!(rig.pass(1_000), 1);
    assert_eq!(rig.link.drain()[0].0, "w1");
}

#[test]
fn requests_to_several_writers_are_in_flight_at_once() {
    let link = Link {
        delay: Duration::from_millis(50),
        ..Link::default()
    };
    let writers: Vec<NodeLease> = (0..6).map(|n| writer(&format!("w{n}"), "e")).collect();
    let rig = rig_with(&writers, 64, link);
    let requests = rig.pass(0);
    assert!(requests > 2, "{requests}");
    assert_eq!(rig.link.most.load(Ordering::SeqCst), requests);
}

#[test]
fn the_commits_an_answer_carries_are_taken_and_a_short_answer_is_dropped() {
    let rig = rig(&[writer("w1", "a")], 2);
    rig.pass(0);
    assert_eq!(
        rig.open.taken(),
        [
            (shard("logs", 0), b"logs/0@w1".to_vec()),
            (shard("logs", 1), b"logs/1@w1".to_vec()),
        ]
    );
    rig.link.set(Reply::Short);
    rig.fleet.set(vec![writer("w1", "a2"), reader()]);
    assert_eq!(rig.pass(1_000), 1);
    assert!(rig.open.taken().is_empty(), "entries do not line up");
    assert_eq!(rig.pass(2_000), 0, "told all the same");
}

mod moved;
mod writers;
