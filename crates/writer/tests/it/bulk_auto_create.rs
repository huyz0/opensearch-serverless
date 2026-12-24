//! docs/specs/write-auto-create: an item that names no index asks the target
//! to make it, once a name, and the target's refusal fails that item alone.

use std::collections::BTreeSet;
use std::time::Duration;

use oss_rest::Exception;
use oss_writer::bulk::{
    Bulk, BulkBudget, Defaults, IdGenerator, IndexInfo, ItemResult, Owner, Planned, StreamConfig,
    Target, stream, write_response,
};
use oss_writer::index::{Outcome, Refused, Written};
use serde_json::Value;

/// Holds the indexes it has made; asked to make `refused`, it refuses.
#[derive(Default)]
struct Making {
    held: BTreeSet<String>,
    asked: Vec<String>,
    refused: &'static str,
}

impl Target for Making {
    fn index(&mut self, name: &str) -> Option<IndexInfo> {
        self.held.contains(name).then(|| IndexInfo {
            name: name.into(),
            uuid: "u".into(),
            shards: 1,
            layout: None,
            partition_size: 1,
            routing_shards: 1,
            routing_required: false,
            write_block: Default::default(),
            read_block: false,
            split_max_bytes: None,
            min_copies: None,
            spare: None,
            copy_gate: None,
            quorum_logged: false,
            caps: oss_format::EngineCaps::HYBRID,
            default_pipeline: None,
            final_pipeline: None,
            merge: Default::default(),
        })
    }

    fn resolve(&mut self, name: &str) -> Result<Option<IndexInfo>, Exception> {
        if name == "unreadable" {
            return Err(oss_writer::bulk::lookup_unavailable(
                name,
                "store unavailable",
            ));
        }
        Ok(self.index(name))
    }

    fn auto_create(&mut self, name: &str) -> Result<bool, (u16, Exception)> {
        self.asked.push(name.to_owned());
        if name == self.refused {
            return Err((400, Exception::new("invalid_index_name_exception", "no")));
        }
        if name == "never" {
            return Ok(false);
        }
        self.held.insert(name.to_owned());
        Ok(true)
    }

    fn owner(&mut self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn apply(&mut self, _: &IndexInfo, _: u32, _: &Planned<'_>) -> Result<Written, Refused> {
        Ok(Written {
            outcome: Outcome::Created,
            version: 1,
            seq_no: 0,
            primary_term: 1,
        })
    }

    fn refresh(&mut self, _: &IndexInfo, _: u32) -> Result<(), String> {
        Ok(())
    }

    fn forward(&mut self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        unreachable!("every shard is local")
    }
}

fn run(body: &str) -> (Value, Making) {
    let budget = BulkBudget::new(1 << 20, 2);
    let config = StreamConfig {
        slice_bytes: 64,
        max_wait: Duration::from_secs(5),
    };
    let mut target = Making {
        refused: "bad",
        ..Making::default()
    };
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 16];
    let items = {
        let mut bulk = Bulk::new(&mut target, &mut ids, 1, false);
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
    (serde_json::from_slice(&out).unwrap(), target)
}

fn statuses(response: &Value) -> Vec<u64> {
    response["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            i.as_object().unwrap().values().next().unwrap()["status"]
                .as_u64()
                .unwrap()
        })
        .collect()
}

// AC-6
#[test]
fn each_missing_name_is_made_once_and_a_refusal_fails_its_item_alone() {
    let body = "\
{\"index\":{\"_index\":\"a\",\"_id\":\"1\"}}\n{\"x\":1}\n\
{\"create\":{\"_index\":\"a\",\"_id\":\"2\"}}\n{\"x\":1}\n\
{\"index\":{\"_index\":\"bad\",\"_id\":\"1\"}}\n{\"x\":1}\n\
{\"index\":{\"_index\":\"never\",\"_id\":\"1\"}}\n{\"x\":1}\n\
{\"update\":{\"_index\":\"b\",\"_id\":\"1\"}}\n{\"doc\":{\"x\":1}}\n\
{\"index\":{\"_index\":\"bad\",\"_id\":\"2\"}}\n{\"x\":1}\n\
{\"index\":{\"_index\":\"never\",\"_id\":\"2\"}}\n{\"x\":1}\n";
    let (response, target) = run(body);
    let got = statuses(&response);
    assert_eq!(got.first(), Some(&201), "{response}");
    assert_eq!(got.get(1), Some(&201), "{response}");
    assert_eq!(got.get(2), Some(&400), "{response}");
    assert_eq!(got.get(3), Some(&404), "{response}");
    assert_eq!(
        response["items"][2]["index"]["error"]["type"],
        "invalid_index_name_exception"
    );
    assert_eq!(
        response["items"][3]["index"]["error"]["type"],
        "index_not_found_exception"
    );
    assert_eq!(
        target.asked,
        ["a", "bad", "never", "b"],
        "a name is asked once, made or refused"
    );
}

// AC-3
#[test]
fn a_delete_and_a_require_alias_item_never_ask_the_target() {
    let body = "\
{\"delete\":{\"_index\":\"d\",\"_id\":\"1\"}}\n\
{\"index\":{\"_index\":\"r\",\"_id\":\"1\",\"require_alias\":true}}\n{\"x\":1}\n";
    let (response, target) = run(body);
    assert_eq!(statuses(&response), [404, 404], "{response}");
    assert!(target.asked.is_empty(), "{:?}", target.asked);
}

// AC-6
#[test]
fn one_request_makes_at_most_a_hundred_indexes() {
    let mut body = String::new();
    for n in 0..101 {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"i{n}\",\"_id\":\"1\"}}}}\n{{\"x\":1}}\n"
        ));
    }
    let (response, target) = run(&body);
    let got = statuses(&response);
    assert_eq!(got.iter().filter(|s| **s == 201).count(), 100, "{response}");
    assert_eq!(got.last(), Some(&400), "{response}");
    assert_eq!(target.asked.len(), 100);
}

// docs/specs/ebs-own-reopen AC-7
#[test]
fn a_name_the_store_could_not_look_up_fails_503_and_is_never_made() {
    let (response, target) = run(
        "{\"index\":{\"_index\":\"unreadable\"}}\n{}\n{\"index\":{\"_index\":\"fresh\"}}\n{}\n",
    );
    assert_eq!(statuses(&response), [503, 201], "{response}");
    assert_eq!(target.asked, ["fresh"], "the unreadable name is not made");
    let error = &response["items"][0]["index"]["error"];
    assert_eq!(error["type"], "store_unavailable_exception", "{error}");
}
