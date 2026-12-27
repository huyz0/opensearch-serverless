//! What `POST /_serverless/migrations/{id}` asks for, checked before
//! anything is written.

use std::collections::HashMap;

use oss_doc::mapping::json::{Json, parse};
use oss_doc::mapping::{DEFAULT_DATE_FORMAT, FieldType, Formats, Leaf, Mapping, NumType};
use oss_writer::bulk::{IndexInfo, Owner};

use crate::alias_route::AliasService;
use crate::writer::WriterRole;
use crate::writer::migrate::subset::{Kind, Subset};

/// The longest migration id.
pub(super) const MAX_ID_BYTES: usize = 128;

/// A migration the request may start.
pub(super) struct Start {
    pub source: IndexInfo,
    pub target: String,
    pub target_uuid: String,
    pub query: Option<Json>,
    pub subset: Option<Subset>,
    pub kinds: HashMap<String, Kind>,
    pub wait_for_signal: Option<String>,
}

/// Refuses an id that could not be a register's last path part.
pub(super) fn check_id(id: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if id.is_empty() || id.len() > MAX_ID_BYTES || !id.chars().all(plain) || id.starts_with('.') {
        // ALLOC: error path; one message.
        return Err(format!(
            "migration id [{id}] must be 1 to {MAX_ID_BYTES} letters, digits, '-', '_' or '.', \
             not starting with '.'"
        ));
    }
    Ok(())
}

fn text<'a>(body: &'a Json, key: &str) -> Result<Option<&'a str>, String> {
    match body.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(s)) => Ok(Some(s)),
        // ALLOC: error path; one message.
        Some(_) => Err(format!("[{key}] must be a string")),
    }
}

/// Checks the request `body` against what `role` and `aliases` know.
///
/// # Errors
///
/// The reason it is refused, for a 400.
pub(super) fn check(
    role: &WriterRole,
    aliases: &AliasService,
    body: &[u8],
) -> Result<Start, String> {
    let body = parse(body).map_err(|e| format!("the body is not JSON: {e}"))?;
    let Json::Obj(members) = &body else {
        return Err("the body must be an object".to_owned());
    };
    for (key, _) in members {
        if !matches!(
            key.as_str(),
            "source" | "target" | "mode" | "query" | "wait_for_signal"
        ) {
            // ALLOC: error path; one message.
            return Err(format!("unknown field [{key}]"));
        }
    }
    match text(&body, "mode")? {
        None | Some("copy") => {}
        Some("move") => return Err("[mode] move is not supported yet: use copy".to_owned()),
        // ALLOC: error path; one message.
        Some(other) => return Err(format!("[mode] must be copy, not [{other}]")),
    }
    let source = text(&body, "source")?.ok_or("[source] is required")?;
    let target = text(&body, "target")?.ok_or("[target] is required")?;
    if source == target {
        return Err("[source] and [target] name the same index".to_owned());
    }
    let source = role
        .index_info(source)
        // ALLOC: error path; one message.
        .ok_or_else(|| format!("no such index [{source}]"))?;
    check_source(role, &source)?;
    let target_info = role
        .index_info(target)
        // ALLOC: error path; one message.
        .ok_or_else(|| format!("no such index [{target}]"))?;
    if target_info.uuid == source.uuid {
        return Err("[source] and [target] name the same index".to_owned());
    }
    if target_info.final_pipeline.is_some() {
        // ALLOC: error path; one message.
        return Err(format!(
            "target [{target}] has a final pipeline, which a migration's writes would skip"
        ));
    }
    if role.migration_holds(&target_info.uuid) {
        // ALLOC: error path; one message.
        return Err(format!(
            "target [{target}] is the source of a running migration"
        ));
    }
    let wait_for_signal = text(&body, "wait_for_signal")?.map(str::to_owned);
    if let Some(signal) = &wait_for_signal {
        check_id(signal).map_err(|e| format!("[wait_for_signal]: {e}"))?;
    }
    let query = body.get("query").filter(|q| **q != Json::Null).cloned();
    let (subset, kinds) = match &query {
        None => (None, HashMap::new()),
        Some(q) => {
            let subset = Subset::parse(q)?;
            let meta = aliases
                .index_meta(target)?
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("no such index [{target}]"))?;
            let mapping = Mapping::from_descriptor(meta.mapping.as_deref())
                .map_err(|e| format!("the target's mapping could not be read: {e}"))?;
            let kinds = kinds_of(&subset, &mapping)?;
            (Some(subset), kinds)
        }
    };
    Ok(Start {
        source,
        target: target.to_owned(),
        target_uuid: target_info.uuid,
        query,
        subset,
        kinds,
        wait_for_signal,
    })
}

/// Refuses a source a migration cannot copy yet: one on the quorum log, with units,
/// or with a shard another node writes.
fn check_source(role: &WriterRole, source: &IndexInfo) -> Result<(), String> {
    if source.quorum_logged || !source.caps.segments_in_bucket {
        // ALLOC: error path; one message.
        return Err(format!(
            "source [{}] is not a hybrid index on the object-store write log",
            source.name
        ));
    }
    if source.layout.is_some() {
        // ALLOC: error path; one message.
        return Err(format!("source [{}] has split units", source.name));
    }
    if role.migration_holds(&source.uuid) {
        // ALLOC: error path; one message.
        return Err(format!("source [{}] is already migrating", source.name));
    }
    for shard in 0..source.shards {
        if let Owner::Node(node) = role.owner(source, shard) {
            // ALLOC: error path; one message.
            return Err(format!(
                "shard [{}][{shard}] is written by [{node}]: start the migration there",
                source.name
            ));
        }
    }
    Ok(())
}

/// How the target compares each field `subset` names.
fn kinds_of(subset: &Subset, mapping: &Mapping) -> Result<HashMap<String, Kind>, String> {
    // ALLOC: one entry a field the query names, bounded by MAX_CLAUSES.
    let mut fields = Vec::new();
    subset.fields(&mut fields);
    let leaves = mapping.leaves();
    // ALLOC: one entry a field the query names.
    let mut kinds = HashMap::new();
    for field in fields {
        let leaf = find(&leaves, field)
            // ALLOC: error path; one message.
            .ok_or_else(|| format!("field [{field}] is not mapped in the target"))?;
        kinds.insert(field.to_owned(), kind_of(field, leaf)?);
    }
    Ok(kinds)
}

fn find<'a>(leaves: &[(String, &'a Leaf)], field: &str) -> Option<&'a Leaf> {
    leaves.iter().find_map(|(name, leaf)| {
        if name == field {
            return Some(*leaf);
        }
        let sub = field.strip_prefix(name.as_str())?.strip_prefix('.')?;
        leaf.multi_fields()
            .iter()
            .find(|(n, _)| n == sub)
            .map(|(_, l)| l)
    })
}

fn kind_of(field: &str, leaf: &Leaf) -> Result<Kind, String> {
    let named = |what: &str| -> String {
        // ALLOC: error path; one message.
        format!(
            "field [{field}] is {what}: a migration query compares keyword, numeric, date or boolean fields"
        )
    };
    match leaf.ty() {
        FieldType::Keyword => {
            let normalizer = leaf.get("normalizer").and_then(|v| v.text());
            if normalizer.is_some_and(|n| n != "default") {
                return Err(named("a keyword with a normalizer"));
            }
            Ok(Kind::Keyword)
        }
        FieldType::Number(NumType::HalfFloat | NumType::ScaledFloat) => Err(named(
            "a half_float or scaled_float, whose values are rounded",
        )),
        FieldType::Number(t) => Ok(Kind::of_number(t)),
        FieldType::Date => {
            let pattern = leaf
                .get("format")
                .and_then(|v| v.text())
                .unwrap_or(DEFAULT_DATE_FORMAT);
            Formats::parse(pattern)
                .map(Kind::Date)
                .ok_or_else(|| named("a date in formats this node cannot read"))
        }
        FieldType::Boolean => Ok(Kind::Boolean),
        _ => Err(named(leaf.type_name())),
    }
}
