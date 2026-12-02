//! The bytes a charged bulk's items are held at, and what it answers when
//! its body refuses to hold more of them or a later slice is refused the
//! budget: a refusal before anything applied ends the request, one after
//! answers what applied and fails each operation left.

// ARITH: test counts and sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::time::Duration;

use oss_writer::bulk::{
    Bulk, BulkBudget, ChargedBody, Defaults, IdGenerator, IndexInfo, Item, ItemResult, Owner,
    Planned, StreamConfig, Target, stream_charged, write_open,
};
use oss_writer::index::{Refused, Written};
use serde_json::Value;

use super::bulk_items::{Known, doc};

/// A body that records each hold's running total and refuses one past `limit`.
struct Holding<'a> {
    bytes: &'a [u8],
    holds: Vec<usize>,
    limit: usize,
    /// Whether reading past the bytes fails rather than ends.
    broken: bool,
}

impl std::io::Read for Holding<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.broken && self.bytes.is_empty() {
            return Err(std::io::Error::other("the connection dropped"));
        }
        self.bytes.read(buf)
    }
}

impl ChargedBody for Holding<'_> {
    fn hold_more(&mut self, bytes: usize) -> Result<(), oss_rest::RestError> {
        assert!(bytes > 0, "a hold adds something");
        let total = self.holds.last().copied().unwrap_or(0) + bytes;
        if total > self.limit {
            return Err(oss_rest::RestError::simple(429, "full"));
        }
        self.holds.push(total);
        Ok(())
    }
}

/// What a charged bulk of `body` answers with holds refused past `limit`:
/// the items it applied, the whole answer, and each hold's running total.
struct Held {
    items: Result<Vec<Item>, oss_rest::RestError>,
    answer: Option<Value>,
    holds: Vec<usize>,
    /// The bytes the indexes the request named were held at, as it finished.
    indexes: usize,
}

fn held(body: &str, slice_bytes: usize, limit: usize) -> Held {
    held_from(body, slice_bytes, limit, false)
}

fn held_from(body: &str, slice_bytes: usize, limit: usize, broken: bool) -> Held {
    let budget = BulkBudget::new(1 << 20, 2);
    let config = StreamConfig {
        slice_bytes,
        max_wait: Duration::from_secs(5),
    };
    let mut target = Known::default();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 64];
    let mut source = Holding {
        bytes: body.as_bytes(),
        holds: Vec::new(),
        limit,
        broken,
    };
    let defaults = Defaults::default();
    let mut bulk = Bulk::new(&mut target, &mut ids, 1, false);
    let streamed = stream_charged(
        &mut source,
        &mut buffer,
        &defaults,
        &budget,
        config,
        &mut bulk,
    );
    let indexes = bulk.indexes_bytes();
    let (items, unapplied) = match streamed {
        Ok(unapplied) => (bulk.finish(), unapplied),
        Err(e) => (Err(e), None),
    };
    let answer = items.as_ref().ok().map(|items| {
        let mut out = Vec::new();
        write_open(&mut out, 0, items, unapplied.is_some()).unwrap();
        if let Some(rest) = unapplied {
            rest.write_rest(&mut source, &mut buffer, &mut out).unwrap();
        }
        out.extend_from_slice(b"]}");
        serde_json::from_slice(&out).unwrap()
    });
    Held {
        items,
        answer,
        holds: source.holds,
        indexes,
    }
}

#[test]
fn the_items_are_held_at_their_list_and_texts_and_the_list_before_it_grows() {
    // Long ids and a missing index's failures: the texts are a large part.
    let id = "x".repeat(300);
    let body: String = (0..40)
        .map(|n| {
            doc(
                if n % 2 == 0 { "i1" } else { "missing" },
                &format!("{id}{n}"),
            )
        })
        .collect();
    let Held {
        items,
        holds,
        indexes,
        ..
    } = held(&body, 256, usize::MAX);
    let items = items.unwrap();
    let size = std::mem::size_of::<Item>();
    let texts: usize = items.iter().map(Item::held_bytes).sum();
    for item in &items {
        let failure = if item.failed() { 1 } else { 0 };
        assert!(
            item.held_bytes() >= item.index.len() + item.id.len() + failure,
            "{item:?}"
        );
    }
    assert!(
        items
            .iter()
            .filter(|i| i.failed())
            .all(|i| i.held_bytes() > i.index.len() + i.id.len())
    );
    assert_eq!(
        holds.last().copied(),
        Some(items.capacity() * size + texts + indexes),
        "the last hold is the list, every item's texts and the indexes named"
    );
    assert!(
        holds.windows(2).all(|w| w[0] < w[1]),
        "holds only grow: {holds:?}"
    );
    // The first hold comes before any item exists: the list alone.
    assert!(holds[0] > 0 && holds[0] % size == 0, "{holds:?}");
    assert!(
        holds.len() >= 4,
        "a hold before and after each slice: {holds:?}"
    );
}

/// 200 operations, each naming another index with a 200-byte name: the
/// even ones exist (their names begin with `i`), the odd ones are missing.
fn many_indexes() -> (Vec<String>, String) {
    let names: Vec<String> = (0..200)
        .map(|n| {
            let first = if n % 2 == 0 { 'i' } else { 'm' };
            format!("{first}{}{n}", "x".repeat(200))
        })
        .collect();
    let body = names.iter().map(|name| doc(name, "1")).collect();
    (names, body)
}

#[test]
fn each_index_a_request_names_is_held_with_its_items() {
    // The lookups remembered grow with the request, as its items do.
    let (names, body) = many_indexes();
    let Held {
        items,
        holds,
        indexes,
        ..
    } = held(&body, 4096, usize::MAX);
    let items = items.unwrap();
    // Each name is a key; each index found holds its name and uuid ("u") too.
    let keys: usize = names.iter().map(String::len).sum();
    let found: usize = names
        .iter()
        .filter(|n| n.starts_with('i'))
        .map(|n| n.len() + 1)
        .sum();
    // A table holds at least a slot and a control byte an entry, and a group.
    let slot = std::mem::size_of::<(String, Option<IndexInfo>)>() + 1;
    let least = keys + found + names.len() * slot + 16;
    assert!(indexes >= least, "{indexes} < {least}");
    // And at most twice the buckets seven eighths full would need.
    let most = keys + found + 2 * (names.len() * 8 / 7 + 1) * slot + 16;
    assert!(indexes <= most, "{indexes} > {most}");
    let texts: usize = items.iter().map(Item::held_bytes).sum();
    assert_eq!(
        holds.last().copied(),
        Some(items.capacity() * std::mem::size_of::<Item>() + texts + indexes)
    );
}

#[test]
fn the_indexes_a_request_names_can_fill_its_body() {
    let (names, body) = many_indexes();
    let whole = held(&body, 4096, usize::MAX).items.unwrap();
    let texts: usize = whole.iter().map(Item::held_bytes).sum();
    let listed = whole.capacity() * std::mem::size_of::<Item>() + texts;
    // Room for every item and its texts and half the names, not every index.
    let limit = listed + names.iter().map(String::len).sum::<usize>() / 2;
    let Held { items, answer, .. } = held(&body, 4096, limit);
    let items = items.unwrap();
    assert!(items.len() < 200, "{}", items.len());
    let answer = answer.unwrap();
    assert_eq!(answer["errors"], true, "{answer}");
    let refused = answer["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["index"]["status"] == 429)
        .count();
    assert_eq!(items.len() + refused, 200, "{answer}");
}

#[test]
fn a_body_that_cannot_hold_the_first_slice_ends_the_request() {
    let body: String = (0..20).map(|n| doc("i1", &format!("d{n}"))).collect();
    // Room for less than one item.
    let limit = std::mem::size_of::<Item>() - 1;
    let Held { items, holds, .. } = held(&body, 128, limit);
    assert_eq!(items.unwrap_err().status(), 429);
    assert!(holds.iter().all(|h| *h <= limit), "{holds:?}");
}

#[test]
fn a_hold_refused_after_a_slice_applied_answers_it_and_fails_the_rest() {
    let body: String = (0..20).map(|n| doc("i1", &format!("d{n}"))).collect();
    let limit = 4 * std::mem::size_of::<Item>();
    let Held {
        items,
        answer,
        holds,
        ..
    } = held(&body, 128, limit);
    let applied = items.unwrap().len();
    assert!(
        (1..20).contains(&applied),
        "some, not all, applied: {applied}"
    );
    assert!(holds.iter().all(|h| *h <= limit), "{holds:?}");
    let answer = answer.unwrap();
    assert_eq!(answer["errors"], true);
    let listed = answer["items"].as_array().unwrap();
    assert_eq!(listed.len(), 20, "one item an operation: {answer}");
    for (n, item) in listed.iter().enumerate() {
        let item = &item["index"];
        assert_eq!(item["_index"], "i1");
        assert_eq!(item["_id"], format!("d{n}"), "in request order");
        if n < applied {
            assert_eq!(item["status"], 201, "{item}");
            assert!(item.get("error").is_none(), "{item}");
        } else {
            assert_eq!(item["status"], 429, "{item}");
            assert_eq!(
                item["error"]["type"], "circuit_breaking_exception",
                "{item}"
            );
        }
    }
}

#[test]
fn a_hold_refused_for_a_slice_s_texts_fails_only_what_follows() {
    let id = "x".repeat(300);
    let body: String = (0..6).map(|n| doc("i1", &format!("{id}{n}"))).collect();
    // The list for the first item fits; its 300-byte id does not.
    let limit = std::mem::size_of::<Item>() + 10;
    let Held {
        items,
        answer,
        holds,
        ..
    } = held(&body, 64, limit);
    assert_eq!(items.unwrap().len(), 1, "the first slice applied");
    assert_eq!(holds, vec![std::mem::size_of::<Item>()]);
    let listed = answer.unwrap()["items"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 6);
    assert_eq!(listed[0]["index"]["status"], 201);
    assert!(
        listed[1..].iter().all(|i| i["index"]["status"] == 429),
        "{listed:?}"
    );
}

#[test]
fn a_hold_refused_for_the_last_slice_s_texts_answers_whole() {
    let id = "x".repeat(300);
    let body: String = (0..3).map(|n| doc("i1", &format!("{id}{n}"))).collect();
    // One slice; its list fits and its texts do not.
    let limit = 4 * std::mem::size_of::<Item>();
    let Held { items, answer, .. } = held(&body, 1 << 20, limit);
    assert_eq!(items.unwrap().len(), 3);
    let answer = answer.unwrap();
    assert_eq!(answer["errors"], false, "{answer}");
    assert_eq!(answer["items"].as_array().unwrap().len(), 3);
}

#[test]
fn a_hold_refused_as_the_body_ends_answers_whole() {
    // One operation: its slice is taken before the end of the body is read,
    // and the hold for its id is refused; nothing follows it.
    let id = "x".repeat(300);
    let body = doc("i1", &id);
    let limit = std::mem::size_of::<Item>() + 10;
    let Held { items, answer, .. } = held(&body, 64, limit);
    assert_eq!(items.unwrap().len(), 1);
    let answer = answer.unwrap();
    assert_eq!(answer["errors"], false, "{answer}");
    assert_eq!(answer["items"].as_array().unwrap().len(), 1);
}

#[test]
fn each_operation_left_is_named_as_its_action_names_it() {
    let mut body: String = (0..6).map(|n| doc("i1", &format!("d{n}"))).collect();
    body.push_str("{\"create\":{\"_index\":\"i1\",\"_id\":\"c\"}}\n{\"n\":1}\n");
    body.push_str(
        "{\"index\":{\"_index\":\"i1\",\"_id\":\"o\",\"op_type\":\"create\"}}\n{\"n\":1}\n",
    );
    body.push_str("{\"update\":{\"_index\":\"i1\",\"_id\":\"u\"}}\n{\"doc\":{\"n\":2}}\n");
    body.push_str("{\"delete\":{\"_index\":\"i1\",\"_id\":\"x\"}}\n");
    body.push_str("{\"index\":{\"_index\":\"i2\"}}\n{\"n\":1}\n");
    let limit = 2 * std::mem::size_of::<Item>();
    let Held { items, answer, .. } = held(&body, 64, limit);
    let applied = items.unwrap().len();
    assert!(applied < 6, "{applied}");
    let answer = answer.unwrap();
    let listed = answer["items"].as_array().unwrap();
    assert_eq!(listed.len(), 11, "{answer}");
    let tail: Vec<(String, String, String)> = listed[6..]
        .iter()
        .map(|i| {
            let (action, item) = i.as_object().unwrap().iter().next().unwrap();
            assert_eq!(item["status"], 429, "{i}");
            (
                action.clone(),
                item["_index"].as_str().unwrap().to_owned(),
                item["_id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let want = [
        ("create", "i1", "c"),
        ("create", "i1", "o"),
        ("update", "i1", "u"),
        ("delete", "i1", "x"),
        ("index", "i2", ""),
    ]
    .map(|(a, i, d)| (a.to_owned(), i.to_owned(), d.to_owned()));
    assert_eq!(tail, want);
}

#[test]
fn a_malformed_line_in_the_rest_ends_the_list_with_its_error() {
    let mut body: String = (0..10).map(|n| doc("i1", &format!("d{n}"))).collect();
    body.push_str("not json\n");
    body.push_str(&doc("i1", "after"));
    let limit = 2 * std::mem::size_of::<Item>();
    let Held { items, answer, .. } = held(&body, 64, limit);
    let applied = items.unwrap().len();
    assert!(applied < 10, "{applied}");
    let answer = answer.unwrap();
    assert_eq!(answer["errors"], true);
    let listed = answer["items"].as_array().unwrap();
    assert_eq!(listed.len(), 11, "the ten read, then the error: {answer}");
    for (n, item) in listed[..10].iter().enumerate() {
        assert_eq!(item["index"]["_id"], format!("d{n}"));
    }
    let last = &listed[10]["index"];
    assert_eq!(last["status"], 400, "{last}");
    assert_eq!(last["_id"], "");
    assert!(last["error"]["type"].is_string(), "{last}");
}

/// A target that, on its first write, has another slice queue for the whole
/// budget, so the bulk's next slice waits behind it.
struct Crowding {
    known: Known,
    budget: BulkBudget,
    release: Option<std::sync::mpsc::SyncSender<()>>,
    holder: Option<std::thread::JoinHandle<()>>,
}

impl Target for Crowding {
    fn index(&mut self, name: &str) -> Option<IndexInfo> {
        self.known.index(name)
    }

    fn owner(&mut self, info: &IndexInfo, shard: u32) -> Owner {
        self.known.owner(info, shard)
    }

    fn apply(
        &mut self,
        info: &IndexInfo,
        shard: u32,
        item: &Planned<'_>,
    ) -> Result<Written, Refused> {
        if self.holder.is_none() {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let budget = self.budget.clone();
            self.holder = Some(std::thread::spawn(move || {
                let grant = budget.acquire(usize::MAX, Duration::from_secs(30));
                rx.recv().ok();
                drop(grant);
            }));
            self.release = Some(tx);
            // Queued ahead of the bulk's next slice.
            while self.budget.waiting() == 0 {
                std::thread::yield_now();
            }
        }
        self.known.apply(info, shard, item)
    }

    fn refresh(&mut self, info: &IndexInfo, shard: u32) -> Result<(), String> {
        self.known.refresh(info, shard)
    }

    fn forward(&mut self, n: &str, i: &IndexInfo, s: u32, p: &[Planned<'_>]) -> Vec<ItemResult> {
        self.known.forward(n, i, s, p)
    }
}

#[test]
fn a_later_slice_refused_the_budget_answers_what_applied_and_fails_the_rest() {
    let body: String = (0..12).map(|n| doc("i1", &format!("d{n}"))).collect();
    let budget = BulkBudget::new(1 << 20, 1);
    let config = StreamConfig {
        slice_bytes: 64,
        max_wait: Duration::from_millis(1),
    };
    let mut target = Crowding {
        known: Known::default(),
        budget: budget.clone(),
        release: None,
        holder: None,
    };
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 64];
    let defaults = Defaults::default();
    let mut source = Holding {
        bytes: body.as_bytes(),
        holds: Vec::new(),
        limit: usize::MAX,
        broken: false,
    };
    let mut out = Vec::new();
    {
        let mut bulk = Bulk::new(&mut target, &mut ids, 1, false);
        let rest = stream_charged(
            &mut source,
            &mut buffer,
            &defaults,
            &budget,
            config,
            &mut bulk,
        )
        .unwrap()
        .expect("the next slice was refused");
        assert_eq!(rest.error().status(), 429);
        let items = bulk.finish().unwrap();
        write_open(&mut out, 0, &items, true).unwrap();
        rest.write_rest(&mut source, &mut buffer, &mut out).unwrap();
        out.extend_from_slice(b"]}");
    }
    if let Some(tx) = target.release.take() {
        tx.send(()).unwrap();
    }
    target.holder.take().unwrap().join().unwrap();
    assert_eq!(budget.in_use(), (0, 0), "every grant given back");
    let answer: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(answer["errors"], true);
    let listed = answer["items"].as_array().unwrap();
    assert_eq!(listed.len(), 12, "{answer}");
    let applied = listed
        .iter()
        .take_while(|i| i["index"]["status"] == 201)
        .count();
    assert!((1..12).contains(&applied), "{answer}");
    for (n, item) in listed.iter().enumerate() {
        let item = &item["index"];
        assert_eq!(item["_id"], format!("d{n}"));
        if n >= applied {
            assert_eq!(item["status"], 429, "{item}");
            assert_eq!(item["error"]["type"], "rejected_execution_exception");
        }
    }
}

#[test]
fn a_body_that_fails_in_the_rest_ends_the_list_with_one_failed_item() {
    let body: String = (0..20).map(|n| doc("i1", &format!("d{n}"))).collect();
    let limit = 2 * std::mem::size_of::<Item>();
    let Held { items, answer, .. } = held_from(&body, 64, limit, true);
    let applied = items.unwrap().len();
    assert!(applied < 20, "{applied}");
    let answer = answer.unwrap();
    let listed = answer["items"].as_array().unwrap();
    assert_eq!(
        listed.len(),
        21,
        "every operation read, then the failure: {answer}"
    );
    for (n, item) in listed[applied..20].iter().enumerate() {
        assert_eq!(item["index"]["_id"], format!("d{}", n + applied));
        assert_eq!(item["index"]["status"], 429);
    }
    let last = &listed[20]["index"];
    assert_eq!(last["status"], 400, "{last}");
    assert_eq!(last["error"]["type"], "parse_exception", "{last}");
}
