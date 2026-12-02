//! A reader telling each shard's writer that it has the shard open: once a
//! writer, again for a new one, never for its own, and with the answered
//! commits taken.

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

fn shard(index: &str, number: i32) -> ShardRef {
    ShardRef {
        index_name: index.to_owned(),
        index_uuid: format!("{index}-uuid"),
        shard: number,
    }
}

/// A commit taken, with its shard.
type Taken = (ShardRef, Vec<u8>);

/// A request as sent: the writer's node and ephemeral ids, and its shards.
type Sent = (String, String, Vec<(String, i32)>);

/// The shards open here, and the commits taken.
#[derive(Clone, Default)]
struct Open {
    shards: Arc<Mutex<Vec<ShardRef>>>,
    taken: Arc<Mutex<Vec<Taken>>>,
}

impl OpenShards for Open {
    fn open(&self) -> Vec<ShardRef> {
        self.shards.lock().expect("open").clone()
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
enum Answer {
    /// A commit for each shard named.
    Commits,
    /// One entry too few.
    Short,
    /// The action is refused.
    Refused,
    /// The request does not arrive.
    Lost,
}

/// Records each request by its writer's node and ephemeral ids.
#[derive(Clone)]
struct Link {
    sent: Arc<Mutex<Vec<(String, String, HeldRequest)>>>,
    answer: Arc<Mutex<Answer>>,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            sent: Arc::default(),
            answer: Arc::new(Mutex::new(Answer::Commits)),
        }
    }
}

impl HeldLink for Link {
    fn send(
        &self,
        lease: &NodeLease,
        request: &HeldRequest,
    ) -> Result<Option<HeldResponse>, LinkError> {
        self.sent.lock().expect("sent").push((
            lease.node_id.clone(),
            lease.ephemeral_id.clone(),
            request.clone(),
        ));
        let commits = || {
            request
                .shards
                .iter()
                .map(|s| {
                    Some(format!("{}/{}@{}", s.index_name, s.shard, lease.node_id).into_bytes())
                })
                .collect::<Vec<_>>()
        };
        match *self.answer.lock().expect("answer") {
            Answer::Commits => Ok(Some(HeldResponse { commits: commits() })),
            Answer::Short => {
                let mut commits = commits();
                commits.pop();
                Ok(Some(HeldResponse { commits }))
            }
            Answer::Refused => Ok(None),
            Answer::Lost => Err(LinkError),
        }
    }
}

impl Link {
    fn set(&self, answer: Answer) {
        *self.answer.lock().expect("answer") = answer;
    }

    /// The requests sent since the last call: writer, ephemeral, shards.
    fn drain(&self) -> Vec<Sent> {
        self.sent
            .lock()
            .expect("sent")
            .drain(..)
            .map(|(n, e, r)| {
                assert_eq!(r.from, "r");
                let shards = r
                    .shards
                    .into_iter()
                    .map(|s| (s.index_name, s.shard))
                    .collect();
                (n, e, shards)
            })
            .collect()
    }
}

struct Rig {
    fleet: Fleet,
    open: Open,
    link: Link,
    announcer: HeldAnnouncer<Fleet, Open, Link>,
}

/// A reader `r` with `shards` of index `logs` open, among `writers`.
fn rig(writers: &[NodeLease], shards: i32) -> Rig {
    let fleet = Fleet::default();
    let mut leases = writers.to_vec();
    leases.push(node("r", "re", &["search"]));
    fleet.set(leases);
    let open = Open::default();
    *open.shards.lock().expect("open") = (0..shards).map(|n| shard("logs", n)).collect();
    let link = Link::default();
    let announcer = HeldAnnouncer::new(fleet.clone(), open.clone(), link.clone(), "r");
    Rig {
        fleet,
        open,
        link,
        announcer,
    }
}

/// The writer placement routes shard `n` of `logs` to among `ids`.
fn owner_of(n: i32, ids: &[&str]) -> String {
    owner(ShardKey::new("logs", n), ids.iter().copied())
        .expect("a writer")
        .to_owned()
}

/// Each writer's shards, by placement over `ids`.
fn by_owner(shards: impl IntoIterator<Item = i32>, ids: &[&str]) -> BTreeMap<String, Vec<i32>> {
    let mut map: BTreeMap<String, Vec<i32>> = BTreeMap::new();
    for n in shards {
        map.entry(owner_of(n, ids)).or_default().push(n);
    }
    map
}

fn sent_by_owner(sent: &[Sent]) -> BTreeMap<String, Vec<i32>> {
    sent.iter()
        .map(|(n, _, shards)| (n.clone(), shards.iter().map(|s| s.1).collect()))
        .collect()
}

#[test]
fn each_open_shard_is_told_to_its_writer_in_one_request_a_writer_and_only_once() {
    let rig = rig(&[writer("w1", "a"), writer("w2", "b")], 8);
    let want = by_owner(0..8, &["w1", "w2"]);
    assert_eq!(want.len(), 2, "both writers hold some of the eight");
    assert_eq!(rig.announcer.pass(), 2);
    let sent = rig.link.drain();
    assert_eq!(sent_by_owner(&sent), want);
    assert_eq!(rig.announcer.pass(), 0, "nothing new: nothing sent");
    assert!(rig.link.drain().is_empty());
}

#[test]
fn a_crashed_writers_shards_are_told_to_their_new_writers_and_no_other() {
    let rig = rig(
        &[writer("w1", "a"), writer("w2", "b"), writer("w3", "c")],
        16,
    );
    rig.announcer.pass();
    rig.link.drain();
    let before = by_owner(0..16, &["w1", "w2", "w3"]);
    let lost = before.get("w2").cloned().expect("w2 holds some");
    rig.fleet.set(vec![
        writer("w1", "a"),
        writer("w3", "c"),
        node("r", "re", &["search"]),
    ]);
    rig.announcer.pass();
    let sent = rig.link.drain();
    assert_eq!(sent_by_owner(&sent), by_owner(lost, &["w1", "w3"]));
}

#[test]
fn a_restarted_writer_is_told_again_and_one_that_kept_its_lease_is_not() {
    let rig = rig(&[writer("w1", "a"), writer("w2", "b")], 8);
    rig.announcer.pass();
    rig.link.drain();
    rig.fleet.set(vec![
        writer("w1", "a2"),
        writer("w2", "b"),
        node("r", "re", &["search"]),
    ]);
    rig.announcer.pass();
    let sent = rig.link.drain();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1.as_str()), ("w1", "a2"));
    let w1 = by_owner(0..8, &["w1", "w2"])
        .remove("w1")
        .expect("w1 holds some");
    assert_eq!(sent_by_owner(&sent)["w1"], w1);
}

#[test]
fn a_lost_request_is_sent_again_at_the_next_pass_and_a_refused_one_is_not() {
    let rig = rig(&[writer("w1", "a")], 3);
    rig.link.set(Answer::Lost);
    assert_eq!(rig.announcer.pass(), 1);
    assert_eq!(rig.announcer.pass(), 1, "sent again");
    rig.link.set(Answer::Refused);
    assert_eq!(rig.announcer.pass(), 1);
    assert_eq!(rig.announcer.pass(), 0, "a refusal is not asked again");
    assert_eq!(rig.link.drain().len(), 3);
    assert!(rig.open.taken.lock().expect("taken").is_empty());
}

#[test]
fn the_commits_an_answer_carries_are_taken_and_a_short_answer_is_dropped() {
    let rig = rig(&[writer("w1", "a")], 2);
    rig.announcer.pass();
    let taken = rig.open.taken.lock().expect("taken").clone();
    assert_eq!(
        taken,
        [
            (shard("logs", 0), b"logs/0@w1".to_vec()),
            (shard("logs", 1), b"logs/1@w1".to_vec()),
        ]
    );
    rig.open.taken.lock().expect("taken").clear();
    rig.link.set(Answer::Short);
    rig.fleet
        .set(vec![writer("w1", "a2"), node("r", "re", &["search"])]);
    assert_eq!(rig.announcer.pass(), 1);
    assert!(
        rig.open.taken.lock().expect("taken").is_empty(),
        "entries do not line up"
    );
    assert_eq!(rig.announcer.pass(), 0, "told all the same");
}

#[test]
fn a_shard_this_node_writes_is_not_sent_and_a_reopened_shard_is_told_again() {
    let rig = rig(&[writer("w1", "a")], 0);
    rig.fleet.set(vec![node("r", "re", &["ingest", "search"])]);
    *rig.open.shards.lock().expect("open") = vec![shard("logs", 0)];
    assert_eq!(
        rig.announcer.pass(),
        0,
        "its own writer pushes to it directly"
    );
    rig.fleet
        .set(vec![writer("w1", "a"), node("r", "re", &["search"])]);
    assert_eq!(rig.announcer.pass(), 1);
    rig.open.shards.lock().expect("open").clear();
    assert_eq!(rig.announcer.pass(), 0);
    *rig.open.shards.lock().expect("open") = vec![shard("logs", 0)];
    assert_eq!(
        rig.announcer.pass(),
        1,
        "closed and opened again: told again"
    );
}

#[test]
fn a_revoked_departed_or_reading_only_node_is_no_writer() {
    let mut revoked = writer("w2", "b");
    revoked.revoked = true;
    let gone = Arc::new(Departed::default());
    gone.mark("w3", "c");
    let fleet = Fleet::default();
    fleet.set(vec![
        writer("w1", "a"),
        revoked,
        writer("w3", "c"),
        node("w4", "d", &["search"]),
    ]);
    let open = Open::default();
    *open.shards.lock().expect("open") = (0..8).map(|n| shard("logs", n)).collect();
    let link = Link::default();
    let announcer =
        HeldAnnouncer::new(fleet, open, link.clone(), "r").with_departed(Arc::clone(&gone));
    assert_eq!(announcer.pass(), 1);
    let sent = link.drain();
    assert_eq!(sent[0].0, "w1");
    assert_eq!(sent[0].2.len(), 8);
}

#[test]
fn no_writer_means_nothing_is_sent_and_more_shards_than_a_request_takes_are_split() {
    let rig = rig(&[], 3);
    assert_eq!(rig.announcer.pass(), 0);
    let count = i32::try_from(MAX_HELD_SHARDS).expect("fits") + 1;
    *rig.open.shards.lock().expect("open") = (0..count).map(|n| shard("logs", n)).collect();
    rig.fleet
        .set(vec![writer("w1", "a"), node("r", "re", &["search"])]);
    assert_eq!(rig.announcer.pass(), 2);
    let sizes: Vec<usize> = rig.link.drain().iter().map(|s| s.2.len()).collect();
    assert_eq!(sizes, [MAX_HELD_SHARDS, 1]);
}

#[test]
fn a_lost_request_to_a_new_writer_is_sent_again_until_it_arrives() {
    let rig = rig(&[writer("w1", "a")], 2);
    rig.announcer.pass();
    rig.link.drain();
    rig.link.set(Answer::Lost);
    rig.fleet
        .set(vec![writer("w1", "a2"), node("r", "re", &["search"])]);
    assert_eq!(rig.announcer.pass(), 1);
    assert_eq!(
        rig.announcer.pass(),
        1,
        "the writers did not change: sent again"
    );
    rig.link.set(Answer::Commits);
    assert_eq!(rig.announcer.pass(), 1);
    assert_eq!(rig.announcer.pass(), 0);
    assert!(rig.link.drain().iter().all(|s| s.1 == "a2"));
}
