use std::sync::Mutex;

use super::*;

#[derive(Default)]
struct Link {
    sent: Mutex<Vec<String>>,
    answer: Option<ThresholdResponse>,
}

impl ThresholdLink for Link {
    fn send(
        &self,
        lease: &NodeLease,
        _: &ThresholdRequest,
    ) -> Result<Option<ThresholdResponse>, LinkError> {
        self.sent.lock().unwrap().push(lease.node_id.clone());
        Ok(self.answer)
    }
}

struct Fleet(Vec<NodeLease>);

impl Leases for Fleet {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.clone().into()
    }
}

struct Settled;

impl LocalAnswer for Settled {
    fn answer(&self, _: &ThresholdRequest, _: i64) -> ThresholdResponse {
        ThresholdResponse {
            settled: true,
            next: 0,
        }
    }
}

fn ids() -> Vec<NodeLease> {
    ["n1", "n2", "n3", "n4"]
        .iter()
        .map(|id| NodeLease::new(id, "e", "127.0.0.1:1", i64::MAX))
        .collect()
}

fn sending(link: Arc<Link>, self_id: &str) -> Sending {
    Sending {
        leases: Arc::new(Fleet(ids())),
        link,
        self_id: self_id.into(),
        local: LocalOwner::default(),
        watch: Arc::default(),
        clock: || 7,
    }
}

fn request() -> ThresholdRequest {
    ThresholdRequest {
        index: "logs".into(),
        uuid: "u".into(),
        shard: 0,
        docs: 10,
    }
}

fn winner() -> String {
    let leases = ids();
    owner(
        ShardKey::new("logs", 0),
        leases.iter().map(|l| l.node_id.as_str()),
    )
    .unwrap()
    .to_owned()
}

#[test]
fn a_report_goes_to_the_node_that_owns_the_index_and_its_answer_comes_back() {
    let answer = ThresholdResponse {
        settled: true,
        next: 0,
    };
    let link = Arc::new(Link {
        answer: Some(answer),
        ..Link::default()
    });
    let other = ids()
        .into_iter()
        .map(|l| l.node_id)
        .find(|id| *id != winner())
        .unwrap();
    let got = QueuedReporter::ask(&sending(Arc::clone(&link), &other), &request());
    assert_eq!(got, Some(answer));
    assert_eq!(*link.sent.lock().unwrap(), [winner()]);
}

#[test]
fn an_unknown_action_is_no_answer() {
    let link = Arc::new(Link::default());
    let other = ids()
        .into_iter()
        .map(|l| l.node_id)
        .find(|id| *id != winner())
        .unwrap();
    assert_eq!(
        QueuedReporter::ask(&sending(link, &other), &request()),
        None
    );
}

#[test]
fn the_owner_answers_itself_without_a_send_once_its_scheduler_exists() {
    let link = Arc::new(Link::default());
    let s = sending(Arc::clone(&link), &winner());
    assert_eq!(
        QueuedReporter::ask(&s, &request()),
        None,
        "no scheduler yet"
    );
    s.local.set(Arc::new(Settled) as Arc<dyn LocalAnswer>).ok();
    assert_eq!(
        QueuedReporter::ask(&s, &request()),
        Some(ThresholdResponse {
            settled: true,
            next: 0
        })
    );
    assert!(link.sent.lock().unwrap().is_empty());
}

#[test]
fn a_queued_report_is_answered_to_the_watch_by_the_thread() {
    use std::time::{Duration, Instant};
    let answer = ThresholdResponse {
        settled: false,
        next: 90,
    };
    let link = Arc::new(Link {
        answer: Some(answer),
        ..Link::default()
    });
    let other = ids()
        .into_iter()
        .map(|l| l.node_id)
        .find(|id| *id != winner())
        .unwrap();
    let s = sending(Arc::clone(&link), &other);
    let cell = Arc::clone(&s.watch);
    let reporter = Arc::new(QueuedReporter::start(s).unwrap());
    let watch = Arc::new(CountWatch::new(
        Arc::clone(&reporter) as Arc<dyn Reporter>,
        || 0,
    ));
    cell.set(Arc::clone(&watch)).ok();
    let sent = || link.sent.lock().unwrap().len();
    let until = |want: usize| {
        let end = Instant::now() + Duration::from_secs(5);
        while sent() < want && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        sent()
    };
    // The hello is sent; its answer starts a watch at 90.
    watch.opened("logs", "u", 0, 10);
    assert_eq!(until(1), 1);
    // The thread has applied the answer once a commit at 90 reports again.
    let manifest =
        oss_format::encode_manifest_with_docs(1, None, &[], -1, -1, None, Some(90)).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while sent() < 2 && Instant::now() < end {
        watch.committed("u", 0, &manifest);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(sent() >= 2, "the commit at the answered threshold reported");
}
