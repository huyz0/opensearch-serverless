//! What a snapshot restore decides: its request body, the target names and
//! how each way it can fail is answered.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/snapshot/`
//! (`SnapshotHandler`'s restore branch, `SnapshotRequestBodies` and
//! `SnapshotOperations.restore`'s name resolution), shallow snapshots only
//! (ADR 0045).

use std::fmt::Write;

use oss_doc::mapping::json::{Json, parse, write_str};

use crate::indices::admin::check_name as check_index_name;
use crate::route::resolve::Refusal;
use crate::snapshot_admin::check_name;
pub use crate::snapshot_restore_aliases::{
    AliasPlan, AliasReport, MAX_RESTORE_ALIASES, plan_aliases,
};
pub use crate::snapshot_restore_global::{GlobalReport, global_state_too_large};
use crate::snapshot_restore_keys::check_keys;
use crate::snapshot_restore_rename::Rename;
use crate::snapshot_restore_settings::SettingsChange;
use crate::snapshot_take_admin::{MAX_TAKE_INDICES, too_large};

fn refuse(status: u16, kind: &'static str, reason: String) -> Refusal {
    Refusal {
        status,
        kind,
        reason,
    }
}

fn text(value: &Json) -> String {
    match value {
        Json::Str(s) | Json::Num(s) => s.clone(),
        // ALLOC: one name, bounded by the 1 MiB body.
        Json::Bool(b) => b.to_string(),
        // ALLOC: one short name, once a request.
        Json::Null => "null".to_owned(),
        // ALLOC: none held; an empty name.
        Json::Arr(_) | Json::Obj(_) => String::new(),
    }
}

/// What a restore was asked for.
#[derive(Debug, Clone)]
pub struct RestoreRequest {
    /// The indices to restore, in the order given and without repeats;
    /// `None` is every index the snapshot captured.
    pub indices: Option<Vec<String>>,
    /// The rename, when both its pattern and replacement were given.
    pub rename: Option<Rename>,
    /// What the created indices' settings drop and take on.
    pub settings: SettingsChange,
    /// Whether an index with shards that had no commit may be restored
    /// (`partial`); its failed shards come back empty.
    pub partial: bool,
    /// Whether the aliases the snapshot recorded come back (`include_aliases`).
    pub include_aliases: bool,
    /// The alias rename, when both its pattern and replacement were given.
    pub alias_rename: Option<Rename>,
    /// Whether the snapshot's global state is applied (`include_global_state`).
    pub include_global_state: bool,
}

/// The request of `POST /_snapshot/{repo}/{name}/_restore`, in the shell's
/// order: the names, the keys it refuses, the keys it does not know, then
/// the rename.
///
/// # Errors
///
/// 400 `invalid_snapshot_name_exception`; 400 `malformed_body` for a body
/// that is not an object; 501 `unsupported_restore` for a key the shell
/// refuses; 400 `unknown_parameter`; 400 `illegal_argument_exception` for a
/// rename pattern or replacement this node cannot apply.
pub fn request(repo: &str, name: &str, body: Option<&[u8]>) -> Result<RestoreRequest, Refusal> {
    check_name(repo, "repository")?;
    check_name(name, "snapshot")?;
    let members = match body.filter(|b| !b.is_empty()) {
        // ALLOC: none held; an empty list.
        None => Vec::new(),
        Some(bytes) => match parse(bytes) {
            Ok(Json::Obj(members)) => members,
            _ => {
                return Err(refuse(
                    400,
                    "malformed_body",
                    // ALLOC: error path; one message.
                    "could not parse the snapshot request: the body is not a JSON object"
                        .to_owned(),
                ));
            }
        },
    };
    check_keys(&members)?;
    let get = |key: &str| {
        members
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .filter(|v| !matches!(v, Json::Null))
    };
    let indices = get("indices")
        .map(|field| -> Result<Vec<String>, Refusal> {
            // ALLOC: one name each, bounded by the 1 MiB body.
            let mut indices: Vec<String> = Vec::new();
            let mut push = |name: String| {
                if !indices.contains(&name) {
                    indices.push(name);
                }
            };
            match field {
                Json::Str(list) => list
                    .split(',')
                    .filter(|piece| !piece.trim().is_empty())
                    // ALLOC: one name, bounded by the 1 MiB body.
                    .for_each(|piece| push(piece.trim().to_owned())),
                Json::Arr(items) => items.iter().for_each(|item| push(text(item))),
                _ => {
                    return Err(refuse(
                        400,
                        "illegal_argument_exception",
                        // ALLOC: error path; one message.
                        "malformed indices section, should be an array of strings".to_owned(),
                    ));
                }
            }
            Ok(indices)
        })
        .transpose()?
        // An empty list, as `_all`, restores every captured index, as
        // `IndexNameExpressionResolver.isAllIndices` reads it.
        .filter(|indices| !indices.is_empty() && *indices != ["_all"]);
    let rename = match (get("rename_pattern"), get("rename_replacement")) {
        (Some(pattern), Some(with)) => Some(Rename::new(&text(pattern), &text(with))?),
        _ => None,
    };
    let alias_rename = match (get("rename_alias_pattern"), get("rename_alias_replacement")) {
        (Some(pattern), Some(with)) => Some(Rename::new(&text(pattern), &text(with))?),
        _ => None,
    };
    let include_aliases = matches!(get("include_aliases"), Some(Json::Bool(true)));
    let partial = matches!(get("partial"), Some(Json::Bool(true)));
    let include_global_state = matches!(get("include_global_state"), Some(Json::Bool(true)));
    let settings = SettingsChange::parse(get("index_settings"), get("ignore_index_settings"))?;
    Ok(RestoreRequest {
        indices,
        rename,
        settings,
        partial,
        include_aliases,
        alias_rename,
        include_global_state,
    })
}

/// One index to restore: what the snapshot calls it and what it becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The captured index's name.
    pub source: String,
    /// The restored index's name.
    pub target: String,
}

/// The names a restore asks for, read as `IndexUtils.filterIndices` reads
/// them: a `*` pattern stands for every captured index it matches, in
/// captured order; a `-` name or pattern, applied after the rest, removes
/// what it matches, and a list of only those starts from every captured
/// index (`-*` restores none); a leading `+` is dropped. A plain name stays
/// as written, to be refused if the snapshot lacks it; an exact exclusion
/// the snapshot lacks is refused here, as core refuses it. No repeats.
fn expand<'a>(named: &'a [String], captured: &'a [String]) -> Result<Vec<&'a str>, Refusal> {
    let excluded = |n: &&String| n.starts_with('-');
    // Exclusions are applied last, so the list starts from every index only
    // when it holds nothing else.
    let mut out: Vec<&str> = if named.iter().all(|n| excluded(&n)) {
        // ALLOC: one reference a captured index.
        captured.iter().map(String::as_str).collect()
    } else {
        // ALLOC: an empty list; one reference an index, at most the names given plus those captured.
        Vec::new()
    };
    for name in named.iter().filter(|n| !excluded(n)) {
        // A captured name is itself, even one starting with `+`.
        let name = if captured.contains(name) {
            name.as_str()
        } else {
            name.strip_prefix('+').unwrap_or(name)
        };
        if captured.iter().any(|c| c == name) || !name.contains('*') {
            if !out.contains(&name) {
                out.push(name);
            }
            continue;
        }
        for index in captured.iter().filter(|c| crate::glob::glob(name, c)) {
            if !out.contains(&index.as_str()) {
                out.push(index);
            }
        }
    }
    for name in named.iter().filter(excluded) {
        let pattern = name.get(1..).unwrap_or_default();
        // An exact name must be captured, as a plain one must.
        if !pattern.contains('*') && !captured.iter().any(|c| c == pattern) {
            return Err(index_not_captured(pattern));
        }
        out.retain(|index| !crate::glob::glob(pattern, index));
    }
    Ok(out)
}

/// Resolves every target name before anything is written, as the shell does:
/// each requested index must be captured, no two may become one name, and
/// no target may be a reserved name (the node checks the rest of a name's
/// rules against the metadata plane's).
///
/// # Errors
///
/// 404 `index_not_found` for an index the snapshot did not capture; 400
/// `index_already_exists` for two sources with one target; 400
/// `snapshot_too_large` for more than [`MAX_TAKE_INDICES`] indices; the
/// index-name refusal for a target that is no name.
pub fn plan(request: &RestoreRequest, captured: &[String]) -> Result<Vec<Target>, Refusal> {
    let requested: Vec<&str> = match &request.indices {
        Some(named) => expand(named, captured)?,
        // ALLOC: one reference a captured index.
        None => captured.iter().map(String::as_str).collect(),
    };
    if requested.len() > MAX_TAKE_INDICES {
        // ALLOC: error path; one message.
        return Err(too_large(&format!(
            "a restore names at most {MAX_TAKE_INDICES} indices; this one names {}",
            requested.len()
        )));
    }
    for name in &requested {
        if !captured.iter().any(|c| c == name) {
            return Err(index_not_captured(name));
        }
    }
    // ALLOC: one entry an index, at most MAX_TAKE_INDICES.
    let mut targets: Vec<Target> = Vec::with_capacity(requested.len());
    for source in requested {
        let target = request
            .rename
            .as_ref()
            // ALLOC: one name an index, at most MAX_TAKE_INDICES.
            .map_or_else(|| source.to_owned(), |r| r.apply(source));
        if let Some(first) = targets.iter().find(|t| t.target == target) {
            return Err(refuse(
                400,
                "index_already_exists",
                // ALLOC: error path; one message.
                format!(
                    "indices [{}] and [{source}] would both be restored as [{target}]",
                    first.source
                ),
            ));
        }
        check_index_name(&target, true)?;
        targets.push(Target {
            // ALLOC: one name an index, at most MAX_TAKE_INDICES.
            source: source.to_owned(),
            target,
        });
    }
    Ok(targets)
}

/// The refusal for an index the snapshot did not capture.
#[must_use]
pub fn index_not_captured(index: &str) -> Refusal {
    refuse(
        404,
        "index_not_found",
        // ALLOC: error path; one message.
        format!("index [{index}] was not captured in the snapshot"),
    )
}

/// The refusal for a target that already names an index or alias.
#[must_use]
pub fn target_exists(target: &str) -> Refusal {
    refuse(
        400,
        "index_already_exists",
        // ALLOC: error path; one message.
        format!("[{target}] already exists"),
    )
}

/// The refusal for a snapshot still being taken.
#[must_use]
pub fn in_progress(repo: &str, name: &str) -> Refusal {
    refuse(
        409,
        "snapshot_in_progress",
        // ALLOC: error path; one message.
        format!("snapshot {repo}/{name} is still being taken; there is nothing to restore yet"),
    )
}

/// The refusal for a shard that something else published on first.
#[must_use]
pub fn restore_conflict(index: &str, shard: u32) -> Refusal {
    refuse(
        409,
        "restore_conflict",
        // ALLOC: error path; one message.
        format!(
            "shard {shard} of [{index}] was written by something else while it was being \
             restored; the restore was rolled back and can be retried"
        ),
    )
}

/// The refusal for what a restore does not carry.
#[must_use]
pub fn unsupported_content(index: &str, why: &str) -> Refusal {
    refuse(
        501,
        "unsupported_snapshot_content",
        // ALLOC: error path; one message.
        format!("[{index}] cannot be restored here: {why}"),
    )
}

/// The refusal while restoring is switched off.
#[must_use]
pub fn restore_disabled() -> Refusal {
    refuse(
        501,
        "unsupported_operation",
        // ALLOC: error path; one message.
        "restoring snapshots is not enabled on this node (serverless.snapshots.restore.enabled)"
            .to_owned(),
    )
}

/// The answer of a restore that waited: the snapshot, the restored indices
/// and how many shards were copied.
#[must_use]
pub fn render_restored(snapshot: &str, targets: &[Target], shards: usize) -> String {
    render_restored_with(snapshot, targets, shards, None)
}

/// [`render_restored`] with the alias report inside the `snapshot` object
/// when the restore was asked for aliases.
#[must_use]
pub fn render_restored_with(
    snapshot: &str,
    targets: &[Target],
    shards: usize,
    aliases: Option<&AliasReport>,
) -> String {
    render_partial_restored(snapshot, targets, (shards, 0), (aliases, None))
}

/// The answer of a restore that may have created shards the snapshot had
/// no commit for: `(restored, failed)` shards, the failed ones empty.
/// Stock reports them allocated and `failed: 0`; reporting them is a
/// deliberate difference.
#[must_use]
pub fn render_partial_restored(
    snapshot: &str,
    targets: &[Target],
    (shards, failed): (usize, usize),
    (aliases, global): (Option<&AliasReport>, Option<&GlobalReport>),
) -> String {
    // ALLOC: the answer, one entry an index.
    let mut out = String::from("{\"snapshot\":{\"snapshot\":");
    write_str(&mut out, snapshot);
    out.push_str(",\"indices\":[");
    for (i, t) in targets.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_str(&mut out, &t.target);
    }
    let _ = write!(
        out,
        "],\"shards\":{{\"total\":{},\"failed\":{failed},\"successful\":{shards}}}",
        shards.saturating_add(failed)
    );
    if let Some(report) = aliases {
        report.write(&mut out);
    }
    if let Some(report) = global {
        report.write(&mut out);
    }
    out.push_str("}}");
    out
}

#[cfg(test)]
#[path = "snapshot_restore_admin_tests.rs"]
mod tests;
