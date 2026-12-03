use std::sync::Mutex;

use super::*;

struct Waiting(Mutex<Vec<(String, u64)>>);

impl Waits for Waiting {
    fn waiting(&self) -> Vec<(String, u64)> {
        self.0.lock().unwrap().clone()
    }
}

struct Shape {
    reads: Mutex<u32>,
    answer: Option<(String, u32)>,
}

impl Shapes for Shape {
    fn shape(&self, _: &str) -> Result<Option<(String, u32)>, String> {
        let mut reads = self.reads.lock().unwrap();
        *reads = reads.saturating_add(1);
        Ok(self.answer.clone())
    }
}

#[derive(Default)]
struct Link {
    sent: Mutex<Vec<(String, WatchRequest)>>,
    /// Sends that fail before the link delivers again.
    drop_first: Mutex<u32>,
}

impl WatchLink for Link {
    fn send(
        &self,
        lease: &NodeLease,
        request: &WatchRequest,
    ) -> Result<Option<WatchResponse>, LinkError> {
        {
            let mut drop = self.drop_first.lock().unwrap();
            if *drop > 0 {
                *drop = drop.saturating_sub(1);
                return Err(LinkError);
            }
        }
        self.sent
            .lock()
            .unwrap()
            .push((lease.node_id.clone(), request.clone()));
        Ok(Some(WatchResponse { held: true }))
    }
}

#[derive(Default)]
struct Local(Mutex<Vec<WatchRequest>>);

impl LocalWatch for Local {
    fn watch(&self, request: &WatchRequest) -> bool {
        self.0.lock().unwrap().push(request.clone());
        true
    }
}

fn leases() -> Vec<NodeLease> {
    ["n1", "n2", "n3"]
        .iter()
        .map(|id| {
            let mut l = NodeLease::new(id, "e", "127.0.0.1:1", i64::MAX);
            l.set_roles(["ingest".to_owned()]);
            l
        })
        .collect()
}

struct Rig {
    waiting: Arc<Waiting>,
    shape: Arc<Shape>,
    link: Arc<Link>,
    local: Arc<Local>,
    watcher: Watcher,
}

fn rig(wanted: &[(&str, u64)], shards: u32) -> Rig {
    let waiting = Arc::new(Waiting(Mutex::new(
        wanted.iter().map(|(i, n)| ((*i).to_owned(), *n)).collect(),
    )));
    let shape = Arc::new(Shape {
        reads: Mutex::new(0),
        answer: Some(("u1".into(), shards)),
    });
    let link = Arc::new(Link::default());
    let local = Arc::new(Local::default());
    let watcher = Watcher::new(Parts {
        waits: Arc::clone(&waiting) as _,
        shapes: Arc::clone(&shape) as _,
        link: Arc::clone(&link) as _,
        local: Arc::clone(&local) as _,
        self_id: "n1".into(),
    });
    Rig {
        waiting,
        shape,
        link,
        local,
        watcher,
    }
}

fn total(r: &Rig) -> usize {
    r.link
        .sent
        .lock()
        .unwrap()
        .len()
        .saturating_add(r.local.0.lock().unwrap().len())
}

#[test]
fn an_index_entering_a_count_state_gets_each_shard_a_watch_at_its_share() {
    let r = rig(&[("logs", 1_000)], 4);
    assert_eq!(r.watcher.pass(0, &leases()), 4);
    assert_eq!(total(&r), 4);
    let all: Vec<WatchRequest> = r
        .link
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, w)| w.clone())
        .chain(r.local.0.lock().unwrap().iter().cloned())
        .collect();
    for w in &all {
        assert_eq!(
            (w.index.as_str(), w.uuid.as_str(), w.threshold),
            ("logs", "u1", 250)
        );
    }
    let mut shards: Vec<i32> = r
        .link
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, w)| w.shard)
        .chain(r.local.0.lock().unwrap().iter().map(|w| w.shard))
        .collect();
    shards.sort_unstable();
    assert_eq!(shards, [0, 1, 2, 3]);
}

#[test]
fn a_shard_whose_writer_is_this_node_is_told_in_process() {
    let r = rig(&[("logs", 400)], 8);
    r.watcher.pass(0, &leases());
    assert!(!r.local.0.lock().unwrap().is_empty());
    assert!(
        r.link
            .sent
            .lock()
            .unwrap()
            .iter()
            .all(|(node, _)| node != "n1")
    );
}

#[test]
fn the_watch_is_repeated_only_after_the_period_and_the_shape_is_read_once() {
    let r = rig(&[("logs", 100)], 2);
    assert_eq!(r.watcher.pass(0, &leases()), 2);
    assert_eq!(r.watcher.pass(REMIND_MS - 1, &leases()), 0);
    assert_eq!(r.watcher.pass(REMIND_MS, &leases()), 2);
    assert_eq!(*r.shape.reads.lock().unwrap(), 1);
}

#[test]
fn a_watch_that_did_not_arrive_is_sent_again_soon_and_only_for_the_shard_it_lost() {
    let r = rig(&[("logs", 100)], 4);
    *r.link.drop_first.lock().unwrap() = 1;
    r.watcher.pass(0, &leases());
    let before = total(&r);
    assert_eq!(
        r.watcher.pass(RETRY_MS - 1, &leases()),
        0,
        "not before the retry period"
    );
    assert_eq!(
        r.watcher.pass(RETRY_MS, &leases()),
        1,
        "only the lost shard"
    );
    assert_eq!(total(&r), before + 1);
    assert!(
        !r.link.sent.lock().unwrap().is_empty(),
        "the lost one went through the link"
    );
    assert_eq!(
        r.watcher.pass(RETRY_MS * 2, &leases()),
        0,
        "once it arrived, nothing more"
    );
    assert_eq!(
        *r.shape.reads.lock().unwrap(),
        1,
        "no extra descriptor read"
    );
}

#[test]
fn an_index_that_stops_waiting_is_forgotten_and_a_later_wait_is_told_afresh() {
    let r = rig(&[("logs", 100)], 2);
    r.watcher.pass(0, &leases());
    r.waiting.0.lock().unwrap().clear();
    assert_eq!(r.watcher.pass(10, &leases()), 0);
    r.waiting.0.lock().unwrap().push(("logs".into(), 100));
    assert_eq!(r.watcher.pass(20, &leases()), 2);
    assert_eq!(*r.shape.reads.lock().unwrap(), 2);
}

#[test]
fn a_changed_count_is_told_at_once() {
    let r = rig(&[("logs", 100)], 2);
    r.watcher.pass(0, &leases());
    r.waiting.0.lock().unwrap()[0].1 = 300;
    assert_eq!(r.watcher.pass(5, &leases()), 2);
}

#[test]
fn an_index_with_no_known_shape_is_read_once_and_never_again_while_it_waits() {
    let mut r = rig(&[("logs", 100)], 2);
    let shape = Arc::new(Shape {
        reads: Mutex::new(0),
        answer: None,
    });
    r.watcher = Watcher::new(Parts {
        waits: Arc::clone(&r.waiting) as _,
        shapes: Arc::clone(&shape) as _,
        link: Arc::clone(&r.link) as _,
        local: Arc::clone(&r.local) as _,
        self_id: "n1".into(),
    });
    assert_eq!(r.watcher.pass(0, &leases()), 0);
    assert_eq!(r.watcher.pass(1_000, &leases()), 0);
    assert_eq!(*shape.reads.lock().unwrap(), 1);
    assert_eq!(r.watcher.pass(REMIND_MS * 3, &leases()), 0);
    assert_eq!(*shape.reads.lock().unwrap(), 1, "no read a period");
}
