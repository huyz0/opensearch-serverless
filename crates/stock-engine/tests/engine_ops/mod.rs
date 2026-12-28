//! Runs the recorded operations of `tests/fixtures/engine/ops.json` through
//! a [`LocalShard`], one request each as the recording did, and answers
//! each with the fields `record.py` keeps of Java's answer.

use std::path::{Path, PathBuf};

use oss_shard_engine::{Expect, Outcome, Refused, VersionType};
use oss_stock_engine::engine::{EngineError, LocalShard};
use serde_json::{Value, json};

/// The engine fixtures' directory.
pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/engine")
}

/// A fixture file, parsed.
pub fn read_json(name: &str) -> Value {
    // The fixtures are small files read whole.
    #[allow(clippy::disallowed_methods)]
    let text = std::fs::read(fixtures().join(name)).expect("reads the fixture");
    serde_json::from_slice(&text).expect("parses the fixture")
}

fn expect_of(op: &Value) -> Expect {
    let mut expect = Expect::default();
    if let Some(v) = op["version"].as_i64() {
        expect.version = v;
    }
    if let Some(t) = op["version_type"].as_str() {
        expect.version_type = VersionType::parse(t).expect("a version type");
    }
    if let Some(s) = op["if_seq_no"].as_i64() {
        expect.if_seq_no = s;
    }
    if let Some(t) = op["if_primary_term"].as_i64() {
        expect.if_primary_term = t;
    }
    expect
}

/// Runs every operation, syncing after each as `index.translog.durability:
/// request` does, and answers each as `record.py`'s `keep` does.
pub fn run(shard: &mut LocalShard<'_>, ops: &Value) -> Vec<Value> {
    let ops = ops.as_array().expect("a list of operations");
    let mut answers = Vec::with_capacity(ops.len());
    for op in ops {
        let id = op["id"].as_str().unwrap_or_default();
        let routing = op["routing"].as_str();
        let written = match op["op"].as_str() {
            Some("flush") => {
                shard.flush(true).expect("flushes");
                answers.push(json!({"status": 200}));
                continue;
            }
            Some("index") => shard.index(
                id,
                op["source"].as_str().expect("a source").as_bytes(),
                routing,
                op["create"].as_bool().unwrap_or(false),
                &expect_of(op),
            ),
            Some("delete") => shard.delete(id, routing, &expect_of(op)),
            other => panic!("unknown operation {other:?}"),
        };
        shard.sync().expect("syncs");
        answers.push(match written {
            Ok(w) => json!({
                "status": match w.outcome {
                    Outcome::Created => 201,
                    Outcome::NotFound => 404,
                    Outcome::Updated | Outcome::Deleted => 200,
                },
                "result": w.outcome.name(),
                "_version": w.version,
                "_seq_no": w.seq_no,
                "_primary_term": w.primary_term,
            }),
            Err(EngineError::Refused(Refused::Conflict(_))) => {
                json!({"status": 409, "error": "version_conflict_engine_exception"})
            }
            Err(e) => panic!("operation {op} failed: {e:?}"),
        });
    }
    answers
}
