//! `BulkResponse` as stock OpenSearch renders it: `took`, `errors`, and
//! each item's outcome or failure, keyed by its action.

use std::io::{self, Write};

use oss_rest::{Exception, Meta, write_json_str};

use crate::index::{Outcome, Refused, Written};

use super::run::IndexInfo;
use crate::mapping::MappingError;

/// What became of one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemResult {
    /// The shard wrote it.
    Written {
        /// The engine's answer.
        written: Written,
        /// Whether the request refreshed its shard (`?refresh=true`).
        forced_refresh: bool,
    },
    /// An update that changed nothing.
    Noop {
        /// The document's `_version`.
        version: i64,
        /// Its `_seq_no`.
        seq_no: i64,
        /// Its `_primary_term`.
        primary_term: i64,
    },
    /// It failed, alone: the rest of the request went on.
    Failed {
        /// The item's HTTP status.
        status: u16,
        /// The failure, as `error`.
        error: Exception,
    },
}

/// One item of the response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The action name it is keyed by: an `index` with `op_type=create` is
    /// a `create`.
    pub action: &'static str,
    /// `_index`.
    pub index: String,
    /// `_id`.
    pub id: String,
    /// The outcome.
    pub result: ItemResult,
}

impl Item {
    /// About how many heap bytes the item holds beyond its own size: its
    /// index and id, and a failure's exception.
    pub fn held_bytes(&self) -> usize {
        let error = match &self.result {
            ItemResult::Failed { error, .. } => error.held_bytes(),
            ItemResult::Written { .. } | ItemResult::Noop { .. } => 0,
        };
        self.index
            .capacity()
            .saturating_add(self.id.capacity())
            .saturating_add(error)
    }

    /// Whether the item failed.
    pub fn failed(&self) -> bool {
        matches!(self.result, ItemResult::Failed { .. })
    }
}

/// A failure of the item's own shard (a version conflict), which names
/// the index, the shard and the index's uuid.
pub fn shard_failure(
    kind: &'static str,
    reason: String,
    index: &str,
    shard: u32,
    uuid: &str,
) -> Exception {
    Exception::new(kind, reason)
        // ALLOC: three short fields an item that failed.
        .with_meta("index", Meta::Str(index.to_owned()))
        .with_meta("shard", Meta::Str(shard.to_string()))
        .with_meta("index_uuid", Meta::Str(uuid.to_owned()))
}

/// A document or mapping refusal as its exception chain.
pub fn mapping_failure(e: &MappingError) -> Exception {
    // ALLOC: the refusal's message; an item that failed.
    let mut out = if e.ty == oss_doc::mapping::JAVA_PARSE {
        Exception::new("parse_exception", e.reason.clone()).plain()
    } else {
        Exception::new(e.ty, e.reason.clone())
    };
    if let Some(cause) = &e.caused_by {
        out = out.caused_by(mapping_failure(cause));
    }
    out
}

/// The status OpenSearch gives a refusal of this type.
pub fn mapping_status(e: &MappingError) -> u16 {
    match e.ty {
        "illegal_state_exception" => 500,
        "extension_busy" | "circuit_breaking_exception" => 429,
        "extension_malformed" => 502,
        _ => 400,
    }
}

/// The engine's answer for one item as its result.
pub fn item_result(result: Result<Written, Refused>, info: &IndexInfo, shard: u32) -> ItemResult {
    match result {
        Ok(written) => ItemResult::Written {
            written,
            forced_refresh: false,
        },
        Err(Refused::Conflict(reason)) => ItemResult::Failed {
            status: 409,
            error: shard_failure(
                "version_conflict_engine_exception",
                reason,
                &info.name,
                shard,
                &info.uuid,
            ),
        },
        Err(Refused::Mapping(e)) => ItemResult::Failed {
            status: mapping_status(&e),
            error: mapping_failure(&e),
        },
    }
}

fn result_name(outcome: Outcome) -> &'static str {
    outcome.name()
}

fn status_of(outcome: Outcome) -> u16 {
    match outcome {
        Outcome::Created => 201,
        Outcome::Updated | Outcome::Deleted => 200,
        Outcome::NotFound => 404,
    }
}

/// Writes the response body for `items`, `took` milliseconds after the
/// request arrived.
///
/// # Errors
///
/// The writer's.
pub fn write(out: &mut dyn Write, took: u64, items: &[Item]) -> io::Result<()> {
    write_open(out, took, items, false)?;
    out.write_all(b"]}")
}

/// Writes the response body for `items` up to the end of the item list,
/// which the caller closes with `]}` after any items it adds;
/// `more_failed` says those will include a failure.
///
/// # Errors
///
/// The writer's.
pub fn write_open(
    out: &mut dyn Write,
    took: u64,
    items: &[Item],
    more_failed: bool,
) -> io::Result<()> {
    let errors = more_failed || items.iter().any(Item::failed);
    write!(out, "{{\"took\":{took},\"errors\":{errors},\"items\":[")?;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        write_item(out, item)?;
    }
    Ok(())
}

/// Writes, each after a comma, a failed item with `status` and `error` for
/// each of `ops`: operations a bulk did not apply. An item without an id
/// answers an empty one: none was given to it.
pub(super) fn write_unapplied(
    out: &mut dyn Write,
    ops: &[super::Op],
    status: u16,
    error: &Exception,
) -> io::Result<()> {
    for op in ops {
        let a = &op.action;
        let action = if a.kind == super::Kind::Index && a.create {
            "create"
        } else {
            a.kind.name()
        };
        out.write_all(b",{")?;
        write_json_str(out, action)?;
        out.write_all(b":{\"_index\":")?;
        write_json_str(out, a.index.as_deref().unwrap_or_default())?;
        out.write_all(b",\"_id\":")?;
        write_json_str(out, a.id.as_deref().unwrap_or_default())?;
        write!(out, ",\"status\":{status},\"error\":{{")?;
        error.write_members(out, true)?;
        out.write_all(b"}}}")?;
    }
    Ok(())
}

/// Writes, after a comma, the one failed item that ends a list whose rest
/// could not be read: it names no operation, so its index and id are empty.
pub(super) fn write_failed_rest(
    out: &mut dyn Write,
    status: u16,
    error: &Exception,
) -> io::Result<()> {
    write!(
        out,
        ",{{\"index\":{{\"_index\":\"\",\"_id\":\"\",\"status\":{status},\"error\":{{"
    )?;
    error.write_members(out, true)?;
    out.write_all(b"}}}")
}

/// The HTTP status of the single-document answer for `item`.
pub fn doc_status(item: &Item) -> u16 {
    match &item.result {
        ItemResult::Written { written, .. } => status_of(written.outcome),
        ItemResult::Noop { .. } => 200,
        ItemResult::Failed { status, .. } => *status,
    }
}

/// Writes `item` as the single-document APIs answer it: `_index`, `_id`,
/// `_version`, `result`, `_shards`, `_seq_no` and `_primary_term`, or the
/// failure as `error` and `status`.
///
/// # Errors
///
/// The writer's.
pub fn write_doc(out: &mut dyn Write, item: &Item) -> io::Result<()> {
    match &item.result {
        ItemResult::Written {
            written,
            forced_refresh,
        } => {
            out.write_all(b"{\"_index\":")?;
            write_json_str(out, &item.index)?;
            out.write_all(b",\"_id\":")?;
            write_json_str(out, &item.id)?;
            write!(out, ",\"_version\":{},\"result\":", written.version)?;
            write_json_str(out, result_name(written.outcome))?;
            if *forced_refresh {
                out.write_all(b",\"forced_refresh\":true")?;
            }
            write!(
                out,
                ",\"_shards\":{{\"total\":1,\"successful\":1,\"failed\":0}},\"_seq_no\":{},\"_primary_term\":{}}}",
                written.seq_no, written.primary_term
            )
        }
        ItemResult::Noop {
            version,
            seq_no,
            primary_term,
        } => {
            out.write_all(b"{\"_index\":")?;
            write_json_str(out, &item.index)?;
            out.write_all(b",\"_id\":")?;
            write_json_str(out, &item.id)?;
            write!(
                out,
                ",\"_version\":{version},\"result\":\"noop\",\"_shards\":{{\"total\":0,\"successful\":0,\"failed\":0}}"
            )?;
            write_seq(out, *seq_no, *primary_term)?;
            out.write_all(b"}")
        }
        ItemResult::Failed { status, error } => {
            out.write_all(b"{\"error\":{\"root_cause\":[{")?;
            error.root().write_members(out, false)?;
            out.write_all(b"}],")?;
            error.write_members(out, true)?;
            write!(out, "}},\"status\":{status}}}")
        }
    }
}

/// `_seq_no` and `_primary_term`, which a response leaves out while the
/// sequence number is unassigned (negative), as `DocWriteResponse` does.
fn write_seq(out: &mut dyn Write, seq_no: i64, primary_term: i64) -> io::Result<()> {
    if seq_no >= 0 {
        write!(
            out,
            ",\"_seq_no\":{seq_no},\"_primary_term\":{primary_term}"
        )?;
    }
    Ok(())
}

fn write_item(out: &mut dyn Write, item: &Item) -> io::Result<()> {
    out.write_all(b"{")?;
    write_json_str(out, item.action)?;
    out.write_all(b":{\"_index\":")?;
    write_json_str(out, &item.index)?;
    out.write_all(b",\"_id\":")?;
    write_json_str(out, &item.id)?;
    match &item.result {
        ItemResult::Written {
            written,
            forced_refresh,
        } => {
            write!(out, ",\"_version\":{},\"result\":", written.version)?;
            write_json_str(out, result_name(written.outcome))?;
            if *forced_refresh {
                out.write_all(b",\"forced_refresh\":true")?;
            }
            write!(
                out,
                ",\"_shards\":{{\"total\":1,\"successful\":1,\"failed\":0}},\"_seq_no\":{},\"_primary_term\":{},\"status\":{}",
                written.seq_no,
                written.primary_term,
                status_of(written.outcome)
            )?;
        }
        ItemResult::Noop {
            version,
            seq_no,
            primary_term,
        } => {
            write!(
                out,
                ",\"_version\":{version},\"result\":\"noop\",\"_shards\":{{\"total\":0,\"successful\":0,\"failed\":0}}"
            )?;
            write_seq(out, *seq_no, *primary_term)?;
            out.write_all(b",\"status\":200")?;
        }
        ItemResult::Failed { status, error } => {
            write!(out, ",\"status\":{status},\"error\":{{")?;
            error.write_members(out, true)?;
            out.write_all(b"}")?;
        }
    }
    out.write_all(b"}}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_illegal_state_is_a_server_error() {
        let refusal = |ty| MappingError {
            ty,
            reason: String::new(),
            caused_by: None,
        };
        assert_eq!(mapping_status(&refusal("illegal_state_exception")), 500);
        assert_eq!(mapping_status(&refusal("mapper_parsing_exception")), 400);
    }

    // docs/specs/extension-analyzer AC-2, AC-16: a failed module call answers by what a caller can do.
    #[test]
    fn a_failed_module_call_answers_by_its_kind() {
        let refusal = |ty| MappingError {
            ty,
            reason: String::new(),
            caused_by: None,
        };
        assert_eq!(mapping_status(&refusal("extension_busy")), 429);
        assert_eq!(mapping_status(&refusal("extension_malformed")), 502);
        assert_eq!(mapping_status(&refusal("extension_failed")), 400);
    }

    #[test]
    fn a_failed_single_document_answer_names_its_root_cause() {
        let refusal = MappingError::mapper_parsing("failed to parse").caused_by(
            MappingError::opensearch_parse("bad point")
                .caused_by(MappingError::illegal_argument("bad point")),
        );
        let item = Item {
            action: "index",
            index: "i".to_owned(),
            id: "1".to_owned(),
            result: ItemResult::Failed {
                status: 400,
                error: mapping_failure(&refusal),
            },
        };
        let mut out = Vec::new();
        write_doc(&mut out, &item).expect("writes");
        let got: serde_json::Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(
            got["error"]["root_cause"],
            serde_json::json!([{"type": "parse_exception", "reason": "bad point"}])
        );
        assert_eq!(got["status"], 400);
    }
}
