//! What `POST /_serverless/migrations/{id}` asks for, checked before
//! anything is written.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use oss_doc::mapping::Mapping;
use oss_doc::mapping::json::{Json, parse};
use oss_writer::bulk::{IndexInfo, Owner};

use oss_reader::subset_count::MatchCount;

use crate::alias_route::AliasService;
use crate::writer::WriterRole;
use crate::writer::migrate::subset::{Kind, Subset};

/// The longest migration id.
pub(super) const MAX_ID_BYTES: usize = 128;

/// A migration the request may start.
pub(super) struct Start {
    pub source: IndexInfo,
    pub target: String,
    pub target_info: IndexInfo,
    pub query: Option<Json>,
    pub matching: Option<MatchCount>,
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
        return Err(format!("target [{target}] is migrating on this node"));
    }
    let wait_for_signal = text(&body, "wait_for_signal")?.map(str::to_owned);
    if let Some(signal) = &wait_for_signal {
        check_id(signal).map_err(|e| format!("[wait_for_signal]: {e}"))?;
    }
    let query = body.get("query").filter(|q| **q != Json::Null).cloned();
    let (subset, kinds, matching) = match &query {
        None => (None, HashMap::new(), None),
        Some(q) => {
            let subset = Subset::parse(q)?;
            let target_mapping = mapping_of(aliases, target)?;
            let source_mapping = mapping_of(aliases, &source.name)?;
            let kinds = super::fields::kinds(&subset, &source_mapping, &target_mapping)?;
            let matching = match_count(q, &source_mapping)?;
            (Some(subset), kinds, Some(matching))
        }
    };
    Ok(Start {
        source,
        target: target.to_owned(),
        target_info,
        query,
        matching,
        subset,
        kinds,
        wait_for_signal,
    })
}

/// The mapping of index `name`, as its descriptor holds it.
fn mapping_of(aliases: &AliasService, name: &str) -> Result<Mapping, String> {
    let meta = aliases
        .index_meta(name)?
        // ALLOC: error path; one message.
        .ok_or_else(|| format!("no such index [{name}]"))?;
    Mapping::from_descriptor(meta.mapping.as_deref())
        // ALLOC: error path; one message.
        .map_err(|e| format!("the mapping of [{name}] could not be read: {e}"))
}

/// The count of the source documents `query` matches, over `mapping`.
fn match_count(query: &Json, mapping: &Mapping) -> Result<MatchCount, String> {
    let mut pins = mapping.ext_analyzer_names();
    pins.extend(mapping.custom_analyzer_names());
    let reader = oss_reader::mapping::Mapping::from_json_pinned(&mapping.to_json(), &pins)
        // ALLOC: error path; one message.
        .map_err(|e| format!("the source's mapping could not be read for its count: {e}"))?;
    let count = MatchCount::new(&query.to_json(), reader)
        .and_then(|c| c.check().map(|()| c))
        // ALLOC: error path; one message.
        .map_err(|e| format!("[query] could not be counted on the source: {e}"))?;
    Ok(count)
}

/// How long the start waits for a node to count a target shard.
const START_COUNT_WAIT: Duration = Duration::from_secs(30);

/// The live documents target `target` holds, which a start requires to
/// be none: the check before the cutover compares them with the source's
/// moved documents. Opens a target shard owned but not open.
///
/// # Errors
///
/// A target shard not reached or counted.
pub(super) fn target_held(role: &WriterRole, target: &IndexInfo) -> Result<u64, String> {
    let deadline = Instant::now()
        .checked_add(START_COUNT_WAIT)
        .unwrap_or_else(Instant::now);
    role.migrate_count_target(target, deadline, true)
        // ALLOC: error path; one message.
        .map_err(|e| format!("target [{}] could not be counted: {e}", target.name))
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
        return Err(format!(
            "source [{}] is migrating on this node",
            source.name
        ));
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
