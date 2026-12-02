//! The writer's side of a held-shards request.

use std::collections::BTreeMap;
use std::sync::Mutex;

use oss_transport::actions::tail::ShardRef;

use super::*;

/// Newest commits by (uuid, shard).
struct Commits(BTreeMap<(String, u32), Arc<[u8]>>);

impl NewestCommits for Commits {
    fn newest(&self, index_uuid: &str, shard: u32) -> Option<Arc<[u8]>> {
        self.0.get(&(index_uuid.to_owned(), shard)).cloned()
    }

    /// A shard with a commit is held; shard 5 is held by writer-9; the rest
    /// are not known.
    fn place(&self, index_uuid: &str, shard: u32) -> Place {
        if self.0.contains_key(&(index_uuid.to_owned(), shard)) {
            Place::Held
        } else if shard == 5 {
            Place::Moved("writer-9".into())
        } else {
            Place::Unknown
        }
    }
}

/// Records each (index, shard, reader) kept.
#[derive(Default)]
struct Kept(Mutex<Vec<(String, u32, String)>>);

impl HoldsReaders for Kept {
    fn holds(&self, index: &str, shard: u32, reader: &str) {
        self.0
            .lock()
            .expect("lock")
            .push((index.to_owned(), shard, reader.to_owned()));
    }

    fn reminds(&self, index: &str, shard: u32, reader: &str) {
        self.holds(index, shard, &format!("{reader} (reminded)"));
    }

    fn open(&self, _: &str, _: u32) -> Vec<String> {
        unreachable!("the handler reads no readers")
    }
}

fn shard(n: i32) -> ShardRef {
    ShardRef {
        index_name: "logs".into(),
        index_uuid: "u1".into(),
        shard: n,
    }
}

fn handler(commits: &[(u32, &[u8])], kept: &Arc<Kept>) -> HeldHandler {
    let commits = Commits(
        commits
            .iter()
            .map(|(s, c)| (("u1".to_owned(), *s), Arc::from(*c)))
            .collect(),
    );
    HeldHandler::new(Arc::new(commits), Arc::clone(kept) as _, "writer-1")
}

#[test]
fn each_named_shard_keeps_its_reader_and_a_held_one_answers_its_newest_commit() {
    let kept = Arc::new(Kept::default());
    let handler = handler(&[(0, b"c0")], &kept);
    let answer = handler.answer(&HeldRequest {
        from: "reader-2".into(),
        shards: vec![shard(0), shard(1)],
        commits: true,
        readers: Vec::new(),
    });
    assert_eq!(answer.commits, [Some(b"c0".to_vec()), None]);
    assert_eq!(
        *kept.0.lock().expect("lock"),
        [
            ("logs".to_owned(), 0, "reader-2".to_owned()),
            ("logs".to_owned(), 1, "reader-2".to_owned())
        ],
        "a shard not held yet is kept too"
    );
}

#[test]
fn the_answer_carries_commits_up_to_its_bound_and_empty_entries_past_it() {
    let kept = Arc::new(Kept::default());
    let big = vec![7u8; MAX_ANSWER_BYTES / 2 + 1];
    let handler = handler(&[(0, &big), (1, &big), (2, b"small")], &kept);
    let answer = handler.answer(&HeldRequest {
        from: "reader-2".into(),
        shards: vec![shard(0), shard(1), shard(2), shard(-1)],
        commits: true,
        readers: Vec::new(),
    });
    let sizes: Vec<Option<usize>> = answer
        .commits
        .iter()
        .map(|c| c.as_ref().map(Vec::len))
        .collect();
    assert_eq!(sizes, [Some(big.len()), None, Some(5), None]);
    assert_eq!(
        kept.0.lock().expect("lock").len(),
        3,
        "a negative shard is skipped"
    );
}

#[test]
fn this_nodes_own_reader_is_not_kept() {
    let kept = Arc::new(Kept::default());
    let handler = handler(&[], &kept);
    handler.answer(&HeldRequest {
        from: "writer-1".into(),
        shards: vec![shard(0)],
        commits: true,
        readers: Vec::new(),
    });
    assert!(kept.0.lock().expect("lock").is_empty());
}

#[test]
fn a_reminder_keeps_its_reader_and_carries_no_commit() {
    let kept = Arc::new(Kept::default());
    let handler = handler(&[(0, b"c0")], &kept);
    let answer = handler.answer(&HeldRequest {
        from: "reader-2".into(),
        shards: vec![shard(0)],
        commits: false,
        readers: Vec::new(),
    });
    assert_eq!(answer.commits, [None]);
    assert_eq!(answer.places, [Place::Held]);
    assert_eq!(
        *kept.0.lock().expect("lock"),
        [("logs".to_owned(), 0, "reader-2 (reminded)".to_owned())]
    );
}

#[test]
fn the_answer_says_where_each_shard_is() {
    let kept = Arc::new(Kept::default());
    let handler = handler(&[(0, b"c0")], &kept);
    let answer = handler.answer(&HeldRequest {
        from: "reader-2".into(),
        shards: vec![shard(0), shard(5), shard(1), shard(-1)],
        commits: true,
        readers: Vec::new(),
    });
    assert_eq!(
        answer.places,
        [
            Place::Held,
            Place::Moved("writer-9".into()),
            Place::Unknown,
            Place::Unknown
        ]
    );
}

#[test]
fn the_readers_another_writer_names_are_kept_but_this_node() {
    let kept = Arc::new(Kept::default());
    let handler = handler(&[(0, b"c0")], &kept);
    handler.answer(&HeldRequest {
        from: "writer-2".into(),
        shards: vec![shard(0)],
        commits: false,
        readers: vec!["reader-5".into(), "writer-1".into()],
    });
    assert_eq!(
        *kept.0.lock().expect("lock"),
        [
            ("logs".to_owned(), 0, "reader-5".to_owned()),
            ("logs".to_owned(), 0, "writer-2 (reminded)".to_owned())
        ]
    );
}
