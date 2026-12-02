//! What each bulk item and the request answer: the refresh a write asks
//! for, the checks on an item of a later slice, the index an item names
//! that does not exist, the sizes an id may have, and the bytes the items
//! are held at.

// ARITH: test counts and sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::time::Duration;

use oss_writer::bulk::{
    Bulk, BulkBudget, ChargedBody, Defaults, IdGenerator, IndexInfo, Item, ItemResult, Owner,
    Planned, StreamConfig, Target, stream, stream_charged, write_open, write_response,
};
use oss_writer::index::{Outcome, Refused, Written};
use serde_json::Value;

/// Accepts every write to indexes named `i...`, refuses to know any other
/// index, and remembers the shards it was asked to refresh.
#[derive(Default)]
struct Known {
    refreshed: Vec<(String, u32)>,
    /// Whether deletes find nothing.
    delete_misses: bool,
}

impl Target for Known {
    fn index(&mut self, name: &str) -> Option<IndexInfo> {
        name.starts_with('i').then(|| IndexInfo {
            name: name.into(),
            uuid: "u".into(),
            shards: 2,
            partition_size: 1,
            routing_shards: 2,
            routing_required: false,
            write_block: Default::default(),
            default_pipeline: None,
            final_pipeline: None,
        })
    }

    fn owner(&mut self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn apply(&mut self, _: &IndexInfo, _: u32, item: &Planned<'_>) -> Result<Written, Refused> {
        let outcome = if self.delete_misses && item.op.source.is_empty() {
            Outcome::NotFound
        } else {
            Outcome::Created
        };
        Ok(Written {
            outcome,
            version: 1,
            seq_no: 0,
            primary_term: 1,
        })
    }

    fn refresh(&mut self, info: &IndexInfo, shard: u32) -> Result<(), String> {
        self.refreshed.push((info.name.clone(), shard));
        Ok(())
    }

    fn forward(&mut self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        unreachable!("every shard is local")
    }
}

/// The response to `body`, and the shards the target refreshed.
fn run(body: &str, slice_bytes: usize, refresh: bool) -> (Value, Vec<(String, u32)>) {
    let budget = BulkBudget::new(1 << 20, 2);
    let config = StreamConfig {
        slice_bytes,
        max_wait: Duration::from_secs(5),
    };
    let mut target = Known::default();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 7];
    let items = {
        let mut bulk = Bulk::new(&mut target, &mut ids, 1, refresh);
        stream(
            &mut body.as_bytes(),
            &mut buffer,
            &Defaults::default(),
            &budget,
            config,
            &mut bulk,
        )
        .unwrap();
        bulk.finish().unwrap()
    };
    let mut out = Vec::new();
    write_response(&mut out, 0, &items).unwrap();
    (serde_json::from_slice(&out).unwrap(), target.refreshed)
}

fn doc(index: &str, id: &str) -> String {
    format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n")
}

#[test]
fn a_refresh_reaches_each_written_shard_once_and_marks_the_items() {
    let body: String = (0..6).map(|n| doc("ia", &n.to_string())).collect();
    let (response, refreshed) = run(&body, 1 << 20, true);
    let mut shards: Vec<u32> = refreshed.iter().map(|(_, s)| *s).collect();
    shards.sort_unstable();
    let before = shards.len();
    shards.dedup();
    assert_eq!(
        before,
        shards.len(),
        "a shard is refreshed once: {refreshed:?}"
    );
    assert!(!refreshed.is_empty());
    for item in response["items"].as_array().unwrap() {
        assert_eq!(item["index"]["forced_refresh"], true);
    }
    // Each slice applies on its own: a shard written by two is still
    // refreshed once.
    let (_, refreshed) = run(&body, 1, true);
    let mut seen = refreshed.clone();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), refreshed.len(), "{refreshed:?}");
    // Without the flag nothing is refreshed or marked.
    let (response, refreshed) = run(&body, 1 << 20, false);
    assert!(refreshed.is_empty());
    assert!(
        response["items"][0]["index"]
            .get("forced_refresh")
            .is_none()
    );
}

#[test]
fn a_shard_whose_writes_all_failed_is_not_refreshed() {
    // Only an item that wrote asks for a refresh: this index does not exist.
    let (_, refreshed) = run(&doc("zz", "1"), 1 << 20, true);
    assert!(refreshed.is_empty());
}

#[test]
fn an_item_of_a_later_slice_that_fails_the_checks_fails_alone() {
    // A one-byte slice sends each operation on its own: the second is an
    // `index` with an external version and no id.
    let body = format!(
        "{}{{\"delete\":{{\"_index\":\"ia\"}}}}\n{}",
        doc("ia", "1"),
        doc("ia", "3")
    );
    let (response, _) = run(&body, 1, false);
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["index"]["status"], 201);
    assert_eq!(items[1]["delete"]["status"], 400);
    assert_eq!(
        items[1]["delete"]["error"]["type"],
        "action_request_validation_exception"
    );
    assert_eq!(items[2]["index"]["status"], 201);
}

#[test]
fn a_missing_index_answers_as_stock_answers_it() {
    let missing = |extra: &str| {
        format!("{{\"index\":{{\"_index\":\"zz\",\"_id\":\"1\"{extra}}}}}\n{{\"n\":1}}\n")
    };
    let (plain, _) = run(&missing(""), 1 << 20, false);
    let e = &plain["items"][0]["index"]["error"];
    assert_eq!(plain["items"][0]["index"]["status"], 404);
    assert_eq!(e["type"], "index_not_found_exception");
    assert_eq!(e["reason"], "no such index [zz]");
    assert_eq!(e["resource.type"], "index_expression");
    assert_eq!(e["resource.id"], "zz");
    assert_eq!(e["index_uuid"], "_na_");
    let (aliased, _) = run(&missing(",\"require_alias\":true"), 1 << 20, false);
    let e = &aliased["items"][0]["index"]["error"];
    assert_eq!(
        e["reason"],
        "no such index [zz] and [require_alias] request flag is [true] and [zz] is not an alias"
    );
    assert!(e.get("resource.type").is_none());
    assert!(e.get("resource.id").is_none());
    assert_eq!(e["index"], "zz");
}

#[test]
fn an_id_may_be_512_bytes_and_not_more() {
    let ok = "a".repeat(512);
    let (response, _) = run(&doc("ia", &ok), 1 << 20, false);
    assert_eq!(response["items"][0]["index"]["status"], 201);
    let long = "a".repeat(513);
    let result = std::panic::catch_unwind(|| run(&doc("ia", &long), 1 << 20, false));
    // The whole request is refused, so `run` (which unwraps) panics.
    assert!(result.is_err());
}

/// A body that records each hold's running total and refuses one past `limit`.
struct Holding<'a> {
    bytes: &'a [u8],
    holds: Vec<usize>,
    limit: usize,
}

impl std::io::Read for Holding<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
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
}

fn held(body: &str, slice_bytes: usize, limit: usize) -> Held {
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
    let (items, unapplied) = match streamed {
        Ok(unapplied) => (bulk.finish(), unapplied),
        Err(e) => (Err(e), None),
    };
    let answer = items.as_ref().ok().map(|items| {
        let mut out = Vec::new();
        write_open(&mut out, 0, items, unapplied.is_some()).unwrap();
        if let Some(rest) = unapplied {
            rest.write_rest(&mut source, &mut buffer, &budget, config, &mut out)
                .unwrap();
        }
        out.extend_from_slice(b"]}");
        serde_json::from_slice(&out).unwrap()
    });
    Held {
        items,
        answer,
        holds: source.holds,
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
    let Held { items, holds, .. } = held(&body, 256, usize::MAX);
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
        Some(items.capacity() * size + texts),
        "the last hold is the list and every item's texts"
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
